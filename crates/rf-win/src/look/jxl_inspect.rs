//! Lossless-file preservation and bounded JPEG XL source inspection.
use crate::thumbs::Bgra;
use anyhow::{Context, bail, ensure};
use jxl::api::*;
use std::{
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    path::Path,
};

const CONTAINER: &[u8; 12] = b"\0\0\0\x0cJXL \r\n\x87\n";
const HEADER_LIMIT: usize = 4 * 1024 * 1024;
const COMPRESSED_LIMIT: u64 = 64 * 1024 * 1024;
const PIXEL_LIMIT: usize = 8_388_608;

#[derive(Clone)]
pub struct ExtraInfo {
    pub label: String,
    pub preview_supported: bool,
}

#[derive(Clone)]
pub struct JxlInfo {
    pub profile: String,
    pub hdr_transfer: Option<&'static str>,
    pub extras: Vec<ExtraInfo>,
    pub fields: Vec<(String, String)>,
}

fn label(kind: ExtraChannel) -> &'static str {
    match kind {
        ExtraChannel::Alpha => "Alpha",
        ExtraChannel::Depth => "Depth",
        ExtraChannel::SpotColor => "Spot color",
        ExtraChannel::SelectionMask => "Selection mask",
        ExtraChannel::Black => "Black (K)",
        ExtraChannel::CFA => "Color filter array",
        ExtraChannel::Thermal => "Thermal",
        ExtraChannel::Optional => "Optional",
        ExtraChannel::Unknown => "Unknown",
        _ => "Reserved",
    }
}

fn supported(kind: ExtraChannel) -> bool {
    matches!(
        kind,
        ExtraChannel::Alpha
            | ExtraChannel::Depth
            | ExtraChannel::SpotColor
            | ExtraChannel::SelectionMask
            | ExtraChannel::Black
            | ExtraChannel::CFA
            | ExtraChannel::Thermal
            | ExtraChannel::Optional
    )
}

fn layout(info: &JxlBasicInfo) -> Option<usize> {
    let (w, h) = info.size;
    (w > 0 && h > 0 && w <= 8192 && h <= 8192 && info.extra_channels.len() <= 32)
        .then_some(w.checked_mul(h)?)
        .filter(|n| *n <= PIXEL_LIMIT)
}

fn looks_jxl(sig: &[u8]) -> bool {
    sig.starts_with(CONTAINER) || sig.starts_with(b"\xff\x0a")
}

fn options(preview: bool) -> JxlDecoderOptions {
    let mut o = JxlDecoderOptions::default();
    o.max_profile_level = ProfileLevel::Main10;
    o.sample_limit = Some(if preview {
        96 * 1024 * 1024
    } else {
        512 * 1024 * 1024
    });
    o.render_spot_colors = false;
    o.adjust_orientation = preview;
    if preview {
        o.high_precision = true;
        o.alpha_mode = AlphaMode::AsIs;
    }
    o
}

fn color(p: Option<&JxlColorProfile>) -> (String, Option<&'static str>) {
    let mut hdr = None;
    let value = match p {
        Some(JxlColorProfile::Icc(bytes)) => format!("Embedded ICC ({} bytes)", bytes.len()),
        Some(JxlColorProfile::Simple(c)) => {
            let (basis, transfer) = match c {
                JxlColorEncoding::RgbColorSpace {
                    white_point,
                    primaries,
                    transfer_function,
                    ..
                } => {
                    let basis = match (white_point, primaries) {
                        (JxlWhitePoint::D65, JxlPrimaries::SRGB) => {
                            "sRGB / Rec.709 primaries".into()
                        }
                        (_, JxlPrimaries::P3) => format!("P3 primaries ({white_point})"),
                        (_, JxlPrimaries::BT2100) => format!("Rec.2020 primaries ({white_point})"),
                        _ => format!("Custom RGB primaries ({white_point})"),
                    };
                    (basis, transfer_function)
                }
                JxlColorEncoding::GrayscaleColorSpace {
                    white_point,
                    transfer_function,
                    ..
                } => (format!("Grayscale ({white_point})"), transfer_function),
                JxlColorEncoding::XYB { .. } => return ("XYB".into(), None),
            };
            let description = match transfer {
                JxlTransferFunction::PQ => {
                    hdr = Some("HDR (PQ)");
                    "PQ".into()
                }
                JxlTransferFunction::HLG => {
                    hdr = Some("HDR (HLG)");
                    "HLG".into()
                }
                JxlTransferFunction::SRGB => "sRGB transfer".into(),
                JxlTransferFunction::BT709 => "Rec.709 transfer".into(),
                JxlTransferFunction::Linear => "linear transfer".into(),
                JxlTransferFunction::DCI => "DCI transfer".into(),
                JxlTransferFunction::Gamma(g) => format!("gamma {g:.3}"),
            };
            format!("{basis}, {description}")
        }
        None => "Color profile unknown".into(),
    };
    (value, hdr)
}

