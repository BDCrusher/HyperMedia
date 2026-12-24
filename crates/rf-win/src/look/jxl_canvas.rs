//! Lossless JPEG XL header edits. The viewport route does not remove hidden pixels.
use super::{MAX_ICC, crop_plan, publish, source_pixel, temporary};
use crate::look::jxl_edit_limits as limits;
use crate::look::{jxl_animation_export, jxl_wide_writer::Bits};
use anyhow::{Context, Result, ensure};
use jxl_bitstream::{Bitstream, ContainerParser, ParseEvent, U};
use jxl_oxide::{
    AllocTracker, FrameHeader, ImageHeader, JxlImage,
    frame::{BlendMode, Encoding, FrameFlags, FrameType, Passes},
};
use jxl_oxide_common::Bundle;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

const GEOMETRY: [(u32, u32); 4] = [(0, 8), (256, 11), (2304, 14), (18688, 30)];

pub(in crate::look) struct Header {
    pub image: ImageHeader,
    start_meta: usize,
    end_meta: usize,
    orientation_bit: Option<usize>,
    pub first_frame: usize,
}

const SIGNATURE: &[u8] = b"\0\0\0\x0cJXL \r\n\x87\x0a";
const FTYP: &[u8] = b"\0\0\0\x14ftypjxl \0\0\0\0jxl ";

// Viewport rewrites never allocate a raster, so large canvases do not
// consume the pixel budget used by the exact-sample re-encoder.
fn viewport_dimensions(w: usize, h: usize) -> Result<()> {
    ensure!(
        (1..=16_384).contains(&w)
            && (1..=16_384).contains(&h)
            && w.checked_mul(h).is_some_and(|n| n <= 64 << 20),
        "JPEG XL viewport is limited to 16,384 pixels per side and 64 Mi pixels"
    );
    Ok(())
}

fn read_source(source: &Path) -> Result<Vec<u8>> {
    let file = File::open(source)?;
    ensure!(
        file.metadata()?.len() <= limits::MAX_INPUT,
        "JPEG XL exceeds the edit byte limit"
    );
    let mut input = Vec::new();
    file.take(limits::MAX_INPUT + 1).read_to_end(&mut input)?;
    ensure!(
        input.len() <= limits::MAX_INPUT as usize,
        "JPEG XL exceeds the edit byte limit"
    );
    Ok(input)
}

pub(in crate::look) fn codestream(source: &Path) -> Result<Vec<u8>> {
    let data = extract_codestream(read_source(source)?)?;
    let header = Header::parse(&data)?;
    Ok(without_preview(&data, &header)?.unwrap_or(data))
}

fn extract_codestream(input: Vec<u8>) -> Result<Vec<u8>> {
    if input.starts_with(b"\xff\x0a") {
        return Ok(input);
    }
    ensure!(input.starts_with(SIGNATURE), "Not JPEG XL");
    let mut out = Vec::new();
    let mut parser = ContainerParser::new();
    for item in parser.feed_bytes(&input) {
        if let ParseEvent::Codestream(part) = item? {
            reserve_coded(&mut out, part.len())?;
            out.extend_from_slice(part);
        }
    }
    ensure!(out.starts_with(b"\xff\x0a"), "Missing JPEG XL codestream");
    ensure!(
        parser.previous_consumed_bytes() == input.len(),
        "Truncated JPEG XL container"
    );
    Ok(out)
}

fn reserve_coded(buf: &mut Vec<u8>, extra: usize) -> Result<()> {
    let needed = buf
        .len()
        .checked_add(extra)
        .context("JPEG XL byte count overflow")?;
    ensure!(
        needed <= limits::MAX_OUTPUT,
        "JPEG XL edit exceeds the byte budget"
    );
    if needed > buf.capacity() {
        let capacity = needed
            .max(buf.capacity().saturating_mul(2))
            .min(limits::MAX_OUTPUT);
        buf.try_reserve_exact(capacity - buf.len())?;
    }
    Ok(())
}

fn emit_box(file: &mut File, kind: &[u8; 4], data: &[u8]) -> Result<()> {
    file.write_all(&u32::try_from(data.len() + 8)?.to_be_bytes())?;
    file.write_all(kind)?;
    file.write_all(data)?;
    Ok(())
}

impl Header {
    pub(in crate::look) fn parse(data: &[u8]) -> Result<Self> {
        let repaired = preview_compat_prefix(data)?;
        let parse_data = repaired.as_ref().map_or(data, |fix| fix.bytes.as_slice());
        let mut bits = Bitstream::new(parse_data);
        let mut image = ImageHeader::parse(&mut bits, ())?;
        repair_preview_width(&mut image, repaired.as_ref());
        if image.metadata.colour_encoding.want_icc() {
            // Check both sizes before jxl-oxide expands the profile. The
            // encoded stream starts with the decompressed size as a varint.
            let at = bits.num_read_bits();
            ensure!(
                bits.read_u64()? <= MAX_ICC as u64,
                "Encoded JPEG XL ICC is too large"
            );
            bits = Bitstream::new(parse_data);
            bits.skip_bits(at)?;
            let encoded = jxl_color::icc::read_icc(&mut bits)?;
            let mut size = 0u64;
            let mut done = false;
            for (i, v) in encoded.into_iter().take(6).enumerate() {
                size |= u64::from(v & 127) << (i * 7);
                if v < 128 {
                    done = true;
                    break;
                }
            }
            ensure!(
                done && (128..=MAX_ICC as u64).contains(&size),
                "Decoded JPEG XL ICC is too large or invalid"
            );
        }
        // Offsets and alignment describe the untouched source stream,
        // not our temporary compatibility prefix.
        let end_meta = bits.num_read_bits() - repaired.as_ref().map_or(0, |fix| fix.dummy_bits);
        let mut boundary = Bitstream::new(data);
        boundary.skip_bits(end_meta)?;
        boundary.zero_pad_to_byte()?;
        let first_frame = boundary.num_read_bits() / 8;
        let mut cursor = Bitstream::new(data);
        cursor.skip_bits(16)?;
        jxl_image::SizeHeader::parse(&mut cursor, ())?;
        let start_meta = cursor.num_read_bits();
        let orientation_bit =
            (!cursor.read_bool()? && cursor.read_bool()?).then(|| cursor.num_read_bits());
        Ok(Self {
            image,
            start_meta,
            end_meta,
            orientation_bit,
            first_frame,
        })
    }

