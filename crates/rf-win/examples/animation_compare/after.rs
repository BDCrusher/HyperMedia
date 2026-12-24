use super::{Bgra, RgbaImage, diag, to_bgra};
use anyhow::{Context, ensure};
use std::{io::{Cursor,Read},path::Path};
const ANIM_BYTES:usize=48*1024*1024;
fn over(dst: &mut [u8], src: [u8;4]) {
    let a=u32::from(src[3]);
    let b=u32::from(dst[3]);
    if a==0 {return}
    if a==255 || b==0 {dst.copy_from_slice(&src);return}
    let n=a*255+b*(255-a);
    for i in 0..3 {
        dst[i]=((u32::from(src[i])*a*255 + u32::from(dst[i])*b*(255-a) + n/2)/n) as u8;
    }
    dst[3]=((n+127)/255) as u8;
}

// Use the same Triangle resize against the borrowed canvas instead of cloning a
// full-resolution image just to discard that clone after scaling.
fn resize_canvas(w: u32, h: u32, bytes: &[u8], nw: u32, nh: u32) -> anyhow::Result<Bgra> {
    let src = image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(w,h,bytes)
        .context("invalid animation canvas")?;
    let _span = diag::Span::new("image.resize_cpu");
    Ok(to_bgra(image::imageops::resize(&src, nw, nh, image::imageops::FilterType::Triangle)))
}

pub(super) fn apng_frames(bytes:&[u8], max_side:u32)->anyhow::Result<Vec<(Bgra,u32)>> {
    use png::{BlendOp, ColorType, DisposeOp, Transformations};
    let mut decoder=png::Decoder::new_with_limits(Cursor::new(bytes),png::Limits { bytes:64*1024*1024 });
    // Preserve the original 16-bit route rather than truncating before alpha blending.
    let info=decoder.read_header_info()?;
    ensure!(info.bit_depth != png::BitDepth::Sixteen,"16-bit APNG retains baseline decoder");
    decoder.set_transformations(Transformations::EXPAND);
    let mut reader=decoder.read_info()?;
    let info=reader.info();
    let count=info.animation_control.context("not APNG")?.num_frames;
    let (w,h)=(info.width,info.height);
    let canvas_bytes=u64::from(w).checked_mul(u64::from(h)).and_then(|n|n.checked_mul(4)).context("APNG canvas overflow")?;
    ensure!((2..=512).contains(&count) && (1..=24*1024*1024).contains(&canvas_bytes),"APNG exceeds bounded compositor");
    let (rw,rh)=super::fit(w,h,max_side.min(768));
    ensure!(u64::from(rw)*u64::from(rh)*4*u64::from(count)<=ANIM_BYTES as u64,"APNG frame budget");
    let mut raw=vec![0;reader.output_buffer_size().context("invalid APNG buffer")?];
    if info.frame_control.is_none() { reader.next_frame(&mut raw)?; }
    let mut canvas=vec![0;canvas_bytes as usize];
    let mut out=Vec::with_capacity(count as usize);
    let mut previous = Vec::new();
    for _ in 0..count {
        let frame=reader.next_frame(&mut raw)?;
        let f=reader.info().frame_control.context("missing APNG frame control")?;
        ensure!(frame.width==f.width && frame.height==f.height && f.x_offset.checked_add(f.width).is_some_and(|end|end<=w)
            && f.y_offset.checked_add(f.height).is_some_and(|end|end<=h),"APNG rectangle exceeds canvas");
        let (x,y,fw,fh)=(f.x_offset as usize,f.y_offset as usize,f.width as usize,f.height as usize);
        let channels=frame.color_type.samples();
        let restore_previous = f.dispose_op == DisposeOp::Previous;
        previous.clear();
        if restore_previous { previous.reserve(fw*fh*4); }
        for row in 0..fh {
            let pos=((y+row)*w as usize+x)*4;
            let dst=&mut canvas[pos..pos+fw*4];
            if restore_previous { previous.extend_from_slice(dst); }
            let data=&raw[row*frame.line_size..row*frame.line_size+fw*channels];
            for (dst,src) in dst.chunks_exact_mut(4).zip(data.chunks_exact(channels)) {
                let rgba=match frame.color_type {
                    ColorType::Rgba=>[src[0],src[1],src[2],src[3]],
                    ColorType::Rgb=>[src[0],src[1],src[2],255],
                    ColorType::GrayscaleAlpha=>[src[0],src[0],src[0],src[1]],
                    ColorType::Grayscale=>[src[0],src[0],src[0],255],
                    _=>anyhow::bail!("unexpected APNG color type"),
                };
                if f.blend_op==BlendOp::Source {dst.copy_from_slice(&rgba)} else {over(dst,rgba)}
            }
        }
        let shown = if (rw, rh) == (w, h) {
            to_bgra(RgbaImage::from_raw(w,h,canvas.clone()).context("APNG canvas")?)
        } else {
            resize_canvas(w, h, &canvas, rw, rh)?
        };
        let denominator=if f.delay_den==0 {100}else{u32::from(f.delay_den)};
        out.push((shown, (u32::from(f.delay_num)*1000/denominator).max(20)));
        if f.dispose_op!=DisposeOp::None {
            for row in 0..fh {
                let pos=((y+row)*w as usize+x)*4;
                let dst=&mut canvas[pos..pos+fw*4];
                if restore_previous {dst.copy_from_slice(&previous[row*fw*4..(row+1)*fw*4])}
                else {dst.fill(0)}
            }
        }
    }
    diag::label("image.animation_backend","APNG straight-alpha compositor");
    Ok(out)
}