fn detailed_header(bytes: &[u8]) -> Option<jxl_image::ImageHeader> {
    use jxl_bitstream::{Bitstream, ContainerParser, ParseEvent};
    use jxl_oxide_common::Bundle;
    if bytes.starts_with(b"\xff\x0a") {
        return jxl_image::ImageHeader::parse(&mut Bitstream::new(bytes), ()).ok();
    }
    let mut parser = ContainerParser::new();
    let mut codestream = Vec::new();
    for event in parser.feed_bytes(bytes) {
        if let ParseEvent::Codestream(part) = event.ok()? {
            if codestream.is_empty()
                && let Ok(header) = jxl_image::ImageHeader::parse(&mut Bitstream::new(part), ())
            {
                return Some(header);
            }
            codestream.extend_from_slice(part);
        }
    }
    jxl_image::ImageHeader::parse(&mut Bitstream::new(&codestream), ()).ok()
}

fn decode_header<T>(
    file: &File,
    read: impl FnOnce(&JxlBasicInfo, Option<&JxlColorProfile>, &[u8]) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let mut r = BufReader::new(file.try_clone()?);
    let mut bytes = Vec::new();
    for target in [32 * 1024usize, 256 * 1024, HEADER_LIMIT] {
        let more = target - bytes.len();
        r.by_ref().take(more as u64).read_to_end(&mut bytes)?;
        ensure!(looks_jxl(&bytes), "Not a JPEG XL file");
        let mut decoder = JxlDecoder::new(options(false));
        let mut input = bytes.as_slice();
        match decoder.process(&mut input, None, None)? {
            Event::BasicInfo => {
                let meta = decoder.basic_info().context("Missing JPEG XL header")?;
                return read(meta, decoder.embedded_color_profile(), &bytes);
            }
            Event::NeedMoreInput { .. } if bytes.len() == target => continue,
            _ => break,
        }
    }
    bail!("JPEG XL header exceeds the inspection limit or is incomplete")
}

/// Read the actual profile from the header, not a synthesized ICC and not
/// after decoding an entire frame. Header reads and output size are bounded.
pub fn save_embedded_icc(source: &Path, dest: &Path) -> anyhow::Result<()> {
    let file = File::open(source)?;
    let bytes = decode_header(&file, |_, profile, _| {
        let Some(JxlColorProfile::Icc(bytes)) = profile else {
            bail!("JPEG XL source has no original embedded ICC profile");
        };
        const ICC_LIMIT: usize = 4 << 20;
        ensure!((128..=ICC_LIMIT).contains(&bytes.len()) && &bytes[36..40] == b"acsp"
            && u32::from_be_bytes(bytes[..4].try_into()?) as usize == bytes.len(),
            "Invalid or oversized embedded ICC profile");
        Ok(bytes.to_vec())
    })?;
    write_sidecar(dest, &bytes)
}

#[derive(Clone, Copy)]
pub enum SourceSidecar { Exif, Xmp, Jumbf }

/// Preserve the exact selected metadata payload, including bounded brob
/// containers. Exif's JXL transport offset is omitted from the TIFF sidecar.
pub fn save_source_sidecar(source: &Path, dest: &Path, mode: SourceSidecar) -> anyhow::Result<()> {
    const BOX_LIMIT: usize = 2_048;
    const PAYLOAD_LIMIT: u64 = 16 << 20;
    let wanted = match mode {
        SourceSidecar::Exif => *b"Exif",
        SourceSidecar::Xmp => *b"xml ",
        SourceSidecar::Jumbf => *b"jumb",
    };
    let f = File::open(source)?;
    let len = f.metadata()?.len();
    let mut r = BufReader::new(f);
    let mut signature = [0u8; 12];
    r.read_exact(&mut signature)?;
    ensure!(&signature == CONTAINER, "JPEG XL codestream contains no metadata boxes");
    let mut matching = None;
    for _ in 0..BOX_LIMIT {
        let at = r.stream_position()?;
        if at == len { break; }
        let mut header = [0u8; 8];
        r.read_exact(&mut header)?;
        let kind: [u8; 4] = header[4..].try_into()?;
        let length = match u32::from_be_bytes(header[..4].try_into()?) {
            0 => len - at,
            1 => {
                let mut extended = [0u8; 8];
                r.read_exact(&mut extended)?;
                u64::from_be_bytes(extended)
            },
            normal => u64::from(normal),
        };
        let until = at.checked_add(length).context("JPEG XL box length overflow")?;
        ensure!((r.stream_position()?..=len).contains(&until), "Invalid JPEG XL box size");
        let wrapped = kind == *b"brob";
        let mut effective = kind;
        if wrapped {
            ensure!(until - r.stream_position()? >= 4, "Truncated JPEG XL compressed box");
            r.read_exact(&mut effective)?;
        }
        if effective == wanted {
            ensure!(matching.is_none(), "More than one matching JPEG XL metadata box");
            let n = until - r.stream_position()?;
            ensure!((1..=PAYLOAD_LIMIT).contains(&n), "JPEG XL metadata exceeds the input limit");
            let mut bytes = Vec::new();
            if wrapped {
                let blob = r.by_ref().take(n);
                brotli_decompressor::Decompressor::new(blob, 8192)
                    .take(PAYLOAD_LIMIT + 1).read_to_end(&mut bytes)?;
            } else {
                r.by_ref().take(n).read_to_end(&mut bytes)?;
                ensure!(bytes.len() as u64 == n, "JPEG XL metadata changed while reading");
            }
            ensure!((1..=PAYLOAD_LIMIT).contains(&(bytes.len() as u64)), "JPEG XL metadata exceeds the output limit");
            matching = Some(bytes);
        }
        r.seek(SeekFrom::Start(until))?;
    }
    ensure!(r.stream_position()? == len, "JPEG XL container exceeds the box search limit");
    let bytes = matching.context("No embedded metadata of this type was found")?;
    let exif;
    let output = if matches!(mode, SourceSidecar::Exif) {
        exif = exif_payload(&bytes).context("Invalid EXIF offset or TIFF header")?;
        &exif[..]
    } else {
        &bytes[..]
    };
    write_sidecar(dest, output)
}

