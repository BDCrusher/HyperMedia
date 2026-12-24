//! Original-resolution export. This path never inherits the preview's 768px budget and
//! yields one composed frame at a time to the encoder.
use super::{Bgra, Decoded, DecodedSource, color, fit, orient, routes, to_bgra, webp_exif_fields};
use anyhow::{Context, ensure};
use image::{AnimationDecoder, ImageDecoder, ImageFormat};
use std::fs::File;
use std::io::{BufReader, Seek};
use std::path::Path;

const MAX_INPUT: u64 = 128 * 1024 * 1024;
const MAX_PIXELS: u64 = 16_777_216;
const MAX_TOTAL_PIXELS: u64 = 268_435_456;
// WebP composes and emits one frame at a time. Give long 1080p clips a
// larger work allowance without relaxing frame, dimension or memory limits.
const MAX_WEBP_TOTAL_PIXELS: u64 = 1 << 30;
const MAX_FRAMES: usize = 512;
const MAX_DIMENSION: u32 = 16_384;

fn guard(w: u32, h: u32) -> anyhow::Result<u64> {
    let pixels = u64::from(w) * u64::from(h);
    ensure!(w <= MAX_DIMENSION && h <= MAX_DIMENSION && (1..=MAX_PIXELS).contains(&pixels),
        "Frame exceeds the safe full-resolution pixel limit");
    Ok(pixels)
}

