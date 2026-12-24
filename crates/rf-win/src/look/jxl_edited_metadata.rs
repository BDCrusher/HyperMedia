//! Normalize ancillary metadata against the actual edited JPEG XL codestream.
//! Unknown/signature/recovery/gain-map boxes are deliberately not carried over.
use anyhow::{Context, Result, ensure};
use exif::{Field, In, Tag, Value};
use jxl_image::ImageHeader;
use std::{
    fs::File,
    io::{self, BufReader, Cursor, Read, Seek, SeekFrom, Write},
    path::Path,
};

const SIG: &[u8; 12] = b"\0\0\0\x0cJXL \r\n\x87\n";
const FTYP: &[u8; 20] = b"\0\0\0\x14ftypjxl \0\0\0\0jxl ";
const MAX_BOX: u64 = 1024 * 1024;
const MAX_PREFIX: usize = 512 * 1024;
const MAX_THUMB_INPUT: u64 = 24 * 1024 * 1024;
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const DC: &str = "http://purl.org/dc/elements/1.1/";
const XMP: &str = "http://ns.adobe.com/xap/1.0/";
const PS: &str = "http://ns.adobe.com/photoshop/1.0/";
const XML: &str = "http://www.w3.org/XML/1998/namespace";

#[derive(Clone, Copy)]
struct Span {
    kind: [u8; 4],
    start: u64,
    len: u64,
}

enum FileKind {
    Raw(u64),
    Boxed(Vec<Span>),
}

fn layout(r: &mut (impl Read + Seek)) -> Result<FileKind> {
    let end = r.seek(SeekFrom::End(0))?;
    r.rewind()?;
    let mut sig = [0; 12];
    let n = r.read(&mut sig)?;
    if sig[..n].starts_with(b"\xff\x0a") {
        return Ok(FileKind::Raw(end));
    }
    ensure!(n == sig.len() && &sig == SIG, "Not a JPEG XL container");
    let mut boxes = Vec::new();
    let mut at = 12;
    while at < end {
        ensure!(
            boxes.len() < 16_384 && end - at >= 8,
            "Invalid JPEG XL box list"
        );
        r.seek(SeekFrom::Start(at))?;
        let mut head = [0; 8];
        r.read_exact(&mut head)?;
        let mut header = 8;
        let wide = match u32::from_be_bytes(head[..4].try_into()?) {
            0 => end - at,
            1 => {
                let mut x = [0; 8];
                r.read_exact(&mut x)?;
                header = 16;
                u64::from_be_bytes(x)
            }
            n => u64::from(n),
        };
        ensure!(
            wide >= header && wide <= end - at,
            "Invalid JPEG XL box range"
        );
        boxes.push(Span {
            kind: head[4..8].try_into()?,
            start: at + header,
            len: wide - header,
        });
        at += wide;
    }
    ensure!(
        boxes.first().is_some_and(|b| &b.kind == b"ftyp"),
        "Missing JPEG XL file type"
    );
    Ok(FileKind::Boxed(boxes))
}

fn edited_header(r: &mut (impl Read + Seek), file: &FileKind) -> Result<ImageHeader> {
    let mut prefix = Vec::new();
    match file {
        FileKind::Raw(size) => {
            r.rewind()?;
            r.take((*size).min(MAX_PREFIX as u64))
                .read_to_end(&mut prefix)?;
        }
        FileKind::Boxed(boxes) => {
            for b in boxes
                .iter()
                .filter(|b| matches!(&b.kind, b"jxlc" | b"jxlp"))
            {
                let skip = if &b.kind == b"jxlp" { 4 } else { 0 };
                ensure!(b.len >= skip, "Truncated JPEG XL fragment");
                r.seek(SeekFrom::Start(b.start + skip))?;
                r.by_ref()
                    .take((b.len - skip).min((MAX_PREFIX - prefix.len()) as u64))
                    .read_to_end(&mut prefix)?;
                if prefix.len() == MAX_PREFIX {
                    break;
                }
            }
        }
    }
    super::jxl_uint_tiff::canvas::image_header(&prefix).context("Edited JPEG XL metadata header")
}