fn write_sidecar(dest: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let mut out = File::options().create_new(true).write(true).open(dest)?;
    let result = out.write_all(bytes).and_then(|_| out.sync_all());
    drop(out);
    if result.is_err() { let _ = std::fs::remove_file(dest); }
    result?;
    Ok(())
}

pub fn inspect(path: &Path) -> anyhow::Result<JxlInfo> {
    let mut file = File::open(path)?;
    let (info, profile, hdr_transfer, details) = decode_header(&file, |meta, embedded, bytes| {
        let (profile, hdr) = color(embedded);
        Ok((meta.clone(), profile, hdr, detailed_header(bytes)))
    })?;
    let mut fields = vec![
        (
            "JPEG XL source size".into(),
            format!("{} × {}", info.size.0, info.size.1),
        ),
        ("Source color".into(), profile.clone()),
        (
            "JPEG XL bit depth".into(),
            match info.bit_depth {
                JxlBitDepth::Int { bits_per_sample } => format!("{bits_per_sample}-bit integer"),
                JxlBitDepth::Float {
                    bits_per_sample,
                    exponent_bits_per_sample,
                } => format!(
                    "{bits_per_sample}-bit float ({exponent_bits_per_sample} exponent bits)"
                ),
            },
        ),
        (
            "Source orientation".into(),
            (info.orientation as u8).to_string(),
        ),
        (
            "Original color profile used".into(),
            if info.uses_original_profile {
                "Yes"
            } else {
                "No"
            }
            .into(),
        ),
    ];
    if let Some(animation) = &info.animation {
        fields.push((
            "JPEG XL animation timebase".into(),
            format!(
                "{}/{} ticks/s",
                animation.tps_numerator, animation.tps_denominator
            ),
        ));
        fields.push((
            "JPEG XL animation plays".into(),
            if animation.num_loops == 0 {
                "Infinite".into()
            } else {
                animation.num_loops.to_string()
            },
        ));
        if animation.have_timecodes {
            fields.push(("Animation timecodes".into(), "Present".into()));
        }
    }
    if let Some((w, h)) = info.preview_size {
        fields.push(("Embedded preview".into(), format!("{w} × {h}")));
    }
    if hdr_transfer.is_some() || info.tone_mapping.intensity_target > 255. {
        fields.push((
            "Intensity target".into(),
            format!("{:.1} nits", info.tone_mapping.intensity_target),
        ));
    }
    let eligible = layout(&info).is_some() && file.metadata()?.len() <= COMPRESSED_LIMIT;
    let extras = info
        .extra_channels
        .iter()
        .take(32)
        .enumerate()
        .map(|(i, ec)| {
            let kind = label(ec.ec_type);
            let value = if ec.ec_type == ExtraChannel::Alpha {
                format!(
                    "{kind} ({})",
                    if ec.alpha_associated {
                        "associated"
                    } else {
                        "straight"
                    }
                )
            } else {
                kind.into()
            };
            fields.push((format!("Extra plane {}", i + 1), value));
            let mut menu = format!("{}: {kind}", i + 1);
            if let Some(detail) = details.as_ref().and_then(|d| d.metadata.ec_info.get(i)) {
                let name: String = detail
                    .name
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(70)
                    .collect();
                if !name.trim().is_empty() {
                    fields.push((format!("Plane {} name", i + 1), name.clone()));
                    menu = format!("{}: {name} ({kind})", i + 1);
                }
                let depth = match detail.bit_depth {
                    jxl_image::BitDepth::IntegerSample { bits_per_sample } => {
                        format!("{bits_per_sample}-bit integer")
                    }
                    jxl_image::BitDepth::FloatSample {
                        bits_per_sample,
                        exp_bits,
                    } => format!("{bits_per_sample}-bit float ({exp_bits} exponent bits)"),
                };
                let grid = details.as_ref().and_then(|h| {
                    let step = 1u32.checked_shl(detail.dim_shift)?;
                    Some((h.size.width.div_ceil(step), h.size.height.div_ceil(step)))
                });
                fields.push((
                    format!("Plane {} sampling", i + 1),
                    grid.map_or_else(
                        || format!("{depth}, sampling shift {}", detail.dim_shift),
                        |(w,h)| format!("{depth}, native grid {w} × {h}, sampling shift {}",detail.dim_shift)
                    ),
                ));
                match detail.ty {
                    jxl_image::ExtraChannelType::SpotColour {
                        red,
                        green,
                        blue,
                        solidity,
                    } => {
                        fields.push((
                            format!("Plane {} spot ink", i + 1),
                            format!("RGB {red:.3}, {green:.3}, {blue:.3}; solidity {solidity:.3}"),
                        ));
                    }
                    jxl_image::ExtraChannelType::Cfa { cfa_channel } => {
                        fields.push((
                            format!("Plane {} CFA index", i + 1),
                            cfa_channel.to_string(),
                        ));
                    }
                    _ => {}
                }
            }
            ExtraInfo {
                label: menu,
                preview_supported: eligible && supported(ec.ec_type),
            }
        })
        .collect();
    let total = file.metadata()?.len();
    let _ = inventory(&mut BufReader::new(&mut file), total, &mut fields);
    Ok(JxlInfo {
        profile,
        hdr_transfer,
        extras,
        fields,
    })
}