    pub(in crate::look) fn replace_with_axes(
        &self,
        data: &[u8],
        w: usize,
        h: usize,
        orientation: u32,
        swap_intrinsic_axes: bool,
    ) -> Result<Vec<u8>> {
        limits::dimensions(w, h)?;
        self.replace_header(data, w, h, orientation, swap_intrinsic_axes)
    }

    fn replace_header(
        &self,
        data: &[u8],
        w: usize,
        h: usize,
        orientation: u32,
        swap_intrinsic_axes: bool,
    ) -> Result<Vec<u8>> {
        let mut out = Bits::default();
        out.put(0x0aff, 16);
        write_size(&mut out, w, h);
        if let Some(at) = self.orientation_bit {
            copy_bits(&mut out, data, self.start_meta, at)?;
            out.put(orientation - 1, 3);
            let mut old = Bitstream::new(data);
            old.skip_bits(at + 3)?;
            if old.read_bool()? {
                let intrinsic = jxl_image::SizeHeader::parse(&mut old, ())?;
                let (iw, ih) = if swap_intrinsic_axes {
                    (
                        proportional_intrinsic(intrinsic.height, self.image.size.height, w),
                        proportional_intrinsic(intrinsic.width, self.image.size.width, h),
                    )
                } else {
                    (
                        proportional_intrinsic(intrinsic.width, self.image.size.width, w),
                        proportional_intrinsic(intrinsic.height, self.image.size.height, h),
                    )
                };
                ensure!(
                    iw <= 1 << 30 && ih <= 1 << 30,
                    "JPEG XL intrinsic size is out of range"
                );
                out.put(1, 1);
                write_size(&mut out, iw, ih);
            } else {
                out.put(0, 1);
            }
            if old.read_bool()? {
                read_preview_size(&mut old)?;
            }
            // A preview is a distinct coded frame for the old canvas.
            out.put(0, 1);
            copy_bits(&mut out, data, old.num_read_bits(), self.end_meta)?;
        } else if orientation == 1 {
            copy_bits(&mut out, data, self.start_meta, self.end_meta)?;
        } else {
            // An original file need not have an orientation field. Expand the
            // compact metadata form, retaining its color, depth and ICC bits.
            let mut old = Bitstream::new(data);
            old.skip_bits(self.start_meta)?;
            let all_default = old.read_bool()?;
            out.put(0, 1);
            out.put(1, 1);
            out.put(orientation - 1, 3);
            out.put(0, 3); // no intrinsic size, preview or animation
            if all_default {
                out.put(0, 1); // integer
                out.put(0, 2); // 8 bits
                out.put(1, 1); // 16-bit Modular buffers
                out.put(0, 2); // no extra planes
                out.put(1, 1); // XYB
                out.put(1, 1); // default color encoding
                out.put(1, 1); // default tone mapping
                out.put(0, 2); // no image metadata extensions
                copy_bits(&mut out, data, old.num_read_bits(), self.end_meta)?;
            } else {
                ensure!(
                    !old.read_bool()?,
                    "JPEG XL orientation field does not match header"
                );
                let from = old.num_read_bits();
                jxl_image::BitDepth::parse(&mut old, ())?;
                old.read_bool()?;
                let extras = old.read_u32(0, 1, 2 + U(4), 1 + U(12))?;
                for _ in 0..extras {
                    jxl_image::ExtraChannelInfo::parse(&mut old, ())?;
                }
                old.read_bool()?;
                jxl_oxide::color::ColourEncoding::parse(&mut old, ())?;
                let after_colour = old.num_read_bits();
                copy_bits(&mut out, data, from, after_colour)?;
                out.put(1, 1); // default tone mapping
                copy_bits(&mut out, data, after_colour, self.end_meta)?;
            }
        }
        out.align();
        Ok(out.bytes)
    }
}

// JPEG XL only writes the explicit preview width when ratio == 0.
fn read_preview_size(bits: &mut Bitstream<'_>) -> Result<(usize, u32)> {
    let div8 = bits.read_bool()?;
    let size = |r: &mut Bitstream<'_>| {
        if div8 {
            r.read_u32(16, 32, 1 + U(5), 33 + U(9))
        } else {
            r.read_u32(1 + U(6), 65 + U(8), 321 + U(10), 1345 + U(12))
        }
    };
    let height = size(bits)? * if div8 { 8 } else { 1 };
    let ratio = bits.read_bits(3)? as usize;
    if ratio == 0 {
        size(bits)?;
        return Ok((0, 0));
    }
    let (num, den) = [(1, 1), (12, 10), (4, 3), (3, 2), (16, 9), (5, 4), (2, 1)][ratio - 1];
    Ok((if div8 { 2 } else { 8 }, height * num / den))
}

struct PreviewCompat {
    bytes: Vec<u8>,
    dummy_bits: usize,
    actual_width: u32,
}

fn preview_compat_prefix(data: &[u8]) -> Result<Option<PreviewCompat>> {
    let mut bits = Bitstream::new(data);
    bits.skip_bits(16)?;
    jxl_image::SizeHeader::parse(&mut bits, ())?;
    if bits.read_bool()? || !bits.read_bool()? {
        return Ok(None);
    }
    bits.skip_bits(3)?;
    if bits.read_bool()? {
        jxl_image::SizeHeader::parse(&mut bits, ())?;
    }
    if !bits.read_bool()? {
        return Ok(None);
    }
    let (dummy_bits, actual_width) = read_preview_size(&mut bits)?;
    if dummy_bits == 0 {
        return Ok(None);
    }
    // jxl-image 0.13 reads a spare width code even if the ratio encoded
    // the width. Supply it to that parser only, not the physical stream.
    let end = bits.num_read_bits();
    let mut out = Bits::default();
    copy_bits(&mut out, data, 0, end)?;
    out.put(0, dummy_bits as u32);
    copy_bits(&mut out, data, end, data.len().min(16 << 20) * 8)?;
    out.align();
    Ok(Some(PreviewCompat {
        bytes: out.bytes,
        dummy_bits,
        actual_width,
    }))
}