fn src_packet(r: &mut (impl Read + Seek), file: &FileKind, wanted: &[u8; 4]) -> Option<Vec<u8>> {
    let FileKind::Boxed(boxes) = file else {
        return None;
    };
    let mut packet = None;
    for b in boxes {
        let mut effective = b.kind;
        let mut start = b.start;
        let mut len = b.len;
        let compressed = &b.kind == b"brob";
        if compressed && len >= 4 {
            r.seek(SeekFrom::Start(start)).ok()?;
            r.read_exact(&mut effective).ok()?;
            start += 4;
            len -= 4;
        }
        if &effective != wanted {
            continue;
        }
        if packet.is_some() || !(1..=MAX_BOX).contains(&len) {
            return None;
        }
        r.seek(SeekFrom::Start(start)).ok()?;
        let mut bytes = Vec::new();
        let input = r.by_ref().take(len);
        if compressed {
            brotli_decompressor::Decompressor::new(input, 4096)
                .take(MAX_BOX + 1)
                .read_to_end(&mut bytes)
                .ok()?;
        } else {
            let mut input = input;
            input.read_to_end(&mut bytes).ok()?;
            if bytes.len() as u64 != len {
                return None;
            }
        }
        if bytes.len() as u64 > MAX_BOX {
            return None;
        }
        packet = Some(bytes);
    }
    packet
}

fn exif_input(packet: Vec<u8>) -> Option<exif::Exif> {
    let offset = u32::from_be_bytes(packet.get(..4)?.try_into().ok()?) as usize;
    let tiff = packet.get(4usize.checked_add(offset)?..)?;
    exif::Reader::new().read_raw(tiff.to_vec()).ok()
}

fn rgb_srgb(header: &ImageHeader) -> bool {
    use jxl_image::color::{ColourEncoding, ColourSpace, Primaries, TransferFunction, WhitePoint};
    matches!(&header.metadata.colour_encoding, ColourEncoding::Enum(p)
        if p.colour_space==ColourSpace::Rgb && p.white_point==WhitePoint::D65 && p.primaries==Primaries::Srgb
        && p.tf==TransferFunction::Srgb)
}

fn portable_tag(t: Tag) -> bool {
    matches!(
        t,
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
            | Tag::ExposureProgram
            | Tag::PhotographicSensitivity
            | Tag::SensitivityType
            | Tag::StandardOutputSensitivity
            | Tag::RecommendedExposureIndex
            | Tag::ISOSpeed
            | Tag::ExposureBiasValue
            | Tag::ApertureValue
            | Tag::MaxApertureValue
            | Tag::ShutterSpeedValue
            | Tag::BrightnessValue
            | Tag::MeteringMode
            | Tag::Flash
            | Tag::FocalLength
            | Tag::FocalLengthIn35mmFilm
            | Tag::LensMake
            | Tag::LensModel
            | Tag::LensSpecification
            | Tag::WhiteBalance
            | Tag::ExposureMode
            | Tag::SubjectDistance
            | Tag::LightSource
            | Tag::SceneCaptureType
    )
}
fn bounded_tag(v: &Value) -> bool {
    match v {
        Value::Ascii(s) => s.len() <= 8 && s.iter().map(Vec::len).sum::<usize>() <= 1024,
        Value::Short(v) => v.len() <= 16,
        Value::Long(v) => v.len() <= 16,
        Value::SRational(v) => v.len() <= 16,
        Value::Rational(v) => v.len() <= 16,
        _ => false,
    }
}
fn rewritten_exif(
    old: Option<&exif::Exif>,
    h: &ImageHeader,
    thumb: Option<&Thumb>,
) -> Option<Vec<u8>> {
    if old.is_none() && thumb.is_none() {
        return None;
    }
    let short = |tag, value| Field {
        tag,
        ifd_num: In::PRIMARY,
        value: Value::Short(vec![value]),
    };
    let long = |tag, value| Field {
        tag,
        ifd_num: In::PRIMARY,
        value: Value::Long(vec![value]),
    };
    let color = if rgb_srgb(h) { 1 } else { 65535 };
    let geometry = [
        short(Tag::Orientation, h.metadata.orientation as u16),
        long(Tag::ImageWidth, h.size.width),
        long(Tag::ImageLength, h.size.height),
        long(Tag::PixelXDimension, h.size.width),
        long(Tag::PixelYDimension, h.size.height),
        short(Tag::ColorSpace, color),
    ];
    let mut writer = exif::experimental::Writer::new();
    let mut seen = Vec::new();
    if let Some(old) = old {
        for f in old
            .fields()
            .filter(|f| f.ifd_num == In::PRIMARY && portable_tag(f.tag) && bounded_tag(&f.value))
        {
            if !seen.contains(&f.tag) {
                writer.push_field(f);
                seen.push(f.tag);
            }
        }
    }
    for f in &geometry {
        writer.push_field(f);
    }
    let thumb_fields = thumb.map(|t| {
        [
            Field {
                tag: Tag::Compression,
                ifd_num: In::THUMBNAIL,
                value: Value::Short(vec![6]),
            },
            Field {
                tag: Tag::Orientation,
                ifd_num: In::THUMBNAIL,
                value: Value::Short(vec![1]),
            },
            Field {
                tag: Tag::ImageWidth,
                ifd_num: In::THUMBNAIL,
                value: Value::Long(vec![t.w]),
            },
            Field {
                tag: Tag::ImageLength,
                ifd_num: In::THUMBNAIL,
                value: Value::Long(vec![t.h]),
            },
        ]
    });
    if let Some(t) = thumb {
        writer.set_jpeg(&t.jpeg, In::THUMBNAIL);
        for f in thumb_fields.as_ref().unwrap() {
            writer.push_field(f);
        }
    }
    let mut out = Cursor::new(Vec::new());
    writer.write(&mut out, false).ok()?;
    let mut payload = vec![0; 4];
    payload.extend(out.into_inner());
    (payload.len() as u64 <= MAX_BOX).then_some(payload)
}