fn inventory(
    r: &mut (impl Read + Seek),
    total: u64,
    fields: &mut Vec<(String, String)>,
) -> anyhow::Result<()> {
    r.rewind()?;
    if total < 12 {
        fields.push(("JPEG XL container".into(), "Raw codestream".into()));
        return Ok(());
    }
    let mut signature = [0; 12];
    r.read_exact(&mut signature)?;
    if &signature != CONTAINER {
        fields.push(("JPEG XL container".into(), "Raw codestream".into()));
        return Ok(());
    }
    fields.push(("JPEG XL container".into(), "Box container".into()));
    let mut seen = Vec::new();
    for _ in 0..4096 {
        let start = r.stream_position()?;
        if total.saturating_sub(start) < 8 {
            break;
        }
        let mut head = [0; 8];
        r.read_exact(&mut head)?;
        let kind: [u8; 4] = head[4..].try_into()?;
        let head_len = u32::from_be_bytes(head[..4].try_into()?);
        let size = match head_len {
            0 => total - start,
            1 => {
                let mut big = [0; 8];
                r.read_exact(&mut big)?;
                u64::from_be_bytes(big)
            }
            n => u64::from(n),
        };
        let header = r.stream_position()? - start;
        ensure!(
            size >= header && size <= total - start,
            "Invalid JPEG XL box size"
        );
        let payload = size - header;
        let mut typ = kind;
        if &kind == b"brob" && payload >= 4 {
            r.read_exact(&mut typ)?;
        }
        if !seen.contains(&typ) {
            seen.push(typ);
            let title = match &typ {
                b"Exif" => Some("EXIF"),
                b"xml " => Some("XMP"),
                b"jumb" => Some("JUMBF"),
                b"jbrd" => Some("Lossless JPEG reconstruction data"),
                b"jhgm" => Some("HDR gain map"),
                _ => None,
            };
            if let Some(title) = title {
                fields.push((
                    title.into(),
                    if &kind == b"brob" {
                        "Present (compressed box)"
                    } else {
                        "Present"
                    }
                    .into(),
                ));
            }
            if matches!(&typ, b"Exif" | b"xml ") && (1..=1024 * 1024).contains(&payload) {
                let mut contents = Vec::new();
                if &kind == b"brob" {
                    let mut compressed =
                        brotli_decompressor::Decompressor::new(r.by_ref().take(payload - 4), 4096);
                    if compressed
                        .by_ref()
                        .take(1024 * 1024 + 1)
                        .read_to_end(&mut contents)
                        .is_err()
                    {
                        contents.clear();
                    }
                } else {
                    r.by_ref().take(payload).read_to_end(&mut contents)?;
                }
                if contents.len() <= 1024 * 1024 {
                    if &typ == b"Exif"
                        && let Some(raw) = exif_payload(&contents)
                    {
                        push_exif(raw, fields);
                    }
                    if &typ == b"xml " {
                        push_xmp(&contents, fields);
                    }
                }
            }
        }
        r.seek(SeekFrom::Start(start + size))?;
    }
    Ok(())
}

