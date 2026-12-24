//! Built-in edited-copy encoders. Never write to the source or replace an existing file.
use anyhow::{Context, ensure};
use exif::{Field, In, Tag, Value};
use image::{ExtendedColorType, ImageEncoder, RgbaImage};
use std::{
    io::{BufReader, Cursor, Write},
    path::Path,
    sync::OnceLock,
};

#[path = "photo_copy_metadata.rs"]
mod descriptive;
use descriptive::Descriptive;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::look::media) enum PhotoFormat {
    Png,
    Jpeg,
    Webp,
    Bmp,
    Tiff,
    Avif,
    Gif,
    Ico,
}

impl PhotoFormat {
    pub(in crate::look::media) fn pref_key(self)->&'static str {
        match self {Self::Png=>"still-png",Self::Jpeg=>"still-jpg",Self::Webp=>"still-webp",Self::Bmp=>"still-bmp",Self::Tiff=>"still-tiff",Self::Avif=>"still-avif",Self::Gif=>"still-gif",Self::Ico=>"still-ico"}
    }
    pub(super) fn ext(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Bmp => "bmp",
            Self::Tiff => "tiff",
            Self::Avif => "avif",
            Self::Gif => "gif",
            Self::Ico => "ico",
        }
    }

    pub(super) fn encode(
        self,
        data: Vec<u8>,
        w: u32,
        h: u32,
        metadata: Option<&PhotoMetadata>,
    ) -> anyhow::Result<Vec<u8>> {
        self.encode_with(data,w,h,metadata,None,None,None)
    }

    pub(super) fn encode_with(
        self, data:Vec<u8>, w:u32,h:u32, metadata:Option<&PhotoMetadata>, quality:Option<u8>, effort:Option<u8>,
        lossless:Option<bool>,
    )->anyhow::Result<Vec<u8>> {
        if self==Self::Avif && lossless==Some(true) {
            let png=Self::Png.encode_with(data,w,h,None,None,Some(1),None)?;
            return crate::look::media::avif_lossless::encode_png_bytes(&png);
        }
        let mut rgba = RgbaImage::from_raw(w, h, data).context("Invalid RGBA layout")?;
        ensure!(w > 0 && h > 0, "Cannot save an empty image");
        let mut out = Cursor::new(Vec::new());
        let xmp = metadata.and_then(|m| m.descriptive.xmp(w, h));
        match self {
            Self::Png => {
                use image::codecs::png::{PngEncoder,CompressionType,FilterType};
                let compression=match effort {
                    Some(0)=>CompressionType::Uncompressed,
                    Some(n)=>CompressionType::Level(n.clamp(1,9)),
                    None=>CompressionType::Fast,
                };
                let mut encoder=PngEncoder::new_with_quality(&mut out,compression,FilterType::Adaptive);
                set_srgb_and_exif(&mut encoder, metadata, w, h)?;
                encoder.write_image(rgba.as_raw(), w, h, ExtendedColorType::Rgba8)?;
            }
            Self::Jpeg => {
                // JPEG has no alpha; composite on white rather than exposing hidden RGB.
                for pixel in rgba.pixels_mut() {
                    let alpha = u16::from(pixel[3]);
                    for v in &mut pixel.0[..3] {
                        *v = ((u16::from(*v) * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
                    }
                }
                let rgb = image::DynamicImage::ImageRgba8(rgba).into_rgb8();
                let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.unwrap_or(95).clamp(1,100));
                set_srgb_and_exif(&mut encoder, metadata, w, h)?;
                encoder.write_image(rgb.as_raw(), w, h, ExtendedColorType::Rgb8)?;
            }
            Self::Webp => {
                if lossless==Some(false) {
                    let alpha=rgba.pixels().any(|p|p[3]!=255);
                    let encoded=rf_win::look::animation_save::encode_lossy_webp(rgba.as_raw(),w,h,quality.unwrap_or(85))?;
                    let mut bytes=webp_with_metadata(&encoded,w,h,alpha,metadata)?;
                    if let Some(xmp)=xmp {webp_xmp(&mut bytes,&xmp)?;}
                    return Ok(bytes);
                }
                let mut encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut out);
                set_srgb_and_exif(&mut encoder, metadata, w, h)?;
                encoder.write_image(rgba.as_raw(), w, h, ExtendedColorType::Rgba8)?;
            }
            Self::Avif => {
                // RGB identity matrix with sRGB primaries/transfer in the AVIF CICP.
                let mut encoder =
                    image::codecs::avif::AvifEncoder::new_with_speed_quality(&mut out, 11-effort.unwrap_or(4).clamp(1,10), quality.unwrap_or(90).clamp(1,100))
                        .with_colorspace(image::codecs::avif::ColorSpace::Srgb)
                        .with_num_threads(Some(4));
                if let Some(exif) = metadata.and_then(|m| m.exif(w, h)) {
                    encoder.set_exif_metadata(exif)?;
                }
                encoder.write_image(rgba.as_raw(), w, h, ExtendedColorType::Rgba8)?;
            }
            Self::Gif => {
                ensure!(
                    w <= u16::MAX as u32 && h <= u16::MAX as u32,
                    "GIF dimensions cannot exceed 65,535"
                );
                gif_alpha(&mut rgba);
                image::codecs::gif::GifEncoder::new_with_speed(&mut out, 10)
                    .encode_frame(image::Frame::new(rgba))?;
            }
            Self::Ico => write_icon(&mut out, &rgba)?,
            Self::Tiff => {
                let mut tif = tiff::encoder::TiffEncoder::new(&mut out)?;
                let mut img = tif.new_image::<tiff::encoder::colortype::RGBA8>(w, h)?;
                img.encoder()
                    .write_tag(tiff::tags::Tag::IccProfile, TiffProfile(srgb_profile()?))?;
                img.encoder()
                    .write_tag(tiff::tags::Tag::ExtraSamples, &[2u16][..])?;
                // TIFF can directly retain portable IFD0 text; nested EXIF is not copied.
                if let Some(metadata) = metadata {
                    for field in &metadata.fields {
                        if let Some(tag) = tiff_text_tag(field.tag)
                            && let Value::Ascii(values) = &field.value
                            && let Some(text) = values
                                .first()
                                .and_then(|text| std::str::from_utf8(text).ok())
                            && !text.is_empty()
                            && !text.contains('\0')
                            && text.is_ascii()
                        {
                            img.encoder().write_tag(tag, text)?;
                        }
                    }
                }
                if let Some(xmp) = &xmp {
                    img.encoder()
                        .write_tag(tiff::tags::Tag::Unknown(700), xmp.as_slice())?;
                }
                img.write_data(rgba.as_raw())?;
            }
            Self::Bmp => {
                image::DynamicImage::ImageRgba8(rgba).write_to(&mut out, image::ImageFormat::Bmp)?
            }
        }
        let mut bytes = out.into_inner();
        if matches!(self, Self::Png)
            && let Some(xmp) = &xmp
        {
            png_xmp(&mut bytes, xmp)?;
        } else if matches!(self, Self::Jpeg) {
            let iptc = metadata.and_then(|m| m.descriptive.iptc_app13());
            jpeg_metadata(&mut bytes, xmp.as_deref(), iptc.as_deref())?;
        } else if matches!(self, Self::Webp)
            && let Some(xmp) = &xmp
        {
            webp_xmp(&mut bytes, xmp)?;
        }
        Ok(bytes)
    }
}

