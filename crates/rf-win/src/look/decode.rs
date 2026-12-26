//! DirectLook image decoding, including a separate fast path for embedded RAW previews.

use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, anyhow};
use image::{AnimationDecoder, DynamicImage, ImageDecoder, RgbaImage};

use crate::thumbs::Bgra;
use rf_core::diagnostics as diag;

#[path = "image_vio_jpeg.rs"]
mod vio_jpeg;
#[path = "image_routes.rs"]
pub(super) mod routes;
#[path = "svg_motion.rs"]
mod svg_motion;
#[path = "dng_sensor.rs"]
mod dng_sensor;
#[path = "dng_compressed.rs"]
mod dng_compressed;
#[path = "raw_helper.rs"]
mod raw_helper;
#[path = "legacy_stills.rs"]
mod legacy_stills;
#[path = "image_color.rs"]
pub(super) mod color;
#[path = "image_color_wic.rs"]
mod color_wic;
#[path = "image_frame_export.rs"]
mod frame_export;
#[path = "image_thumbnail_triangle.rs"]
mod thumbnail_triangle;
#[path = "image_webp_native.rs"]
mod webp_native;
#[path = "image_webp_stream.rs"]
mod webp_stream;
pub use webp_stream::WebpStream;
#[path = "image_jxl_stream.rs"]
mod jxl_stream;
pub(super) use jxl_stream::TaggedHdrStill;
pub use jxl_stream::JxlStream;
#[path = "jxl_progressive.rs"]
mod jxl_progressive;
pub use jxl_progressive::decode_first as decode_progressive_jxl;
#[path = "image_gif_native.rs"]
mod gif_native;
#[path = "image_gif_apng_stream.rs"]
mod gif_apng_stream;
pub(super) use gif_apng_stream::{apng16_source_hint, visit_native_apng16, visit_native_apng16_through};
pub use gif_apng_stream::GifApngStream;
pub(in crate::look) use frame_export::gif_repeat as gif_export_repeat;
pub use frame_export::{AnimationRepeat,visit_original_frames,visit_timed_animation};
pub(super) use frame_export::visit_timed_animation_large;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodedSource {
    Image,
    WindowsCodec,
    EmbeddedJpeg,
    RawSensor,
    ShellThumbnail,
    /// Legacy shell result for callers that also accept a file icon.
    ShellImage,
}

impl DecodedSource {
    pub fn diagnostics_label(self) -> &'static str {
        match self {
            Self::Image => "in-app image decoder",
            Self::WindowsCodec => "Windows Imaging Component",
            Self::EmbeddedJpeg => "embedded JPEG",
            Self::RawSensor => "bundled LibRaw sensor decoder",
            Self::ShellThumbnail => "Windows shell thumbnail",
            Self::ShellImage => "Windows shell image",
        }
    }
}

/// Ã‡Ã¶zÃ¼lmÃ¼ÅŸ resim: kareler (BGRA, sÃ¼re ms), yÃ¶n (EXIF 1â€“8), EXIF alanlarÄ±.
pub struct Decoded {
    pub source: DecodedSource,
    pub frames: Vec<(Bgra, u32)>,
    /// EXIF yÃ¶nÃ¼ (1 = dÃ¼z). Kareler zaten bu yÃ¶ne gÃ¶re dÃ¶ndÃ¼rÃ¼lmÃ¼ÅŸ gelir.
    pub orientation: u8,
    pub exif: Vec<(String, String)>,
    /// AsÄ±l boyut (dÃ¶ndÃ¼rÃ¼lmÃ¼ÅŸ, kÃ¼Ã§Ã¼ltÃ¼lmemiÅŸ).
    pub width: u32,
    pub height: u32,
}

const RAW_EXTENSIONS: &[&str] =
    &["arw", "cr2", "cr3", "crw", "dng", "erf", "kdc", "mef", "mos", "mrw", "nef", "nrw", "orf", "pef", "raf", "raw", "rw2", "rwl", "sr2", "srf", "srw", "x3f", "3fr", "arq", "bay", "cap", "dcr", "dcs", "drf", "fff", "gpr", "iiq", "k25", "mdc", "obm", "ptx", "pxn", "qtk", "rwz"];

pub fn is_raw(ext: &str) -> bool {
    RAW_EXTENSIONS.contains(&ext)
}

pub(super) fn to_bgra(img: RgbaImage) -> Bgra {
    let _span = diag::Span::new("image.channel_swizzle_cpu");
    let (width, height) = img.dimensions();
    let mut data = img.into_raw();
    for px in data.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Bgra { width, height, data }
}

/// En uzun kenarÄ± `max_side`'Ä± aÅŸmayacak boyut.
fn fit(w: u32, h: u32, max_side: u32) -> (u32, u32) {
    let m = w.max(h);
    if m <= max_side || m == 0 {
        return (w, h);
    }
    let s = max_side as f64 / m as f64;
    (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1))
}

pub(super) fn shrink(img: RgbaImage, max_side: u32) -> RgbaImage {
    let (w, h) = img.dimensions();
    let (nw, nh) = fit(w, h, max_side);
    if (nw, nh) == (w, h) { img } else {
        let _span = diag::Span::new("image.resize_cpu");
        image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle)
    }
}

fn shrink_raw_preview(img: RgbaImage, max_side: u32) -> RgbaImage {
    use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer, images};

    let (w, h) = img.dimensions();
    let (nw, nh) = fit(w, h, max_side);
    if (nw, nh) == (w, h) {
        return img;
    }

    // Embedded JPEGs are opaque. Bilinear convolution uses the same kernel as image's Triangle.
    if let Ok(src) = images::ImageRef::new(w, h, img.as_raw(), PixelType::U8x4) {
        let mut dst = images::Image::new(nw, nh, PixelType::U8x4);
        let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear)).use_alpha(false);
        if Resizer::new().resize(&src, &mut dst, &options).is_ok() {
            if let Some(resized) = RgbaImage::from_raw(nw, nh, dst.into_vec()) {
                return resized;
            }
        }
    }
    shrink(img, max_side)
}

pub(super) fn exif_fields(raw: &[u8], default_orientation: u8) -> (u8, Vec<(String, String)>) {
    let Ok(ex) = exif::Reader::new().read_raw(raw.to_vec()) else {
        return (default_orientation, Vec::new());
    };
    let orientation =
        ex.get_field(exif::Tag::Orientation, exif::In::PRIMARY).and_then(|f| f.value.get_uint(0)).map_or(default_orientation, |v| v.clamp(1, 8) as u8);
    let fields = ex
        .fields()
        .filter(|f| !matches!(f.tag, exif::Tag::MakerNote | exif::Tag::UserComment) && f.tag.description().is_some())
        .map(|f| (f.tag.to_string(), f.display_value().with_unit(&ex).to_string().trim_matches('"').to_string()))
        .filter(|(_, v)| !v.is_empty() && v.len() < 200)
        .collect();
    (orientation, fields)
}

fn webp_exif_fields(raw: &[u8]) -> (u8, Vec<(String, String)>) {
    if raw.len() > 4 * 1024 * 1024 { return (1, Vec::new()); }
    exif_fields(raw.strip_prefix(b"Exif\0\0").unwrap_or(raw), 1)
}

fn orient(img: DynamicImage, o: u8) -> DynamicImage {
    match o {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}

fn frames_of<'a>(frames: image::Frames<'a>, max_side: u32, orientation: u8) -> anyhow::Result<Vec<(Bgra, u32)>> {
    let mut out = Vec::new();
    let mut bytes = 0usize;
    for f in frames {
        let f = f?;
        let (n, d) = f.delay().numer_denom_ms();
        let ms = if d == 0 { 100 } else { (n / d).max(20) };
        let oriented = orient(DynamicImage::ImageRgba8(f.into_buffer()), orientation).into_rgba8();
        let frame = to_bgra(shrink(oriented, max_side.min(768)));
        bytes = bytes.saturating_add(frame.data.len());
        if bytes > 48 * 1024 * 1024 || out.len() >= 512 {
            out.truncate(1);
            break;
        }
        out.push((frame, ms));
    }
    Ok(out)
}