fn push_xmp(bytes: &[u8], fields: &mut Vec<(String, String)>) {
    const DC: &str = "http://purl.org/dc/elements/1.1/";
    const XMP: &str = "http://ns.adobe.com/xap/1.0/";
    const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
    let Ok(text) = std::str::from_utf8(bytes) else {
        return;
    };
    let opt = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: 4096,
    };
    let Ok(tree) = roxmltree::Document::parse_with_options(text.trim_matches('\0'), opt) else {
        return;
    };
    for (ns, tag) in [
        (DC, "title"),
        (DC, "creator"),
        (DC, "description"),
        (DC, "rights"),
        (XMP, "Rating"),
        (XMP, "Label"),
    ] {
        let value = tree
            .descendants()
            .filter(|n| n.has_tag_name((RDF, "Description")))
            .find_map(|description| {
                description.attribute((ns, tag)).or_else(|| {
                    description
                        .children()
                        .find(|n| n.has_tag_name((ns, tag)))
                        .and_then(|n| {
                            n.descendants()
                                .filter(|c| c.is_text())
                                .filter_map(|c| c.text())
                                .find(|v| !v.trim().is_empty())
                        })
                })
            });
        if let Some(value) = value {
            let sanitized: String = value
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(220)
                .collect();
            if !sanitized.is_empty() {
                fields.push((format!("XMP {tag}"), sanitized));
            }
        }
    }
}

fn exif_payload(contents: &[u8]) -> Option<Vec<u8>> {
    let offset = u32::from_be_bytes(contents.get(..4)?.try_into().ok()?) as usize;
    let tiff = contents.get(4usize.checked_add(offset)?..)?;
    (tiff.starts_with(b"II\x2a\0") || tiff.starts_with(b"MM\0\x2a")).then(|| tiff.to_vec())
}

fn push_exif(bytes: Vec<u8>, fields: &mut Vec<(String, String)>) {
    let Ok(exif) = exif::Reader::new().read_raw(bytes) else {
        return;
    };
    for f in exif
        .fields()
        .filter(|f| {
            f.ifd_num == exif::In::PRIMARY
                && f.tag.context() != exif::Context::Gps
                && !matches!(
                    f.tag,
                    exif::Tag::MakerNote
                        | exif::Tag::UserComment
                        | exif::Tag::BodySerialNumber
                        | exif::Tag::LensSerialNumber
                )
                && f.tag.description().is_some()
        })
        .take(36)
    {
        let value = f.display_value().with_unit(&exif).to_string();
        if !value.is_empty() && value.len() < 200 {
            fields.push((format!("EXIF {}", f.tag), value));
        }
    }
}

/// Inspect one selected visible frame without modifying the source.
pub fn extra_preview_frame(path: &Path, index: usize, frame: usize, max_side: u32) -> anyhow::Result<Bgra> {
    // Supported original Modular stills show their actual sampled raster,
    // rather than promoting it to the canvas grid as composed exports do.
    if frame == 0 && super::jxl_plane_sidecar::hint(path)
        && let Ok(plane) = super::jxl_plane_sidecar::native_preview(path,index)
    {
        use jxl_image::ExtraChannelType as Type;
        let kind=match plane.kind {
            Type::Alpha{..}=>ExtraChannel::Alpha, Type::Depth=>ExtraChannel::Depth,
            Type::SpotColour{..}=>ExtraChannel::SpotColor, Type::SelectionMask=>ExtraChannel::SelectionMask,
            Type::Black=>ExtraChannel::Black, Type::Cfa{..}=>ExtraChannel::CFA,
            Type::Thermal=>ExtraChannel::Thermal, Type::Optional=>ExtraChannel::Optional,
            Type::NonOptional=>ExtraChannel::Unknown,
        };
        return visualize(&plane.samples,plane.width,plane.height,max_side,kind);
    }
    let plane = extra_samples(path, index, frame)?;
    visualize(&plane.samples, plane.width, plane.height, max_side, plane.kind)
}

#[cfg(test)]
fn extra_preview(path: &Path, index: usize, max_side: u32) -> anyhow::Result<Bgra> {
    extra_preview_frame(path, index, 0, max_side)
}

pub(super) struct PlaneSamples {
    pub index: usize,
    pub samples: Vec<f32>,
    pub source_name: Option<String>,
    pub width: usize,
    pub height: usize,
    pub source_layout: Option<(u32, u32, u32)>,
    pub kind_name: &'static str,
    kind: ExtraChannel,
}