// TIFF/EP specifies the ICC tag as UNDEFINED rather than TIFF BYTE.
struct TiffProfile<'a>(&'a [u8]);
impl tiff::encoder::TiffValue for TiffProfile<'_> {
    const BYTE_LEN: u8 = 1;
    const FIELD_TYPE: tiff::tags::Type = tiff::tags::Type::UNDEFINED;
    fn count(&self) -> usize {
        self.0.len()
    }
    fn data(&self) -> std::borrow::Cow<'_, [u8]> {
        std::borrow::Cow::Borrowed(self.0)
    }
}

fn png_xmp(bytes: &mut Vec<u8>, xmp: &[u8]) -> anyhow::Result<()> {
    const SIG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR";
    ensure!(
        bytes.starts_with(SIG) && bytes.len() >= 33,
        "Invalid generated PNG"
    );
    let prefix = b"XML:com.adobe.xmp\0\0\0\0\0";
    let mut chunk = Vec::with_capacity(12 + prefix.len() + xmp.len());
    chunk.extend_from_slice(&((prefix.len() + xmp.len()) as u32).to_be_bytes());
    chunk.extend_from_slice(b"iTXt");
    chunk.extend_from_slice(prefix);
    chunk.extend_from_slice(xmp);
    let crc = descriptive::png_crc(&[&chunk[4..]]);
    chunk.extend_from_slice(&crc.to_be_bytes());
    bytes.splice(33..33, chunk);
    Ok(())
}