fn repair_preview_width(image: &mut ImageHeader, fix: Option<&PreviewCompat>) {
    if let (Some(preview), Some(fix)) = (&mut image.metadata.preview, fix) {
        preview.width = fix.actual_width;
    }
}

pub(in crate::look) fn image_header(data: &[u8]) -> Result<ImageHeader> {
    let repaired = preview_compat_prefix(data)?;
    let mut header = ImageHeader::parse(
        &mut Bitstream::new(repaired.as_ref().map_or(data, |fix| fix.bytes.as_slice())),
        (),
    )?;
    repair_preview_width(&mut header, repaired.as_ref());
    Ok(header)
}

fn write_size(out: &mut Bits, w: usize, h: usize) {
    out.put(0, 1);
    let dimension = |out: &mut Bits, n| {
        if n <= 262_144 {
            out.size(n);
        } else {
            out.put(3, 2);
            out.put(n as u32 - 1, 30);
        }
    };
    dimension(out, h);
    out.put(0, 3);
    dimension(out, w);
}

fn proportional_intrinsic(size: u32, old: u32, new: usize) -> usize {
    ((u64::from(size) * new as u64 + u64::from(old) / 2) / u64::from(old)).max(1) as usize
}

fn copy_bits(out: &mut Bits, data: &[u8], start: usize, end: usize) -> Result<()> {
    ensure!(
        start <= end && end <= data.len() * 8,
        "Invalid JPEG XL bit range"
    );
    // Frame and metadata headers are small; group payloads use byte copies.
    let mut bits = Bitstream::new(data);
    bits.skip_bits(start)?;
    let mut left = end - start;
    while left != 0 {
        let n = left.min(16) as u32;
        out.put(bits.read_bits(n as usize)?, n);
        left -= n as usize;
    }
    Ok(())
}

fn without_preview(data: &[u8], header: &Header) -> Result<Option<Vec<u8>>> {
    let Some(preview) = &header.image.metadata.preview else {
        return Ok(None);
    };
    // The preview has its own canvas. Using the full image dimensions
    // to parse its group table works only when both fit the same grid.
    let mut preview_header = image_header(data)?;
    preview_header.size.width = preview.width;
    preview_header.size.height = preview.height;
    let mut reader = Bitstream::new(
        data.get(header.first_frame..)
            .context("Missing JPEG XL preview")?,
    );
    let tracker = AllocTracker::with_limit(limits::DECODE_HEAP);
    let frame = jxl_frame::Frame::parse(
        &mut reader,
        jxl_frame::FrameContext {
            image_header: std::sync::Arc::new(preview_header),
            tracker: Some(&tracker),
            pool: jxl_oxide::JxlThreadPool::none(),
        },
    )?;
    let f = frame.header();
    ensure!(
        f.frame_type == FrameType::RegularFrame
            && !f.have_crop
            && f.blending_info.mode == BlendMode::Replace
            && f.ec_blending_info
                .iter()
                .all(|blend| blend.mode == BlendMode::Replace),
        "Invalid JPEG XL embedded preview frame"
    );
    let end = header
        .first_frame
        .checked_add(reader.num_read_bits() / 8)
        .and_then(|at| at.checked_add(frame.toc().total_byte_size()))
        .context("JPEG XL preview frame size overflow")?;
    let rest = data
        .get(end..)
        .filter(|s| !s.is_empty())
        .context("Truncated JPEG XL scene")?;
    let w = header.image.size.width as usize;
    let h = header.image.size.height as usize;
    viewport_dimensions(w, h)?;
    let mut output = header.replace_header(data, w, h, header.image.metadata.orientation, false)?;
    output.try_reserve_exact(rest.len())?;
    output.extend_from_slice(rest);
    Ok(Some(output))
}

