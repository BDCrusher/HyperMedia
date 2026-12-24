//! Canonical, original-sample PNG transport for the reference still JPEG XL encoder.
use anyhow::{Context, Result, ensure};
use image::{DynamicImage, ImageBuffer, metadata::Orientation};
use std::{
    borrow::Cow,
    fs::{File, OpenOptions},
    io::{BufReader, BufWriter, Write},
    path::Path,
};
use tiff::{
    decoder::{Decoder as Tiff, DecodingResult, Limits},
    tags::Tag,
};

const INPUT: u64 = 128 << 20;
const PIXELS: u64 = 16_777_216;
const MAX_PROFILE: usize = 4 << 20;

#[derive(Default)]
struct Meta {
    icc: Option<Vec<u8>>,
    exif: Option<Vec<u8>>,
    xmp: Option<String>,
}

pub fn supported_extension(ext: &str) -> bool {
    ["webp", "tif", "tiff"]
        .iter()
        .any(|v| ext.eq_ignore_ascii_case(v))
}

fn file(path: &Path) -> Result<File> {
    let file = File::open(path)?;
    ensure!(
        (12..=INPUT).contains(&file.metadata()?.len()),
        "Image input exceeds the JPEG XL transport budget"
    );
    Ok(file)
}
fn dimensions(w: u32, h: u32) -> Result<()> {
    ensure!(
        w <= 8192 && h <= 8192 && (1..=PIXELS).contains(&(u64::from(w) * u64::from(h))),
        "Image exceeds the JPEG XL transport pixel budget"
    );
    Ok(())
}
fn check_profile(icc: Option<&[u8]>, gray: bool) -> Result<()> {
    if let Some(p) = icc {
        ensure!(
            (132..=MAX_PROFILE).contains(&p.len())
                && p.len() % 4 == 0
                && u32::from_be_bytes(p[..4].try_into()?) as usize == p.len()
                && &p[36..40] == b"acsp"
                && &p[16..20] == if gray { b"GRAY" } else { b"RGB " },
            "Original color profile does not match the decoded samples"
        );
        moxcms::ColorProfile::new_from_slice(p).context("Malformed source ICC profile")?;
    }
    Ok(())
}
fn xmp(raw: Vec<u8>) -> Result<String> {
    ensure!(
        raw.len() <= MAX_PROFILE,
        "XMP metadata exceeds the transport limit"
    );
    let text = String::from_utf8(raw).context("XMP metadata is not UTF-8")?;
    ensure!(!text.contains('\0'), "Invalid NUL in XMP metadata");
    Ok(text)
}

fn webp(path: &Path, read: bool) -> Result<Option<(DynamicImage, Meta)>> {
    let mut d = image_webp::WebPDecoder::new(BufReader::new(file(path)?))?;
    let (w, h) = d.dimensions();
    dimensions(w, h)?;
    ensure!(!d.is_animated(), "Use the timed export for animated WebP");
    if !read {
        return Ok(None);
    }
    d.set_memory_limit(MAX_PROFILE);
    let icc = d.icc_profile()?;
    check_profile(icc.as_deref(), false)?;
    let mut exif = d.exif_metadata()?.map(|v| {
        v.strip_prefix(b"Exif\0\0")
            .map_or_else(|| v.clone(), |p| p.to_owned())
    });
    if let Some(data) = &exif {
        ensure!(
            data.starts_with(b"II\x2a\0") || data.starts_with(b"MM\0\x2a"),
            "Invalid WebP EXIF payload"
        );
    }
    let orientation = exif
        .as_mut()
        .and_then(|b| Orientation::remove_from_exif_chunk(b))
        .unwrap_or(Orientation::NoTransforms);
    let xmp = d.xmp_metadata()?.map(xmp).transpose()?;
    d.set_memory_limit(128 << 20);
    let mut samples = vec![0; d.output_buffer_size().context("Bad WebP buffer size")?];
    d.read_image(&mut samples)?;
    let mut image = if d.has_alpha() {
        DynamicImage::ImageRgba8(
            ImageBuffer::from_raw(w, h, samples).context("Bad WebP RGBA layout")?,
        )
    } else {
        DynamicImage::ImageRgb8(
            ImageBuffer::from_raw(w, h, samples).context("Bad WebP RGB layout")?,
        )
    };
    image.apply_orientation(orientation);
    Ok(Some((image, Meta { icc, exif, xmp })))
}