fn jpeg_metadata(
    bytes: &mut Vec<u8>,
    xmp: Option<&[u8]>,
    iptc: Option<&[u8]>,
) -> anyhow::Result<()> {
    if xmp.is_none() && iptc.is_none() {
        return Ok(());
    }
    ensure!(
        bytes.starts_with(b"\xff\xd8") && bytes.len() >= 6,
        "Invalid generated JPEG"
    );
    // JFIF APP0 still comes first.
    let pos = if bytes[2..4] == [0xff, 0xe0] {
        4 + usize::from(u16::from_be_bytes(bytes[4..6].try_into()?))
    } else {
        2
    };
    ensure!(pos <= bytes.len(), "Invalid generated JPEG header");
    let mut segments = Vec::new();
    for (marker, prefix, payload) in [
        (0xe1, &b"http://ns.adobe.com/xap/1.0/\0"[..], xmp),
        (0xed, &b""[..], iptc),
    ] {
        if let Some(payload) = payload {
            let len = u16::try_from(prefix.len() + payload.len() + 2)?;
            segments.extend_from_slice(&[0xff, marker]);
            segments.extend_from_slice(&len.to_be_bytes());
            segments.extend_from_slice(prefix);
            segments.extend_from_slice(payload);
        }
    }
    bytes.splice(pos..pos, segments);
    Ok(())
}

/// The lossy encoder returns image chunks; preserve the same sRGB and edited-copy
/// metadata as the built-in lossless encoder, without touching the VP8 payload.
fn webp_with_metadata(encoded:&[u8],w:u32,h:u32,alpha:bool,metadata:Option<&PhotoMetadata>)->anyhow::Result<Vec<u8>> {
    ensure!(encoded.len()>=20 && &encoded[..4]==b"RIFF" && &encoded[8..12]==b"WEBP","Invalid encoded WebP");
    ensure!((1..=16_777_216).contains(&w) && (1..=16_777_216).contains(&h),"WebP canvas out of range");
    let mut bytes=b"RIFF\0\0\0\0WEBP".to_vec();
    let mut header=[0u8;10];
    let exif=metadata.and_then(|m|m.exif(w,h));
    header[0]=0x20|if alpha {0x10}else{0}|if exif.is_some(){0x08}else{0};
    header[4..7].copy_from_slice(&(w-1).to_le_bytes()[..3]);
    header[7..10].copy_from_slice(&(h-1).to_le_bytes()[..3]);
    let chunk=|out:&mut Vec<u8>,id:&[u8],payload:&[u8]|->anyhow::Result<()> {
        out.extend_from_slice(id);
        out.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len()%2!=0 {out.push(0);}
        Ok(())
    };
    chunk(&mut bytes,b"VP8X",&header)?;
    chunk(&mut bytes,b"ICCP",srgb_profile()?)?;
    let mut p=12usize;
    let (mut seen_image,mut seen_alpha)=(false,false);
    while p<encoded.len() {
        ensure!(encoded.len()-p>=8,"Short WebP chunk");
        let id=&encoded[p..p+4];
        let n=u32::from_le_bytes(encoded[p+4..p+8].try_into()?) as usize;
        let end=(p+8).checked_add(n).filter(|&end|end<=encoded.len()).context("Invalid WebP chunk length")?;
        if id==b"ALPH" {
            ensure!(!seen_image && !seen_alpha,"Invalid WebP alpha layout");
            seen_alpha=true;
            chunk(&mut bytes,id,&encoded[p+8..end])?;
        } else if id==b"VP8 " {
            ensure!(!seen_image,"Multiple WebP image chunks");
            seen_image=true;
            chunk(&mut bytes,id,&encoded[p+8..end])?;
        }
        p=end+(n%2);
    }
    ensure!(p==encoded.len() && seen_image && seen_alpha==alpha,"Invalid lossy WebP pixels");
    if let Some(exif)=exif {chunk(&mut bytes,b"EXIF",&exif)?;}
    let n=u32::try_from(bytes.len()-8)?;
    bytes[4..8].copy_from_slice(&n.to_le_bytes());
    Ok(bytes)
}