/// Export target frame when `only` is set; otherwise visit the animation or page sequence.
/// Indices are zero-based. The callback is given the lossless original dimensions.
pub fn visit_original_frames(
    path: &Path,
    only: Option<usize>,
    mut visit: impl FnMut(usize, &Bgra) -> anyhow::Result<()>,
) -> anyhow::Result<usize> {
    let file = File::open(path)?;
    ensure!(file.metadata()?.len() <= MAX_INPUT, "Image exceeds the frame export input limit");
    let mut total = 0u64;
    let mut written = 0;
    let work_limit = if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("webp")) {
        MAX_WEBP_TOTAL_PIXELS
    } else { MAX_TOTAL_PIXELS };
    let mut emit = |index: usize, frame: &Bgra| -> anyhow::Result<bool> {
        ensure!(index < MAX_FRAMES, "Image exceeds the 512-frame export limit");
        total += guard(frame.width, frame.height)?;
        ensure!(total <= work_limit, "Image exceeds the frame export pixel budget");
        if only.is_none_or(|n| n == index) {
            visit(index, frame)?;
            written += 1;
        }
        Ok(only != Some(index))
    };
    let ext=path.extension().and_then(|x|x.to_str()).unwrap_or("");
    if ext.eq_ignore_ascii_case("svg") {
        super::visit_original_svg_frames(path,&mut emit)?;
    } else if ext.eq_ignore_ascii_case("ico") {
        visit_ico(path, &mut emit)?;
    } else if ext.eq_ignore_ascii_case("jxl") {
        routes::visit_jxl_export(path, &mut emit)?;
    } else if ext.eq_ignore_ascii_case("avif") {
        let (mut stream, first) = crate::look::avif_stream::AvifStream::open(path, MAX_DIMENSION)?
            .context("AVIF has no supported animation")?;
        guard(first.width, first.height)?;
        let last = only.unwrap_or(stream.frame_count() - 1);
        ensure!(last < stream.frame_count() && last < MAX_FRAMES,
            "Selected frame or sequence exceeds the 512-frame export limit");
        for index in only.unwrap_or(0)..=last {
            let (frame, _) = stream.frame(index, || false)?.context("Missing AVIF frame")?;
            if !emit(index, &frame)? { break; }
        }
    } else {
        use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
        let reader = image::ImageReader::new(BufReader::new(file)).with_guessed_format()?;
        let Some(format) = reader.format() else { anyhow::bail!("Unsupported frame export format") };
        let mut input = reader.into_inner();
        let mut animation_color = None;
        let mut orientation = 1;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_DIMENSION);
        limits.max_image_height = Some(MAX_DIMENSION);
        limits.max_alloc = Some(128 * 1024 * 1024);
        let decoder_limits = |d: &mut dyn ImageDecoder| -> anyhow::Result<()> {
            let (w, h) = d.dimensions();
            guard(w, h)?;
            d.set_limits(limits.clone())?;
            Ok(())
        };
        match format {
            ImageFormat::Tiff => {
                visit_tiff(path, MAX_DIMENSION, |i, _, _, frame| emit(i, &frame))?;
            }
            format => {
                let frames = match format {
                    ImageFormat::Gif => {
                        let mut d = GifDecoder::new(input)?;
                        decoder_limits(&mut d)?;
                        d.into_frames()
                    }
                    ImageFormat::Png => {
                        let start = input.stream_position()?;
                        let cicp = color::png_cicp_reader(&mut input);
                        input.seek(std::io::SeekFrom::Start(start))?;
                        let mut d = PngDecoder::with_limits(input, limits.clone())?;
                        decoder_limits(&mut d)?;
                        ensure!(d.is_apng()?, "PNG has no animation");
                        if d.color_type().bytes_per_pixel() != d.color_type().channel_count() {
                            drop(d);
                            let file = File::open(path)?;
                            let (frames, _) = super::gif_apng_stream::original_apng16(&file)?;
                            for (index, f) in frames.enumerate() {
                                if !emit(index, &to_bgra(f?.into_buffer()))? { break; }
                            }
                            ensure!(written > 0, "Selected APNG frame is not in the source");
                            return Ok(written);
                        }
                        let icc = if cicp.is_none() { d.icc_profile().ok().flatten() } else { None };
                        animation_color = Some(color::AnimationColor::new(icc.as_deref(), cicp));
                        d.apng()?.into_frames()
                    }
                    ImageFormat::WebP => {
                        let mut d = WebPDecoder::new(input)?;
                        decoder_limits(&mut d)?;
                        ensure!(d.has_animation(), "WebP has no animation");
                        orientation = d.exif_metadata().ok().flatten().map_or(1, |b| webp_exif_fields(&b).0);
                        animation_color = Some(color::AnimationColor::new(d.icc_profile().ok().flatten().as_deref(), None));
                        d.into_frames()
                    }
                    _ => anyhow::bail!("Unsupported frame export format"),
                };
                for (index, frame) in frames.enumerate() {
                    let rgba = orient(image::DynamicImage::ImageRgba8(frame?.into_buffer()), orientation).into_rgba8();
                    let mut frame = to_bgra(rgba);
                    if let Some(color) = &animation_color {
                        color.apply_bgra(&mut frame.data);
                    }
                    if !emit(index, &frame)? { break; }
                }
            }
        }
    }
    ensure!(written > 0, "Selected frame or page is not in the source");
    Ok(written)
}

