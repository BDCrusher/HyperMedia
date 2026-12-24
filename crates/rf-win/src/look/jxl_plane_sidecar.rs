//! Original stored JPEG XL auxiliary planes. This is deliberately not the
//! display-resolution or normalized Float32 data used by the EXR export.
use super::{RawPlanes, canvas, publish, raw_modular, temporary};
use crate::look::jxl_wide_writer::{self as writer, Canvas, Frame};
use anyhow::{Context, Result, ensure};
use jxl_image::{BitDepth, ExtraChannelInfo, ExtraChannelType};
use jxl_oxide::{FrameHeader, ImageHeader, JxlImage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufReader, BufWriter, Read, Write},
    path::Path,
};

const MAGIC: &[u8; 8] = b"DLJXLP01";
const MAX_HEADER: usize = 64 << 10;
const MAX_SOURCE_FILE: u64 = 128 << 20;
const MAX_SAMPLES: usize = 32_000_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "encoding", rename_all = "snake_case", deny_unknown_fields)]
enum Depth {
    Unsigned { bits: u32 },
    FloatBits { bits: u32, exponent_bits: u32 },
}
impl Depth {
    fn new(value: BitDepth) -> Result<Self> {
        Ok(match value {
            BitDepth::IntegerSample {
                bits_per_sample: bits @ 1..=31,
            } => Self::Unsigned { bits },
            BitDepth::FloatSample {
                bits_per_sample: bits,
                exp_bits: exponent_bits @ 2..=8,
            } if (exponent_bits + 3..=(exponent_bits + 24).min(32)).contains(&bits) => {
                Self::FloatBits {
                    bits,
                    exponent_bits,
                }
            }
            _ => anyhow::bail!("JPEG XL sample depth is not supported for original plane editing"),
        })
    }