/// Animasyonlu GIF / APNG / WebP: birden Ã§ok kare varsa onlarÄ± dÃ¶ner.
fn animated(bytes: &[u8], format: image::ImageFormat, max_side: u32) -> Option<Vec<(Bgra, u32)>> {
    use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
    let (mut frames, color) = match format {
        image::ImageFormat::Gif => {
            let mut d = GifDecoder::new(Cursor::new(bytes)).ok()?;
            let icc = d.icc_profile().ok().flatten();
            let color = color::AnimationColor::new(icc.as_deref(), None);
            (frames_of(d.into_frames(), max_side, 1).ok()?, color)
        }
        image::ImageFormat::Png => {
            let mut d = PngDecoder::new(Cursor::new(bytes)).ok()?;
            if !d.is_apng().ok()? {
                return None;
            }
            let cicp = color::png_cicp(bytes);
            let icc = if cicp.is_none() { d.icc_profile().ok().flatten() } else { None };
            let color = color::AnimationColor::new(icc.as_deref(), cicp);
            let frames = match routes::apng_frames(bytes, max_side) {
                Ok(f) => f,
                // Keep the previous route for profiles outside the guarded compositor.
                Err(_) => frames_of(d.apng().ok()?.into_frames(), max_side, 1).ok()?,
            };
            (frames, color)
        }
        image::ImageFormat::WebP => {
            let mut d = WebPDecoder::new(Cursor::new(bytes)).ok()?;
            if !d.has_animation() {
                return None;
            }
            let icc = d.icc_profile().ok().flatten();
            let color = color::AnimationColor::new(icc.as_deref(), None);
            let orientation = d.exif_metadata().ok().flatten().map_or(1, |b| webp_exif_fields(&b).0);
            (frames_of(d.into_frames(), max_side, orientation).ok()?, color)
        }
        _ => return None,
    };
    for (frame, _) in &mut frames {
        color.apply_bgra(&mut frame.data);
    }
    (frames.len() > 1).then_some(frames)
}

fn with_image_crate(bytes: &[u8], max_side: u32) -> anyhow::Result<Decoded> {
    with_image_crate_oriented(bytes, max_side, 1, shrink)
}

fn with_image_crate_oriented(
    bytes: &[u8],
    max_side: u32,
    default_orientation: u8,
    resize: fn(RgbaImage, u32) -> RgbaImage,
) -> anyhow::Result<Decoded> {
    let reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let format = reader.format().ok_or_else(|| anyhow!("unknown format"))?;
    if diag::enabled() { diag::label("image.codec", image_codec(format)); }
    if max_side > 256 && format == image::ImageFormat::OpenExr
        && let Ok(rgba) = super::hdr_viewer::tone_map_exr_sdr(bytes)
    {
        let (width, height) = rgba.dimensions();
        return Ok(Decoded { source: DecodedSource::Image,
            frames: vec![(to_bgra(resize(rgba, max_side)), 0)], orientation: 1,
            exif: Vec::new(), width, height });
    }
    let animation = if max_side > 256 {
        let _span = diag::Span::new("image.animation_probe_and_decode");
        animated(bytes, format, max_side)
    } else { None };
    if let Some(frames) = animation {
        let (width, height) = (frames[0].0.width, frames[0].0.height);
        return Ok(Decoded { source: DecodedSource::Image, frames, orientation: 1, exif: Vec::new(), width, height });
    }
    let cicp = (max_side > 256 && format == image::ImageFormat::Png)
        .then(|| color::png_cicp(bytes)).flatten();
    let (dec, orientation, exif, icc) = {
        let _span = diag::Span::new("image.headers_and_exif_cpu");
        let mut dec = reader.into_decoder()?;
        let (orientation, exif) = dec.exif_metadata().ok().flatten()
            .map(|r| exif_fields(&r, default_orientation)).unwrap_or((default_orientation, Vec::new()));
        let icc = if max_side > 256 && cicp.is_none() { dec.icc_profile().ok().flatten() } else { None };
        (dec, orientation, exif, icc)
    };
    let img = {
        let _span = diag::Span::new("image.decode_and_orient_cpu");
        let img = if format == image::ImageFormat::WebP && let Some(rgba) = webp_native::decode(bytes, dec.dimensions()) {
            diag::label("image.decoder_backend", "libwebp lossy still");
            DynamicImage::ImageRgba8(rgba)
        } else {
            DynamicImage::from_decoder(dec)?
        };
        orient(img, orientation)
    };
    let (width, height) = (img.width(), img.height());
    let rgba = color::convert(&img, icc.as_deref(), cicp).unwrap_or_else(|| img.into_rgba8());
    Ok(Decoded { source: DecodedSource::Image, frames: vec![(to_bgra(resize(rgba, max_side)), 0)], orientation, exif, width, height })
}