/// The generic image decoder chooses the best ICO image. The page viewer must
/// expose every directory entry, including siblings with the same dimensions.
fn visit_ico(path: &Path, mut visit: impl FnMut(usize,&Bgra)->anyhow::Result<bool>) -> anyhow::Result<()> {
    const MAX_ICON: u64 = 16 * 1024 * 1024;
    let src=File::open(path)?;
    ensure!(src.metadata()?.len() <= MAX_ICON,"Icon exceeds 16 MiB");
    use std::io::Read as _;
    let mut data=Vec::new();
    src.take(MAX_ICON+1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= MAX_ICON && data.starts_with(&[0,0,1,0]),"Invalid icon header");
    let count=u16::from_le_bytes(data.get(4..6).ok_or_else(||anyhow::anyhow!("Missing icon directory"))?.try_into()?) as usize;
    ensure!((1..=128).contains(&count) && data.len()>=6+16*count,"Invalid icon directory");
    for i in 0..count {
        let e=&data[6+i*16..22+i*16];
        let n=u32::from_le_bytes(e[8..12].try_into()?) as usize;
        let offset=u32::from_le_bytes(e[12..16].try_into()?) as usize;
        ensure!(offset>=6+16*count && (1..=2*1024*1024).contains(&n),"Invalid icon entry");
        let bytes=data.get(offset..offset.checked_add(n).ok_or_else(||anyhow::anyhow!("Invalid icon entry size"))?)
            .ok_or_else(||anyhow::anyhow!("Truncated icon entry"))?;
        // Check the embedded format before the library can allocate from an
        // untrusted PNG/DIB header. ICO dimensions are limited to 256×256.
        let expected=(if e[0]==0 {256} else {u32::from(e[0])},if e[1]==0 {256} else {u32::from(e[1])});
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            ensure!(bytes.len()>=24 && &bytes[12..16]==b"IHDR","Invalid icon PNG");
            let w=u32::from_be_bytes(bytes[16..20].try_into()?);
            let h=u32::from_be_bytes(bytes[20..24].try_into()?);
            ensure!((w,h)==expected,"Icon PNG dimensions do not match the directory");
        } else {
            ensure!(bytes.len()>=16,"Truncated icon bitmap");
            let header=u32::from_le_bytes(bytes[..4].try_into()?);
            ensure!(header>=40,"Unsupported icon bitmap header");
            let w=i32::from_le_bytes(bytes[4..8].try_into()?);
            let h=i32::from_le_bytes(bytes[8..12].try_into()?);
            ensure!(w==expected.0 as i32 && h.unsigned_abs()==2*expected.1,"Icon bitmap dimensions do not match the directory");
        }
        let mut ico=Vec::with_capacity(22+n);
        ico.extend_from_slice(&[0,0,1,0,1,0]);
        ico.extend_from_slice(&e[..12]);
        ico.extend_from_slice(&22u32.to_le_bytes());
        ico.extend_from_slice(bytes);
        let decoded=image::load_from_memory_with_format(&ico,ImageFormat::Ico)?.into_rgba8();
        ensure!(decoded.dimensions()==expected,"Unexpected decoded icon dimensions");
        if !visit(i,&to_bgra(decoded))? {break}
    }
    Ok(())
}

pub(super) fn preview_ico(path: &Path, _max_side: u32) -> anyhow::Result<Decoded> {
    let mut frames=Vec::new();
    visit_ico(path,|_,frame|{
        frames.push((Bgra { width:frame.width,height:frame.height,data:frame.data.clone() },0));
        Ok(true)
    })?;
    ensure!(frames.len()>1,"Single-image icon");
    let size=(frames[0].0.width,frames[0].0.height);
    Ok(Decoded {source:DecodedSource::Image,frames,orientation:1,exif:Vec::new(), width:size.0,height:size.1})
}

pub(super) fn preview_tiff(path: &Path, max_side: u32) -> anyhow::Result<(Decoded, Vec<(u32, u32)>)> {
    let mut frames = Vec::new();
    let mut page_sizes = Vec::new();
    let mut retained = 0;
    visit_tiff(path, max_side.min(768), |_, w, h, frame| {
        retained += frame.data.len();
        if retained > 48 * 1024 * 1024 { return Ok(false); }
        frames.push((frame, 0));
        page_sizes.push((w, h));
        Ok(true)
    })?;
    ensure!(frames.len() > 1, "TIFF does not have multiple previewable pages");
    let (width, height) = page_sizes[0];
    Ok((Decoded {
        source: DecodedSource::WindowsCodec, frames, orientation: 1,
        exif: Vec::new(), width, height,
    }, page_sizes))
}

