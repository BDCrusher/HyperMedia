//! Narrow, bounded codec routes. The established decoder remains the fallback.
use super::{Bgra, DynamicImage, ImageDecoder, RgbaImage, diag, finish_thumbnail, orient, thumbnail_target, to_bgra};
use anyhow::{Context, ensure};
use std::{io::{Cursor, Read}, path::Path};

const JPEG_INPUT: usize = 24 * 1024 * 1024;
const ANIM_BYTES: usize = 48 * 1024 * 1024;

pub(super) fn scaled_jpeg(path: &Path, max_side: u32) -> anyhow::Result<Bgra> {
    let (pixels,_,_,_)=jpeg_idct(path,max_side,false)?;
    Ok(pixels)
}

pub(super) fn jpeg_preview(path: &Path, max_side: u32) -> anyhow::Result<super::Decoded> {
    let (pixels,(width,height),orientation,exif)=jpeg_idct(path,max_side,true)?;
    Ok(super::Decoded {source:super::DecodedSource::Image,frames:vec![(pixels,0)],orientation,exif,width,height})
}

fn jpeg_idct(path:&Path,max_side:u32,preview:bool) -> anyhow::Result<(Bgra,(u32,u32),u8,Vec<(String,String)>)> {
    use libjpeg_turbo_rs::{Decoder, PixelFormat, ScalingFactor};
    let mut bytes = Vec::new();
    {
        let _span = diag::Span::new("thumb.jpeg_read_file_bytes");
        std::fs::File::open(path)?.take((JPEG_INPUT + 1) as u64).read_to_end(&mut bytes)?;
    }
    ensure!(bytes.len() <= JPEG_INPUT && bytes.starts_with(&[0xff,0xd8,0xff]), "outside scaled JPEG route");
    let decoder = Decoder::new(&bytes)?;
    let head = decoder.header();
    let (w,h) = (u32::from(head.width),u32::from(head.height));
    ensure!(w != 0 && h != 0 && u64::from(w)*u64::from(h) <= 32_000_000
        && head.precision == 8 && !head.is_lossless && matches!(head.components.len(),1|3), "outside scaled JPEG route");
    let mut info = image::ImageReader::with_format(Cursor::new(&bytes), image::ImageFormat::Jpeg).into_decoder()?;
    let icc=info.icc_profile()?;
    ensure!(icc.is_none() || (preview && head.components.len()==3), "profiled JPEG uses ordinary decode");
    let (orientation,exif) = info.exif_metadata()?.map_or((1,Vec::new()),|raw| super::exif_fields(&raw,1));
    let target = if preview { max_side.clamp(1,2048) } else { thumbnail_target(w,h,max_side) };
    if preview {
        ensure!(w.max(h)<=8192 && w.max(h)>target && w.max(h).div_ceil(2)>=target,
            "JPEG does not benefit from scaled viewer decode");
    }
    let short = u64::from(w.min(h));
    let (dw,dh)=super::fit(w,h,target);
    let denominator = [8_u64,4,2].into_iter().find(|&d| u64::from(w.max(h)).div_ceil(d) >= u64::from(dw.max(dh))
        && short.div_ceil(d) >= u64::from(dw.min(dh)))
        .context("no useful JPEG IDCT scale")?;
    let img=if let Some(img)=super::vio_jpeg::scaled(&bytes,w,h,denominator){
        diag::label("thumb.backend","Vio scaled JPEG IDCT");img
    }else{
        let _span = diag::Span::new("thumb.jpeg_scaled_idct");
        let output=decoder.with_output_format(PixelFormat::Rgba)
            .with_scale(ScalingFactor::try_new(1,denominator as u32)?).decode_image()?;
        let (sw,sh)=(u32::try_from(output.width)?,u32::try_from(output.height)?);
        RgbaImage::from_raw(sw,sh,output.data).context("RGB layout")?
    };
    let (dw,dh)=if (5..=8).contains(&orientation){(dh,dw)}else{(dw,dh)};
    let mut img=DynamicImage::ImageRgba8(img);
    if let Some(icc)=icc.as_deref() {
        img=DynamicImage::ImageRgba8(super::color::convert(&img,Some(icc),None).context("profiled JPEG retains original decoder")?);
    }
    let img=orient(img,orientation).into_rgba8();
    let img=if img.dimensions()==(dw,dh) {img} else {
        let _span=diag::Span::new("thumb.jpeg_scaled_geometry_fit");
        if preview {
            super::shrink_raw_preview(img,target)
        } else {
            image::imageops::resize(&img,dw,dh,image::imageops::FilterType::Triangle)
        }
    };
    let original=if (5..=8).contains(&orientation) {(h,w)} else {(w,h)};
    let pixels=if preview {to_bgra(img)} else {finish_thumbnail(img,target)?};
    Ok((pixels,original,orientation,exif))
}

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