pub(super) fn extra_samples(path: &Path, index: usize, frame: usize) -> anyhow::Result<PlaneSamples> {
    let mut planes = selected_extra_samples(path, Some(index), frame)?;
    planes.pop().context("JPEG XL plane was not decoded")
}

pub(super) fn all_extra_samples(path: &Path, frame: usize) -> anyhow::Result<Vec<PlaneSamples>> {
    selected_extra_samples(path, None, frame)
}

fn selected_extra_samples(path: &Path, selected: Option<usize>, frame: usize) -> anyhow::Result<Vec<PlaneSamples>> {
    ensure!(frame < 2048, "JPEG XL plane inspection is limited to the first 2048 frames");
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(COMPRESSED_LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= COMPRESSED_LIMIT,
        "JPEG XL source exceeds the plane preview input limit"
    );
    let mut input = bytes.as_slice();
    let mut decoder = JxlDecoder::new(options(true));
    ensure!(
        decoder.process(&mut input, None, None)? == Event::BasicInfo,
        "Missing JPEG XL header"
    );
    let info = decoder.basic_info().context("Missing JPEG XL dimensions")?;
    let len = layout(info).context("JPEG XL extra-plane preview exceeds the canvas limit")?;
    let (w, h) = info.size;
    let available = &info.extra_channels;
    if let Some(index) = selected {
        let ec = available.get(index).context("JPEG XL extra-plane index is out of range")?;
        ensure!(supported(ec.ec_type), "This JPEG XL extra-plane type is not exportable");
    }
    let count = available.iter().enumerate().filter(|(i, ch)|
        selected.is_none_or(|index| index == *i) && supported(ch.ec_type)).count();
    ensure!(count > 0 && len.checked_mul(count).is_some_and(|n| n <= 32 * 1024 * 1024),
        "No supported JPEG XL planes, or combined plane samples exceed the export limit");
    let details = detailed_header(&bytes[..bytes.len().min(HEADER_LIMIT)]);
    let mut format = JxlPixelFormat::rgb_f32(available.len());
    format.color_data_format = None;
    let mut planes = Vec::with_capacity(count);
    for (index, ec) in available.iter().enumerate() {
        if selected.is_some_and(|i| i != index) || !supported(ec.ec_type) { continue; }
        let detail = details.as_ref().and_then(|h| h.metadata.ec_info.get(index));
        let source_layout = detail.map(|p| {
            let (bits, exp) = match p.bit_depth {
                jxl_image::BitDepth::IntegerSample { bits_per_sample } => (bits_per_sample, 0),
                jxl_image::BitDepth::FloatSample { bits_per_sample, exp_bits } => (bits_per_sample, exp_bits),
            };
            (bits, exp, p.dim_shift)
        });
        let source_name = detail.map(|p| p.name.chars().filter(|c| !c.is_control()).take(70).collect::<String>())
            .filter(|name| !name.trim().is_empty());
        let mut samples = Vec::new();
        samples.try_reserve_exact(len).context("Could not allocate JPEG XL data plane")?;
        samples.resize(len, f32::NAN);
        format.extra_channel_format[index] = Some(JxlDataFormat::f32());
        planes.push(PlaneSamples {
            index, samples, width: w, height: h, source_layout, source_name,
            kind_name: label(ec.ec_type), kind: ec.ec_type,
        });
    }
    decoder.set_pixel_format(format)?;
    if frame > 0 {
        let offset = usize::try_from(decoder.start_new_frame(extra_seek_target(&bytes, frame)?)?)?;
        input = bytes.get(offset..).context("JPEG XL plane frame offset is out of bounds")?;
    }
    for _ in 0..4 {
        let mut buffers: Vec<_> = planes.iter_mut().map(|p| {
            // Each output buffer exclusively borrows its own aligned Float32 allocation.
            let raw = unsafe {
                std::slice::from_raw_parts_mut(p.samples.as_mut_ptr().cast::<u8>(), p.samples.len() * 4)
            };
            JxlOutputBuffer::new(raw, h, w * 4)
        }).collect();
        match decoder.process(&mut input, Some(&mut buffers), None)? {
            Event::FrameHeader => {}
            Event::FrameComplete { .. } => return Ok(planes),
            _ => bail!("JPEG XL extra-plane preview did not produce a complete frame"),
        }
    }
    bail!("JPEG XL extra-plane preview exceeded the frame budget")
}