fn escape(out: &mut String, v: &str) {
    for c in v.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if !c.is_control() || matches!(c, '\t' | '\n' | '\r') => out.push(c),
            _ => {}
        }
    }
}

fn rewritten_xmp(packet: &[u8], h: &ImageHeader) -> Option<Vec<u8>> {
    use std::fmt::Write as _;
    let text = std::str::from_utf8(packet).ok()?.trim_matches('\0');
    let opts = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: 4096,
    };
    let doc = roxmltree::Document::parse_with_options(text, opts).ok()?;
    let (w, ht, o, c) = (
        h.size.width,
        h.size.height,
        h.metadata.orientation,
        if rgb_srgb(h) { 1 } else { 65535 },
    );
    let mut out = format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="{RDF}"><rdf:Description rdf:about="" xmlns:dc="{DC}" xmlns:xmp="{XMP}" xmlns:photoshop="{PS}" xmlns:tiff="http://ns.adobe.com/tiff/1.0/" xmlns:exif="http://ns.adobe.com/exif/1.0/" tiff:Orientation="{o}" tiff:ImageWidth="{w}" tiff:ImageLength="{ht}" exif:PixelXDimension="{w}" exif:PixelYDimension="{ht}" exif:ColorSpace="{c}">"#
    );
    for (namespace, prefix, name, container) in [
        (DC, "dc", "title", "Alt"),
        (DC, "dc", "description", "Alt"),
        (DC, "dc", "rights", "Alt"),
        (DC, "dc", "creator", "Seq"),
        (DC, "dc", "subject", "Bag"),
        (XMP, "xmp", "Rating", ""),
        (XMP, "xmp", "Label", ""),
        (XMP, "xmp", "CreateDate", ""),
        (PS, "photoshop", "CaptionWriter", ""),
        (PS, "photoshop", "Credit", ""),
        (PS, "photoshop", "Headline", ""),
        (PS, "photoshop", "DateCreated", ""),
    ] {
        let mut candidates = Vec::new();
        for node in doc
            .descendants()
            .filter(|n| n.has_tag_name((RDF, "Description")))
        {
            if let Some(value) = node.attribute((namespace, name)) {
                candidates.push((None, value));
                break;
            }
            if let Some(child) = node.children().find(|n| n.has_tag_name((namespace, name))) {
                if let Some(list) = child.children().find(|n| n.has_tag_name((RDF, container))) {
                    for item in list
                        .children()
                        .filter(|n| n.has_tag_name((RDF, "li")))
                        .take(16)
                    {
                        if !item.children().any(|n| n.is_element())
                            && let Some(text) = item.text()
                        {
                            let lang = item.attribute((XML, "lang")).filter(|s| {
                                !s.is_empty()
                                    && s.len() <= 24
                                    && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                            });
                            candidates.push((lang, text));
                        }
                    }
                } else if !child.children().any(|n| n.is_element())
                    && let Some(text) = child.text()
                {
                    candidates.push((None, text));
                }
                if !candidates.is_empty() {
                    break;
                }
            }
        }
        candidates.retain(|(_, t)| !t.trim().is_empty() && t.len() <= 1024);
        if candidates.is_empty() {
            continue;
        }
        let mut entry = format!("<{prefix}:{name}>");
        if container.is_empty() {
            escape(&mut entry, candidates[0].1.trim());
        } else {
            let _ = write!(entry, "<rdf:{container}>");
            for (lang, text) in candidates {
                if container == "Alt" {
                    let _ = write!(
                        entry,
                        "<rdf:li xml:lang=\"{}\">",
                        lang.unwrap_or("x-default")
                    );
                } else {
                    entry.push_str("<rdf:li>");
                }
                escape(&mut entry, text.trim());
                entry.push_str("</rdf:li>");
            }
            let _ = write!(entry, "</rdf:{container}>");
        }
        let _ = write!(entry, "</{prefix}:{name}>");
        if out.len() + entry.len() < 48 * 1024 {
            out.push_str(&entry);
        }
    }
    out.push_str("</rdf:Description></rdf:RDF></x:xmpmeta>");
    Some(out.into_bytes())
}