/// The bounded 8-bit route color-manages supported profiles before falling back to the pack.
pub(super) fn native_jxl(path:&Path,max_side:u32)->anyhow::Result<super::Decoded> {
    native_jxl_mode(path,max_side,false)
}
pub(super) fn native_jxl_mode(path:&Path,max_side:u32,thumbnail:bool)->anyhow::Result<super::Decoded> {
    let mut frames = Vec::new();
    let mut bytes = 0;
    let (width, height, orientation) = native_jxl_visit(path, max_side, false, thumbnail, |_, frame, delay, _| {
        bytes += frame.data.len();
        ensure!(bytes <= ANIM_BYTES, "JPEG XL preview frame budget");
        frames.push((frame, delay.map_or(0,|ms|ms.round().clamp(20.,u32::MAX as f64) as u32)));
        Ok(true)
    })?;
    Ok(super::Decoded{source:super::DecodedSource::Image,frames,width,height,orientation,exif:Vec::new()})
}

pub(super) fn visit_jxl_export(
    path: &Path,
    mut visit: impl FnMut(usize, &Bgra) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    if let Ok(Some((mut stream, _))) = super::JxlStream::open(path, u32::MAX) {
        for index in 0..stream.frame_count() {
            let (frame, _) = stream.frame(index, || false)?.context("Missing JPEG XL frame")?;
            if !visit(index, &frame)? { break; }
        }
        return Ok(());
    }
    native_jxl_visit(path, u32::MAX, true, false, |index, frame, _, _| visit(index, &frame))?;
    Ok(())
}

pub(super) fn visit_jxl_animation(
    path:&Path,
    mut visit:impl FnMut(usize,&Bgra,f64,u32)->anyhow::Result<()>,
)->anyhow::Result<()>{
    if let Ok(Some((mut stream, _))) = super::JxlStream::open(path, u32::MAX) {
        let loops = stream.original_loop_count();
        for index in 0..stream.frame_count() {
            let ms = stream.original_frame_duration_ms(index).context("Missing JPEG XL frame delay")?;
            let (frame, _) = stream.frame(index, || false)?.context("Missing JPEG XL frame")?;
            visit(index, &frame, ms, loops)?;
        }
        return Ok(());
    }
    native_jxl_visit(path,u32::MAX,true,false,|i,frame,ms,loops| {
        visit(i,&frame,ms.context("Missing JPEG XL animation frame timing")?,loops.context("JPEG XL is not animated")?)?;
        Ok(true)
    })?;
    Ok(())
}

type HdrJxl = (image::ImageBuffer<image::Rgba<u16>, Vec<u16>>, u8, u8);

pub(in crate::look) fn read_hdr_jxl(bytes: &[u8]) -> anyhow::Result<HdrJxl> {
    use jxl::api::*;
    let mut options = JxlDecoderOptions::default();
    options.sample_limit = Some(48 * 1024 * 1024);
    options.alpha_mode = AlphaMode::Unpremultiplied;
    options.max_profile_level = ProfileLevel::Main10;
    let mut decoder = JxlDecoder::new(options);
    let mut input = bytes;
    ensure!(decoder.process(&mut input, None, None)? == Event::BasicInfo, "Missing JPEG XL headers");
    let info = decoder.basic_info().context("JPEG XL dimensions")?.clone();
    let tags = jxl_hdr_tags(decoder.embedded_color_profile())
        .context("Native HDR requires JPEG XL tagged with supported D65 RGB PQ or HLG")?;
    read_hdr_jxl_frame(&mut decoder, &mut input, &info, tags)
}

fn jxl_hdr_tags(profile: Option<&jxl::api::JxlColorProfile>) -> Option<(u8, u8)> {
    use jxl::api::*;
    let Some(JxlColorProfile::Simple(JxlColorEncoding::RgbColorSpace {
        white_point: JxlWhitePoint::D65, primaries, transfer_function, ..
    })) = profile else { return None };
    let p = match primaries {
        JxlPrimaries::SRGB => 1,
        JxlPrimaries::BT2100 => 9,
        JxlPrimaries::P3 => 12,
        _ => return None,
    };
    let t = match transfer_function {
        JxlTransferFunction::PQ => 16,
        JxlTransferFunction::HLG => 18,
        _ => return None,
    };
    Some((p, t))
}