fn extra_seek_target(bytes: &[u8], frame: usize) -> anyhow::Result<VisibleFrameSeekTarget> {
    let mut opts = options(true);
    opts.scan_frames_only = true;
    let mut scan = JxlDecoder::new(opts);
    let mut input = bytes;
    ensure!(scan.process(&mut input, None, None)? == Event::BasicInfo, "Missing JPEG XL header");
    for _ in 0..=(frame + 1) * 2 {
        match scan.process(&mut input, None, None)? {
            Event::FrameHeader => {}
            Event::FrameComplete { has_more_frames } => {
                if let Some(header) = scan.scanned_frames().get(frame) {
                    return Ok(header.seek_target);
                }
                if !has_more_frames { break; }
            }
            Event::Complete => break,
            _ => bail!("Incomplete JPEG XL animation timeline"),
        }
    }
    bail!("Selected JPEG XL plane frame does not exist")
}

fn visualize(
    data: &[f32],
    w: usize,
    h: usize,
    max_side: u32,
    kind: ExtraChannel,
) -> anyhow::Result<Bgra> {
    ensure!(
        data.iter().any(|&v| v.is_finite()),
        "JPEG XL extra plane contains no finite samples"
    );
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    if !matches!(kind, ExtraChannel::Alpha | ExtraChannel::SelectionMask) {
        let finite = data.iter().copied().filter(|x| x.is_finite());
        let range = finite.fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), x| {
            (a.min(x), b.max(x))
        });
        if range.0 < range.1 && (range.0 < 0. || range.1 > 1.) {
            (lo, hi) = range;
        }
    }
    let side = max_side.clamp(1, 2048) as usize;
    let scale = (side as f64 / w.max(h) as f64).min(1.);
    let ow = ((w as f64 * scale).round() as usize).max(1);
    let oh = ((h as f64 * scale).round() as usize).max(1);
    let mut pixels = Vec::with_capacity(ow * oh * 4);
    for y in 0..oh {
        for x in 0..ow {
            let v = data[y * h / oh * w + x * w / ow];
            let normalized = if v.is_finite() {
                ((f64::from(v) - f64::from(lo)) / (f64::from(hi) - f64::from(lo))).clamp(0., 1.)
            } else {
                0.
            };
            let gray = (normalized * 255.).round() as u8;
            pixels.extend_from_slice(&[gray, gray, gray, 255]);
        }
    }
    Ok(Bgra {
        width: ow as u32,
        height: oh as u32,
        data: pixels,
    })
}