fn tiff(path: &Path, read: bool) -> Result<Option<(DynamicImage, Meta)>> {
    let mut limits = Limits::default();
    limits.ifd_value_size = MAX_PROFILE;
    let mut d = Tiff::new(BufReader::new(file(path)?))?.with_limits(limits);
    let (w, h) = d.dimensions()?;
    dimensions(w, h)?;
    ensure!(
        !d.more_images() && d.find_tag(Tag::SubIfd)?.is_none(),
        "Exact JPEG XL input needs a single-page TIFF"
    );
    let photo = d.get_tag_unsigned::<u16>(Tag::PhotometricInterpretation)?;
    ensure!(
        matches!(photo, 1 | 2)
            && d.find_tag_unsigned::<u16>(Tag::PlanarConfiguration)?
                .unwrap_or(1)
                == 1,
        "TIFF needs interleaved RGB or black-is-zero grayscale"
    );
    let compression = d.find_tag_unsigned::<u16>(Tag::Compression)?.unwrap_or(1);
    ensure!(
        matches!(compression, 1 | 5 | 8 | 32773 | 32946),
        "Unsupported TIFF compression for exact conversion"
    );
    let samples = d
        .find_tag_unsigned::<u16>(Tag::SamplesPerPixel)?
        .unwrap_or(1);
    let gray = photo == 1;
    let color = if gray { 1 } else { 3 };
    let extra = d
        .find_tag_unsigned_vec::<u16>(Tag::ExtraSamples)?
        .unwrap_or_default();
    let alpha = match (samples, extra.as_slice()) {
        (n, []) if n == color => false,
        (n, [2]) if n == color + 1 => true,
        _ => anyhow::bail!("TIFF has associated alpha or unsupported extra samples"),
    };
    let depths = d.get_tag_u16_vec(Tag::BitsPerSample)?;
    ensure!(
        depths.len() == samples as usize
            && depths.first().is_some_and(|b| matches!(b, 8 | 16))
            && depths.iter().all(|b| *b == depths[0]),
        "TIFF needs 8- or 16-bit samples of identical depth"
    );
    let formats = d
        .find_tag_unsigned_vec::<u16>(Tag::SampleFormat)?
        .unwrap_or_else(|| vec![1; samples as usize]);
    ensure!(
        formats.len() == samples as usize && formats.iter().all(|v| *v == 1),
        "TIFF needs unsigned integer samples"
    );
    let orient = d.find_tag_unsigned::<u8>(Tag::Orientation)?.unwrap_or(1);
    let orientation = Orientation::from_exif(orient).context("Invalid TIFF orientation")?;
    for tag in [
        Tag::MinSampleValue,
        Tag::MaxSampleValue,
        Tag::SMinSampleValue,
        Tag::SMaxSampleValue,
    ] {
        ensure!(
            d.find_tag(tag)?.is_none(),
            "TIFF has an explicit sample range that PNG transport would lose"
        );
    }
    let icc = d
        .find_tag(Tag::IccProfile)?
        .map(|v| v.into_u8_vec())
        .transpose()?;
    check_profile(icc.as_deref(), gray)?;
    // PNG ICC carries the calibrated encoding when TIFF has one. Do not
    // silently assume sRGB for separately calibrated TIFF primaries or curves.
    for id in [291, 301, 318, 319, 342] {
        ensure!(
            icc.is_some() || d.find_tag(Tag::Unknown(id))?.is_none(),
            "TIFF has calibration without a portable ICC profile"
        );
    }
    if !read {
        return Ok(None);
    }
    let xmp = d
        .find_tag(Tag::Unknown(700))?
        .map(|v| v.into_u8_vec())
        .transpose()?
        .map(xmp)
        .transpose()?;
    macro_rules! image {
        ($variant:ident,$data:ident) => {
            DynamicImage::$variant(
                ImageBuffer::from_raw(w, h, $data).context("Unexpected TIFF sample count")?,
            )
        };
    }
    let mut image = match (gray, alpha, depths[0], d.read_image()?) {
        (true, false, 8, DecodingResult::U8(p)) => image!(ImageLuma8, p),
        (true, true, 8, DecodingResult::U8(p)) => image!(ImageLumaA8, p),
        (false, false, 8, DecodingResult::U8(p)) => image!(ImageRgb8, p),
        (false, true, 8, DecodingResult::U8(p)) => image!(ImageRgba8, p),
        (true, false, 16, DecodingResult::U16(p)) => image!(ImageLuma16, p),
        (true, true, 16, DecodingResult::U16(p)) => image!(ImageLumaA16, p),
        (false, false, 16, DecodingResult::U16(p)) => image!(ImageRgb16, p),
        (false, true, 16, DecodingResult::U16(p)) => image!(ImageRgba16, p),
        _ => anyhow::bail!("Unsupported TIFF raster"),
    };
    image.apply_orientation(orientation);
    Ok(Some((
        image,
        Meta {
            icc,
            exif: None,
            xmp,
        },
    )))
}