pub(crate) fn svg_thumbnail(path:&Path,size:u32)->Option<Bgra> {
    use std::io::Read;
    const MAX_BYTES:u64=8*1024*1024;
    let mut bytes=Vec::new();
    std::fs::File::open(path).ok()?.take(MAX_BYTES+1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64>MAX_BYTES {return None;}
    svg(&bytes,size.max(1)).ok()?.frames.into_iter().next().map(|(pixels,_)|pixels)
}

fn svg(bytes: &[u8], max_side: u32) -> anyhow::Result<Decoded> {
    raster_svg(bytes, Some(max_side))
}

fn raster_svg(bytes: &[u8], max_side: Option<u32>) -> anyhow::Result<Decoded> {
    use resvg::{tiny_skia, usvg};
    let mut opt = usvg::Options::default();
    // Do not resolve absolute paths, network URLs, or relative files from an SVG.
    opt.image_href_resolver.resolve_string = Box::new(|_, _| None);
    // sistem yazÄ± tipleri yalnÄ±z metin iÃ§eren SVG'de gerekir; yÃ¼klemesi pahalÄ±, bir kez yapÄ±lÄ±r
    if bytes.windows(5).any(|w| w == b"<text") {
        static FONTS: std::sync::OnceLock<std::sync::Arc<usvg::fontdb::Database>> = std::sync::OnceLock::new();
        opt.fontdb = FONTS
            .get_or_init(|| {
                let mut db = usvg::fontdb::Database::new();
                db.load_system_fonts();
                std::sync::Arc::new(db)
            })
            .clone();
    }
    let tree = usvg::Tree::from_data(bytes, &opt)?;
    let size = tree.size();
    let (w, h) = (size.width().max(1.0), size.height().max(1.0));
    // kÃ¼Ã§Ã¼k SVG'ler net gÃ¶rÃ¼nsÃ¼n diye en az 1024 piksele bÃ¼yÃ¼tÃ¼lÃ¼r
    let s = if let Some(edge) = max_side {
        let target = edge.clamp(1,4096) as f32;
        target.min(w.max(h).max(1024.0)) / w.max(h)
    } else {1.};
    let (pw, ph) = (((w*s).ceil() as u32).max(1), ((h*s).ceil() as u32).max(1));
    anyhow::ensure!(pw<=16_384 && ph<=16_384 && u64::from(pw)*u64::from(ph)<=16_777_216,
        "SVG exceeds the safe exact-size raster budget");
    let mut pix = tiny_skia::Pixmap::new(pw.max(1), ph.max(1)).ok_or_else(|| anyhow!("svg size"))?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(s, s), &mut pix.as_mut());
    // tiny-skia Ã¶nceden Ã§arpÄ±lmÄ±ÅŸ RGBA verir: dÃ¼z alfaya Ã§evir
    let mut data = pix.take();
    for px in data.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a > 0 && a < 255 {
            for c in &mut px[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
        px.swap(0, 2);
    }
    Ok(Decoded { source: DecodedSource::Image, frames: vec![(Bgra { width: pw, height: ph, data }, 0)], orientation: 1, exif: Vec::new(), width: w.round() as u32, height: h.round() as u32 })
}

fn svg_frame_count(seconds:f32)->usize {
    (seconds*12.).ceil().clamp(2.,120.) as usize
}

fn visit_original_svg_frames(path:&Path, mut visit:impl FnMut(usize,&Bgra)->anyhow::Result<bool>) -> anyhow::Result<()> {
    let mut bytes=Vec::new();
    std::fs::File::open(path)?.take(512*1024+1).read_to_end(&mut bytes)?;
    let motion=svg_motion::Motion::read(&bytes).context("No supported SVG motion tracks")?;
    let count=svg_frame_count(motion.seconds);
    for i in 0..count {
        let time=i as f32*motion.seconds/count as f32;
        let frame=raster_svg(motion.sample(time).as_bytes(),None)?;
        let (pixels,_)=frame.frames.first().context("SVG raster is empty")?;
        if !visit(i,pixels)? {break;}
    }
    Ok(())
}

fn svg_with_motion(bytes: &[u8], max_side:u32) -> anyhow::Result<Decoded> {
    let Some(motion)=svg_motion::Motion::read(bytes) else {return svg(bytes,max_side)};
    // Cache only bounded preview frames; export can re-sample the SVG separately.
    let count=svg_frame_count(motion.seconds);
    let edge=(32_000_000f64 / (4.*count as f64)).sqrt().floor() as u32;
    let side=max_side.min(edge.max(1));
    let duration=(motion.seconds*1000./count as f32).round().max(40.) as u32;
    let mut output=svg(motion.sample(0.).as_bytes(),side)?;
    output.frames[0].1=duration;
    for i in 1..count {
        let time=i as f32*motion.seconds/count as f32;
        let decoded=svg(motion.sample(time).as_bytes(),side)?;
        let Some((frame,_))=decoded.frames.into_iter().next() else {break};
        output.frames.push((frame,duration));
    }
    Ok(output)
}

fn native_dng(bytes: &[u8], max_side: u32) -> anyhow::Result<Decoded> {
    let (pixels, mut width, mut height, orientation)=dng_sensor::decode(bytes,max_side)
        .or_else(|_| dng_compressed::decode(bytes,max_side))?;
    let pixels=orient(DynamicImage::ImageRgba8(pixels),orientation).into_rgba8();
    if (5..=8).contains(&orientation) {std::mem::swap(&mut width,&mut height);}
    Ok(Decoded{source:DecodedSource::Image,frames:vec![(to_bgra(pixels),0)],orientation,
        exif:Vec::new(),width,height})
}

/// Windows Imaging Component: kurulu codec'ler (HEIC, AVIF, JXL, JPEG XR, kamera RAWâ€¦).
fn wic(path: &Path, max_side: u32) -> anyhow::Result<Decoded> {
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::core::{Interface, PCWSTR};
    crate::shell::ensure_com();
    let w = crate::wide::wide(path);
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let dec = f.CreateDecoderFromFilename(PCWSTR(w.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        let frame = dec.GetFrame(0)?;
        let (mut fw, mut fh) = (0u32, 0u32);
        frame.GetSize(&mut fw, &mut fh)?;
        let (nw, nh) = fit(fw, fh, max_side);
        let mut src: IWICBitmapSource = frame.cast()?;
        if (nw, nh) != (fw, fh) {
            let sc = f.CreateBitmapScaler()?;
            sc.Initialize(&src, nw, nh, WICBitmapInterpolationModeFant)?;
            src = sc.cast()?;
        }
        let stride = nw.checked_mul(4).context("WIC stride overflow")?;
        let len = stride.checked_mul(nh).context("WIC buffer overflow")?;
        let mut data = vec![0u8; len as usize];
        let managed = max_side > 256 && color_wic::copy_icc_to_srgb(&f, &frame, &src, stride, &mut data).unwrap_or(false);
        if managed { diag::label("image.color_output", "WIC ICC to sRGB"); }
        if !managed {
            let conv = f.CreateFormatConverter()?;
            conv.Initialize(&src, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
            conv.CopyPixels(std::ptr::null(), stride, &mut data)?;
        }
        Ok(Decoded { source: DecodedSource::WindowsCodec, frames: vec![(Bgra { width: nw, height: nh, data }, 0)], orientation: 1, exif: Vec::new(), width: fw, height: fh })
    }
}

/// Kamera RAW dosyasÄ±nÄ±n iÃ§ine gÃ¶mÃ¼lÃ¼ en bÃ¼yÃ¼k JPEG Ã¶nizleme.
fn raw_embedded_jpeg(bytes: &[u8], max_side: u32, raw_orientation: u8) -> anyhow::Result<Decoded> {
    let mut candidates = Vec::new();
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == 0xFF && bytes[i + 1] == 0xD8 && bytes[i + 2] == 0xFF {
            let r = image::ImageReader::with_format(Cursor::new(&bytes[i..]), image::ImageFormat::Jpeg);
            if let Ok((w, h)) = r.into_dimensions() {
                candidates.push((std::cmp::Reverse(u64::from(w) * u64::from(h)), i));
            }
        }
        i += 1;
    }
    candidates.sort_unstable();
    for (_, start) in candidates {
        if let Ok(mut decoded) = with_image_crate_oriented(&bytes[start..], max_side, raw_orientation, shrink) {
            decoded.source = DecodedSource::EmbeddedJpeg;
            return Ok(decoded);
        }
    }
    Err(anyhow!("no usable embedded JPEG"))
}

fn read_at(file: &mut std::fs::File, offset: u64, bytes: &mut [u8]) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(bytes)
}

/// Read only the TIFF directories that can describe a standalone preview JPEG.
fn tiff_previews(file: &mut std::fs::File, header: &[u8; 16]) -> Option<(Vec<(u32, u32)>, Option<u8>)> {
    let little = match &header[..4] {
        b"II\x2a\0" | b"II\x55\0" => true,
        b"MM\0\x2a" => false,
        _ => return None,
    };
    let word = |b: &[u8]| {
        if little { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) }
    };
    let long = |b: &[u8]| {
        let bytes = [b[0], b[1], b[2], b[3]];
        if little { u32::from_le_bytes(bytes) } else { u32::from_be_bytes(bytes) }
    };
    let mut directories = vec![long(&header[4..])];
    let mut previews = Vec::new();
    let mut orientation = None;
    for index in 0..16 {
        let Some(&offset) = directories.get(index) else {
            break;
        };
        if offset == 0 || directories[..index].contains(&offset) {
            continue;
        }
        let mut count = [0; 2];
        if read_at(file, u64::from(offset), &mut count).is_err() {
            continue;
        }
        let count = usize::from(word(&count));
        if count > 1024 {
            continue;
        }
        let mut entries = vec![0; count * 12 + 4];
        if read_at(file, u64::from(offset) + 2, &mut entries).is_err() {
            continue;
        }
        let (mut jpeg, mut jpeg_len, mut strip, mut strip_len) = (0, 0, 0, 0);
        let (mut compression, mut photometric) = (0, 0);
        for entry in entries[..count * 12].chunks_exact(12) {
            let tag = word(entry);
            let kind = word(&entry[2..]);
            let len = long(&entry[4..]);
            let data = &entry[8..];
            if tag == 330 && matches!(kind, 4 | 13) && (2..=16).contains(&len) {
                let mut offsets = vec![0; len as usize * 4];
                if read_at(file, u64::from(long(data)), &mut offsets).is_ok() {
                    directories.extend(offsets.chunks_exact(4).map(long));
                }
            } else if len == 1 {
                let value = match kind {
                    3 => u32::from(word(data)),
                    4 | 13 => long(data),
                    _ => continue,
                };
                match tag {
                    259 => compression = value,
                    262 => photometric = value,
                    273 => strip = value,
                    274 if index == 0 && (1..=8).contains(&value) => orientation = Some(value as u8),
                    279 => strip_len = value,
                    330 => directories.push(value),
                    513 => jpeg = value,
                    514 => jpeg_len = value,
                    _ => {}
                }
            }
        }
        if jpeg != 0 && jpeg_len != 0 {
            previews.push((jpeg, jpeg_len));
        }
        if matches!(compression, 6 | 7) && matches!(photometric, 2 | 6) && strip != 0 && strip_len != 0 {
            previews.push((strip, strip_len));
        }
        let next = long(&entries[count * 12..]);
        if next != 0 {
            directories.push(next);
        }
    }
    Some((previews, orientation))
}

/// Prefer a bounded read of the JPEG over developing the RAW for a screen preview.
pub fn decode_raw_preview(path: &Path, max_side: u32) -> Option<Decoded> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0; 16];
    file.read_exact(&mut header).ok()?;
    let (ranges, raw_orientation) = if &header == b"FUJIFILMCCD-RAW " {
        let mut range = [0; 8];
        read_at(&mut file, 84, &mut range).ok()?;
        (vec![(u32::from_be_bytes(range[..4].try_into().ok()?), u32::from_be_bytes(range[4..].try_into().ok()?))], None)
    } else {
        tiff_previews(&mut file, &header)?
    };
    let file_len = file.metadata().ok()?.len();
    let mut candidates = Vec::new();
    for (offset, len) in ranges {
        if !(4..=32 * 1024 * 1024).contains(&len) || u64::from(offset) + u64::from(len) > file_len {
            continue;
        }
        let mut head = vec![0; (len as usize).min(128 * 1024)];
        if read_at(&mut file, u64::from(offset), &mut head).is_err() || !head.starts_with(&[0xff, 0xd8, 0xff]) {
            continue;
        }
        let reader = image::ImageReader::with_format(Cursor::new(head), image::ImageFormat::Jpeg);
        if let Ok((w, h)) = reader.into_dimensions() {
            if w.max(h) >= 1024 && u64::from(w) * u64::from(h) <= 100_000_000 {
                candidates.push((u64::from(w) * u64::from(h), offset, len));
            }
        }
    }
    // Some cameras embed a sensor-sized JPEG beside the screen preview. Decoding
    // the smaller usable image avoids allocating and resizing the larger one.
    candidates.sort_unstable();
    candidates.dedup();
    for (_, offset, len) in candidates {
        let mut bytes = vec![0; len as usize];
        if read_at(&mut file, u64::from(offset), &mut bytes).is_ok() {
            if let Ok(mut decoded) = with_image_crate_oriented(&bytes, max_side, raw_orientation.unwrap_or(1), shrink_raw_preview) {
                decoded.source = DecodedSource::EmbeddedJpeg;
                return Some(decoded);
            }
        }
    }
    None
}