fn read_hdr_jxl_frame(
    decoder: &mut jxl::api::JxlDecoder,
    input: &mut &[u8],
    info: &jxl::api::JxlBasicInfo,
    tags: (u8, u8),
) -> anyhow::Result<HdrJxl> {
    use jxl::api::*;
    ensure!(info.animation.is_none(), "Native JPEG XL HDR preview supports still images only");
    ensure!(
        matches!(info.bit_depth, JxlBitDepth::Int { bits_per_sample: 1..=16 })
            && info.extra_channels.len() <= 1
            && info.extra_channels.iter().all(|x| x.ec_type == ExtraChannel::Alpha),
        "Unsupported HDR JPEG XL channel layout"
    );
    decoder.set_pixel_format(JxlPixelFormat::rgba16(info.extra_channels.len()))?;
    ensure!(jxl_hdr_tags(decoder.output_color_profile()) == Some(tags),
        "The JPEG XL decoder did not retain the source HDR profile");
    let (w, h) = info.size;
    let len = w.checked_mul(h).and_then(|n| n.checked_mul(8)).context("JPEG XL canvas overflow")?;
    ensure!((1..=96 * 1024 * 1024).contains(&len) && w <= 8192 && h <= 8192,
        "HDR JPEG XL exceeds the pixel budget");
    let mut pixels = vec![0_u8; len];
    loop {
        let mut output = JxlOutputBuffer::new(&mut pixels, h, w * 8);
        match decoder.process(input, Some(std::slice::from_mut(&mut output)), None)? {
            Event::FrameHeader => {},
            Event::FrameComplete { has_more_frames: false } => break,
            _ => anyhow::bail!("Incomplete or unsupported still JPEG XL"),
        }
    }
    let samples = pixels.chunks_exact(2).map(|v| u16::from_ne_bytes([v[0], v[1]])).collect();
    let img = image::ImageBuffer::from_raw(w as u32, h as u32, samples).context("JPEG XL pixel layout")?;
    Ok((img, tags.0, tags.1))
}