struct Thumb {
    jpeg: Vec<u8>,
    w: u32,
    h: u32,
}
fn thumbnail(r: &mut (impl Read + Seek), h: &ImageHeader) -> Option<Thumb> {
    use jxl::api::*;
    if !rgb_srgb(h) {
        return None;
    } // Don't relabel HDR/wide gamut or an unknown original profile.
    let n = r.seek(SeekFrom::End(0)).ok()?;
    if n > MAX_THUMB_INPUT {
        return None;
    }
    r.rewind().ok()?;
    let mut input = Vec::new();
    r.take(MAX_THUMB_INPUT + 1).read_to_end(&mut input).ok()?;
    let mut bytes = input.as_slice();
    let mut options = JxlDecoderOptions::default();
    options.max_profile_level = ProfileLevel::Main10;
    options.alpha_mode = AlphaMode::Unpremultiplied;
    // Keep the raster in stored orientation for the explicit EXIF transform below.
    options.adjust_orientation = false;
    options.sample_limit = Some(20 * 1024 * 1024);
    let mut d = JxlDecoder::new(options);
    if d.process(&mut bytes, None, None).ok()? != Event::BasicInfo {
        return None;
    }
    let info = d.basic_info()?.clone();
    let (w, h) = info.size;
    if w == 0 || h == 0 || w.checked_mul(h)? > 4_194_304 {
        return None;
    }
    d.set_pixel_format(JxlPixelFormat::rgba8(info.extra_channels.len()))
        .ok()?;
    let mut rgba = vec![0; w * h * 4];
    for _ in 0..2048 {
        let mut buf = JxlOutputBuffer::new(&mut rgba, h, w * 4);
        match d
            .process(&mut bytes, Some(std::slice::from_mut(&mut buf)), None)
            .ok()?
        {
            Event::FrameHeader => {}
            Event::FrameComplete { .. } => {
                let picture = image::RgbaImage::from_raw(w as u32, h as u32, rgba)?;
                let picture = image::DynamicImage::ImageRgba8(picture);
                let picture = match info.orientation as u8 {
                    2 => picture.fliph(),
                    3 => picture.rotate180(),
                    4 => picture.flipv(),
                    5 => picture.rotate90().fliph(),
                    6 => picture.rotate90(),
                    7 => picture.rotate270().fliph(),
                    8 => picture.rotate270(),
                    _ => picture,
                };
                let thumb = if picture.width().max(picture.height()) > 160 {
                    picture.thumbnail(160, 160)
                } else {
                    picture
                }
                .into_rgba8();
                let (w, h) = thumb.dimensions();
                let mut rgb = Vec::with_capacity((w * h * 3) as usize);
                for pixel in thumb.pixels() {
                    let a = u16::from(pixel[3]);
                    rgb.extend(
                        pixel.0[..3]
                            .iter()
                            .map(|&v| ((u16::from(v) * a + 255 * (255 - a) + 127) / 255) as u8),
                    );
                }
                let mut jpeg = Vec::new();
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 82)
                    .encode(&rgb, w, h, image::ExtendedColorType::Rgb8)
                    .ok()?;
                return Some(Thumb { jpeg, w, h });
            }
            _ => return None,
        }
    }
    None
}