/// A design file's own picture (see `crate::design`) is small (CorelDRAW saves 256 px on the
/// short side): the previewer shows it enlarged smoothly to at least this long side.
const DESIGN_SIDE: u32 = 720;

/// The size a design file's picture is shown at: enlarged to `DESIGN_SIDE`, within `max_side`.
fn design_size(w: u32, h: u32, max_side: u32) -> (u32, u32) {
    let long = w.max(h).max(1);
    let target = DESIGN_SIDE.max(long).min(max_side);
    let s = target as f64 / long as f64;
    (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1))
}

fn design(path: &Path, max_side: u32) -> Option<Decoded> {
    let img = crate::design::preview(path)?;
    let (w, h) = img.dimensions();
    let (dw, dh) = design_size(w, h, max_side);
    let img = if (dw, dh) == (w, h) { img } else { image::imageops::resize(&img, dw, dh, image::imageops::FilterType::CatmullRom) };
    Some(Decoded { source: DecodedSource::Image, frames: vec![(to_bgra(img), 0)], orientation: 1, exif: Vec::new(), width: dw, height: dh })
}

/// `img` in BGRA, its long side at most `max_side` (never enlarged).
pub(crate) fn bgra_within(img: RgbaImage, max_side: u32) -> Bgra {
    to_bgra(shrink(img, max_side))
}

fn psd_dimensions_are_bounded(width:u32,height:u32,channels:u16)->bool {
    (1..=16_384).contains(&width) && (1..=16_384).contains(&height)
        && (1..=56).contains(&channels)
        && u64::from(width)*u64::from(height)*u64::from(channels.max(4))<=128*1024*1024
}

#[test]
fn psd_dimension_budget_accepts_normal_preview_sizes() {
    assert!(psd_dimensions_are_bounded(3840,2160,3));
    assert!(!psd_dimensions_are_bounded(0,1080,4));
    assert!(!psd_dimensions_are_bounded(1920,1080,0));
}

fn psd(bytes: &[u8], max_side: u32) -> anyhow::Result<Decoded> {
    let header=bytes.get(..26).context("PSD header")?;
    anyhow::ensure!(&header[..4]==b"8BPS","PSD signature");
    let channels=u16::from_be_bytes([header[12],header[13]]);
    let height=u32::from_be_bytes(header[14..18].try_into()?);
    let width=u32::from_be_bytes(header[18..22].try_into()?);
    anyhow::ensure!(psd_dimensions_are_bounded(width,height,channels),"PSD exceeds preview raster budget");
    let p=psd::Psd::from_bytes(bytes).map_err(|e|anyhow!("psd: {e}"))?;
    let rgba=p.rgba();
    let img = RgbaImage::from_raw(p.width(), p.height(), rgba).context("psd pixels")?;
    let (width, height) = img.dimensions();
    Ok(Decoded { source: DecodedSource::Image, frames: vec![(to_bgra(shrink(img, max_side)), 0)], orientation: 1, exif: Vec::new(), width, height })
}

/// Resmin (EXIF yÃ¶nÃ¼ne gÃ¶re dÃ¶ndÃ¼rÃ¼lmÃ¼ÅŸ) boyutu; yalnÄ±z baÅŸlÄ±k okunur, hÄ±zlÄ±dÄ±r.
pub fn dimensions(path: &Path) -> Option<(u32, u32)> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if crate::design::is_design_ext(&ext) {
        if let Some(img) = crate::design::preview(path) {
            return Some(design_size(img.width(), img.height(), u32::MAX));
        }
    }
    if ext == "svg" || ext == "svgz" {
        let bytes = std::fs::read(path).ok()?;
        let mut options = resvg::usvg::Options::default();
        options.image_href_resolver.resolve_string = Box::new(|_, _| None);
        let tree = resvg::usvg::Tree::from_data(&bytes, &options).ok()?;
        return Some((tree.size().width().round() as u32, tree.size().height().round() as u32));
    }
    if !is_raw(&ext) {
        if let Ok(r) = image::ImageReader::open(path).and_then(|r| r.with_guessed_format()) {
            if let Ok(mut d) = r.into_decoder() {
                let (w, h) = d.dimensions();
                let o = d.exif_metadata().ok().flatten().map_or(1, |raw| exif_fields(&raw, 1).0);
                return Some(if (5..=8).contains(&o) { (h, w) } else { (w, h) });
            }
        }
    }
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::core::PCWSTR;
    crate::shell::ensure_com();
    let w = crate::wide::wide(path);
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let dec = f.CreateDecoderFromFilename(PCWSTR(w.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let (mut fw, mut fh) = (0u32, 0u32);
        frame.GetSize(&mut fw, &mut fh).ok()?;
        Some((fw, fh))
    }
}

/// Resmi tam Ã§Ã¶zÃ¼nÃ¼rlÃ¼kte (en uzun kenar en Ã§ok `max_side`) Ã§Ã¶zer; sÄ±rayla dener.
pub fn decode_full(path: &Path, max_side: u32) -> anyhow::Result<Decoded> {
    decode_full_with_orientation(path, max_side, None, Some(crate::thumbs::Kind::Thumbnail))
}

/// Prefer in-process animated JPEG XL on the verified input subset.
pub fn native_jxl_enabled() -> bool {
    static ACTIVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ACTIVE.get_or_init(|| std::env::var_os("DIRECTLOOK_NATIVE_JXL").is_none_or(|value| value != "0"))
}

/// Try the bounded in-process JPEG XL route; callers retain optional pack fallback.
pub fn decode_native_jxl(path: &Path, max_side: u32) -> anyhow::Result<Decoded> {
    decode_native_jxl_with_cms(path, max_side, None)
}

pub fn decode_native_jxl_with_cms(path: &Path, max_side: u32, jxl_bin: Option<&Path>) -> anyhow::Result<Decoded> {
    decode_native_jxl_mode(path,max_side,jxl_bin,false)
}
fn decode_native_jxl_mode(path:&Path,max_side:u32,jxl_bin:Option<&Path>,thumbnail:bool)->anyhow::Result<Decoded>{
    if let Ok(Some(sdr)) = super::jxl_gain::reverse_sdr(path, max_side) { return Ok(sdr); }
    (if thumbnail {routes::native_jxl_mode(path,max_side,true)} else {routes::native_jxl(path,max_side)}).or_else(|prior| {
        if super::jxl_cmyk::has_cmyk_profile(path) {
            let cmyk = super::jxl_cmyk::decode_with_cms(path, jxl_bin)?;
            let rgba = RgbaImage::from_raw(cmyk.width, cmyk.height, cmyk.rgba)
                .context("Invalid profiled CMYK JPEG XL raster")?;
            diag::label("image.input_pack", "in-process profiled CMYK JPEG XL");
            diag::label("image.color_output", "embedded CMYK ICC to sRGB");
            return Ok(Decoded { source: DecodedSource::Image,
                frames: vec![(to_bgra(shrink(rgba, max_side)), 0)],
                orientation: cmyk.orientation, exif: Vec::new(), width: cmyk.width, height: cmyk.height });
        }
        JxlStream::decode_first_still(path, max_side)?.ok_or(prior)
    })
}

/// Fast display-sized JPEG. Callers needing original pixels use decode_picture.
pub fn decode_jpeg_view_preview(path: &Path, max_side: u32) -> anyhow::Result<Decoded> {
    routes::jpeg_preview(path,max_side)
}

pub fn decode_picture(path: &Path, max_side: u32) -> anyhow::Result<Decoded> {
    decode_picture_with_page_sizes(path, max_side).map(|(decoded, _)| decoded)
}