/// Copy the exact JXL file, including boxes, ICC, animation, hidden channels
/// and future extensions. An existing destination is never overwritten.
pub fn copy_exact(source: &Path, dest: &Path) -> anyhow::Result<()> {
    let mut source = File::open(source)?;
    let before = source.metadata()?;
    ensure!(before.is_file(), "Expected a JPEG XL file");
    let mut sig = [0; 12];
    let n = source.read(&mut sig)?;
    ensure!(looks_jxl(&sig[..n]), "Source file is not JPEG XL");
    source.rewind()?;
    let mut target = File::options().write(true).create_new(true).open(dest)?;
    let copy = (|| {
        let copied = io::copy(&mut source, &mut target)?;
        let after = source.metadata()?;
        ensure!(
            copied == before.len()
                && before.len() == after.len()
                && before.modified().ok() == after.modified().ok(),
            "The source changed during the exact copy"
        );
        target.flush()?;
        Ok::<(), anyhow::Error>(())
    })();
    if copy.is_err() {
        drop(target);
        let _ = std::fs::remove_file(dest);
    }
    copy
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static ALPHA: &[u8] = include_bytes!("../../tests/data/look/directlook-planes.jxl");

    fn temp_path(name: &str) -> std::path::PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        std::env::temp_dir().join(format!(
            "rf-jxl-{name}-{}-{}.jxl",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn push_box(out: &mut Vec<u8>, ty: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(&((payload.len() + 8) as u32).to_be_bytes());
        out.extend_from_slice(ty);
        out.extend_from_slice(payload);
    }

    #[test]
    fn planar_alpha_matches_the_source_without_replacing_color() {
        let path = temp_path("plane");
        std::fs::write(&path, ALPHA).unwrap();
        let info = inspect(&path).unwrap();
        assert_eq!(info.extras.len(), 1);
        assert!(info.extras[0].label.contains("Alpha") && info.extras[0].preview_supported);
        let img = extra_preview(&path, 0, 2048).unwrap();
        assert_eq!((img.width, img.height), (2, 2));
        assert_eq!(
            img.data,
            [0, 85, 170, 255]
                .into_iter()
                .flat_map(|a| [a, a, a, 255])
                .collect::<Vec<_>>()
        );
        assert!(extra_preview(&path, 1, 2048).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), ALPHA);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn animated_plane_inspection_seeks_to_the_requested_visible_frame() {
        let bytes = include_bytes!("../../tests/data/look/directlook-animated-planes.jxl");
        let path = temp_path("animated-plane");
        std::fs::write(&path, bytes).unwrap();
        let info = inspect(&path).unwrap();
        assert!(info.extras[1].label.contains("Depth"));
        for frame in [2usize, 0, 1, 2] {
            let image = extra_preview_frame(&path, 1, frame, 2048).unwrap();
            assert_eq!((image.width, image.height), (16, 4));
            for (i, pixel) in image.data.chunks_exact(4).enumerate() {
                // Original 8-bit depth from the reference encoder, not the RGB preview.
                let sample = ((i * 1297 + frame * 991 + 3007) % 256) as u8;
                assert_eq!(pixel, &[sample, sample, sample, 255], "frame {frame} pixel {i}");
            }
        }
        assert!(extra_preview_frame(&path, 1, 3, 2048).is_err());
        assert!(extra_preview_frame(&path, 1, 2048, 2048).is_err());
        assert!(extra_preview_frame(&path, 5, 0, 2048).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn planar_depth_is_inspectable_without_an_alpha_channel() {
        // A separately generated lossless 2x2 RGB codestream with a depth plane.
        let bytes = include_bytes!("../../tests/data/look/directlook-depth.jxl");
        let path = temp_path("depth");
        std::fs::write(&path, bytes).unwrap();
        let info = inspect(&path).unwrap();
        assert_eq!(info.extras.len(), 1);
        assert_eq!(info.extras[0].label, "1: Depth");
        let img = extra_preview(&path, 0, 2048).unwrap();
        assert_eq!((img.width, img.height), (2, 2));
        assert_eq!(
            img.data,
            [0, 64, 128, 255]
                .into_iter()
                .flat_map(|v| [v, v, v, 255])
                .collect::<Vec<_>>()
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn named_spot_and_depth_planes_and_compressed_xmp_are_distinct() {
        // Lossless fixture authored with the official libjxl C API:
        // 2x2 RGB, two named planes, and an encoded brob XMP box.
        let path = temp_path("spot");
        let bytes = include_bytes!("../../tests/data/look/directlook-spot.jxl");
        std::fs::write(&path, bytes).unwrap();
        let info = inspect(&path).unwrap();
        assert_eq!(info.extras[0].label, "1: Z Depth (Depth)");
        assert_eq!(info.extras[1].label, "2: Orange Varnish (Spot color)");
        for (k, v) in [
            ("Plane 2 sampling", "8-bit integer, sampling shift 0"),
            (
                "Plane 2 spot ink",
                "RGB 1.000, 0.500, 0.000; solidity 0.750",
            ),
            ("XMP title", "Compressed metadata"),
        ] {
            assert!(
                info.fields
                    .iter()
                    .any(|(key, value)| key == k && value == v),
                "{k}: {:?}",
                info.fields
            );
        }
        for (i, expected) in [[0, 64, 128, 255], [255, 128, 64, 0]]
            .into_iter()
            .enumerate()
        {
            let result = extra_preview(&path, i, 2048).unwrap();
            assert_eq!(
                result.data,
                expected
                    .into_iter()
                    .flat_map(|v| [v, v, v, 255])
                    .collect::<Vec<_>>()
            );
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn container_inventory_and_exact_copy_preserve_all_boxes() {
        let mut source = CONTAINER.to_vec();
        push_box(&mut source, b"ftyp", b"jxl \0\0\0\0jxl ");
        push_box(&mut source, b"jxlc", ALPHA);
        let field = exif::Field {
            tag: exif::Tag::Make,
            ifd_num: exif::In::PRIMARY,
            value: exif::Value::Ascii(vec![b"Test Camera".to_vec()]),
        };
        let mut exif = exif::experimental::Writer::new();
        exif.push_field(&field);
        let mut tiff = io::Cursor::new(Vec::new());
        exif.write(&mut tiff, true).unwrap();
        let mut payload = vec![0, 0, 0, 2, 0, 0]; // offset excludes the initial four bytes
        payload.extend(tiff.into_inner());
        push_box(&mut source, b"Exif", &payload);
        push_box(&mut source, b"xml ", b"<?xpacket begin=''?><xmp/>");
        push_box(&mut source, b"jumb", b"opaque JUMBF fixture");
        push_box(&mut source, b"jhgm", b"opaque gain-map fixture");
        let file = temp_path("source");
        let dest = temp_path("copy");
        std::fs::write(&file, &source).unwrap();
        let info = inspect(&file).unwrap();
        for label in ["EXIF", "XMP", "JUMBF", "HDR gain map", "EXIF Make"] {
            assert!(
                info.fields.iter().any(|(key, _)| key == label),
                "{label}: {:?}",
                info.fields
            );
        }
        assert!(
            info.fields
                .iter()
                .any(|(k, v)| k == "EXIF Make" && v.contains("Test Camera"))
        );
        copy_exact(&file, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), source);
        assert!(copy_exact(&file, &dest).is_err());
        assert!(copy_exact(&file, &file).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), source);
        std::fs::remove_file(file).unwrap();
        std::fs::remove_file(dest).unwrap();
    }
}