fn write_box_header(w: &mut impl Write, kind: &[u8; 4], size: u64) -> Result<()> {
    if let Ok(short) = u32::try_from(size.checked_add(8).context("JPEG XL box too large")?) {
        w.write_all(&short.to_be_bytes())?;
        w.write_all(kind)?;
    } else {
        w.write_all(&1u32.to_be_bytes())?;
        w.write_all(kind)?;
        w.write_all(
            &size
                .checked_add(16)
                .context("JPEG XL box too large")?
                .to_be_bytes(),
        )?;
    }
    Ok(())
}

/// Write a fresh container around the edited codestream. Callers stage the
/// destination and publish it without overwrite.
// A viewport edit must remain raster-free. Rebuild only metadata that can
// describe the rewritten canvas; old previews and gain grids no longer align.
pub(super) fn viewport_packets(
    source: &Path,
    header: &ImageHeader,
) -> Result<Vec<([u8; 4], Vec<u8>)>> {
    let mut r = BufReader::new(File::open(source)?);
    let layout = layout(&mut r)?;
    let old = src_packet(&mut r, &layout, b"Exif").and_then(exif_input);
    let mut packets = Vec::new();
    if let Some(level) =
        src_packet(&mut r, &layout, b"jxll").filter(|p| matches!(p.as_slice(), [5] | [10]))
    {
        packets.push((*b"jxll", level));
    }
    if let Some(bytes) = rewritten_exif(old.as_ref(), header, None) {
        packets.push((*b"Exif", bytes));
    }
    if let Some(bytes) =
        src_packet(&mut r, &layout, b"xml ").and_then(|raw| rewritten_xmp(&raw, header))
    {
        packets.push((*b"xml ", bytes));
    }
    Ok(packets)
}

#[cfg(test)]
pub(super) fn test_source_packet(path: &Path, kind: &[u8; 4]) -> Option<Vec<u8>> {
    let mut r = BufReader::new(File::open(path).ok()?);
    let layout = layout(&mut r).ok()?;
    src_packet(&mut r, &layout, kind)
}

pub(super) fn rewrite(
    source: &Path,
    mut edited: impl Read + Seek,
    mut output: impl Write,
) -> Result<()> {
    rewrite_with_gain(source, &mut edited, &mut output, None)
}

pub(super) fn rewrite_with_gain(
    source: &Path,
    mut edited: impl Read + Seek,
    output: impl Write,
    replacement_gain: Option<&[u8]>,
) -> Result<()> {
    use super::jxl_uint_tiff::canvas::author_preview;
    // A source authored preview is replaceable only for a narrow, verified
    // edited codestream subset. Unsupported formats retain the TIFF/EXIF policy.
    let mut original = BufReader::new(File::open(source)?);
    let original_layout = layout(&mut original)?;
    if edited_header(&mut original, &original_layout)
        .ok()
        .is_some_and(|h| h.metadata.preview.is_some())
        && let FileKind::Raw(n) = layout(&mut edited)?
        && n <= MAX_THUMB_INPUT
    {
        edited.rewind()?;
        let mut raw = Vec::new();
        edited.by_ref().take(n).read_to_end(&mut raw)?;
        if let Ok(preview) = author_preview(&raw) {
            return rewrite_impl(
                source,
                Cursor::new(preview),
                output,
                false,
                replacement_gain,
            );
        }
    }
    rewrite_impl(source, edited, output, false, replacement_gain)
}

pub(super) fn rewrite_orientation(
    source: &Path,
    mut edited: impl Read + Seek,
    mut output: impl Write,
) -> Result<()> {
    rewrite_impl(source, &mut edited, &mut output, true, None)
}