pub fn decode_hdr_iso_photo(path: &Path, max_side: u32) -> anyhow::Result<Decoded> {
    if let Ok(rgba)=super::bmff_gain::reverse_sdr(path) {
        let (width,height)=rgba.dimensions();
        diag::label("image.color_output","authored SDR alternate of HDR-base gain map");
        return Ok(Decoded {source:DecodedSource::Image,frames:vec![(to_bgra(shrink(rgba,max_side)),0)],
            orientation:1,exif:Vec::new(),width,height});
    }
    let (raster, primaries, transfer)=super::hdr_avif::read(path,None)?;
    let (width,height)=raster.dimensions();
    let rgba=color::tone_map(&DynamicImage::ImageRgba16(raster),primaries,transfer);
    diag::label("image.color_output", "high precision HDR still to sRGB");
    Ok(Decoded {source:DecodedSource::Image,frames:vec![(to_bgra(shrink(rgba,max_side)),0)],
        orientation:1,exif:Vec::new(),width,height})
}

/// The buffered page pixels can be scaled for preview. The accompanying sizes
/// report the original dimensions of retained TIFF/ICO pages in the same order.
pub fn decode_picture_with_page_sizes(path: &Path, max_side: u32) -> anyhow::Result<(Decoded, Vec<(u32, u32)>)> {
    let _span = diag::Span::new("image.decode_picture");
    if path.extension().and_then(|v| v.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("jxl"))
        && native_jxl_enabled() && let Ok(decoded) = decode_native_jxl(path, max_side)
    {
        return Ok((decoded, Vec::new()));
    }
    if max_side > 256
        && path.extension().and_then(|x| x.to_str()).is_some_and(|x| x.eq_ignore_ascii_case("tif") || x.eq_ignore_ascii_case("tiff"))
        && let Ok(decoded_with_sizes) = frame_export::preview_tiff(path, max_side)
    {
        return Ok(decoded_with_sizes);
    }
    if max_side >= 1024
        && path.extension().and_then(|x| x.to_str()).is_some_and(|x| x.eq_ignore_ascii_case("ico"))
        && let Ok(decoded) = frame_export::preview_ico(path, max_side)
    {
        let sizes = decoded.frames.iter().map(|(page, _)| (page.width, page.height)).collect();
        return Ok((decoded, sizes));
    }
    decode_full_with_orientation(path, max_side, None, Some(crate::thumbs::Kind::ThumbnailOnly))
        .map(|decoded| (decoded, Vec::new()))
}

/// Catalog preview, not the image viewer: stream the compressed file and decode just
/// the first frame. Leave the full-size/animated viewer and fallback order unchanged.
fn image_codec(format: image::ImageFormat) -> &'static str {
    use image::ImageFormat::*;
    match format {
        Png => "PNG or APNG", Jpeg => "JPEG", Gif => "GIF", WebP => "WebP",
        Bmp => "BMP", Ico => "ICO", Tiff => "TIFF", Qoi => "QOI",
        Tga => "TGA", Dds => "DDS", Pnm => "PNM", OpenExr => "OpenEXR",
        Hdr => "HDR", Avif => "AVIF", _ => "other supported image format",
    }
}

pub fn decode_thumbnail(path: &Path, max_side: u32) -> anyhow::Result<Bgra> {
    let _span = diag::Span::new("thumb.decode_total");
    let ext = path.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
    if is_raw(&ext)
        && max_side <= 256
        && let Some(decoded) = decode_raw_preview(path, 256)
        && let Some((pixels, _)) = decoded.frames.into_iter().next()
    {
        diag::count("thumb.raw_embedded_preview", 1);
        diag::label("thumb.backend", "Embedded RAW camera preview");
        return Ok(pixels);
    }
    if matches!(ext.as_str(), "jpg" | "jpeg")
        && let Ok(frame) = routes::scaled_jpeg(path, max_side)
    {
        diag::label("thumb.codec", "JPEG");
        diag::label("thumb.backend", "scaled JPEG IDCT");
        return Ok(frame);
    }
    if ext=="gif" && gif_native::enabled() && std::env::var_os("HYPERMEDIA_TEST_GIF_THUMB").as_deref()!=Some(std::ffi::OsStr::new("0")) {
        let try_native=||->anyhow::Result<Bgra>{
            use std::io::Read;
            let mut f=std::fs::File::open(path)?;
            let mut h=[0u8;10];f.read_exact(&mut h)?;
            anyhow::ensure!(&h[..6]==b"GIF87a"||&h[..6]==b"GIF89a","GIF signature");
            let w=u16::from_le_bytes([h[6],h[7]]) as u32;let height=u16::from_le_bytes([h[8],h[9]]) as u32;
            gif_native::WuffsGif::first_thumbnail(&f,w,height,max_side)
        };
        if let Ok(b)=try_native(){diag::label("thumb.backend","Wuffs GIF first frame");return Ok(b)}
    }
    if ext == "webp" && let Some(bytes) = webp_native::read_lossy_still(path)
        && let Ok(frame) = native_webp_thumbnail(&bytes, max_side)
    {
        diag::label("thumb.backend", "libwebp lossy still");
        return Ok(frame);
    }
    if ext=="webp" && std::env::var_os("HYPERMEDIA_TEST_WEBP_RGBA").as_deref()!=Some(std::ffi::OsStr::new("0"))
        && let Ok(frame)=lossless_webp_rgba_thumbnail(path,max_side)
    {
        diag::label("thumb.backend","opaque WebP caller RGBA");
        return Ok(frame);
    }
    if ext=="png" && std::env::var_os("HYPERMEDIA_TEST_PNG_ROWS").as_deref()!=Some(std::ffi::OsStr::new("0"))
        && let Ok(frame)=png_rows_thumbnail(path,max_side)
    {
        diag::label("thumb.backend","PNG exact streaming rows");
        return Ok(frame)
    }
    if matches!(ext.as_str(), "png" | "apng" | "jpeg" | "jpg" | "webp" | "gif" | "bmp" | "ico" | "tif" | "tiff" | "qoi")
        && let Ok(frame) = stream_thumbnail(path, max_side)
    {
        diag::label("thumb.backend", "in-app streaming decoder");
        return Ok(frame);
    }
    diag::count("thumb.full_decode_fallbacks", 1);
    let decoded = if ext=="jxl" && native_jxl_enabled()
        && std::env::var_os("HYPERMEDIA_TEST_JXL_THUMB").as_deref()!=Some(std::ffi::OsStr::new("0")){
        match decode_native_jxl_mode(path,256,None,true){
            Ok(decoded)=>decoded,
            Err(_)=>decode_full_with_orientation(path,256,None,Some(crate::thumbs::Kind::ThumbnailOnly))?,
        }
    }else{decode_picture(path,256)?};
    diag::label("thumb.backend", decoded.source.diagnostics_label());
    decoded.frames.into_iter().next().map(|(frame, _)| frame).context("thumbnail has no frame")
}

fn native_webp_thumbnail(bytes: &[u8], max_side:u32) -> anyhow::Result<Bgra> {
    let mut decoder=image::ImageReader::with_format(Cursor::new(bytes),image::ImageFormat::WebP).into_decoder()?;
    let orientation=decoder.exif_metadata().ok().flatten()
        .and_then(|raw| exif::Reader::new().read_raw(raw).ok())
        .and_then(|exif| exif.get_field(exif::Tag::Orientation,exif::In::PRIMARY).and_then(|field|field.value.get_uint(0)))
        .map_or(1,|v|v.clamp(1,8) as u8);
    let rgba=webp_native::decode(bytes,decoder.dimensions()).context("native WebP declined")?;
    let img=orient(DynamicImage::ImageRgba8(rgba),orientation).into_rgba8();
    let (w,h)=img.dimensions();
    finish_thumbnail(img,thumbnail_target(w,h,max_side))
}