fn source(path: &Path, read: bool) -> Result<Option<(DynamicImage, Meta)>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if ext.eq_ignore_ascii_case("webp") {
        webp(path, read)
    } else if ext.eq_ignore_ascii_case("tif") || ext.eq_ignore_ascii_case("tiff") {
        tiff(path, read)
    } else {
        anyhow::bail!("Unsupported JPEG XL still transport format")
    }
}

pub fn hint(path: &Path) -> bool {
    source(path, false).is_ok()
}

/// Prepare a single PNG for pinned cjxl. This is not a color conversion:
/// samples and alpha stay intact, orientation is baked, ICC is passed through,
/// and applicable WebP EXIF/TIFF or WebP XMP are normalized for transport.
pub fn prepare(input: &Path, png_path: &Path) -> Result<()> {
    let (image, meta) = source(input, true)?.context("Missing JPEG XL transport raster")?;
    let (w, h) = (image.width(), image.height());
    let mut info = png::Info::with_size(w, h);
    use image::ColorType::*;
    (info.color_type, info.bit_depth) = match image.color() {
        L8 => (png::ColorType::Grayscale, png::BitDepth::Eight),
        La8 => (png::ColorType::GrayscaleAlpha, png::BitDepth::Eight),
        Rgb8 => (png::ColorType::Rgb, png::BitDepth::Eight),
        Rgba8 => (png::ColorType::Rgba, png::BitDepth::Eight),
        L16 => (png::ColorType::Grayscale, png::BitDepth::Sixteen),
        La16 => (png::ColorType::GrayscaleAlpha, png::BitDepth::Sixteen),
        Rgb16 => (png::ColorType::Rgb, png::BitDepth::Sixteen),
        Rgba16 => (png::ColorType::Rgba, png::BitDepth::Sixteen),
        _ => anyhow::bail!("Unsupported transport sample layout"),
    };
    info.icc_profile = meta.icc.map(Cow::Owned);
    info.exif_metadata = meta.exif.map(Cow::Owned);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(png_path)?;
    let write = || -> Result<()> {
        let mut enc = png::Encoder::with_info(BufWriter::new(file), info)?;
        enc.set_compression(png::Compression::Fast);
        if let Some(xmp) = meta.xmp {
            enc.add_itxt_chunk("XML:com.adobe.xmp".into(), xmp)?;
        }
        let mut writer = enc.write_header()?;
        {
            let mut rows = writer.stream_writer_with_size(32 << 10)?;
            let bytes = image.as_bytes();
            if image.color().bytes_per_pixel() == image.color().channel_count() {
                rows.write_all(bytes)?;
            } else {
                let stride = w as usize * image.color().bytes_per_pixel() as usize;
                let mut be = Vec::with_capacity(stride);
                for row in bytes.chunks_exact(stride) {
                    be.clear();
                    for n in row.chunks_exact(2) {
                        be.extend_from_slice(&u16::from_ne_bytes([n[0], n[1]]).to_be_bytes());
                    }
                    rows.write_all(&be)?;
                }
            }
            rows.finish()?;
        }
        writer.finish()?;
        Ok(())
    };
    let result = write();
    if result.is_err() {
        let _ = std::fs::remove_file(png_path);
    }
    result
}