fn rewrite_impl(
    source: &Path,
    mut edited: impl Read + Seek,
    mut output: impl Write,
    header_only: bool,
    replacement_gain: Option<&[u8]>,
) -> Result<()> {
    ensure!(
        replacement_gain.is_none_or(|data| !data.is_empty() && data.len() <= 64 << 20),
        "Invalid replacement JPEG XL gain map length"
    );
    let edited_layout = layout(&mut edited)?;
    let header = edited_header(&mut edited, &edited_layout)?;
    let mut original = BufReader::new(File::open(source)?);
    let orig_layout = layout(&mut original)?;
    let old = src_packet(&mut original, &orig_layout, b"Exif").and_then(exif_input);
    let xmp = src_packet(&mut original, &orig_layout, b"xml ")
        .and_then(|raw| rewritten_xmp(&raw, &header));
    let source_header = edited_header(&mut original, &orig_layout).ok();
    let wants_thumb = old.as_ref().is_some_and(|e| {
        e.get_field(Tag::JPEGInterchangeFormat, In::THUMBNAIL)
            .is_some()
    }) || source_header
        .as_ref()
        .is_some_and(|h| h.metadata.preview.is_some());
    // A header-only orientation edit keeps all samples and both gain-grid
    // dimensions unchanged. The HDR decoder rotates the lookup with the image.
    let mut aligned_gain = None;
    if replacement_gain.is_none()
        && header_only
        && source_header.as_ref().is_some_and(|s| {
            s.size.width == header.size.width && s.size.height == header.size.height
        })
        && super::jxl_gain::hint(source)
        && let FileKind::Boxed(boxes) = &orig_layout
    {
        let mut known = Vec::new();
        for b in boxes {
            let mut kind = b.kind;
            if &kind == b"brob" && b.len >= 4 {
                original.seek(SeekFrom::Start(b.start))?;
                original.read_exact(&mut kind)?;
            }
            if &kind == b"jhgm" && b.len <= 64 * 1024 * 1024 {
                known.push(*b);
            }
        }
        if known.len() == 1 {
            aligned_gain = known.pop();
        }
    }
    let thumb = if wants_thumb {
        thumbnail(&mut edited, &header)
    } else {
        None
    };
    let exif = rewritten_exif(old.as_ref(), &header, thumb.as_ref());
    if matches!(edited_layout, FileKind::Raw(_))
        && exif.is_none()
        && xmp.is_none()
        && aligned_gain.is_none()
        && replacement_gain.is_none()
    {
        edited.rewind()?;
        io::copy(&mut edited, &mut output)?;
        return Ok(());
    }

    output.write_all(SIG)?;
    output.write_all(FTYP)?;
    match edited_layout {
        FileKind::Raw(len) => {
            // A newly written raw codestream can use Level 10 features.
            let level = if src_packet(&mut original, &orig_layout, b"jxll").as_deref()
                == Some(&[10])
                || header.size.width > 262_144
                || header.size.height > 262_144
                || header.metadata.bit_depth.bits_per_sample() > 16
                || header
                    .metadata
                    .ec_info
                    .iter()
                    .any(|ec| matches!(ec.ty, jxl_image::ExtraChannelType::Black))
                || u64::from(header.size.width) * u64::from(header.size.height) > 268_435_456
            {
                10
            } else {
                5
            };
            if level == 10 {
                write_box_header(&mut output, b"jxll", 1)?;
                output.write_all(&[level])?;
            }
            write_box_header(&mut output, b"jxlc", len)?;
            edited.rewind()?;
            ensure!(
                io::copy(&mut edited.by_ref().take(len), &mut output)? == len,
                "Edited JPEG XL changed"
            );
        }
        FileKind::Boxed(boxes) => {
            for b in boxes
                .iter()
                .filter(|b| matches!(&b.kind, b"jxll" | b"jxlc" | b"jxlp"))
            {
                write_box_header(&mut output, &b.kind, b.len)?;
                edited.seek(SeekFrom::Start(b.start))?;
                ensure!(
                    io::copy(&mut edited.by_ref().take(b.len), &mut output)? == b.len,
                    "Edited JPEG XL changed"
                );
            }
        }
    }
    if let Some(data) = replacement_gain {
        write_box_header(&mut output, b"jhgm", data.len() as u64)?;
        output.write_all(data)?;
    } else if let Some(b) = aligned_gain {
        write_box_header(&mut output, &b.kind, b.len)?;
        original.seek(SeekFrom::Start(b.start))?;
        ensure!(
            io::copy(&mut original.by_ref().take(b.len), &mut output)? == b.len,
            "Original gain map changed"
        );
    }
    for (kind, value) in [(b"Exif", exif), (b"xml ", xmp)] {
        if let Some(value) = value {
            write_box_header(&mut output, kind, value.len() as u64)?;
            output.write_all(&value)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edited_copy_rebuilds_metadata_and_drops_stale_boxes() -> Result<()> {
        let stream = include_bytes!("../../tests/data/look/directlook-planes.jxl");
        let mut native = Cursor::new(stream);
        let native_layout = layout(&mut native)?;
        let header = edited_header(&mut native, &native_layout)?;
        let legacy = Thumb {
            jpeg: vec![255, 216, 255, 217],
            w: 99,
            h: 99,
        };
        let old = rewritten_exif(None, &header, Some(&legacy)).unwrap();
        let xmp = br#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:tiff="http://ns.adobe.com/tiff/1.0/" xmlns:exif="http://ns.adobe.com/exif/1.0/"><rdf:Description dc:title="Old &amp; still useful" tiff:Orientation="8" tiff:ImageWidth="999" exif:GPSLatitude="private"/></rdf:RDF>"#;
        let dir = std::env::temp_dir().join(format!("directlook-meta-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let source = dir.join("source.jxl");
        let mut source_bytes = [SIG.as_slice(), FTYP.as_slice()].concat();
        for (kind, data) in [
            (b"jxlc", stream.as_slice()),
            (b"Exif", old.as_slice()),
            (b"xml ", xmp.as_slice()),
            (b"jhgm", b"old gain"),
            (b"jumb", b"old signature"),
            (b"jbrd", b"old restorable JPEG"),
        ] {
            write_box_header(&mut source_bytes, kind, data.len() as u64)?;
            source_bytes.extend_from_slice(data);
        }
        std::fs::write(&source, &source_bytes)?;
        let mut out = Vec::new();
        rewrite(&source, Cursor::new(stream), &mut out)?;
        assert_eq!(std::fs::read(&source)?, source_bytes);
        let mut r = Cursor::new(&out);
        let file = layout(&mut r)?;
        for kind in [b"jumb", b"jhgm", b"jbrd"] {
            assert!(src_packet(&mut r, &file, kind).is_none());
        }
        let xmp = String::from_utf8(src_packet(&mut r, &file, b"xml ").unwrap())?;
        assert!(xmp.contains("Old &amp; still useful"));
        assert!(xmp.contains(&format!("tiff:ImageWidth=\"{}\"", header.size.width)));
        assert!(!xmp.contains("GPSLatitude") && !xmp.contains(r#"ImageWidth="999""#));
        let exif = src_packet(&mut r, &file, b"Exif").unwrap();
        let parsed = exif_input(exif.clone()).unwrap();
        let field = |tag, ifd| parsed.get_field(tag, ifd).and_then(|f| f.value.get_uint(0));
        assert_eq!(field(Tag::ImageWidth, In::PRIMARY), Some(header.size.width));
        assert_eq!(
            field(Tag::Orientation, In::PRIMARY),
            Some(header.metadata.orientation)
        );
        if let Some(offset) = field(Tag::JPEGInterchangeFormat, In::THUMBNAIL) {
            let len = field(Tag::JPEGInterchangeFormatLength, In::THUMBNAIL).unwrap() as usize;
            let offset = 4 + offset as usize;
            let jpeg = &exif[offset..offset + len];
            assert_ne!(jpeg, legacy.jpeg);
            let image = image::load_from_memory(jpeg)?;
            assert_eq!(
                (image.width(), image.height()),
                (header.size.width, header.size.height)
            );
        } else {
            assert!(!rgb_srgb(&header), "expected a regenerated SDR preview");
        }
        let mut replacement = Vec::new();
        rewrite_with_gain(
            &source,
            Cursor::new(stream),
            &mut replacement,
            Some(b"new gain"),
        )?;
        let mut r = Cursor::new(&replacement);
        let file = layout(&mut r)?;
        assert_eq!(
            src_packet(&mut r, &file, b"jhgm").as_deref(),
            Some(b"new gain".as_slice())
        );
        std::fs::remove_file(source)?;
        std::fs::remove_dir(dir)?;
        Ok(())
    }
}