fn lossless_webp_rgba_thumbnail(path:&Path,max_side:u32)->anyhow::Result<Bgra>{
    let file=std::fs::File::open(path)?;
    let mut d=image_webp::WebPDecoder::new(std::io::BufReader::new(file))?;
    let (w,h)=d.dimensions();
    anyhow::ensure!(d.is_lossless_opaque_still() && w.min(h)>0 && u64::from(w)*u64::from(h)<=16_777_216,"opaque lossless WebP");
    let orientation=d.exif_metadata().ok().flatten()
        .and_then(|raw|exif::Reader::new().read_raw(raw).ok())
        .and_then(|exif|exif.get_field(exif::Tag::Orientation,exif::In::PRIMARY).and_then(|field|field.value.get_uint(0)))
        .map_or(1,|v|v.clamp(1,8) as u8);
    anyhow::ensure!(orientation==1,"nontrivial orientation uses existing lower-peak path");
    let mut bytes=vec![0;w as usize*h as usize*4];
    d.read_lossless_opaque_rgba(&mut bytes)?;
    let img=orient(DynamicImage::ImageRgba8(RgbaImage::from_raw(w,h,bytes).context("WebP raster")?),orientation).into_rgba8();
    let (w,h)=img.dimensions();
    if std::env::var_os("HYPERMEDIA_TEST_CODEC_TRACE").is_some(){eprintln!("codec-route: webp-lossless-direct-rgba");}
    finish_thumbnail(img,thumbnail_target(w,h,max_side))
}
fn png_rows_thumbnail(path:&Path,max_side:u32)->anyhow::Result<Bgra>{
    use png::{BitDepth,ColorType};
    let file=std::fs::File::open(path)?;
    let decoder=png::Decoder::new(std::io::BufReader::new(file));
    let mut reader=decoder.read_info()?;
    let info=reader.info();
    let (w,h)=(info.width,info.height);
    anyhow::ensure!(info.bit_depth==BitDepth::Eight && info.color_type==ColorType::Rgba && !info.interlaced
        && info.animation_control.is_none() && info.exif_metadata.is_none() && info.icc_profile.is_none()
        && w.max(h)<=8192 && w.min(h)>0 && w as u64*h as u64<=16_777_216,"PNG row profile");
    let target=thumbnail_target(w,h,max_side);let(nw,nh)=fit(w,h,target);
    anyhow::ensure!((w,h)!=(nw,nh),"PNG no resize");
    let first=reader.next_row()?.context("PNG first row")?;
    if thumbnail_triangle::opaque(first.data()){
        // Keep the already decoded first row, then finish into one owned
        // raster without rereading the file. The normal filter decides
        // opacity across the entire image, including later alpha.
        let mut bytes=Vec::with_capacity(w as usize*h as usize*4);
        bytes.extend_from_slice(first.data());
        for _ in 1..h {let row=reader.next_row()?.context("PNG row")?;bytes.extend_from_slice(row.data());}
        reader.finish()?;
        anyhow::ensure!(reader.info().exif_metadata.is_none() && reader.info().animation_control.is_none() && reader.info().icc_profile.is_none(),"PNG metadata after image");
        let img=RgbaImage::from_raw(w,h,bytes).context("PNG raster size")?;
        if std::env::var_os("HYPERMEDIA_TEST_CODEC_TRACE").is_some(){eprintln!("codec-route: png-rows-raster");}
        return finish_thumbnail(img,target)
    }
    let mut filter=thumbnail_triangle::CenterRows::new(w,h,nw,nh).context("PNG row filter bounds")?;
    filter.push(first.data()).context("PNG row size")?;
    for _ in 1..h{
        let row=reader.next_row()?.context("PNG row")?;
        filter.push(row.data()).context("PNG row size")?;
    }
    reader.finish()?;
    anyhow::ensure!(reader.info().exif_metadata.is_none() && reader.info().animation_control.is_none() && reader.info().icc_profile.is_none(),"PNG metadata after image");
    let out=filter.finish().context("PNG thumbnail incomplete")?;
    if std::env::var_os("HYPERMEDIA_TEST_CODEC_TRACE").is_some(){eprintln!("codec-route: png-exact-rows");}
        Ok(to_bgra(out))
}

fn stream_thumbnail(path: &Path, max_side: u32) -> anyhow::Result<Bgra> {
    let mut decoder = {
        let _span = diag::Span::new("thumb.open_and_headers");
        let reader = image::ImageReader::open(path)?.with_guessed_format()?;
        if diag::enabled() && let Some(format) = reader.format() {
            diag::label("thumb.codec", image_codec(format));
        }
        reader.into_decoder()?
    };
    let orientation = {
        let _span = diag::Span::new("thumb.exif_orientation");
        decoder.exif_metadata().ok().flatten()
            .and_then(|raw| exif::Reader::new().read_raw(raw).ok())
            .and_then(|exif| exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY).and_then(|field| field.value.get_uint(0)))
            .map_or(1, |value| value.clamp(1, 8) as u8)
    };
    let img = {
        // The decoder reads from a buffered file, so this stage includes streamed reads.
        let _span = diag::Span::new("thumb.stream_read_decode_and_orient");
        orient(DynamicImage::from_decoder(decoder)?, orientation).into_rgba8()
    };
    let (w, h) = img.dimensions();
    finish_thumbnail(img, thumbnail_target(w, h, max_side))
}

fn thumbnail_target(w: u32, h: u32, max_side: u32) -> u32 {
    // Preserve the visible center, including filter guards, before cropping.
    let long = u64::from(w.max(h));
    let short = u64::from(w.min(h)).max(1);
    (u64::from(max_side).saturating_mul(long).div_ceil(short)).min(256) as u32
}

fn shrink_catalog_thumbnail(img: RgbaImage, max_side: u32) -> RgbaImage {
    // Match the existing triangular downscale for opaque previews using the
    // integer/SIMD bilinear path. Keep the established alpha handling for
    // translucent inputs; this change never touches the full-size image.
    if img.width().max(img.height()) > max_side
        && img.as_raw().iter().skip(3).step_by(4).all(|&alpha| alpha == 255)
    {
        shrink_raw_preview(img, max_side)
    } else {
        let (w,h)=img.dimensions();
        let (nw,nh)=fit(w,h,max_side);
        if (nw,nh)!=(w,h) && std::env::var_os("HYPERMEDIA_TEST_EXACT_THUMB_ROW").as_deref()!=Some(std::ffi::OsStr::new("0")) {
            if let Some(out)=thumbnail_triangle::resize(&img,nw,nh) {
                if std::env::var_os("HYPERMEDIA_TEST_CODEC_TRACE").is_some(){eprintln!("codec-route: exact-thumbnail-row");}
                return out;
            }
        }
        shrink(img, max_side)
    }
}

// Resize a borrowed GIF canvas directly. The opaque branch uses the same
// FIR bilinear path as shrink_catalog_thumbnail; translucent input retains
// the exact Triangle coefficients. No full-sized second raster is retained.
fn finish_borrowed_gif_thumbnail(bytes:&[u8],w:u32,h:u32,max_side:u32)->anyhow::Result<Bgra>{
    use fast_image_resize::{FilterType,PixelType,ResizeAlg,ResizeOptions,Resizer,images};
    let target=thumbnail_target(w,h,max_side);
    let (nw,nh)=fit(w,h,target);
    let img=if (nw,nh)==(w,h) {
        RgbaImage::from_raw(w,h,bytes.to_vec()).context("GIF layout")?
    } else if bytes.iter().skip(3).step_by(4).all(|&a|a==255) {
        let src=images::ImageRef::new(w,h,bytes,PixelType::U8x4)?;
        let mut dst=images::Image::new(nw,nh,PixelType::U8x4);
        let opts=ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear)).use_alpha(false);
        Resizer::new().resize(&src,&mut dst,&opts)?;
        RgbaImage::from_raw(nw,nh,dst.into_vec()).context("GIF resized layout")?
    } else {
        thumbnail_triangle::resize_bytes(bytes,w,h,nw,nh).context("GIF thumbnail resize")?
    };
    finish_thumbnail(img,target)
}
fn finish_thumbnail(img: RgbaImage, target: u32) -> anyhow::Result<Bgra> {
    let center=std::env::var_os("HYPERMEDIA_TEST_CENTER_THUMB").as_deref()!=Some(std::ffi::OsStr::new("0"));
    let img = {
        let _span = diag::Span::new("thumb.resize_stage_cpu");
        if center && img.width().max(img.height())>target {
            if thumbnail_triangle::opaque(img.as_raw()) {
                shrink_raw_preview(img,target)
            } else {
                let (nw,nh)=fit(img.width(),img.height(),target);
                if let Some(out)=thumbnail_triangle::center_resize(&img,nw,nh){
                    if std::env::var_os("HYPERMEDIA_TEST_CODEC_TRACE").is_some(){eprintln!("codec-route: exact-center-thumb");}
                    return Ok(to_bgra(out))
                }
                shrink_catalog_thumbnail(img,target)
            }
        } else {
            shrink_catalog_thumbnail(img,target)
        }
    };
    let (w, h) = img.dimensions();
    let edge = w.min(h);
    let crop = |n: u32| {
        // Keep an extra texel at odd sizes and one guard texel on either side
        // to preserve the centered crop and its bilinear filtering.
        let skip = ((n - edge) / 2).saturating_sub(1);
        (skip, n - 2 * skip)
    };
    let (x, w) = crop(w);
    let (y, h) = crop(h);
    let img = if x == 0 && y == 0 { img } else {
        let _span = diag::Span::new("thumb.center_crop_cpu");
        image::imageops::crop_imm(&img, x, y, w, h).to_image()
    };
    Ok(to_bgra(img))
}