fn webp_xmp(bytes: &mut Vec<u8>, xmp: &[u8]) -> anyhow::Result<()> {
    ensure!(
        bytes.len() >= 30 && bytes.starts_with(b"RIFF") && &bytes[8..16] == b"WEBPVP8X",
        "Invalid generated extended WebP"
    );
    // WebP encodes a VP8X header when our required ICC profile is present.
    bytes[20] |= 0x04;
    bytes.extend_from_slice(b"XMP ");
    bytes.extend_from_slice(&(xmp.len() as u32).to_le_bytes());
    bytes.extend_from_slice(xmp);
    if xmp.len() % 2 != 0 {
        bytes.push(0);
    }
    let len = u32::try_from(bytes.len() - 8)?;
    bytes[4..8].copy_from_slice(&len.to_le_bytes());
    Ok(())
}

fn tiff_text_tag(tag: Tag) -> Option<tiff::tags::Tag> {
    use tiff::tags::Tag as T;
    match tag {
        Tag::ImageDescription => Some(T::ImageDescription),
        Tag::Make => Some(T::Make),
        Tag::Model => Some(T::Model),
        Tag::Artist => Some(T::Artist),
        Tag::Copyright => Some(T::Copyright),
        Tag::DateTime => Some(T::DateTime),
        _ => None,
    }
}

fn write_icon(out: impl Write, source: &RgbaImage) -> anyhow::Result<()> {
    use image::codecs::ico::{IcoEncoder, IcoFrame};
    let mut images = Vec::with_capacity(6);
    let (width, height) = source.dimensions();
    let longest = u64::from(width.max(height));
    let scaled_w = (u64::from(width) * 256).div_ceil(longest) as u32;
    let scaled_h = (u64::from(height) * 256).div_ceil(longest) as u32;
    let raster = image::imageops::resize(
        source,
        scaled_w,
        scaled_h,
        image::imageops::FilterType::Lanczos3,
    );
    let mut largest = RgbaImage::new(256, 256);
    image::imageops::replace(
        &mut largest,
        &raster,
        i64::from((256 - scaled_w) / 2),
        i64::from((256 - scaled_h) / 2),
    );
    for side in [16u32, 32, 48, 64, 128] {
        let canvas =
            image::imageops::resize(&largest, side, side, image::imageops::FilterType::Lanczos3);
        images.push(IcoFrame::as_png(
            canvas.as_raw(),
            side,
            side,
            ExtendedColorType::Rgba8,
        )?);
    }
    images.push(IcoFrame::as_png(
        largest.as_raw(),
        256,
        256,
        ExtendedColorType::Rgba8,
    )?);
    IcoEncoder::new(out).encode_images(&images)?;
    Ok(())
}

fn gif_alpha(rgba: &mut RgbaImage) {
    for p in rgba.pixels_mut() {
        if p[3] < 128 {
            p.0 = [0; 4];
        } else {
            p[3] = 255;
        }
    }
}

fn srgb_profile() -> anyhow::Result<&'static [u8]> {
    static ICC: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    ICC.get_or_init(|| canonical_icc(&moxcms::ColorProfile::new_srgb().encode().ok()?))
        .as_deref()
        .context("Could not generate the output sRGB profile")
}