    fn accepts(&self, value: u32) -> bool {
        match *self {
            Self::Unsigned { bits } | Self::FloatBits { bits, .. } => {
                bits == 32 || u64::from(value) < (1u64 << bits)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Kind {
    Alpha {
        associated: bool,
    },
    Depth,
    SpotColor {
        ink_rgb_and_solidity_f32_bits: [u32; 4],
    },
    SelectionMask,
    Black,
    Cfa {
        index: u32,
    },
    Thermal,
    Optional,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plane {
    index: usize,
    name: String,
    width: usize,
    height: usize,
    dim_shift: u32,
    depth: Depth,
    kind: Kind,
}
impl Plane {
    fn new(info: &ExtraChannelInfo, index: usize, w: usize, h: usize) -> Result<Self> {
        use ExtraChannelType::*;
        ensure!(
            info.dim_shift <= 3,
            "JPEG XL native data-plane sampling exceeds 8×"
        );
        let step = 1usize << info.dim_shift;
        let kind = match info.ty {
            Alpha { alpha_associated } => Kind::Alpha {
                associated: alpha_associated,
            },
            Depth => Kind::Depth,
            SpotColour {
                red,
                green,
                blue,
                solidity,
            } => Kind::SpotColor {
                ink_rgb_and_solidity_f32_bits: [red, green, blue, solidity].map(f32::to_bits),
            },
            SelectionMask => Kind::SelectionMask,
            Black => Kind::Black,
            Cfa { cfa_channel } => Kind::Cfa { index: cfa_channel },
            Thermal => Kind::Thermal,
            Optional => Kind::Optional,
            NonOptional => anyhow::bail!("Unsupported required JPEG XL extra plane"),
        };
        Ok(Self {
            index,
            name: info.name.to_string(),
            width: w.div_ceil(step),
            height: h.div_ceil(step),
            dim_shift: info.dim_shift,
            depth: self::Depth::new(info.bit_depth)?,
            kind,
        })
    }
    fn samples(&self) -> usize {
        self.width * self.height
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    codestream_sha256: String,
    source_width: usize,
    source_height: usize,
    source_orientation: u32,
    sample_storage: String,
    planes: Vec<Plane>,
}

struct Layout {
    w: usize,
    h: usize,
    colors: usize,
    planes: Vec<Plane>,
}

fn layout(header: &ImageHeader) -> Result<Layout> {
    use jxl_oxide::color::ColourSpace;
    let m = &header.metadata;
    ensure!(
        !m.xyb_encoded
            && m.animation.is_none()
            && m.preview.is_none()
            && (1..=8).contains(&m.orientation)
            && (1..=8).contains(&m.ec_info.len()),
        "Native JPEG XL plane sidecars need an original-profile still with 1–8 extra planes (no embedded preview)"
    );
    Depth::new(m.bit_depth)?;
    let colors = match m.colour_encoding.colour_space() {
        ColourSpace::Grey => 1,
        ColourSpace::Rgb => 3,
        _ => anyhow::bail!("Unsupported original JPEG XL color channel layout"),
    };
    let (w, h) = (header.size.width as usize, header.size.height as usize);
    crate::look::jxl_edit_limits::dimensions(w, h)?;
    let planes = m
        .ec_info
        .iter()
        .enumerate()
        .map(|(i, p)| Plane::new(p, i, w, h))
        .collect::<Result<Vec<_>>>()?;
    let samples = planes.iter().map(Plane::samples).sum::<usize>() + colors * w * h;
    ensure!(
        samples <= MAX_SAMPLES,
        "JPEG XL native plane sample budget exceeded"
    );
    Ok(Layout {
        w,
        h,
        colors,
        planes,
    })
}

fn hint_layout(source: &Path) -> Result<Layout> {
    let mut file = File::open(source)?;
    ensure!(
        file.metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= MAX_SOURCE_FILE),
        "JPEG XL source exceeds the native sidecar input budget"
    );
    let mut head = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_HEADER as u64)
        .read_to_end(&mut head)?;
    let (first, carries_icc) = probe_prefix(&head)?;
    if let Err(ref error) = first
        && carries_icc
        && head.len() == MAX_HEADER
        && error.chain().any(|e| {
            e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::UnexpectedEof)
                || e.downcast_ref::<jxl_bitstream::Error>()
                    .is_some_and(jxl_bitstream::Error::unexpected_eof)
                || e.downcast_ref::<jxl_color::Error>()
                    .is_some_and(jxl_color::Error::unexpected_eof)
        })
    {
        // Only an already validated, ICC-tagged source whose exact metadata
        // parse hit EOF can trigger one larger prefix read. No pixel decode.
        const ICC_PROBE_LIMIT: usize = 4 << 20;
        Read::by_ref(&mut file)
            .take((ICC_PROBE_LIMIT - MAX_HEADER) as u64)
            .read_to_end(&mut head)?;
        return probe_prefix(&head)?.0;
    }
    first
}

fn probe_prefix(prefix: &[u8]) -> Result<(Result<Layout>, bool)> {
    use jxl_bitstream::{Bitstream, ContainerParser, ParseEvent};
    use jxl_oxide_common::Bundle;
    let mut coded = Vec::new();
    let data = if prefix.starts_with(b"\xff\x0a") {
        prefix
    } else {
        for event in ContainerParser::new().feed_bytes(prefix) {
            if let ParseEvent::Codestream(data) = event? {
                coded.extend_from_slice(data);
            }
        }
        &coded
    };
    let image = ImageHeader::parse(&mut Bitstream::new(data), ())?;
    let l = layout(&image)?;
    let carries_icc = image.metadata.colour_encoding.want_icc();
    let exact = || {
        let head = canvas::Header::parse(data)?;
        let bytes = data
            .get(head.first_frame..)
            .context("Missing JPEG XL frame header")?;
        let f = FrameHeader::parse(&mut Bitstream::new(bytes), &head.image)?;
        validate_frame(&f, &l)?;
        Ok(l)
    };
    Ok((exact(), carries_icc))
}

/// Bounded header and frame eligibility hint; does not decode pixel data.
pub fn hint(source: &Path) -> bool {
    hint_layout(source).is_ok()
}

fn invertible(p: &Plane) -> Option<u32> {
    let Depth::Unsigned { bits } = p.depth else {
        return None;
    };
    matches!(
        p.kind,
        Kind::Depth | Kind::SelectionMask | Kind::Alpha { associated: false }
    )
    .then(|| (1u32 << bits) - 1)
}

pub fn can_invert_plane(source: &Path, index: usize) -> bool {
    hint_layout(source).is_ok_and(|l| l.planes.get(index).and_then(invertible).is_some())
}

fn validate_frame(frame: &FrameHeader, l: &Layout) -> Result<()> {
    use jxl_frame::filter::{EdgePreservingFilter, Gabor};
    use jxl_oxide::frame::{Encoding, FrameType};
    ensure!(
        frame.is_last
            && frame.resets_canvas
            && !frame.have_crop
            && frame.x0 == 0
            && frame.y0 == 0
            && (frame.width as usize, frame.height as usize) == (l.w, l.h)
            && frame.encoding == Encoding::Modular
            && frame.frame_type == FrameType::RegularFrame
            && !frame.do_ycbcr
            && frame.upsampling == 1
            && frame.ec_upsampling.iter().all(|&n| n == 1)
            && !frame.flags.use_lf_frame()
            && !frame.flags.noise()
            && !frame.flags.patches()
            && !frame.flags.splines()
            && matches!(frame.restoration_filter.gab, Gabor::Disabled)
            && matches!(frame.restoration_filter.epf, EdgePreservingFilter::Disabled),
        "Native sidecars require one full-canvas original-space Modular frame without render effects"
    );
    Ok(())
}

fn original(source: &Path) -> Result<(Vec<u8>, canvas::Header, Layout)> {
    let m = source.metadata()?;
    ensure!(
        m.is_file() && m.len() <= MAX_SOURCE_FILE,
        "JPEG XL source exceeds the native sidecar input budget"
    );
    let coded = canvas::codestream(source)?;
    ensure!(
        coded.len() as u64 <= MAX_SOURCE_FILE,
        "JPEG XL codestream exceeds the native sidecar input budget"
    );
    let head = canvas::Header::parse(&coded)?;
    let l = layout(&head.image)?;
    Ok((coded, head, l))
}

fn decoded_planes(source: &JxlImage, l: &Layout) -> Result<RawPlanes> {
    ensure!(
        source.num_loaded_frames() == 1 && source.num_loaded_keyframes() == 1,
        "Native JPEG XL plane sidecars require one complete frame"
    );
    let f = source.frame(0).context("Missing JPEG XL source frame")?;
    validate_frame(f.header(), l)?;
    let raw = raw_modular(f, source.pool(), None, false)?;
    ensure!(
        raw.len() == l.colors + l.planes.len()
            && (0..l.colors).all(|i| raw.dimensions(i) == (l.w, l.h))
            && l.planes
                .iter()
                .all(|p| raw.dimensions(l.colors + p.index) == (p.width, p.height)),
        "Decoded JPEG XL plane dimensions do not match source layout"
    );
    Ok(raw)
}

fn is_ext(p: &Path, ext: &str) -> bool {
    p.extension()
        .is_some_and(|actual| actual.eq_ignore_ascii_case(ext))
}

fn digest(source: &[u8]) -> String {
    format!("{:x}", Sha256::digest(source))
}

pub fn export(source: &Path, target: &Path) -> Result<usize> {
    export_inner(source, target, None)
}

pub fn export_plane(source: &Path, index: usize, target: &Path) -> Result<usize> {
    export_inner(source, target, Some(index))
}

fn export_inner(source: &Path, target: &Path, selected: Option<usize>) -> Result<usize> {
    ensure!(
        is_ext(target, "jxlplanes") && target.symlink_metadata().is_err(),
        "Choose a new .jxlplanes destination"
    );
    let (coded, head, l) = original(source)?;
    let image = canvas::decode(&coded)?;
    let channels = decoded_planes(&image, &l)?;
    let planes = if let Some(i) = selected {
        vec![
            l.planes
                .get(i)
                .context("No such JPEG XL data plane")?
                .clone(),
        ]
    } else {
        l.planes.clone()
    };
    let manifest = Manifest {
        codestream_sha256: digest(&coded),
        source_width: l.w,
        source_height: l.h,
        source_orientation: head.image.metadata.orientation,
        sample_storage: "one uint32 little-endian word per original sample (raw float bits for float planes), row-major, in planes order".into(),
        planes,
    };
    let meta = serde_json::to_vec_pretty(&manifest)?;
    ensure!(meta.len() <= MAX_HEADER, "JPEG XL plane manifest too large");
    let (temp, file) = temporary(target)?;
    let mut out = BufWriter::with_capacity(128 << 10, file);
    out.write_all(MAGIC)?;
    out.write_all(&(meta.len() as u32).to_le_bytes())?;
    out.write_all(&meta)?;
    let mut row = Vec::new();
    for p in &manifest.planes {
        row.try_reserve_exact(p.width * 4)?;
        for y in 0..p.height {
            row.clear();
            for x in 0..p.width {
                let w = channels.sample(l.colors + p.index, x, y) as u32;
                ensure!(
                    p.depth.accepts(w),
                    "JPEG XL plane sample exceeds its declared representation"
                );
                row.extend_from_slice(&w.to_le_bytes());
            }
            out.write_all(&row)?;
        }
    }
    out.flush()?;
    out.get_ref().sync_all()?;
    drop(out);
    publish(&temp.0, target)?;
    Ok(manifest.planes.len())
}

fn read_words(file: &mut impl Read, p: &Plane) -> Result<Vec<u32>> {
    let mut words = Vec::new();
    words.try_reserve_exact(p.samples())?;
    let mut row = vec![0u8; p.width * 4];
    for _ in 0..p.height {
        file.read_exact(&mut row)
            .context("Truncated JPEG XL native plane samples")?;
        for word in row.chunks_exact(4) {
            let value = u32::from_le_bytes(word.try_into().unwrap());
            ensure!(
                p.depth.accepts(value),
                "Edited sample exceeds native JPEG XL plane width"
            );
            words.push(value);
        }
    }
    Ok(words)
}

fn read_edits(
    path: &Path,
    coded: &[u8],
    orientation: u32,
    l: &Layout,
) -> Result<BTreeMap<usize, Vec<u32>>> {
    ensure!(is_ext(path, "jxlplanes"), "Choose a .jxlplanes file");
    let file = File::open(path)?;
    let md = file.metadata()?;
    ensure!(
        md.is_file() && (12..=12 + MAX_HEADER as u64 + 4 * MAX_SAMPLES as u64).contains(&md.len()),
        "Invalid or oversized JPEG XL plane sidecar"
    );
    let mut input = BufReader::with_capacity(128 << 10, file);
    let mut prefix = [0u8; 12];
    input.read_exact(&mut prefix)?;
    ensure!(
        &prefix[..8] == MAGIC,
        "Unrecognized JPEG XL plane sidecar format"
    );
    let n = u32::from_le_bytes(prefix[8..].try_into().unwrap()) as usize;
    ensure!(
        (2..=MAX_HEADER).contains(&n),
        "Invalid JPEG XL plane sidecar manifest length"
    );
    let mut json = vec![0; n];
    input.read_exact(&mut json)?;
    let m: Manifest =
        serde_json::from_slice(&json).context("Invalid JPEG XL plane sidecar manifest")?;
    ensure!(
        m.codestream_sha256 == digest(coded)
            && (m.source_width, m.source_height, m.source_orientation) == (l.w, l.h, orientation),
        "This JPEG XL plane sidecar was made for a different original image"
    );
    ensure!(
        (1..=l.planes.len()).contains(&m.planes.len()),
        "Unexpected JPEG XL sidecar plane count"
    );
    let mut previous = None;
    for p in &m.planes {
        ensure!(
            l.planes.get(p.index) == Some(p) && previous.is_none_or(|i| i < p.index),
            "JPEG XL plane identity, sampling, depth or order does not match the original"
        );
        previous = Some(p.index);
    }
    let expected = 12 + n + 4 * m.planes.iter().map(Plane::samples).sum::<usize>();
    ensure!(
        expected as u64 == md.len(),
        "Unexpected JPEG XL native plane payload size"
    );
    let mut edited = BTreeMap::new();
    for p in &m.planes {
        edited.insert(p.index, read_words(&mut input, p)?);
    }
    ensure!(
        input.read(&mut [0])? == 0,
        "Unexpected extra data after JPEG XL native planes"
    );
    Ok(edited)
}

/// Re-encode a JPEG XL copy with replacement extra planes. Color and untouched
/// planes retain original sample codes. Coded effects and stale unrelated container
/// metadata are not carried into this reconstructed copy.
pub fn apply(source: &Path, sidecar: &Path, target: &Path) -> Result<usize> {
    ensure!(
        is_ext(target, "jxl") && target.symlink_metadata().is_err(),
        "Choose a new JPEG XL destination"
    );
    let (coded, head, l) = original(source)?;
    let m = &head.image.metadata;
    let edited = read_edits(sidecar, &coded, m.orientation, &l)?;
    let count = edited.len();
    rebuild(coded, head, l, source, target, Edit::Replace(edited))?;
    Ok(count)
}

/// Invert integer samples exactly (max - value) without touching RGB or
/// another channel. Associated alpha and floating-point data are not inverted.
pub fn invert_plane(source: &Path, index: usize, target: &Path) -> Result<()> {
    ensure!(
        is_ext(target, "jxl") && target.symlink_metadata().is_err(),
        "Choose a new JPEG XL destination"
    );
    let (coded, head, l) = original(source)?;
    let max =
        l.planes.get(index).and_then(invertible).context(
            "Invert is available only for unsigned depth, selection mask or straight alpha",
        )?;
    rebuild(coded, head, l, source, target, Edit::Invert { index, max })
}

enum Edit {
    Replace(BTreeMap<usize, Vec<u32>>),
    Invert { index: usize, max: u32 },
}

fn rebuild(
    coded: Vec<u8>,
    head: canvas::Header,
    l: Layout,
    source_path: &Path,
    target: &Path,
    edit: Edit,
) -> Result<()> {
    let m = &head.image.metadata;
    let image = canvas::decode(&coded)?;
    let channels = decoded_planes(&image, &l)?;
    if let Edit::Invert { index, max } = &edit {
        let plane = &l.planes[*index];
        ensure!(
            (0..plane.height).all(|y| (0..plane.width).all(|x| channels.sample(
                l.colors + index,
                x,
                y
            ) as u32
                <= *max)),
            "Original samples exceed the declared unsigned plane depth"
        );
    }
    let f = image
        .frame_header(0)
        .context("Missing original JPEG XL frame")?;
    let out = Canvas {
        w: l.w,
        h: l.h,
        gray: l.colors == 1,
        depth: m.bit_depth,
        orientation: m.orientation as u16,
        profile: None,
        extras: &m.ec_info,
        animation: None,
    };
    // Keep both original color/ICC and channel metadata bit-for-bit as
    // authored; the pixel header below just describes the new Modular frame.
    let mut bytes = head.replace_with_axes(&coded, l.w, l.h, m.orientation, false)?;
    writer::append_frame(
        &mut bytes,
        &out,
        Frame {
            name: &f.name,
            last: true,
            ..Default::default()
        },
        |c, x, y| {
            let Some(slot) = c.checked_sub(l.colors) else {
                return channels.sample(c, x, y);
            };
            match &edit {
                Edit::Replace(edited) => edited.get(&slot).map_or_else(
                    || channels.sample(c, x, y),
                    |p| p[y * l.planes[slot].width + x] as i32,
                ),
                Edit::Invert { index, max } if *index == slot => {
                    (max - channels.sample(c, x, y) as u32) as i32
                }
                Edit::Invert { .. } => channels.sample(c, x, y),
            }
        },
    )?;
    drop(channels);
    let check = canvas::decode(&bytes)?;
    let new = layout(check.image_header())?;
    ensure!(
        check.num_loaded_frames() == 1
            && check.num_loaded_keyframes() == 1
            && (l.w, l.h, l.colors, &l.planes) == (new.w, new.h, new.colors, &new.planes)
            && check.image_header().metadata.orientation == m.orientation
            && check.original_icc() == image.original_icc(),
        "Reconstructed JPEG XL does not match the original native plane layout"
    );
    let (temp, mut f) = temporary(target)?;
    crate::look::jxl_edited_metadata::rewrite(source_path, std::io::Cursor::new(&bytes), &mut f)?;
    f.sync_all()?;
    drop(f);
    publish(&temp.0, target)?;
    Ok(())
}

/// A display-only view of the original sampled grid. Exact export keeps the
/// encoded bits independently, including NaNs, subnormals and signed zero.
pub(in crate::look) struct NativePreview {
    pub samples: Vec<f32>,
    pub width: usize,
    pub height: usize,
    pub kind: ExtraChannelType,
}

pub(in crate::look) fn native_preview(source: &Path, index: usize) -> Result<NativePreview> {
    let (coded, head, l) = original(source)?;
    let p = l
        .planes
        .get(index)
        .context("No such original JPEG XL data plane")?;
    let image = canvas::decode(&coded)?;
    let planes = decoded_planes(&image, &l)?;
    let orientation = head.image.metadata.orientation;
    let (width, height) = if orientation >= 5 {
        (p.height, p.width)
    } else {
        (p.width, p.height)
    };
    let mut samples = Vec::new();
    samples.try_reserve_exact(p.samples())?;
    for y in 0..height {
        for x in 0..width {
            let (sx, sy) = super::source_pixel(orientation, x, y, p.width, p.height);
            let bits = planes.sample(l.colors + index, sx, sy) as u32;
            ensure!(
                p.depth.accepts(bits),
                "Original sample exceeds its declared native depth"
            );
            samples.push(match p.depth {
                Depth::Unsigned { bits: width } => {
                    (f64::from(bits) / f64::from((1u32 << width) - 1)) as f32
                }
                Depth::FloatBits {
                    bits: width,
                    exponent_bits,
                } => float_sample(bits, width, exponent_bits),
            });
        }
    }
    let kind = head.image.metadata.ec_info[index].ty;
    Ok(NativePreview {
        samples,
        width,
        height,
        kind,
    })
}

fn float_sample(word: u32, bits: u32, exp_width: u32) -> f32 {
    if (bits, exp_width) == (32, 8) {
        return f32::from_bits(word);
    }
    let fraction_width = bits - exp_width - 1;
    let mask = (1u32 << exp_width) - 1;
    let exponent = (word >> fraction_width) & mask;
    let fraction = word & ((1u32 << fraction_width) - 1);
    let ratio = f64::from(fraction) / f64::from(1u32 << fraction_width);
    let bias = (1i32 << (exp_width - 1)) - 1;
    let value = match exponent {
        n if n == mask => {
            if fraction == 0 {
                f64::INFINITY
            } else {
                f64::NAN
            }
        }
        0 => ratio * 2f64.powi(1 - bias),
        n => (1.0 + ratio) * 2f64.powi(n as i32 - bias),
    };
    let signed = if word & (1u32 << (bits - 1)) == 0 {
        value
    } else {
        -value
    };
    signed as f32
}