/// Build a genuine JPEG XL preview frame while keeping the primary frame
/// bytes unchanged. Only attempt this for verified 8-bit native sRGB
/// stills: the preview and the main frame share an image/color header.
pub(in crate::look) fn author_preview(data: &[u8]) -> Result<Vec<u8>> {
    use crate::look::jxl_wide_writer::{Canvas, Frame, append_frame, colour, header};
    let h = Header::parse(data)?;
    let m = &h.image.metadata;
    use jxl_image::color::{ColourEncoding, ColourSpace, Primaries, TransferFunction, WhitePoint};
    let compatible = matches!(&m.colour_encoding, ColourEncoding::Enum(p)
        if p.colour_space == ColourSpace::Rgb && p.white_point == WhitePoint::D65
        && p.primaries == Primaries::Srgb && p.tf == TransferFunction::Srgb);
    let (w, height) = (h.image.size.width, h.image.size.height);
    ensure!(
        compatible
            && !m.xyb_encoded
            && m.orientation == 1
            && m.animation.is_none()
            && m.preview.is_none()
            && m.ec_info.is_empty()
            && matches!(
                m.bit_depth,
                jxl_image::BitDepth::IntegerSample { bits_per_sample: 8 }
            )
            && data.len() <= 24 << 20
            && u64::from(w) * u64::from(height) <= 4_194_304,
        "Authored preview generation currently needs an upright, native sRGB 8-bit RGB JPEG XL still without extra planes"
    );
    let im = decode(data)?;
    ensure!(
        im.num_loaded_frames() == 1,
        "Authored preview generation requires one frame"
    );
    let pixels = im
        .render_frame(0)
        .map_err(anyhow::Error::from_boxed)?
        .image_all_channels();
    ensure!(
        pixels.buf().len() == w as usize * height as usize * 3,
        "Unexpected authored preview samples"
    );
    let image = image::RgbImage::from_raw(
        w,
        height,
        pixels
            .buf()
            .iter()
            .map(|&s| (s.mul_add(255.0, 0.5).floor()).clamp(0.0, 255.0) as u8)
            .collect(),
    )
    .context("Build authored preview pixels")?;
    let resized = if w.max(height) > 64 {
        image::DynamicImage::ImageRgb8(image)
            .thumbnail(64, 64)
            .into_rgb8()
    } else {
        image
    };
    let (pw, ph) = resized.dimensions();
    let canvas = Canvas {
        w: pw as usize,
        h: ph as usize,
        depth: m.bit_depth,
        gray: false,
        orientation: 1,
        profile: colour(&m.colour_encoding),
        extras: &[],
        animation: None,
    };
    let mut miniature = header(&canvas)?;
    let frame_start = miniature.len();
    append_frame(
        &mut miniature,
        &canvas,
        Frame {
            last: true,
            ..Default::default()
        },
        |channel, x, y| i32::from(resized.get_pixel(x as u32, y as u32)[channel]),
    )?;

    let mut old = Bitstream::new(data);
    let mut out = Bits::default();
    copy_bits(&mut out, data, 0, h.start_meta)?;
    old.skip_bits(h.start_meta)?;
    ensure!(!old.read_bool()?, "Incompatible compact JPEG XL header");
    let extra = old.read_bool()?;
    out.put(0, 1); // not all-default metadata
    out.put(1, 1); // expand the extra fields to set has_preview
    if extra {
        let start = old.num_read_bits();
        old.skip_bits(3)?;
        if old.read_bool()? {
            jxl_image::SizeHeader::parse(&mut old, ())?;
        }
        copy_bits(&mut out, data, start, old.num_read_bits())?;
        ensure!(!old.read_bool()?, "Existing authored preview");
    } else {
        out.put(0, 3); // identity orientation
        out.put(0, 1); // no intrinsic size
    }
    out.put(1, 1);
    out.put(0, 1); // explicit height in pixels
    out.put(0, 2);
    out.put(ph - 1, 6);
    out.put(0, 3); // explicit width in pixels
    out.put(0, 2);
    out.put(pw - 1, 6);
    if extra {
        copy_bits(&mut out, data, old.num_read_bits(), h.end_meta)?;
    } else {
        out.put(0, 1); // not animated
        let start = old.num_read_bits();
        jxl_image::BitDepth::parse(&mut old, ())?;
        old.skip_bits(1)?;
        ensure!(
            old.read_u32(0, 1, 2 + U(4), 1 + U(12))? == 0,
            "Unsupported authored preview extras"
        );
        old.skip_bits(1)?;
        jxl_oxide::color::ColourEncoding::parse(&mut old, ())?;
        copy_bits(&mut out, data, start, old.num_read_bits())?;
        out.put(1, 1); // default tone mapping
        copy_bits(&mut out, data, old.num_read_bits(), h.end_meta)?;
    }
    out.align();
    out.bytes.extend_from_slice(&miniature[frame_start..]);
    out.bytes.extend_from_slice(&data[h.first_frame..]);

    // Re-read the actual authored frame header and verify the original coded
    // bytes survive stripping it; this catches geometry/packing mistakes.
    let authored = Header::parse(&out.bytes)?;
    let declared = authored
        .image
        .metadata
        .preview
        .as_ref()
        .context("Generated preview is missing")?;
    ensure!(
        (declared.width, declared.height) == (pw, ph),
        "Generated preview geometry mismatch"
    );
    let removed = without_preview(&out.bytes, &authored)?
        .context("Generated preview could not be removed")?;
    let check = Header::parse(&removed)?;
    ensure!(
        removed[check.first_frame..] == data[h.first_frame..],
        "Generated preview altered primary frame bytes"
    );
    Ok(out.bytes)
}

pub fn save_authored_preview(source: &Path, target: &Path) -> Result<()> {
    ensure!(
        std::fs::metadata(source)?.len() <= 24 << 20,
        "Authored preview input is too large"
    );
    let data = codestream(source)?;
    let output = author_preview(&data)?;
    let (temp, mut file) = temporary(target)?;
    crate::look::jxl_edited_metadata::rewrite_orientation(
        source,
        std::io::Cursor::new(output),
        &mut file,
    )?;
    file.sync_all()?;
    drop(file);
    publish(&temp.0, target)?;
    Ok(())
}

pub(super) fn decode(data: &[u8]) -> Result<JxlImage> {
    decode_with_buffer_width(data, true)
}

pub(super) fn decode_with_buffer_width(data: &[u8], force_wide: bool) -> Result<JxlImage> {
    let stripped = if data.starts_with(b"\xff\x0a") {
        without_preview(data, &Header::parse(data)?)?
    } else {
        None
    };
    decode_normal_with_width(stripped.as_deref().unwrap_or(data), force_wide)
}

fn decode_normal_with_width(data: &[u8], force_wide: bool) -> Result<JxlImage> {
    let image = JxlImage::builder()
        .alloc_tracker(AllocTracker::with_limit(limits::DECODE_HEAP))
        .force_wide_buffers(force_wide)
        .read(data)
        .map_err(anyhow::Error::from_boxed)?;
    ensure!(
        image.is_loading_done() && (1..=limits::MAX_FRAMES).contains(&image.num_loaded_frames()),
        "Incomplete or oversized JPEG XL frame sequence"
    );
    Ok(image)
}

fn skip_blending(bits: &mut Bitstream<'_>, f: &FrameHeader, has_extra: bool) -> Result<()> {
    if f.frame_type.is_normal_frame() {
        for blend in std::iter::once(&f.blending_info).chain(&f.ec_blending_info) {
            bits.read_u32(0, 1, 2, 3 + U(2))?;
            if has_extra && blend.mode.use_alpha() {
                bits.read_u32(0, 1, 2, 3 + U(3))?;
            }
            if (has_extra && blend.mode.use_alpha()) || blend.mode == BlendMode::Mul {
                bits.read_bool()?;
            }
            if !f.resets_canvas {
                bits.read_bits(2)?;
            }
        }
    }
    Ok(())
}