pub fn decode_raw_detail(path: &Path, max_side: u32, preview_orientation: u8, preview_size: (u32, u32)) -> anyhow::Result<Decoded> {
    decode_full_with_orientation(path, max_side, Some((preview_orientation, preview_size)), None)
}

// Allow for the rounding and border pixels of camera-generated previews.
pub fn same_raw_aspect((w, h): (u32, u32), (nw, nh): (u32, u32)) -> bool {
    let a = u64::from(nw) * u64::from(h);
    let b = u64::from(w) * u64::from(nh);
    a != 0 && b != 0 && a.abs_diff(b) <= a.max(b) / 100
}

fn raw_container_orientation(path: &Path) -> Option<u8> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0; 16];
    file.read_exact(&mut header).ok()?;
    tiff_previews(&mut file, &header)?.1
}

fn orient_raw_wic(mut decoded: Decoded, orientation: u8, preview_size: Option<(u32, u32)>) -> anyhow::Result<Decoded> {
    let swaps_axes = (5..=8).contains(&orientation);
    if orientation == 1
        || (swaps_axes && preview_size.is_some_and(|size| same_raw_aspect(size, (decoded.width, decoded.height))))
    {
        return Ok(decoded);
    }
    let (pixels, delay) = decoded.frames.pop().context("missing WIC frame")?;
    let image = RgbaImage::from_raw(pixels.width, pixels.height, pixels.data).context("invalid WIC frame")?;
    let image = orient(DynamicImage::ImageRgba8(image), orientation).into_rgba8();
    let (width, height) = image.dimensions();
    decoded.frames.push((Bgra { width, height, data: image.into_raw() }, delay));
    if swaps_axes {
        std::mem::swap(&mut decoded.width, &mut decoded.height);
    }
    decoded.orientation = orientation;
    Ok(decoded)
}