/// Only the bounded, standard-color 8-bit route takes precedence over official pack.
pub(super) fn native_jxl(path:&Path,max_side:u32)->anyhow::Result<super::Decoded> {
    use jxl::api::*;
    let _span=diag::Span::new("image.jxl_in_process_decode");
    let mut data=Vec::new();
    std::fs::File::open(path)?.take(48*1024*1024+1).read_to_end(&mut data)?;
    ensure!(data.len()<=48*1024*1024, "JPEG XL exceeds input budget");
    let mut options=JxlDecoderOptions::default();
    options.sample_limit=Some(48*1024*1024);
    options.alpha_mode=AlphaMode::Unpremultiplied;
    let mut decoder=JxlDecoder::new(options);
    let mut input=data.as_slice();
    ensure!(decoder.process(&mut input,None,None)?==Event::BasicInfo,"missing JPEG XL headers");
    let info=decoder.basic_info().context("JPEG XL dimensions")?.clone();
    let srgb=|p:&JxlColorProfile|matches!(p,JxlColorProfile::Simple(
        JxlColorEncoding::RgbColorSpace {white_point:JxlWhitePoint::D65,primaries:JxlPrimaries::SRGB,transfer_function:JxlTransferFunction::SRGB,..}
        |JxlColorEncoding::GrayscaleColorSpace {white_point:JxlWhitePoint::D65,transfer_function:JxlTransferFunction::SRGB,..}));
    ensure!(decoder.embedded_color_profile().is_some_and(srgb)
        && matches!(info.bit_depth,JxlBitDepth::Int{bits_per_sample:1..=8})
        && info.extra_channels.len()<=1 && info.extra_channels.iter().all(|x|x.ec_type==ExtraChannel::Alpha),
        "JPEG XL profile retains official pack route");
    decoder.set_pixel_format(JxlPixelFormat::rgba8(info.extra_channels.len()))?;
    ensure!(decoder.output_color_profile().is_none_or(srgb),"non-sRGB JPEG XL output");
    let (w,h)=info.size;
    let len=w.checked_mul(h).and_then(|p|p.checked_mul(4)).context("JPEG XL canvas overflow")?;
    ensure!((1..=ANIM_BYTES).contains(&len) && w<=8192 && h<=8192,"JPEG XL canvas budget");
    let animated=info.animation.is_some();
    let explicit_test=std::env::var_os("DIRECTLOOK_NATIVE_JXL").is_some_and(|v| v=="1");
    ensure!(explicit_test || animated && info.orientation as u8 == 1,
        "still or oriented JPEG XL retains pack route");
    let cap=if animated{max_side.min(768)}else{max_side};
    let (rw,rh)=super::fit(w as u32,h as u32,cap);
    let retain=rw as usize*rh as usize*4;
    let mut frames=Vec::new();
    let mut pixels=vec![0u8;len];
    let mut delay=0;
    let mut complete=false;
    for _ in 0..1537 {
        let mut output=JxlOutputBuffer::new(&mut pixels,h,w*4);
        match decoder.process(&mut input,Some(std::slice::from_mut(&mut output)),None)?{
            Event::FrameHeader=>{
                let frame=decoder.frame_header().context("JPEG XL frame duration")?;
                delay=frame.duration.map_or(0,|x|x.round().clamp(20.,u32::MAX as f64) as u32);
            }
            Event::FrameComplete{has_more_frames}=>{
                ensure!(frames.len()<512 && (frames.len()+1)*retain<=ANIM_BYTES,"JPEG XL output frame budget");
                let shown = if (rw, rh) == (w as u32, h as u32) {
                    let img = RgbaImage::from_raw(w as u32, h as u32, std::mem::take(&mut pixels))
                        .context("JPEG XL pixel layout")?;
                    let out = to_bgra(img);
                    if has_more_frames { pixels = vec![0; len]; }
                    out
                } else {
                    let out = resize_canvas(w as u32, h as u32, &pixels, rw, rh)?;
                    if has_more_frames { pixels.fill(0); }
                    out
                };
                frames.push((shown,delay));
                if !has_more_frames {complete=true;break}
            }
            Event::Complete=>{complete=true;break},
            _=>anyhow::bail!("incomplete JPEG XL input")
        }
    }
    ensure!(complete && !frames.is_empty(),"JPEG XL has no fully decoded image");
    diag::label("image.input_pack","in-process JPEG XL");
    diag::label("image.codec","JPEG XL");
    Ok(super::Decoded{source:super::DecodedSource::Image,frames,width:w as u32,height:h as u32,
        orientation:info.orientation as u8,exif:Vec::new()})
}