fn emit_blending(
    out: &mut Bits,
    f: &FrameHeader,
    has_extra: bool,
    full_replace: bool,
) -> Result<()> {
    for blend in std::iter::once(&f.blending_info).chain(&f.ec_blending_info) {
        let mode = blend.mode;
        out.u32_code(mode as u32, [(0, 0), (1, 0), (2, 0), (3, 2)])?;
        if has_extra && mode.use_alpha() {
            out.u32_code(blend.alpha_channel, [(0, 0), (1, 0), (2, 0), (3, 3)])?;
        }
        if (has_extra && mode.use_alpha()) || mode == BlendMode::Mul {
            out.put(u32::from(blend.clamp), 1);
        }
        if !full_replace {
            out.put(blend.source, 2);
        }
    }
    Ok(())
}

fn emit_offset(out: &mut Bits, x: i64) -> Result<()> {
    let x = i32::try_from(x)?;
    out.u32_code(((x as u32) << 1) ^ ((x >> 31) as u32), GEOMETRY)
}

fn rewrite_frame<'a>(
    bytes: &'a [u8],
    source: &ImageHeader,
    f: &FrameHeader,
    crop: [usize; 4],
    full_output: &ImageHeader,
) -> Result<(Vec<u8>, &'a [u8])> {
    let mut full_reader = Bitstream::new(bytes);
    let _ = FrameHeader::parse(&mut full_reader, source)?;
    let header_end = full_reader.num_read_bits();
    let mut reader = Bitstream::new(bytes);
    let mut out = Bits::default();
    let default = reader.read_bool()?;
    if f.frame_type == FrameType::LfFrame {
        // Shared low-frequency frames have implicit dimensions: unlike
        // regular frames they cannot encode an explicit old canvas size.
        let mut after = Bitstream::new(bytes);
        let new = FrameHeader::parse(&mut after, full_output)?;
        let same_grid = |up| {
            f.sample_width(up) == new.sample_width(up)
                && f.sample_height(up) == new.sample_height(up)
        };
        ensure!(
            header_end == after.num_read_bits()
                && same_grid(f.upsampling)
                && f.ec_upsampling.iter().copied().all(same_grid),
            "This viewport would change the shared JPEG XL low-frequency grid. Use a pixel-removing crop instead."
        );
        return Ok((Vec::new(), bytes));
    }
    let regular = f.frame_type.is_normal_frame();
    let [left, top, w, h] = crop;
    let (new_x, new_y) = if regular {
        (i64::from(f.x0) - left as i64, i64::from(f.y0) - top as i64)
    } else {
        (0, 0)
    };
    let full_replace = regular
        && f.blending_info.mode == BlendMode::Replace
        && new_x <= 0
        && new_y <= 0
        && new_x + i64::from(f.width) >= w as i64
        && new_y + i64::from(f.height) >= h as i64;
    if default {
        // The all-default shortcut has no adjustable rectangle. Spell out
        // identical defaults with explicit original frame dimensions.
        out.put(0, 1);
        out.put(0, 2); // regular
        out.put(0, 1); // VarDCT
        out.put(0, 2); // zero flags
        if !source.metadata.xyb_encoded {
            out.put(0, 1);
        }
        out.put(0, 2); // no upsampling
        for _ in &source.metadata.ec_info {
            out.put(0, 2);
        }
        if source.metadata.xyb_encoded {
            out.put(f.x_qm_scale, 3);
            out.put(f.b_qm_scale, 3);
        }
        out.put(0, 2); // one pass
    } else {
        FrameType::parse(&mut reader, ())?;
        Encoding::parse(&mut reader, ())?;
        FrameFlags::parse(&mut reader, ())?;
        if !source.metadata.xyb_encoded {
            reader.read_bool()?;
        }
        if !f.flags.use_lf_frame() {
            if f.do_ycbcr {
                reader.skip_bits(6)?;
            }
            reader.skip_bits(2 + source.metadata.ec_info.len() * 2)?;
        }
        if f.encoding == Encoding::Modular {
            reader.skip_bits(2)?;
        }
        if source.metadata.xyb_encoded && f.encoding == Encoding::VarDct {
            reader.skip_bits(6)?;
        }
        if f.frame_type != FrameType::ReferenceOnly {
            Passes::parse(&mut reader, ())?;
        }
        copy_bits(&mut out, bytes, 0, reader.num_read_bits())?;
        if reader.read_bool()? {
            if regular {
                reader.read_u32(U(8), 256 + U(11), 2304 + U(14), 18688 + U(30))?;
                reader.read_u32(U(8), 256 + U(11), 2304 + U(14), 18688 + U(30))?;
            }
            reader.read_u32(U(8), 256 + U(11), 2304 + U(14), 18688 + U(30))?;
            reader.read_u32(U(8), 256 + U(11), 2304 + U(14), 18688 + U(30))?;
        }
    }
    out.put(1, 1);
    if regular {
        emit_offset(&mut out, new_x)?;
        emit_offset(&mut out, new_y)?;
    }
    out.u32_code(f.width, GEOMETRY)?;
    out.u32_code(f.height, GEOMETRY)?;
    let has_extra = !source.metadata.ec_info.is_empty();
    if !default {
        skip_blending(&mut reader, f, has_extra)?;
    }
    if regular {
        emit_blending(&mut out, f, has_extra, full_replace)?;
        if let Some(a) = &source.metadata.animation {
            if !default {
                reader.read_u32(0, 1, U(8), U(32))?;
                if a.have_timecodes {
                    reader.skip_bits(32)?;
                }
            }
            out.u32_code(f.duration, [(0, 0), (1, 0), (0, 8), (0, 32)])?;
            if a.have_timecodes {
                out.put(f.timecode, 32);
            }
        }
        if !default {
            reader.read_bool()?;
        }
        out.put(u32::from(f.is_last), 1);
    }
    if !f.is_last {
        if !default {
            reader.read_bits(2)?;
        }
        out.put(f.save_as_reference, 2);
    }
    if f.frame_type == FrameType::ReferenceOnly
        || (f.resets_canvas && !f.is_last && (f.duration == 0 || f.save_as_reference != 0))
    {
        if !default {
            reader.read_bool()?;
        }
    }
    if f.frame_type == FrameType::ReferenceOnly
        || (full_replace && !f.is_last && (f.duration == 0 || f.save_as_reference != 0))
    {
        out.put(u32::from(f.save_before_ct), 1);
    }
    if default {
        out.put(0, 2); // empty name
        out.put(1, 1); // default restoration
        out.put(0, 2); // no extensions
    } else {
        copy_bits(&mut out, bytes, reader.num_read_bits(), header_end)?;
    }
    // The TOC permutation bitstream may be unaligned relative to the header.
    // Find its end, copy the permutation without the old padding, then append
    // the lengths and all compressed group payloads without changing a byte.
    let permuted = full_reader.read_bool()?;
    if permuted {
        let groups = f.num_groups();
        let passes = f.passes.num_passes;
        let count = if groups == 1 && passes == 1 {
            1
        } else {
            2 + f.num_lf_groups() + groups * passes
        };
        ensure!(count <= 65536, "JPEG XL group count too large");
        let mut decoder = jxl_coding::Decoder::parse(&mut full_reader, 8)?;
        decoder.begin(&mut full_reader)?;
        let _ = jxl_coding::read_permutation(&mut full_reader, &mut decoder, count, 0)?;
        decoder.finalize()?;
    }
    copy_bits(&mut out, bytes, header_end, full_reader.num_read_bits())?;
    full_reader.zero_pad_to_byte()?;
    out.align();
    let mut check = Bitstream::new(&out.bytes);
    let new = FrameHeader::parse(&mut check, full_output)?;
    ensure!(
        new.frame_type == f.frame_type
            && new.width == f.width
            && new.height == f.height
            && i64::from(new.x0) == new_x
            && i64::from(new.y0) == new_y
            && new.duration == f.duration
            && new.timecode == f.timecode
            && new.is_last == f.is_last
            && new.save_as_reference == f.save_as_reference
            && new.flags == f.flags
            && new.blending_info.mode == f.blending_info.mode,
        "Rewritten JPEG XL frame metadata does not match its source"
    );
    let tail = bytes
        .get(full_reader.num_read_bits() / 8..)
        .context("Incomplete JPEG XL frame table")?;
    Ok((out.bytes, tail))
}