fn decode_full_with_orientation(
    path: &Path,
    max_side: u32,
    raw_preview: Option<(u8, (u32, u32))>,
    shell_fallback: Option<crate::thumbs::Kind>,
) -> anyhow::Result<Decoded> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if max_side>256 && matches!(ext.as_str(),"avif"|"heic"|"heif"|"hif")
        && (ext == "avif" || super::hdr_avif::available() || super::heif_native::supports(path))
        && let Ok(decoded)=decode_hdr_iso_photo(path,max_side)
    {
        return Ok(decoded);
    }
    if super::heif_native::supports(path) && let Ok(decoded)=super::heif_native::preview(path,max_side) {
        return Ok(decoded);
    }
    // (before reading the file: a CorelDRAW file is tens of MB, its picture one small entry)
    if crate::design::is_design_ext(&ext) {
        if let Some(d) = design(path, max_side) {
            return Ok(d);
        }
    }
    let raw = is_raw(&ext);
    let mut raw_orientation = 1;
    if raw {
        raw_orientation = raw_container_orientation(path).or(raw_preview.map(|(orientation, _)| orientation)).unwrap_or(1);
        let preview_size = raw_preview.map(|(_, size)| size);
        if let Ok(decoded) = wic(path, max_side).and_then(|decoded| orient_raw_wic(decoded, raw_orientation, preview_size))
            && preview_size.is_none_or(|size| same_raw_aspect(size, (decoded.width, decoded.height)))
        {
            return Ok(decoded);
        }
    }
    if raw && ext != "dng" && max_side >= 768
        && let Ok(decoded)=raw_helper::decode(path,max_side)
        && raw_preview.is_none_or(|(_,size)|same_raw_aspect(size,(decoded.width,decoded.height)))
    {
        return Ok(decoded);
    }
    let bytes = {
        let _span = diag::Span::new("image.read_file_bytes");
        std::fs::read(path).with_context(|| path.display().to_string())?
    };
    diag::count("image.compressed_bytes_read", bytes.len() as u64);
    if ext == "svg" || ext == "svgz" {
        diag::label("image.codec", "SVG");
        let _span = diag::Span::new("image.svg_parse_and_render");
        if shell_fallback == Some(crate::thumbs::Kind::ThumbnailOnly) {
            return svg_with_motion(&bytes, max_side).or_else(|_|svg(&bytes,max_side));
        }
        return svg(&bytes, max_side);
    }
    if matches!(ext.as_str(),"pcx"|"xbm"|"fits"|"fit"|"fts")
        && let Ok(pixels)=legacy_stills::decode(&bytes,&ext)
    {
        let (width,height)=pixels.dimensions();
        return Ok(Decoded{source:DecodedSource::Image,frames:vec![(to_bgra(shrink(pixels,max_side)),0)],
            orientation:1,exif:Vec::new(),width,height});
    }
    if !raw {
        if let Ok(d) = with_image_crate(&bytes, max_side) {
            return Ok(d);
        }
    }
    if !raw {
        let _span = diag::Span::new("image.wic_decode_scale_and_copy");
        if let Ok(d) = wic(path, max_side) {
            return Ok(d);
        }
    }
    if raw {
        if ext == "dng" && let Ok(decoded)=native_dng(&bytes,max_side)
            && raw_preview.is_none_or(|(_, size)| same_raw_aspect(size,(decoded.width,decoded.height)))
        {
            diag::label("image.codec", "DNG native sensor decode");
            return Ok(decoded)
        }
        if ext == "dng" && max_side >= 768
            && let Ok(decoded)=raw_helper::decode(path,max_side)
            && raw_preview.is_none_or(|(_,size)|same_raw_aspect(size,(decoded.width,decoded.height)))
        {
            return Ok(decoded);
        }
        if let Ok(d) = raw_embedded_jpeg(&bytes, max_side, raw_orientation) {
            return Ok(d);
        }
    }
    if ext == "psd" || ext == "psb" {
        if let Ok(d) = psd(&bytes, max_side) {
            return Ok(d);
        }
    }
    let Some(kind) = shell_fallback else {
        return Err(anyhow!("no decodable detail image"));
    };
    let t = {
        let _span = diag::Span::new("image.shell_decode_and_copy");
        crate::thumbs::get_image(path, max_side.min(1024), kind)?
    };
    let (width, height) = (t.width, t.height);
    let source = if matches!(kind, crate::thumbs::Kind::ThumbnailOnly) { DecodedSource::ShellThumbnail } else { DecodedSource::ShellImage };
    Ok(Decoded { source, frames: vec![(t, 0)], orientation: 1, exif: Vec::new(), width, height })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(name: &str) -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
    }

    #[test]
    fn native_hdr_jxl_matches_tagged_png_and_preserves_source_samples() {
        for (stem, transfer) in [("hdr-pq", 16), ("hdr-hlg", 18)] {
            let jxl = data(&format!("look/{stem}.jxl"));
            let png = data(&format!("look/{stem}.png"));
            let (raw, p, t) = routes::read_hdr_jxl(&std::fs::read(&jxl).unwrap()).unwrap();
            assert_eq!((raw.width(), raw.height(), p, t), (4, 2, 9, transfer));
            assert_eq!(raw.get_pixel(3, 1).0, [60001, 60002, 60003, 47777]);
            let decoded = decode_picture(&jxl, 4096).unwrap();
            let reference = decode_picture(&png, 4096).unwrap();
            assert_eq!(decoded.frames[0].0.data, reference.frames[0].0.data);
            assert!(decoded.frames[0].0.data[4] < decoded.frames[0].0.data[8]);
            assert!(decoded.frames[0].0.data[8] < decoded.frames[0].0.data[12]);
        }
        assert!(routes::read_hdr_jxl(&std::fs::read(data("look/directlook-p3.jxl")).unwrap()).is_err());
    }

    #[test]
    fn decodes_common_formats() {
        for f in ["look/a.png", "look/a.jpg", "look/a.webp", "look/a.gif", "look/a.svg"] {
            let d = decode_full(&data(f), 4096).unwrap();
            assert!(d.frames[0].0.width > 0, "{f}");
        }
    }

    #[test]
    fn animated_gif_has_frames() {
        let d = decode_full(&data("look/anim.gif"), 4096).unwrap();
        assert_eq!(d.frames.len(), 3);
        assert_eq!(d.frames[0].1, 100);
    }

    #[test]
    fn native_jxl_manages_embedded_display_p3_to_srgb() {
        // Two raw RGB pixels encoded losslessly with an embedded Display P3 profile.
        let d = decode_native_jxl(&data("look/directlook-p3.jxl"), 4096).unwrap();
        assert_eq!((d.width, d.height), (2, 1));
        assert_eq!(d.frames.len(), 1);
        let source_bgra = [98, 128, 153, 255, 170, 110, 32, 255];
        let observed = &d.frames[0].0.data;
        assert_ne!(observed, &source_bgra);
        let transform = color::AnimationColor::new(None, Some((12, 13)));
        let mut expected = source_bgra;
        transform.apply_bgra(&mut expected);
        for (&a, e) in observed.iter().zip(expected) {
            assert!(a.abs_diff(e) <= 1, "expected {expected:?}, got {observed:?}");
        }
    }

    #[test]
    fn directlook_color_manages_profiled_static_and_animated_png() {
        let profile = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        for animated in [false, true] {
            let path = std::env::temp_dir().join(format!("rf-directlook-profile-{}-{animated}.png", std::process::id()));
            let mut info = png::Info::with_size(1, 1);
            info.color_type = png::ColorType::Rgba;
            info.icc_profile = Some(std::borrow::Cow::Borrowed(&profile));
            let mut enc = png::Encoder::with_info(std::fs::File::create(&path).unwrap(), info).unwrap();
            if animated { enc.set_animated(2, 0).unwrap(); }
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(&[153, 128, 98, 171]).unwrap();
            if animated { writer.write_image_data(&[143, 128, 98, 171]).unwrap(); }
            writer.finish().unwrap();
            let decoded = decode_picture(&path, 4096);
            let _ = std::fs::remove_file(path);
            let decoded = decoded.unwrap();
            assert_eq!(decoded.frames.len(), if animated { 2 } else { 1 });
            assert_ne!(&decoded.frames[0].0.data[..3], &[98, 128, 153]);
            assert_eq!(decoded.frames[0].0.data[3], 171);
        }
    }

    #[test]
    fn exif_orientation_read() {
        let d = decode_full(&data("look/rot6.jpg"), 4096).unwrap();
        assert_eq!(d.orientation, 6);
        assert!(d.exif.iter().any(|(k, v)| k == "Model" && v.contains("Test Kamera")), "{:?}", d.exif);
    }

    #[test]
    fn raw_tiff_preview_prefers_the_smaller_usable_jpeg_and_uses_container_orientation() {
        use std::io::Write;
        let path = std::env::temp_dir().join(format!("rf-raw-preview-{}.dng", std::process::id()));
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(b"II\x2a\0\x08\0\0\0").unwrap();
        for (ifd, next, jpeg_offset, width, height) in [(8_u32, 128_u32, 1024_u32, 1600, 1200), (128, 0, 65_536, 1200, 800)] {
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
                .encode(&vec![64; (width * height * 3) as usize], width, height, image::ExtendedColorType::Rgb8)
                .unwrap();
            file.seek(SeekFrom::Start(u64::from(ifd))).unwrap();
            file.write_all(&3_u16.to_le_bytes()).unwrap();
            for (tag, kind, value) in [(274_u16, 3_u16, 6), (513, 4, jpeg_offset), (514, 4, jpeg.len() as u32)] {
                file.write_all(&tag.to_le_bytes()).unwrap();
                file.write_all(&kind.to_le_bytes()).unwrap();
                file.write_all(&1_u32.to_le_bytes()).unwrap();
                file.write_all(&value.to_le_bytes()).unwrap();
            }
            file.write_all(&next.to_le_bytes()).unwrap();
            file.seek(SeekFrom::Start(u64::from(jpeg_offset))).unwrap();
            file.write_all(&jpeg).unwrap();
        }
        drop(file);
        let decoded = decode_raw_preview(&path, 1024);
        assert_eq!(raw_container_orientation(&path), Some(6));
        let b = decode_thumbnail(&path, 96).expect("thumbnail reads embedded RAW JPEG");
        assert_eq!((b.width, b.height), (171, 256));
        std::fs::remove_file(path).unwrap();
        let decoded = decoded.unwrap();
        assert_eq!(decoded.source, DecodedSource::EmbeddedJpeg);
        assert_eq!((decoded.width, decoded.height, decoded.orientation), (800, 1200, 6));
        assert_eq!((decoded.frames[0].0.width, decoded.frames[0].0.height), (683, 1024));
    }

    #[test]
    fn raw_detail_rotates_landscape_codec_pixels_once_for_a_portrait_preview() {
        let pixel = |value| [value, value, value, 255];
        let landscape = Decoded {
            source: DecodedSource::WindowsCodec,
            frames: vec![(Bgra { width: 3, height: 2, data: (0..6).flat_map(pixel).collect() }, 0)],
            orientation: 1,
            exif: Vec::new(),
            width: 3,
            height: 2,
        };
        let portrait = orient_raw_wic(landscape, 8, Some((20, 30))).unwrap();
        assert_eq!((portrait.width, portrait.height), (2, 3));
        let expected: Vec<_> = [2, 5, 1, 4, 0, 3].into_iter().flat_map(pixel).collect();
        assert_eq!(portrait.frames[0].0.data, expected);
        let already_oriented = orient_raw_wic(portrait, 8, Some((20, 30))).unwrap();
        assert_eq!((already_oriented.width, already_oriented.height), (2, 3));
        assert_eq!(already_oriented.frames[0].0.data, expected);
    }

    #[test]
    fn invalid_raws_do_not_return_extension_icons_as_pictures() {
        let mut outside_file = b"II\x2a\0\x08\0\0\0\x02\0".to_vec();
        for tag in [513_u16, 514] {
            outside_file.extend(tag.to_le_bytes());
            outside_file.extend(4_u16.to_le_bytes());
            outside_file.extend(1_u32.to_le_bytes());
            outside_file.extend(4096_u32.to_le_bytes());
        }
        outside_file.extend(0_u32.to_le_bytes());
        let cases: &[&[u8]] = &[b"", b"II\x2a\0\x08\0\0\0\x02\0", &outside_file];
        for (index, bytes) in cases.iter().enumerate() {
            let path = std::env::temp_dir().join(format!("rf-invalid-raw-{}-{index}.dng", std::process::id()));
            std::fs::write(&path, bytes).unwrap();
            let preview = decode_raw_preview(&path, 2560);
            let picture = decode_picture(&path, 8192);
            let detail = decode_raw_detail(&path, 8192, 1, (1, 1));
            std::fs::remove_file(&path).unwrap();
            assert!(preview.is_none());
            assert!(picture.is_err());
            assert!(detail.is_err());
        }
    }

    #[test]
    fn raw_scan_recovers_from_a_broken_larger_jpeg_and_keeps_orientation() {
        let mut broken = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut broken).encode(&[90; 96 * 72], 96, 72, image::ExtendedColorType::L8).unwrap();
        // Strip the Huffman tables so the header still reports a size, but pixel decode fails.
        let mut marker = 2;
        while broken[marker + 1] != 0xda {
            let len = usize::from(u16::from_be_bytes([broken[marker + 2], broken[marker + 3]]));
            if broken[marker + 1] == 0xc4 {
                broken.drain(marker..marker + 2 + len);
            } else {
                marker += 2 + len;
            }
        }
        let header = image::ImageReader::with_format(Cursor::new(&broken), image::ImageFormat::Jpeg);
        assert_eq!(header.into_dimensions().unwrap(), (96, 72));
        assert!(with_image_crate(&broken, 8192).is_err());
        let intact = std::fs::read(data("look/a.jpg")).unwrap();
        let original = with_image_crate(&intact, 8192).unwrap();
        broken.extend(intact);

        let decoded = raw_embedded_jpeg(&broken, 8192, 6).unwrap();
        assert_eq!(decoded.source, DecodedSource::EmbeddedJpeg);
        assert_eq!((decoded.width, decoded.height, decoded.orientation), (original.height, original.width, 6));
    }

    #[test]
    fn large_images_are_scaled_down() {
        let d = decode_full(&data("look/a.png"), 32).unwrap();
        assert_eq!((d.frames[0].0.width, d.frames[0].0.height), (32, 24));
        assert_eq!((d.width, d.height), (64, 48));
    }

    #[test]
    fn header_dimensions() {
        assert_eq!(dimensions(&data("look/a.png")), Some((64, 48)));
        assert_eq!(dimensions(&data("look/rot6.jpg")), Some((40, 60)));
        assert_eq!(dimensions(&data("look/a.svg")), Some((80, 60)));
    }

    #[test]
    fn pixels_are_bgra() {
        let d = decode_full(&data("look/a.png"), 4096).unwrap();
        // sol Ã¼st kÃ¶ÅŸe kÄ±rmÄ±zÄ± (200, 30, 30) ama Ã§apraz Ã§izgi siyah; (60, 2) kÄ±rmÄ±zÄ±
        let f = &d.frames[0].0;
        let i = ((2 * f.width + 60) * 4) as usize;
        assert_eq!(&f.data[i..i + 4], &[30, 30, 200, 255]);
    }
}