fn visit_tiff(
    path: &Path,
    max_side: u32,
    mut visit: impl FnMut(usize, u32, u32, Bgra) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::core::{Interface, PCWSTR};
    crate::shell::ensure_com();
    let path = crate::wide::wide(path);
    unsafe {
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let decoder = factory.CreateDecoderFromFilename(PCWSTR(path.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        let count = decoder.GetFrameCount()? as usize;
        ensure!(count <= MAX_FRAMES, "TIFF exceeds the 512-page limit");
        for index in 0..count {
            let page = decoder.GetFrame(index as u32)?;
            let (mut w, mut h) = (0, 0);
            page.GetSize(&mut w, &mut h)?;
            guard(w, h)?;
            let (nw, nh) = fit(w, h, max_side);
            let mut source: IWICBitmapSource = page.cast()?;
            if (w, h) != (nw, nh) {
                let scaler = factory.CreateBitmapScaler()?;
                scaler.Initialize(&source, nw, nh, WICBitmapInterpolationModeFant)?;
                source = scaler.cast()?;
            }
            let converter = factory.CreateFormatConverter()?;
            converter.Initialize(&source, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
            let stride = nw * 4;
            let mut data = vec![0; stride as usize * nh as usize];
            converter.CopyPixels(std::ptr::null(), stride, &mut data)?;
            if !visit(index, w, h, Bgra { width: nw, height: nh, data })? { break; }
        }
    }
    Ok(())
}


/// GIF-compatible repetition: finite count excludes the initial playback;
/// 'Once' omits the optional Netscape extension entirely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnimationRepeat {
    Once,
    Infinite,
    More(u16),
}

fn animation_repetitions(count: image::metadata::LoopCount) -> anyhow::Result<AnimationRepeat> {
    Ok(match count {
        image::metadata::LoopCount::Infinite => AnimationRepeat::Infinite,
        image::metadata::LoopCount::Finite(n) => match n.get()-1 {
            0 => AnimationRepeat::Once,
            n => AnimationRepeat::More(u16::try_from(n).map_err(|_|anyhow::anyhow!("Loop count exceeds the GIF limit"))?),
        },
    })
}

// Image's GIF decoder treats a missing Netscape block and an explicit infinite
// loop alike. Parse just the GIF container blocks so a one-shot stays one-shot.
pub(in crate::look) fn gif_repeat(reader: &mut BufReader<File>) -> anyhow::Result<AnimationRepeat> {
    use std::io::{Read,SeekFrom};
    fn read<const N:usize>(r:&mut impl Read) -> std::io::Result<[u8;N]> {
        let mut b=[0;N]; r.read_exact(&mut b)?; Ok(b)
    }
    let h=read::<13>(reader)?;
    ensure!(&h[..6]==b"GIF87a" || &h[..6]==b"GIF89a","Invalid GIF header");
    let palette=|flags:u8|if flags&128==0{0}else{3usize*(2usize<<usize::from(flags&7))};
    reader.seek_relative(palette(h[10]) as i64)?;
    let mut blocks=0u64;
    let mut repeat=None;
    loop {
        let lead=read::<1>(reader)?[0];
        let mut application=false;
        match lead {
            0x3b => break,
            0x21 => {
                if read::<1>(reader)?[0]==0xff {
                    let n=usize::from(read::<1>(reader)?[0]);
                    let mut b=[0u8;255];
                    reader.read_exact(&mut b[..n])?;
                    application=matches!(&b[..n],b"NETSCAPE2.0"|b"ANIMEXTS1.0");
                    if n==0 { continue; }
                }
            }
            0x2c => {
                let h=read::<9>(reader)?;
                reader.seek_relative(palette(h[8]) as i64)?;
                let _=read::<1>(reader)?;
            }
            _ => anyhow::bail!("Invalid GIF container block"),
        }
        let mut first=true;
        loop {
            let n=usize::from(read::<1>(reader)?[0]);
            if n==0 {break;}
            blocks+=1;
            ensure!(blocks<=2_000_000,"GIF has too many data blocks");
            if application && first {
                ensure!(n==3 && repeat.is_none(),"Ambiguous GIF loop metadata");
                let b=read::<3>(reader)?;
                ensure!(b[0]==1,"Invalid GIF loop metadata");
                repeat=Some(match u16::from_le_bytes([b[1],b[2]]) {
                    0=>AnimationRepeat::Infinite, n=>AnimationRepeat::More(n),
                });
            } else {
                reader.seek_relative(n as i64)?;
            }
            first=false;
        }
    }
    reader.seek(SeekFrom::Start(0))?;
    Ok(repeat.unwrap_or(AnimationRepeat::Once))
}

/// Stream full-size composed animation frames with preserved rational timing.
/// GIF, APNG, animated WebP, and supported JPEG XL use bounded built-in decoders.
pub fn visit_timed_animation(
    path:&Path,
    visit:impl FnMut(usize,&Bgra,image::Delay,AnimationRepeat)->anyhow::Result<()>,
)->anyhow::Result<usize>{
    visit_timed_animation_large(path,false,visit)
}

pub(in crate::look) fn visit_timed_animation_large(
    path:&Path,large:bool,
    mut visit:impl FnMut(usize,&Bgra,image::Delay,AnimationRepeat)->anyhow::Result<()>,
)->anyhow::Result<usize>{
    use image::codecs::{gif::GifDecoder,png::PngDecoder,webp::WebPDecoder};
    use std::io::SeekFrom;
    let file=File::open(path)?;
    ensure!(file.metadata()?.len()<=MAX_INPUT,"Animation exceeds the export input limit");
    if path.extension().is_some_and(|x|x.eq_ignore_ascii_case("jxl")) {
        let mut count=0;
        let mut total=0;
        routes::visit_jxl_animation(path,|index,frame,ms,loops|{
            total+=guard(frame.width,frame.height)?;
            ensure!(total<=MAX_TOTAL_PIXELS,"Animation exceeds the animation export pixel budget");
            ensure!((0. ..=655_354.999).contains(&ms),"Frame delay exceeds the GIF time limit");
            // GIF rounds duration to centiseconds; retain sub-millisecond JXL
            // timing until then instead of using viewer's minimum delay.
            let delay=image::Delay::from_numer_denom_ms((ms*1000.).round() as u32,1000);
            let repeat=animation_repetitions(std::num::NonZeroU32::new(loops).map_or(
                image::metadata::LoopCount::Infinite,image::metadata::LoopCount::Finite))?;
            visit(index,frame,delay,repeat)?;
            count+=1;
            Ok(())
        })?;
        ensure!(count>=2,"Source does not have two animation frames");
        return Ok(count);
    }
    if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("avif") || x.eq_ignore_ascii_case("avifs")) {
        let (mut stream, _) = crate::look::avif_stream::AvifStream::open(path, MAX_DIMENSION)?
            .context("AVIF has no supported animation")?;
        let count = stream.frame_count();
        ensure!((2..=MAX_FRAMES).contains(&count), "AVIF exceeds the bounded animation export frame count");
        let repeat = match stream.loop_plays() {
            None => AnimationRepeat::Infinite,
            Some(0 | 1) => AnimationRepeat::Once,
            Some(plays) => AnimationRepeat::More(plays - 1),
        };
        let mut total = 0;
        for index in 0..count {
            let (ticks, scale) = stream.original_frame_timing(index).context("Missing AVIF timing")?;
            ensure!(scale > 0, "Invalid AVIF time scale");
            let mut n = u64::from(ticks) * 1000;
            let mut d = u64::from(scale);
            let (mut a, mut b) = (n,d);
            while b != 0 { (a,b) = (b,a%b); }
            n /= a;
            d /= a;
            ensure!(n <= u64::from(u32::MAX), "AVIF delay exceeds the animation export timing limits");
            let (frame, _) = stream.frame(index, || false)?.context("Missing AVIF frame")?;
            total += guard(frame.width, frame.height)?;
            ensure!(total <= MAX_TOTAL_PIXELS, "AVIF exceeds the animation export pixel budget");
            visit(index, &frame, image::Delay::from_numer_denom_ms(n as u32,d as u32), repeat)?;
        }
        return Ok(count);
    }
    let reader=image::ImageReader::new(BufReader::new(file)).with_guessed_format()?;
    let format=reader.format();
    let work_limit = if large {u64::MAX} else if format == Some(ImageFormat::WebP) {
        MAX_WEBP_TOTAL_PIXELS
    } else { MAX_TOTAL_PIXELS };
    let mut input=reader.into_inner();
    let mut limits=image::Limits::default();
    limits.max_image_width=Some(MAX_DIMENSION);
    limits.max_image_height=Some(MAX_DIMENSION);
    limits.max_alloc=Some(128*1024*1024);
    let check=|d:&mut dyn ImageDecoder|->anyhow::Result<()>{
        let(w,h)=d.dimensions();
        guard(w,h)?;
        d.set_limits(limits.clone())?;
        Ok(())
    };
    let mut color=None;
    let mut orientation=1;
    let (frames,repeat)=match format {
        Some(ImageFormat::Gif)=>{
            let repeat=gif_repeat(&mut input)?;
            let mut d=GifDecoder::new(input)?;
            check(&mut d)?;
            (d.into_frames(),repeat)
        }
        Some(ImageFormat::Png)=>{
            let cicp=color::png_cicp_reader(&mut input);
            input.seek(SeekFrom::Start(0))?;
            let mut d=PngDecoder::with_limits(input,limits.clone())?;
            check(&mut d)?;
            ensure!(d.is_apng()?,"PNG is not animated");
            if d.color_type().bytes_per_pixel() != d.color_type().channel_count() {
                drop(d);
                let file=File::open(path)?;
                let (frames,plays)=super::gif_apng_stream::original_apng16(&file)?;
                let repeat=match plays {
                    None=>AnimationRepeat::Infinite,
                    Some(1)=>AnimationRepeat::Once,
                    Some(n)=>AnimationRepeat::More(n.saturating_sub(1)),
                };
                (frames,repeat)
            } else {
                let icc=if cicp.is_none(){d.icc_profile().ok().flatten()}else{None};
                color=Some(color::AnimationColor::new(icc.as_deref(),cicp));
                let d=d.apng()?;
                let repeat=animation_repetitions(d.loop_count())?;
                (d.into_frames(),repeat)
            }
        }
        Some(ImageFormat::WebP)=>{
            let mut d=WebPDecoder::new(input)?;
            check(&mut d)?;
            ensure!(d.has_animation(),"WebP is not animated");
            orientation=d.exif_metadata().ok().flatten().map_or(1,|b|webp_exif_fields(&b).0);
            color=Some(color::AnimationColor::new(d.icc_profile().ok().flatten().as_deref(),None));
            let repeat=animation_repetitions(d.loop_count())?;
            (d.into_frames(),repeat)
        }
        _=>anyhow::bail!("Animation export supports GIF, APNG, animated WebP, and JPEG XL sources"),
    };
    let mut count=0;
    let mut total=0;
    for (index,f) in frames.enumerate() {
        ensure!(index<MAX_FRAMES,"Animation exceeds the 512-frame export limit");
        let f=f?;
        let delay=f.delay();
        let rgba=orient(image::DynamicImage::ImageRgba8(f.into_buffer()),orientation).into_rgba8();
        let mut f=to_bgra(rgba);
        total+=guard(f.width,f.height)?;
        ensure!(total<=work_limit,"Animation exceeds the animation export pixel budget");
        if let Some(color)=&color {color.apply_bgra(&mut f.data);}
        visit(index,&f,delay,repeat)?;
        count+=1;
    }
    ensure!(count>=2,"Source does not have two animation frames");
    Ok(count)
}