pub fn save(
    source: &Path,
    target: &Path,
    selection: [f32; 4],
    edits: jxl_animation_export::JxlAnimationTransform,
) -> Result<()> {
    ensure!(
        target
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("jxl"))
            && target.symlink_metadata().is_err(),
        "Choose a new JPEG XL destination"
    );
    let input = read_source(source)?;
    let data = extract_codestream(input)?;
    let data = without_preview(&data, &Header::parse(&data)?)?.unwrap_or(data);
    let header = Header::parse(&data)?;

    let orientation =
        jxl_animation_export::compose_orientation(header.image.metadata.orientation, edits)?;
    let (w, h) = (
        header.image.size.width as usize,
        header.image.size.height as usize,
    );
    viewport_dimensions(w, h)?;
    let [l, t, r, b] = crop_plan(selection, orientation, w, h)?;
    let (a, b0) = source_pixel(orientation, l, t, w, h);
    let (c, d) = source_pixel(orientation, r - 1, b - 1, w, h);
    let viewport = [a.min(c), b0.min(d), a.abs_diff(c) + 1, b0.abs_diff(d) + 1];
    let output = header.replace_header(&data, viewport[2], viewport[3], orientation, false)?;
    let output_header = ImageHeader::parse(&mut Bitstream::new(&output), ())?;
    ensure!(
        output_header.size.width as usize == viewport[2]
            && output_header.size.height as usize == viewport[3]
            && output_header.metadata.orientation == orientation
            && output_header.metadata.preview.is_none(),
        "JPEG XL viewport validation failed"
    );

    let boxes = crate::look::jxl_edited_metadata::viewport_packets(source, &output_header)?;
    let (temp, mut file) = temporary(target)?;
    let mut box_at = None;
    if !boxes.is_empty() {
        file.write_all(SIGNATURE)?;
        file.write_all(FTYP)?;
        if let Some((kind, data)) = boxes.iter().find(|(kind, _)| kind == b"jxll") {
            emit_box(&mut file, kind, data)?;
        }
        box_at = Some(file.stream_position()?);
        // Reserve the size field, then patch it when the codestream ends.
        file.write_all(b"\0\0\0\0jxlc")?;
    }
    let extra_bytes = if boxes.is_empty() {
        0
    } else {
        SIGNATURE.len()
            + FTYP.len()
            + 8
            + boxes.iter().map(|(_, data)| data.len() + 8).sum::<usize>()
    };
    let mut bytes_written = output.len() + extra_bytes;
    ensure!(
        bytes_written <= limits::MAX_OUTPUT,
        "JPEG XL viewport exceeds the edit byte budget"
    );
    file.write_all(&output)?;

    // The source codestream is already in a bounded buffer. Scan only its
    // per-frame headers and group tables, then stream the exact coded groups
    // to disk. Never build JxlImage, copy payloads into per-frame buffers, or
    // allocate a decoded reference canvas for a viewport-only edit.
    let mut start = header.first_frame;
    let input_header = std::sync::Arc::new(header.image);
    let tracker = AllocTracker::with_limit(32 << 20);
    let mut lf_frames = [false; 4];
    let mut has_regular = false;
    let mut finished = false;
    for _ in 0..limits::MAX_FRAMES {
        let bytes = data
            .get(start..)
            .filter(|x| !x.is_empty())
            .context("Missing JPEG XL frame")?;
        let mut reader = Bitstream::new(bytes);
        let shape = FrameHeader::parse(&mut reader, &input_header)?;
        viewport_dimensions(shape.width as usize, shape.height as usize)?;
        reader = Bitstream::new(bytes);
        let parsed = jxl_frame::Frame::parse(
            &mut reader,
            jxl_frame::FrameContext {
                image_header: input_header.clone(),
                tracker: Some(&tracker),
                pool: jxl_oxide::JxlThreadPool::none(),
            },
        )?;
        let frame = parsed.header();
        if frame.flags.use_lf_frame() {
            ensure!(
                lf_frames.get(frame.lf_level as usize).copied() == Some(true),
                "JPEG XL frame references missing low-frequency data"
            );
        }
        if frame.lf_level != 0 {
            lf_frames[frame.lf_level as usize - 1] = true;
        }
        let len = (reader.num_read_bits() / 8)
            .checked_add(parsed.toc().total_byte_size())
            .context("JPEG XL frame length overflow")?;
        let bytes = bytes
            .get(..len)
            .context("Truncated JPEG XL frame payload")?;
        let (prefix, tail) = rewrite_frame(bytes, &input_header, frame, viewport, &output_header)?;
        bytes_written = bytes_written
            .checked_add(prefix.len() + tail.len())
            .context("JPEG XL output length overflow")?;
        ensure!(
            bytes_written <= limits::MAX_OUTPUT,
            "JPEG XL viewport exceeds the edit byte budget"
        );
        file.write_all(&prefix)?;
        file.write_all(tail)?;
        has_regular |= frame.frame_type.is_normal_frame();
        if frame.is_last {
            finished = true;
            break;
        }
        start = start
            .checked_add(len)
            .context("JPEG XL frame offset overflow")?;
    }
    ensure!(
        finished && has_regular,
        "Incomplete or oversized JPEG XL frame sequence"
    );

    if let Some(at) = box_at {
        let end = file.stream_position()?;
        let box_size = u32::try_from(
            end.checked_sub(at)
                .context("Invalid JPEG XL box position")?,
        )?;
        file.seek(SeekFrom::Start(at))?;
        file.write_all(&box_size.to_be_bytes())?;
        file.seek(SeekFrom::Start(end))?;
        for (kind, data) in boxes.iter().filter(|(kind, _)| kind != b"jxll") {
            emit_box(&mut file, kind, data)?;
        }
    }
    file.sync_all()?;
    drop(file);
    publish(&temp.0, target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::look::jxl_wide_writer::{Canvas, Frame, append_frame, header};

    fn test_image(w: usize, h: usize) -> Vec<u8> {
        let canvas = Canvas {
            w,
            h,
            gray: false,
            orientation: 1,
            depth: jxl_image::BitDepth::IntegerSample { bits_per_sample: 8 },
            profile: crate::look::jxl_wide_writer::colour(&jxl_oxide::color::ColourEncoding::Enum(
                jxl_oxide::color::EnumColourEncoding::srgb(
                    jxl_oxide::color::RenderingIntent::Relative,
                ),
            )),
            extras: &[],
            animation: None,
        };
        let mut data = header(&canvas).unwrap();
        append_frame(
            &mut data,
            &canvas,
            Frame {
                last: true,
                ..Default::default()
            },
            |c, x, y| ((c * 31 + x * 7 + y * 9) % 256) as i32,
        )
        .unwrap();
        data
    }

    fn source_with_preview(w: usize, h: usize) -> (Vec<u8>, Vec<u8>) {
        let image = test_image(w, h);
        let preview = test_image(17, 13);
        let hdr = Header::parse(&image).unwrap();
        let ph = Header::parse(&preview).unwrap();
        let mut old = Bitstream::new(&image);
        old.skip_bits(hdr.start_meta).unwrap();
        assert!(!old.read_bool().unwrap());
        let extra = old.read_bool().unwrap();
        if extra {
            old.skip_bits(3).unwrap();
            assert!(!old.read_bool().unwrap());
            assert!(!old.read_bool().unwrap());
        }
        let after = old.num_read_bits();
        let mut header = Bits::default();
        copy_bits(&mut header, &image, 0, hdr.start_meta).unwrap();
        header.put(0, 1);
        header.put(1, 1);
        header.put(0, 3);
        header.put(1, 1);
        write_size(&mut header, w * 15_000, h * 20_000);
        header.put(1, 1);
        header.put(0, 1); // non-multiple-of-eight preview size
        header.put(0, 2);
        header.put(12, 6);
        header.put(0, 3); // custom ratio
        header.put(0, 2);
        header.put(16, 6);
        if extra {
            copy_bits(&mut header, &image, after, hdr.end_meta).unwrap();
        } else {
            header.put(0, 1); // no animation
            jxl_image::BitDepth::parse(&mut old, ()).unwrap();
            old.skip_bits(1).unwrap();
            assert_eq!(old.read_u32(0, 1, 2 + U(4), 1 + U(12)).unwrap(), 0);
            old.skip_bits(1).unwrap();
            jxl_oxide::color::ColourEncoding::parse(&mut old, ()).unwrap();
            copy_bits(&mut header, &image, after, old.num_read_bits()).unwrap();
            header.put(1, 1); // default tone mapping
            copy_bits(&mut header, &image, old.num_read_bits(), hdr.end_meta).unwrap();
        }
        header.align();
        header.bytes.extend_from_slice(&preview[ph.first_frame..]);
        header.bytes.extend_from_slice(&image[hdr.first_frame..]);
        (header.bytes, image)
    }

    #[test]
    fn generated_preview_keeps_primary_samples() -> Result<()> {
        let original = test_image(101, 55);
        let generated = author_preview(&original)?;
        let head = Header::parse(&generated)?;
        let preview = head
            .image
            .metadata
            .preview
            .as_ref()
            .context("Missing generated preview")?;
        assert_eq!((preview.width, preview.height), (64, 35));
        let before = decode(&original)?
            .render_frame(0)
            .map_err(anyhow::Error::from_boxed)?
            .image_all_channels();
        let after = decode(&generated)?
            .render_frame(0)
            .map_err(anyhow::Error::from_boxed)?
            .image_all_channels();
        assert_eq!(before.buf(), after.buf());
        Ok(())
    }

    #[test]
    fn removes_preview_with_different_group_grid_than_image() -> Result<()> {
        let (stream, full) = source_with_preview(513, 251);
        let header = Header::parse(&stream)?;
        let stripped = without_preview(&stream, &header)?.context("Expected preview")?;
        let main = Header::parse(&stripped)?;
        assert_eq!(
            &stripped[main.first_frame..],
            &full[Header::parse(&full)?.first_frame..]
        );
        let image = decode(&stream)?;
        assert_eq!((image.width(), image.height()), (513, 251));
        assert_eq!(image.num_loaded_frames(), 1);
        Ok(())
    }

    #[test]
    fn viewport_strips_preview_scales_display_and_keeps_supported_boxes() -> Result<()> {
        let (stream, full) = source_with_preview(33, 25);
        assert!(Header::parse(&stream)?.image.metadata.preview.is_some());
        let p = std::env::var_os("DIRECTLOOK_VIEWPORT_TEST_DIR").map(std::path::PathBuf::from);
        let persist = p.is_some();
        let dir = p.unwrap_or_else(|| {
            std::env::temp_dir().join(format!(
                "directlook-jxl-viewport-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ))
        });
        std::fs::create_dir_all(&dir)?;
        let source = dir.join("preview-and-metadata.jxl");
        let target = dir.join("preview-viewport.jxl");
        let mut file = File::create(&source)?;
        file.write_all(SIGNATURE)?;
        file.write_all(FTYP)?;
        emit_box(&mut file, b"jxll", &[5])?;
        // Standard Brotli-compressed Exif with one valid TIFF IFD.
        let mut compressed = b"Exif".to_vec();
        compressed.extend_from_slice(&[
            27, 29, 0, 248, 143, 212, 94, 53, 89, 146, 147, 144, 77, 118, 10, 51, 91, 27, 53, 160,
            18, 20, 5, 2, 134, 173, 67, 124, 8, 10,
        ]);
        emit_box(&mut file, b"brob", &compressed)?;
        let xmp = br#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:dc="http://purl.org/dc/elements/1.1/"><rdf:Description dc:title="DirectLook gallery metadata"/></rdf:RDF>"#;
        emit_box(&mut file, b"xml ", xmp)?;
        emit_box(&mut file, b"free", b"old private thumbnail")?;
        emit_box(&mut file, b"jxlc", &stream)?;
        drop(file);

        save(&source, &target, [0.2, 0.2, 0.8, 0.8], Default::default())?;
        let edited = std::fs::read(&target)?;
        use crate::look::jxl_edited_metadata::test_source_packet as packet;
        let exif = packet(&target, b"Exif").context("edited Exif")?;
        let exif = exif::Reader::new().read_raw(exif[4..].to_vec())?;
        for (tag, expected) in [
            (exif::Tag::Orientation, 1),
            (exif::Tag::ImageWidth, 21),
            (exif::Tag::ImageLength, 15),
        ] {
            assert_eq!(
                exif.get_field(tag, exif::In::PRIMARY)
                    .and_then(|f| f.value.get_uint(0)),
                Some(expected)
            );
        }
        assert!(exif.fields().all(|f| f.ifd_num != exif::In::THUMBNAIL));
        let xmp = String::from_utf8(packet(&target, b"xml ").context("edited XMP")?)?;
        assert!(xmp.contains("DirectLook gallery metadata"));
        assert!(!edited.windows(21).any(|x| x == b"old private thumbnail"));
        let image = decode(&edited)?;
        let meta = &image.image_header().metadata;
        assert!(meta.preview.is_none());
        let (w, h) = (image.width(), image.height());
        assert_eq!((w, h), (21, 15));
        let intrinsic = meta.intrinsic_size.as_ref().unwrap();
        assert_eq!((intrinsic.width, intrinsic.height), (315_000, 300_000));
        let a = decode(&full)?;
        let a = a
            .render_frame(0)
            .map_err(anyhow::Error::from_boxed)?
            .image_all_channels();
        let b = image
            .render_frame(0)
            .map_err(anyhow::Error::from_boxed)?
            .image_all_channels();
        for y in 0..h as usize {
            for x in 0..w as usize {
                for c in 0..3 {
                    assert_eq!(
                        a.buf()[((y + 5) * 33 + x + 6) * 3 + c],
                        b.buf()[(y * w as usize + x) * 3 + c]
                    );
                }
            }
        }
        let exact = dir.join("preview-exact-rotated.jxl");
        super::super::save_jxl(
            &source,
            &exact,
            Some((
                [0.2, 0.2, 0.8, 0.8],
                jxl_animation_export::JxlAnimationTransform {
                    clockwise_turns: 1,
                    ..Default::default()
                },
            )),
        )?;
        let rotated = decode(&codestream(&exact)?)?;
        let meta = &rotated.image_header().metadata;
        assert_eq!(
            (rotated.width(), rotated.height(), meta.orientation),
            (15, 21, 1)
        );
        assert!(meta.preview.is_none());
        let intrinsic = meta.intrinsic_size.as_ref().unwrap();
        assert_eq!((intrinsic.width, intrinsic.height), (300_000, 315_000));
        let c = rotated
            .render_frame(0)
            .map_err(anyhow::Error::from_boxed)?
            .image_all_channels();
        for y in 0..21 {
            for x in 0..15 {
                for ch in 0..3 {
                    assert_eq!(
                        c.buf()[(y * 15 + x) * 3 + ch],
                        a.buf()[((19 - x) * 33 + 6 + y) * 3 + ch]
                    );
                }
            }
        }
        if persist {
            std::fs::write(dir.join("preview-full-without-metadata.jxl"), &full)?;
        } else {
            std::fs::remove_file(source)?;
            std::fs::remove_file(target)?;
            std::fs::remove_file(exact)?;
            std::fs::remove_dir(dir)?;
        }
        Ok(())
    }
}