fn native_jxl_visit(
    path: &Path, max_side: u32, original: bool, thumbnail: bool,
    mut visit: impl FnMut(usize, Bgra, Option<f64>, Option<u32>) -> anyhow::Result<bool>,
) -> anyhow::Result<(u32, u32, u8)> {
    use jxl::api::*;
    let _span=diag::Span::new("image.jxl_in_process_decode");
    let mut data=Vec::new();
    std::fs::File::open(path)?.take(48*1024*1024+1).read_to_end(&mut data)?;
    ensure!(data.len()<=48*1024*1024, "JPEG XL exceeds input budget");
    let mut options=JxlDecoderOptions::default();
    options.sample_limit=Some(48*1024*1024);
    options.alpha_mode=AlphaMode::Unpremultiplied;
    options.max_profile_level=ProfileLevel::Main10;
    let mut decoder=JxlDecoder::new(options);
    let mut input=data.as_slice();
    // Keep the original frame/sample limits for ordinary and animated images.
    // A large Linear Float JXL can exceed the ordinary header's sample cap;
    // retry only through the stricter, still-only float path in that case.
    let header = decoder.process(&mut input,None,None);
    if !matches!(&header, Ok(Event::BasicInfo))
        || decoder.basic_info().is_some_and(|info| matches!(info.bit_depth,JxlBitDepth::Float {..}))
    {
        let float=crate::look::jxl_float::decode(&data)?;
        let (w,h)=float.rgba.dimensions();
        let orientation=float.orientation;
        let rgba=crate::look::jxl_float::tone_map(&float);
        drop(float);
        visit(0,to_bgra(super::shrink(rgba,max_side)),None,None)?;
        diag::label("image.input_pack","in-process JPEG XL float tone mapping");
        return Ok((w,h,orientation));
    }
    let info=decoder.basic_info().context("JPEG XL dimensions")?.clone();
    if let Some(tags) = jxl_hdr_tags(decoder.embedded_color_profile()) {
        let (img, primaries, transfer) = read_hdr_jxl_frame(&mut decoder, &mut input, &info, tags)?;
        let (w, h) = img.dimensions();
        let rgba = super::color::tone_map(&DynamicImage::ImageRgba16(img), primaries, transfer);
        // The decoder has already applied the JXL orientation to pixels and dimensions.
        visit(0, to_bgra(super::shrink(rgba, max_side)), None, None)?;
        diag::label("image.input_pack", "in-process JPEG XL HDR tone mapping");
        diag::label("image.codec", "JPEG XL");
        return Ok((w, h, info.orientation as u8));
    }
    let srgb=|p:&JxlColorProfile|matches!(p,JxlColorProfile::Simple(
        JxlColorEncoding::RgbColorSpace {white_point:JxlWhitePoint::D65,primaries:JxlPrimaries::SRGB,transfer_function:JxlTransferFunction::SRGB,..}
        |JxlColorEncoding::GrayscaleColorSpace {white_point:JxlWhitePoint::D65,transfer_function:JxlTransferFunction::SRGB,..}));
    ensure!(matches!(info.bit_depth,JxlBitDepth::Int{bits_per_sample:1..=8})
        && info.extra_channels.len()<=1 && info.extra_channels.iter().all(|x|x.ec_type==ExtraChannel::Alpha),
        "JPEG XL profile retains official pack route");
    decoder.set_pixel_format(JxlPixelFormat::rgba8(info.extra_channels.len()))?;
    // The source/embedded profile can differ from the actual output profile,
    // particularly when the JXL decoder converts an XYB stream to sRGB itself.
    let output_profile = decoder.output_color_profile().context("missing JPEG XL output profile")?;
    let embedded_icc = matches!(decoder.embedded_color_profile(), Some(JxlColorProfile::Icc(_)));
    let color = match output_profile {
        JxlColorProfile::Icc(profile) => super::color::AnimationColor::new(Some(profile), None),
        JxlColorProfile::Simple(JxlColorEncoding::RgbColorSpace {
            white_point:JxlWhitePoint::D65,primaries:JxlPrimaries::P3,transfer_function:JxlTransferFunction::SRGB,..
        }) => super::color::AnimationColor::new(None, Some((12, 13))),
        _ => super::color::AnimationColor::new(None, None),
    };
    ensure!(srgb(output_profile) || color.is_active(),"JPEG XL output profile retains official pack route");
    let (w,h)=info.size;
    let len=w.checked_mul(h).and_then(|p|p.checked_mul(4)).context("JPEG XL canvas overflow")?;
    ensure!((1..=ANIM_BYTES).contains(&len) && w<=8192 && h<=8192,"JPEG XL canvas budget");
    let loops=info.animation.as_ref().map(|a|a.num_loops);
    let animated=loops.is_some();
    let explicit_test=std::env::var_os("DIRECTLOOK_NATIVE_JXL").is_some_and(|v| v=="1");
    // Only the verified ordinary 8-bit unprofiled sRGB original-profile still subset may
    // bypass the older fallback for a catalog thumbnail. Full viewer,
    // animation, HDR, CMYK, extra planes, and oriented/ICC images keep
    // the established routing. The preceding gain-map route is unchanged.
    let ordinary_thumbnail=thumbnail && info.uses_original_profile && !animated && !embedded_icc && !color.is_active()
        && srgb(output_profile) && info.orientation as u8==1
        && matches!(info.bit_depth,JxlBitDepth::Int{bits_per_sample:8});
    if ordinary_thumbnail && std::env::var_os("HYPERMEDIA_TEST_CODEC_TRACE").is_some(){
        eprintln!("codec-route: native-jxl-thumbnail");
    }
    ensure!(explicit_test || ordinary_thumbnail || (animated || embedded_icc || color.is_active()) && info.orientation as u8 == 1,
        "still or oriented JPEG XL retains pack route");
    let cap=if animated && !original{max_side.min(768)}else{max_side};
    let (rw,rh)=super::fit(w as u32,h as u32,cap);
    let mut count = 0;
    let mut pixels=vec![0u8;len];
    let mut delay=None;
    let mut complete=false;
    for _ in 0..1537 {
        let mut output=JxlOutputBuffer::new(&mut pixels,h,w*4);
        match decoder.process(&mut input,Some(std::slice::from_mut(&mut output)),None)?{
            Event::FrameHeader=>{
                let frame=decoder.frame_header().context("JPEG XL frame duration")?;
                delay=frame.duration;
            }
            Event::FrameComplete{has_more_frames}=>{
                ensure!(count < 512,"JPEG XL output frame budget");
                let mut shown = if (rw, rh) == (w as u32, h as u32) {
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
                color.apply_bgra(&mut shown.data);
                let more = visit(count, shown, delay, loops)?;
                count += 1;
                if !more {complete=true;break}
                if !has_more_frames {complete=true;break}
            }
            Event::Complete=>{complete=true;break},
            _=>anyhow::bail!("incomplete JPEG XL input")
        }
    }
    ensure!(complete && count > 0,"JPEG XL has no fully decoded image");
    diag::label("image.input_pack","in-process JPEG XL");
    diag::label("image.codec","JPEG XL");
    Ok((w as u32, h as u32, info.orientation as u8))
}