fn canonical_icc(source: &[u8]) -> Option<Vec<u8>> {
    // ICC requires a four-byte alignment for every tag and the exact D50
    // PCS header illuminant; strict readers otherwise reject this profile.
    let tags = u32::from_be_bytes(source.get(128..132)?.try_into().ok()?) as usize;
    let end = 132usize.checked_add(tags.checked_mul(12)?)?;
    let mut output = source.get(..end)?.to_vec();
    for i in (132..end).step_by(12) {
        let old_offset = u32::from_be_bytes(source[i + 4..i + 8].try_into().ok()?) as usize;
        let size = u32::from_be_bytes(source[i + 8..i + 12].try_into().ok()?) as usize;
        let data = source.get(old_offset..old_offset.checked_add(size)?)?;
        output.resize(output.len().next_multiple_of(4), 0);
        let new_offset = u32::try_from(output.len()).ok()?;
        output[i + 4..i + 8].copy_from_slice(&new_offset.to_be_bytes());
        output.extend_from_slice(data);
    }
    output.resize(output.len().next_multiple_of(4), 0);
    let length = u32::try_from(output.len()).ok()?;
    output[..4].copy_from_slice(&length.to_be_bytes());
    output[68..80].copy_from_slice(&[0, 0, 0xf6, 0xd6, 0, 1, 0, 0, 0, 0, 0xd3, 0x2d]);
    output[84..100].fill(0); // An all-zero ICC profile ID means it is unset.
    Some(output)
}

fn set_srgb_and_exif(
    encoder: &mut impl ImageEncoder,
    source: Option<&PhotoMetadata>,
    w: u32,
    h: u32,
) -> anyhow::Result<()> {
    // Edits operate on the viewer's SDR raster. Reusing its input ICC profile
    // could double-convert already-managed pixels or mislabel tone-mapped HDR.
    encoder.set_icc_profile(srgb_profile()?.to_vec())?;
    if let Some(exif) = source.and_then(|m| m.exif(w, h)) {
        encoder.set_exif_metadata(exif)?;
    }
    Ok(())
}

pub(super) struct PhotoMetadata {
    fields: Vec<Field>,
    descriptive: Descriptive,
}

impl PhotoMetadata {
    pub(super) fn read(path: &Path) -> Option<Self> {
        if !path.is_absolute() {
            return None;
        }
        let file = std::fs::File::open(path).ok()?;
        // The EXIF library may read the whole container (e.g. TIFF) to find IFDs.
        if file.metadata().ok()?.len() > 128 * 1024 * 1024 {
            return None;
        }
        let source = exif::Reader::new()
            .read_from_container(&mut BufReader::new(file))
            .ok();
        let mut fields: Vec<Field> = Vec::new();
        if let Some(source) = source {
            for f in source.fields() {
                if f.ifd_num == In::PRIMARY
                    && portable_tag(f.tag)
                    && bounded_value(&f.value)
                    && fields.iter().all(|previous| previous.tag != f.tag)
                {
                    fields.push(f.clone());
                }
            }
        }
        let descriptive = Descriptive::read(path);
        // Make compatible captions/attribution visible even in EXIF-only copies.
        for (tag, value) in [
            (Tag::ImageDescription, descriptive.baseline_caption()),
            (Tag::Artist, descriptive.baseline_artist()),
            (Tag::Copyright, descriptive.baseline_copyright()),
        ] {
            if let Some(value) = value
                && !fields.iter().any(|field| field.tag == tag)
            {
                fields.push(Field {
                    tag,
                    ifd_num: In::PRIMARY,
                    value: Value::Ascii(vec![value.as_bytes().to_vec()]),
                });
            }
        }
        (!(fields.is_empty() && descriptive.is_empty())).then_some(Self {
            fields,
            descriptive,
        })
    }

    fn exif(&self, w: u32, h: u32) -> Option<Vec<u8>> {
        let updated = [
            Field {
                tag: Tag::Orientation,
                ifd_num: In::PRIMARY,
                value: Value::Short(vec![1]),
            },
            Field {
                tag: Tag::PixelXDimension,
                ifd_num: In::PRIMARY,
                value: Value::Long(vec![w]),
            },
            Field {
                tag: Tag::PixelYDimension,
                ifd_num: In::PRIMARY,
                value: Value::Long(vec![h]),
            },
            Field {
                tag: Tag::ColorSpace,
                ifd_num: In::PRIMARY,
                value: Value::Short(vec![1]),
            },
        ];
        let mut writer = exif::experimental::Writer::new();
        for field in self.fields.iter().chain(&updated) {
            writer.push_field(field);
        }
        let mut output = Cursor::new(Vec::new());
        writer.write(&mut output, false).ok()?;
        let bytes = output.into_inner();
        (bytes.len() <= 60_000).then_some(bytes)
    }
}

fn portable_tag(tag: Tag) -> bool {
    // Don't copy GPS, serials, opaque maker notes, gain maps, stale previews,
    // or metadata such as orientation and pixel size that is rebuilt above.
    matches!(
        tag,
        Tag::ImageDescription
            | Tag::Make
            | Tag::Model
            | Tag::Artist
            | Tag::Copyright
            | Tag::DateTime
            | Tag::DateTimeOriginal
            | Tag::DateTimeDigitized
            | Tag::OffsetTime
            | Tag::OffsetTimeOriginal
            | Tag::OffsetTimeDigitized
            | Tag::SubSecTime
            | Tag::SubSecTimeOriginal
            | Tag::SubSecTimeDigitized
            | Tag::ExposureTime
            | Tag::FNumber
            | Tag::PhotographicSensitivity
            | Tag::ExposureProgram
            | Tag::ExposureBiasValue
            | Tag::ApertureValue
            | Tag::ShutterSpeedValue
            | Tag::MeteringMode
            | Tag::Flash
            | Tag::FocalLength
            | Tag::FocalLengthIn35mmFilm
            | Tag::LensMake
            | Tag::LensModel
            | Tag::WhiteBalance
            | Tag::ExposureMode
            | Tag::ExposureIndex
            | Tag::BrightnessValue
            | Tag::MaxApertureValue
            | Tag::SensitivityType
            | Tag::StandardOutputSensitivity
            | Tag::RecommendedExposureIndex
            | Tag::ISOSpeed
            | Tag::LensSpecification
            | Tag::LightSource
            | Tag::SceneCaptureType
            | Tag::SensingMethod
            | Tag::SubjectDistance
            | Tag::SubjectDistanceRange
    )
}

fn bounded_value(value: &Value) -> bool {
    match value {
        Value::Ascii(s) => s.len() <= 8 && s.iter().map(Vec::len).sum::<usize>() <= 1024,
        Value::Short(s) => s.len() <= 32,
        Value::Long(s) => s.len() <= 32,
        Value::Rational(s) => s.len() <= 32,
        Value::SRational(s) => s.len() <= 32,
        _ => false,
    }
}

pub(super) fn write_new(path: &Path, data: &[u8]) -> anyhow::Result<()> {
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    if let Err(error) = out.write_all(data) {
        drop(out);
        // Only clean up the file this call successfully created.
        let _ = std::fs::remove_file(path);
        return Err(error.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageDecoder;

    fn source() -> PhotoMetadata {
        PhotoMetadata {
            descriptive: Descriptive::default(),
            fields: vec![
                Field {
                    tag: Tag::Make,
                    ifd_num: In::PRIMARY,
                    value: Value::Ascii(vec![b"Example".to_vec()]),
                },
                Field {
                    tag: Tag::DateTimeOriginal,
                    ifd_num: In::PRIMARY,
                    value: Value::Ascii(vec![b"2026:12:13 12:34:56".to_vec()]),
                },
            ],
        }
    }

    #[test]
    fn edited_copies_sanitize_and_transcode_descriptive_metadata() {
        const XMP: &[u8] = br#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:tiff="http://ns.adobe.com/tiff/1.0/" xmlns:exif="http://ns.adobe.com/exif/1.0/"><rdf:Description xmp:Rating="4" tiff:Orientation="6" exif:GPSLatitude="SECRET"><dc:title><rdf:Alt><rdf:li xml:lang="x-default">Cats &amp; Dogs</rdf:li><rdf:li xml:lang="fr">Chats</rdf:li></rdf:Alt></dc:title><dc:identifier>SECRET-PRIVATE-ID</dc:identifier></rdf:Description></rdf:RDF>"#;
        let mut iim =
            b"\x1c\x02\x78\x00\x0fA safe caption.\x1c\x02\x5a\x00\x0bSecret City".to_vec();
        let mut iptc = b"Photoshop 3.0\0\x38BIM\x04\x04\0\0".to_vec();
        iptc.extend_from_slice(&(iim.len() as u32).to_be_bytes());
        if iim.len() % 2 != 0 {
            iim.push(0);
        }
        iptc.extend(iim);
        let mut bytes = PhotoFormat::Jpeg
            .encode(vec![0, 0, 0, 255], 1, 1, None)
            .unwrap();
        jpeg_metadata(&mut bytes, Some(XMP), Some(&iptc)).unwrap();
        let path =
            std::env::temp_dir().join(format!("rf-descriptive-source-{}.jpg", std::process::id()));
        std::fs::write(&path, &bytes).unwrap();
        let metadata = PhotoMetadata::read(&path).expect("loads XMP/IPTC even without EXIF");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_file(path).unwrap();
        for format in [
            PhotoFormat::Png,
            PhotoFormat::Jpeg,
            PhotoFormat::Webp,
            PhotoFormat::Tiff,
        ] {
            let copy = format
                .encode([12, 23, 34, 255].repeat(8), 4, 2, Some(&metadata))
                .unwrap();
            let mut decoder = image::ImageReader::new(Cursor::new(copy.as_slice()))
                .with_guessed_format()
                .unwrap()
                .into_decoder()
                .unwrap();
            let rebuilt = if format == PhotoFormat::Tiff {
                descriptive::read_tiff_xmp(Cursor::new(&copy)).expect("TIFF XMP packet")
            } else {
                decoder
                    .xmp_metadata()
                    .unwrap_or_else(|e| panic!("{format:?} XMP: {e}"))
                    .expect("XMP packet")
            };
            let rebuilt = String::from_utf8(rebuilt).unwrap();
            assert!(
                rebuilt.contains("Cats &amp; Dogs")
                    && rebuilt.contains("Chats")
                    && rebuilt.contains("A safe caption.")
            );
            assert!(rebuilt.contains("<xmp:Rating>4</xmp:Rating>"));
            assert!(
                rebuilt.contains("tiff:Orientation=\"1\"")
                    && rebuilt.contains("tiff:ImageWidth=\"4\"")
            );
            assert!(!rebuilt.contains("SECRET") && !rebuilt.contains("Secret City"));
            if format == PhotoFormat::Jpeg {
                let iptc = decoder.iptc_metadata().unwrap().expect("IPTC resource");
                assert!(iptc.windows(15).any(|w| w == b"A safe caption."));
                assert!(!iptc.windows(11).any(|w| w == b"Secret City"));
            }
        }
        let avif = PhotoFormat::Avif
            .encode([12, 23, 34, 255].repeat(8), 4, 2, Some(&metadata))
            .unwrap();
        let exif = exif::Reader::new()
            .read_from_container(&mut Cursor::new(avif))
            .unwrap();
        assert!(
            matches!(&exif.get_field(Tag::ImageDescription, In::PRIMARY).unwrap().value,
            Value::Ascii(s) if s == &[b"A safe caption.".to_vec()])
        );
    }

    #[test]
    fn keeps_capture_metadata_rewrites_edit_tags_and_marks_actual_srgb() {
        let source = source();
        for format in [
            PhotoFormat::Png,
            PhotoFormat::Jpeg,
            PhotoFormat::Webp,
            PhotoFormat::Avif,
        ] {
            let bytes = format
                .encode(
                    [200, 35, 75, 255, 255, 0, 0, 128].repeat(10),
                    5,
                    4,
                    Some(&source),
                )
                .unwrap();
            let metadata = exif::Reader::new()
                .read_from_container(&mut Cursor::new(&bytes))
                .unwrap_or_else(|e| panic!("{format:?}: {e}"));
            for (tag, val) in [
                (Tag::Orientation, 1),
                (Tag::PixelXDimension, 5),
                (Tag::PixelYDimension, 4),
                (Tag::ColorSpace, 1),
            ] {
                assert_eq!(
                    metadata
                        .get_field(tag, In::PRIMARY)
                        .unwrap()
                        .value
                        .get_uint(0),
                    Some(val),
                    "{format:?}"
                );
            }
            assert!(
                metadata
                    .get_field(Tag::DateTimeOriginal, In::PRIMARY)
                    .is_some()
            );
            assert!(metadata.get_field(Tag::Make, In::PRIMARY).is_some());
            assert!(!portable_tag(Tag::GPSLatitude) && !portable_tag(Tag::MakerNote));
            if format != PhotoFormat::Avif {
                let mut decoder = image::ImageReader::new(Cursor::new(bytes))
                    .with_guessed_format()
                    .unwrap()
                    .into_decoder()
                    .unwrap();
                assert_eq!(decoder.dimensions(), (5, 4));
                let icc = decoder.icc_profile().unwrap().unwrap();
                assert_eq!(icc, srgb_profile().unwrap());
                assert!(moxcms::ColorProfile::new_from_slice(&icc).is_ok());
            }
        }
    }

    #[test]
    fn gif_uses_binary_alpha_and_ico_includes_six_padded_sizes() {
        let source = vec![200, 35, 75, 255, 255, 0, 0, 127];
        let gif = PhotoFormat::Gif.encode(source.clone(), 2, 1, None).unwrap();
        let frame = image::load_from_memory(&gif).unwrap().into_rgba8();
        assert_eq!(frame.dimensions(), (2, 1));
        assert_eq!(frame.get_pixel(0, 0).0, [200, 35, 75, 255]);
        assert_eq!(frame.get_pixel(1, 0).0[3], 0);
        let ico = PhotoFormat::Ico.encode(source, 2, 1, None).unwrap();
        assert_eq!(&ico[..6], &[0, 0, 1, 0, 6, 0]);
        for (i, side) in [16, 32, 48, 64, 128, 0].iter().enumerate() {
            assert_eq!(&ico[6 + 16 * i..8 + 16 * i], &[*side; 2]);
        }
        let icon = image::load_from_memory(&ico).unwrap().into_rgba8();
        assert_eq!(icon.dimensions(), (256, 256));
        assert_eq!(icon.get_pixel(0, 0).0[3], 0);
        assert!(icon.get_pixel(20, 128).0[3] >= 230);
    }

    #[test]
    fn tiff_round_trips_profile_text_and_alpha() {
        let img = PhotoFormat::Tiff
            .encode(
                vec![200, 35, 75, 255, 255, 0, 0, 128],
                2,
                1,
                Some(&source()),
            )
            .unwrap();
        let mut tiff = tiff::decoder::Decoder::new(Cursor::new(&img)).unwrap();
        let mut profile = tiff::tags::ValueBuffer::empty(tiff::tags::Type::UNDEFINED);
        assert!(
            tiff.image_ifd()
                .find_tag_buf(tiff::tags::Tag::IccProfile, &mut profile)
                .unwrap()
                .is_some()
        );
        assert_eq!(profile.data_type(), tiff::tags::Type::UNDEFINED);
        assert_eq!(profile.as_bytes(), srgb_profile().unwrap());
        let d = image::ImageReader::new(Cursor::new(&img))
            .with_guessed_format()
            .unwrap()
            .into_decoder()
            .unwrap();
        let pix = image::DynamicImage::from_decoder(d).unwrap().into_rgba8();
        assert_eq!(pix.get_pixel(1, 0).0, [255, 0, 0, 128]);
        let exif = exif::Reader::new()
            .read_from_container(&mut Cursor::new(&img))
            .unwrap();
        assert!(matches!(
            &exif.get_field(Tag::Make, In::PRIMARY).unwrap().value,
            Value::Ascii(text) if text == &[b"Example".to_vec()]
        ));
    }

    #[test]
    fn copy_never_overwrites_source_or_existing_file() {
        let path =
            std::env::temp_dir().join(format!("rf-photo-copy-existing-{}", std::process::id()));
        std::fs::write(&path, b"existing").unwrap();
        let result = write_new(&path, b"edited");
        assert_eq!(std::fs::read(&path).unwrap(), b"existing");
        let _ = std::fs::remove_file(&path);
        assert!(result.is_err());
    }
}
