//! Exact unsigned numeric sample export; deliberately not a display-normalized TIFF.
use anyhow::{Context, Result, ensure};
use jxl_bitstream::{ContainerParser, ParseEvent};
use jxl_oxide::{AllocTracker, JxlImage};

use jxl_render::ImageBuffer;
#[path = "jxl_canvas.rs"]
pub(super) mod canvas;
#[path = "jxl_crop_region.rs"]
mod crop_region;
#[path = "jxl_exact_layers.rs"]
mod exact_layers;
#[path = "jxl_plane_sidecar.rs"]
pub mod jxl_plane_sidecar;
pub use canvas::{save as save_jxl_viewport, save_authored_preview};
#[path = "jxl_rendered_crop.rs"]
mod rendered_crop;
pub use rendered_crop::{
    save as save_jxl_rendered_crop, save_with_reference as save_jxl_rendered_crop_with_reference,
};
use std::{
    fs::{File, OpenOptions},
    io::{BufWriter, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

const MAX_INPUT: u64 = 64 << 20;
const HEADER_LIMIT: usize = 64 << 10;
const MAX_PIXELS: u64 = 8_388_608;
const MAX_ICC: usize = 4 << 20;
static SERIAL: AtomicUsize = AtomicUsize::new(0);

struct Layout {
    width: u32,
    height: u32,
    bits: u32,
    gray: bool,
    orientation: u16,
}

fn layout(header: &jxl_oxide::ImageHeader, jxl: bool) -> Result<Layout> {
    use jxl_oxide::{
        color::{ColourEncoding, ColourSpace, TransferFunction},
        image::BitDepth,
    };
    let m = &header.metadata;
    let valid_depth = |depth| match depth {
        BitDepth::IntegerSample {
            bits_per_sample: 1..=31,
        } => true,
        BitDepth::FloatSample {
            bits_per_sample,
            exp_bits: exp @ 2..=8,
        } => jxl && (exp + 3..=exp + 24).contains(&bits_per_sample),
        _ => false,
    };
    ensure!(valid_depth(m.bit_depth), "Unsupported JPEG XL sample depth");
    let bits = match m.bit_depth {
        BitDepth::IntegerSample { bits_per_sample }
        | BitDepth::FloatSample {
            bits_per_sample, ..
        } => bits_per_sample,
    };
    ensure!(
        !m.xyb_encoded && (jxl || m.preview.is_none()) && (1..=8).contains(&m.orientation),
        "Exact sample export needs original-profile JPEG XL (TIFF also requires no preview)"
    );
    ensure!(
        jxl || (m.animation.is_none() && m.ec_info.is_empty() && bits >= 25),
        "Exact TIFF export needs a 25-31-bit still without extra channels"
    );
    if jxl {
        ensure!(
            m.ec_info.len() <= 8
                && m.ec_info.iter().all(|ec| ec.dim_shift <= 3
                    && valid_depth(ec.bit_depth)
                    && ec.ty != jxl_image::ExtraChannelType::NonOptional),
            "Exact integer JPEG XL export supports extra-plane sampling up to 8x"
        );
    }

    let gray = match m.colour_encoding.colour_space() {
        ColourSpace::Rgb => false,
        ColourSpace::Grey => true,
        _ => anyhow::bail!("Exact TIFF export needs RGB or grayscale"),
    };
    if !jxl {
        // The TIFF route retains its original conservative profile contract.
        let ColourEncoding::Enum(e) = &m.colour_encoding else {
            anyhow::bail!("Exact TIFF export requires a structured JPEG XL color profile");
        };
        ensure!(
            e.tf != TransferFunction::Unknown,
            "Unknown JPEG XL transfer function"
        );
    }
    let (width, height) = (header.size.width, header.size.height);
    if jxl {
        if m.animation.is_none() {
            crop_region::source_dimensions(width as usize, height as usize)?;
        } else {
            super::jxl_edit_limits::dimensions(width as usize, height as usize)?;
        }
    } else {
        ensure!(
            width <= 8192
                && height <= 8192
                && (1..=MAX_PIXELS).contains(&(u64::from(width) * u64::from(height))),
            "Exact TIFF dimensions exceed the pixel limit"
        );
    }
    Ok(Layout {
        width,
        height,
        bits,
        gray,
        orientation: m.orientation as u16,
    })
}

fn header_only(bytes: &[u8]) -> Result<jxl_oxide::ImageHeader> {
    if bytes.starts_with(b"\xff\x0a") {
        return canvas::image_header(bytes);
    }
    ensure!(
        bytes.starts_with(b"\0\0\0\x0cJXL \r\n\x87\x0a"),
        "Not JPEG XL"
    );
    let mut parser = ContainerParser::new();
    let mut codestream = Vec::new();
    for event in parser.feed_bytes(bytes) {
        if let ParseEvent::Codestream(part) = event? {
            codestream.extend_from_slice(part);
        }
    }
    canvas::image_header(&codestream)
}

fn probe(file: &mut File, jxl: bool) -> Result<Layout> {
    ensure!(
        file.metadata()?.len()
            <= if jxl {
                super::jxl_edit_limits::MAX_INPUT
            } else {
                MAX_INPUT
            },
        "JPEG XL file exceeds the exact export input limit"
    );
    let mut bytes = Vec::new();
    file.take(HEADER_LIMIT as u64).read_to_end(&mut bytes)?;
    layout(&header_only(&bytes)?, jxl)
}

/// Bounded, inexpensive metadata hint. Decoding may find further limitations.
pub fn hint(path: &Path) -> bool {
    File::open(path)
        .and_then(|mut f| probe(&mut f, false).map_err(std::io::Error::other))
        .is_ok()
}

pub fn hint_jxl(path: &Path) -> bool {
    File::open(path)
        .and_then(|mut f| probe(&mut f, true).map_err(std::io::Error::other))
        .is_ok()
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
fn temporary(target: &Path) -> Result<(Temp, File)> {
    let parent = target.parent().context("Missing TIFF output folder")?;
    for _ in 0..64 {
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(
            ".directlook-numeric-tiff-{}-{serial}.tmp",
            std::process::id()
        ));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((Temp(path), file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!("Could not reserve a new TIFF temporary file")
}
fn publish(temp: &Path, target: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW},
        core::PCWSTR,
    };
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let (from, to) = (wide(temp), wide(target));
    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )?;
    }
    Ok(())
}

fn tiff_header(l: &Layout, icc: &[u8]) -> Result<Vec<u8>> {
    const SHORT: u16 = 3;
    const LONG: u16 = 4;
    const ASCII: u16 = 2;
    const UNDEFINED: u16 = 7;
    const ENTRIES: u16 = 15;
    let samples = if l.gray { 1 } else { 3 };
    let last = (1u32 << l.bits) - 1;
    let description = format!(
        "DirectLook exact integer sample export: JPEG XL unsigned {}-bit; nominal range 0..{last}; not rescaled.\0",
        l.bits
    );
    let mut extra = Vec::new();
    let offset = 8 + 2 + u32::from(ENTRIES) * 12 + 4;
    let mut append = |data: &[u8]| {
        let pos = offset + extra.len() as u32;
        extra.extend_from_slice(data);
        extra.resize(extra.len().next_multiple_of(4), 0);
        pos
    };
    let bps = if l.gray {
        32
    } else {
        append(&[32, 0, 32, 0, 32, 0])
    };
    let comment = append(description.as_bytes());
    let format = if l.gray {
        1
    } else {
        append(&[1, 0, 1, 0, 1, 0])
    };
    let range_max = if l.gray {
        last
    } else {
        append(&last.to_le_bytes().repeat(samples as usize))
    };
    let icc_pos = append(icc);
    let strip = offset + extra.len() as u32;
    let byte_count =
        u32::try_from(u64::from(l.width) * u64::from(l.height) * u64::from(samples) * 4)?;
    let mut result = b"II\x2a\0\x08\0\0\0".to_vec();
    result.extend_from_slice(&ENTRIES.to_le_bytes());
    for (tag, kind, count, v) in [
        (256u16, LONG, 1, l.width),
        (257, LONG, 1, l.height),
        (258, SHORT, samples, bps),
        (259, SHORT, 1, 1),
        (262, SHORT, 1, if l.gray { 1 } else { 2 }),
        (270, ASCII, description.len() as u32, comment),
        (273, LONG, 1, strip),
        (274, SHORT, 1, u32::from(l.orientation)),
        (277, SHORT, 1, samples),
        (278, LONG, 1, l.height),
        (279, LONG, 1, byte_count),
        (284, SHORT, 1, 1),
        (339, SHORT, samples, format),
        (341, LONG, samples, range_max),
        (34675, UNDEFINED, icc.len() as u32, icc_pos),
    ] {
        result.extend_from_slice(&tag.to_le_bytes());
        result.extend_from_slice(&kind.to_le_bytes());
        result.extend_from_slice(&count.to_le_bytes());
        result.extend_from_slice(&v.to_le_bytes());
    }
    result.extend_from_slice(&0u32.to_le_bytes()); // no next IFD
    debug_assert_eq!(result.len(), offset as usize);
    result.extend_from_slice(&extra);
    Ok(result)
}

fn profile(image: &JxlImage, gray: bool) -> Result<Vec<u8>> {
    let icc = image.rendered_icc();
    ensure!(
        image
            .original_icc()
            .is_none_or(|source| source == icc.as_slice()),
        "JPEG XL did not retain its exact source ICC profile"
    );
    ensure!(
        (128..=MAX_ICC).contains(&icc.len())
            && u32::from_be_bytes(icc[..4].try_into()?) as usize == icc.len()
            && &icc[36..40] == b"acsp"
            && &icc[16..20] == if gray { b"GRAY" } else { b"RGB " },
        "JPEG XL color profile cannot be represented as an original TIFF ICC profile"
    );
    Ok(icc)
}

/// Save original integer values into unsigned 32-bit TIFF, without rescaling.
/// The structured source color profile is carried as an ICC; orientation is preserved.
pub fn save(source: &Path, target: &Path) -> Result<()> {
    save_impl(source, target, None, false)
}

/// Export a selection in display coordinates, applying only rotation and flips.
/// Store the selected integer samples as-is with the result's orientation set to 1.
pub fn save_crop(
    source: &Path,
    target: &Path,
    selection: [f32; 4],
    edits: super::jxl_animation_export::JxlAnimationTransform,
) -> Result<()> {
    save_impl(source, target, Some((selection, edits)), false)
}

fn crop_plan(selection: [f32; 4], orientation: u32, w: usize, h: usize) -> Result<[usize; 4]> {
    ensure!(
        selection.iter().all(|x| (0.0..=1.0).contains(x)),
        "Invalid TIFF crop selection"
    );
    let (dw, dh) = if orientation >= 5 { (h, w) } else { (w, h) };
    let [x0, y0, x1, y1] = selection;
    ensure!(
        (x0 - x1).abs() * dw as f32 >= 1.0 && (y0 - y1).abs() * dh as f32 >= 1.0,
        "Select a crop at least one source pixel wide and tall"
    );
    Ok([
        (x0.min(x1) * dw as f32).floor() as usize,
        (y0.min(y1) * dh as f32).floor() as usize,
        ((x0.max(x1) * dw as f32).ceil() as usize).min(dw),
        ((y0.max(y1) * dh as f32).ceil() as usize).min(dh),
    ])
}

fn source_pixel(orientation: u32, x: usize, y: usize, w: usize, h: usize) -> (usize, usize) {
    match orientation {
        1 => (x, y),
        2 => (w - 1 - x, y),
        3 => (w - 1 - x, h - 1 - y),
        4 => (x, h - 1 - y),
        5 => (y, x),
        6 => (y, h - 1 - x),
        7 => (w - 1 - y, h - 1 - x),
        8 => (w - 1 - y, x),
        _ => unreachable!("validated orientation"),
    }
}

pub fn save_jxl(
    source: &Path,
    target: &Path,
    crop: Option<([f32; 4], super::jxl_animation_export::JxlAnimationTransform)>,
) -> Result<()> {
    ensure!(
        target
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("jxl")),
        "Choose a JPEG XL destination"
    );
    save_impl(source, target, crop, true)
}

fn save_impl(
    source: &Path,
    target: &Path,
    crop: Option<([f32; 4], super::jxl_animation_export::JxlAnimationTransform)>,
    write_jxl: bool,
) -> Result<()> {
    use jxl_oxide::frame::Encoding;
    ensure!(target.symlink_metadata().is_err(), "Output already exists");
    if write_jxl {
        let bytes = canvas::codestream(source)?;
        let original = canvas::Header::parse(&bytes)?;
        let l = layout(&original.image, true)?;
        let image = canvas::decode(&bytes)?;
        return write_jxl_frames(&image, l, source, target, crop, &bytes, &original);
    }
    let mut file = File::open(source)?;
    let _ = probe(&mut file, false)?;
    file.rewind()?;
    let image = JxlImage::builder()
        .alloc_tracker(AllocTracker::with_limit(192 << 20))
        .force_wide_buffers(true)
        .read(file.take(MAX_INPUT))
        .map_err(anyhow::Error::from_boxed)?;
    let l = layout(image.image_header(), write_jxl)?;
    ensure!(image.is_loading_done(), "JPEG XL input is incomplete");
    ensure!(
        image.num_loaded_frames() == 1 && image.num_loaded_keyframes() == 1,
        "Exact TIFF requires a complete single-frame JPEG XL"
    );
    let frame = image
        .frame_header(0)
        .context("Missing JPEG XL frame header")?;
    ensure!(
        frame.encoding == Encoding::Modular
            && frame.resets_canvas
            && !frame.have_crop
            && !frame.do_ycbcr
            && frame.upsampling == 1
            && frame.is_last
            && (frame.width, frame.height) == (l.width, l.height),
        "Exact TIFF needs an unscaled, full-canvas, original-space Modular frame"
    );
    let rendered = image.render_frame(0).map_err(anyhow::Error::from_boxed)?;
    let grids = rendered.color_channels();
    ensure!(
        grids.len() == if l.gray { 1 } else { 3 } && rendered.extra_channels().1.is_empty(),
        "Unexpected JPEG XL color plane count"
    );
    let channels = grids
        .iter()
        .map(|grid| {
            let ImageBuffer::I32(grid) = grid else {
                anyhow::bail!("JPEG XL decoder did not expose original integer samples");
            };
            ensure!(
                (grid.width(), grid.height()) == (l.width as usize, l.height as usize),
                "JPEG XL integer plane dimensions do not match the original canvas"
            );
            Ok(grid.buf())
        })
        .collect::<Result<Vec<_>>>()?;
    let (w, h) = (l.width as usize, l.height as usize);
    let ([left, top, right, bottom], orientation, output) = match crop {
        Some((selection, edits)) => {
            let orientation =
                super::jxl_animation_export::compose_orientation(u32::from(l.orientation), edits)?;
            let rect = crop_plan(selection, orientation, w, h)?;
            let output = Layout {
                width: (rect[2] - rect[0]) as u32,
                height: (rect[3] - rect[1]) as u32,
                orientation: 1,
                ..l
            };
            (rect, orientation, output)
        }
        None => ([0, 0, w, h], 1, l),
    };
    let icc = profile(&image, output.gray)?;
    let header = tiff_header(&output, &icc)?;
    let (temp, file) = temporary(target)?;
    let mut writer = BufWriter::new(file);
    writer.write_all(&header)?;
    let max = (1u32 << output.bits) - 1;
    let mut row = Vec::with_capacity((right - left) * 4 * channels.len());
    for y in top..bottom {
        row.clear();
        for x in left..right {
            let (sx, sy) = source_pixel(orientation, x, y, w, h);
            let i = sy * w + sx;
            for raster in &channels {
                let pixel = u32::try_from(raster[i])
                    .context("Negative sample in unsigned source JPEG XL")?;
                ensure!(
                    pixel <= max,
                    "Integer sample exceeds the declared JPEG XL depth"
                );
                row.extend_from_slice(&pixel.to_le_bytes());
            }
        }
        writer.write_all(&row)?;
    }
    writer.flush()?;
    writer.get_ref().sync_all()?;
    drop(writer);
    publish(&temp.0, target)?;
    Ok(())
}

fn write_jxl_frames(
    image: &JxlImage,
    l: Layout,
    source_path: &Path,
    target: &Path,
    crop: Option<([f32; 4], super::jxl_animation_export::JxlAnimationTransform)>,
    bytes: &[u8],
    original: &canvas::Header,
) -> Result<()> {
    use super::jxl_wide_writer::{self as writer, Canvas, Frame};
    use jxl_oxide::frame::{Encoding, FrameType};
    let m = &image.image_header().metadata;
    let count = image.num_loaded_frames();
    ensure!(
        (1..=super::jxl_edit_limits::MAX_FRAMES).contains(&count)
            && (m.animation.is_some() || image.num_loaded_keyframes() == 1),
        "Exact JPEG XL export needs 1-2,048 frames"
    );
    let (w, h) = (l.width as usize, l.height as usize);
    let ([left, top, right, bottom], orientation) = if let Some((selection, edits)) = crop {
        let orientation =
            super::jxl_animation_export::compose_orientation(u32::from(l.orientation), edits)?;
        (crop_plan(selection, orientation, w, h)?, orientation)
    } else {
        ([0, 0, w, h], 1)
    };
    let color_planes = if l.gray { 1 } else { 3 };
    let channel_count = color_planes + m.ec_info.len();
    let large = w * h > super::jxl_edit_limits::MAX_PIXELS;
    if large {
        ensure!(
            count == 1 && m.animation.is_none(),
            "Large exact JPEG XL crops require a single full-canvas Modular still"
        );
        let (selection, edits) = crop.context(
            "This large JPEG XL supports a small exact crop, not full-image exact export",
        )?;
        let _plan = crop_region::Plan::new(selection, edits, m.orientation, w, h, channel_count)?;
    }
    let mut sample_budget = super::jxl_edit_limits::SampleBudget::default();
    let canvas = Canvas {
        w: right - left,
        h: bottom - top,
        depth: m.bit_depth,
        gray: l.gray,
        orientation: if crop.is_some() { 1 } else { l.orientation },
        profile: writer::colour(&m.colour_encoding),
        extras: &m.ec_info,
        animation: m.animation.as_ref(),
    };
    let t = &m.tone_mapping;
    let standard_profile = canvas.profile.is_some()
        && t.intensity_target == 255.0
        && t.min_nits == 0.0
        && !t.relative_to_max_display
        && t.linear_below == 0.0
        && m.intrinsic_size.is_none();
    let composition = exact_layers::plan(image, [left, top, right, bottom], orientation)?;
    let mut result = if standard_profile {
        writer::header(&canvas)?
    } else {
        original.replace_with_axes(
            bytes,
            canvas.w,
            canvas.h,
            u32::from(canvas.orientation),
            crop.is_some() && orientation >= 5,
        )?
    };
    for i in 0..count {
        let source = image.frame(i).context("Missing JPEG XL frame")?;
        let frame = source.header();
        ensure!(
            frame.encoding == Encoding::Modular
                && matches!(
                    frame.frame_type,
                    FrameType::RegularFrame | FrameType::ReferenceOnly
                )
                && !frame.do_ycbcr
                && frame.upsampling == 1
                && frame.ec_upsampling.iter().all(|&n| n == 1)
                && !frame.flags.use_lf_frame()
                && !frame.flags.noise()
                && !frame.flags.splines()
                && matches!(
                    frame.restoration_filter.gab,
                    jxl_frame::filter::Gabor::Disabled
                )
                && matches!(
                    frame.restoration_filter.epf,
                    jxl_frame::filter::EdgePreservingFilter::Disabled
                )
                && frame.is_last == (i + 1 == count),
            "Exact JPEG XL export requires original-space Modular layers without interpolation or restoration filters"
        );
        let (fw, fh) = (frame.width as usize, frame.height as usize);
        if large {
            ensure!(
                fw == w && fh == h && !frame.have_crop && frame.resets_canvas,
                "Large exact JPEG XL crops require a full-canvas Modular frame"
            );
        } else {
            sample_budget.consume(
                fw,
                fh,
                color_planes,
                m.ec_info.iter().map(|ec| ec.dim_shift),
            )?;
        }

        let layer = composition.as_ref().map(|layers| &layers[i]);
        if let Some(sprite) = layer.and_then(|layer| layer.sprite()) {
            let [l0, t0, r0, b0] = sprite.area;
            let channels = raw_modular(source, image.pool(), None, false)?;
            ensure!(
                channels.len() == channel_count
                    && (0..channel_count).all(|c| channels.dimensions(c) == (fw, fh)),
                "JPEG XL reference sample dimensions did not match its retained sprite"
            );
            writer::append_composed_layer(
                &mut result,
                &canvas,
                Frame {
                    name: &frame.name,
                    rect: Some([0, 0, r0 - l0, b0 - t0]),
                    reference: frame.save_as_reference,
                    before_ct: true,
                    ..Default::default()
                },
                true,
                &[],
                |c, x, y| {
                    if !sprite.contains(x, y) {
                        return 0;
                    }
                    let (sx, sy) = source_pixel(orientation, l0 + x, t0 + y, fw, fh);
                    channels.sample(c, sx, sy)
                },
            )?;
            continue;
        }

        // Work with each frame's raw plane coordinates, before any blending or
        // normalization; the output must not include samples outside the crop.
        let [x0, y0] = [i64::from(frame.x0), i64::from(frame.y0)];
        let [sx0, sy0, sx1, sy1] = [
            x0.max(0),
            y0.max(0),
            (x0 + fw as i64).min(w as i64),
            (y0 + fh as i64).min(h as i64),
        ];
        let [il, it, ir, ib] = if sx0 < sx1 && sy0 < sy1 {
            let inverse = [0, 1, 2, 3, 4, 5, 8, 7, 6][orientation as usize];
            let (dw, dh) = if orientation >= 5 { (h, w) } else { (w, h) };
            let (a, b) = source_pixel(inverse, sx0 as usize, sy0 as usize, dw, dh);
            let (c, d) = source_pixel(inverse, sx1 as usize - 1, sy1 as usize - 1, dw, dh);
            [
                a.min(c).max(left),
                b.min(d).max(top),
                (a.max(c) + 1).min(right),
                (b.max(d) + 1).min(bottom),
            ]
        } else {
            [0; 4]
        };
        let mut blends = Vec::with_capacity(m.ec_info.len() + 1);
        let mut push = |b: &jxl_oxide::frame::BlendingInfo| {
            blends.push(jxl_oxide::frame::BlendingInfo {
                mode: b.mode,
                source: b.source,
                alpha_channel: b.alpha_channel,
                clamp: b.clamp,
            })
        };
        push(&frame.blending_info);
        for b in &frame.ec_blending_info {
            push(b);
        }
        if il >= ir || it >= ib {
            // Preserve frame timing and references, but do not carry any
            // source pixels outside a pixel-removing crop. This dummy sample
            // sits one pixel past the right edge and contributes nothing.
            writer::append_frame(
                &mut result,
                &canvas,
                Frame {
                    duration: frame.duration,
                    timecode: frame.timecode,
                    name: &frame.name,
                    last: frame.is_last,
                    rect: Some([canvas.w, 0, 1, 1]),
                    blending: &blends,
                    reference: frame.save_as_reference,
                    before_ct: frame.save_before_ct,
                },
                |_, _, _| 0,
            )?;
            continue;
        }
        let rect = [il - left, it - top, ir - il, ib - it];

        let ncolor = if l.gray { 1 } else { 3 };
        let shifts = std::iter::repeat_n(0, ncolor)
            .chain(m.ec_info.iter().map(|ec| ec.dim_shift))
            .collect::<Vec<_>>();
        let layers_unmodified =
            crop.is_none() && (il as i64, it as i64, ir - il, ib - it) == (x0, y0, fw, fh);
        for &shift in shifts.iter().filter(|&&s| s != 0) {
            let step = 1usize << shift;
            let (ma, mb) = source_pixel(orientation, il, it, w, h);
            let (mc, md) = source_pixel(orientation, ir - 1, ib - 1, w, h);
            let ox = (ma.min(mc) as i64 - x0) as usize;
            let oy = (mb.min(md) as i64 - y0) as usize;
            ensure!(
                layers_unmodified
                    || [ox, oy, ir - il, ib - it]
                        .into_iter()
                        .all(|v| v.is_multiple_of(step)),
                "This crop crosses a subsampled channel's grid. Align the crop edges, or use the JPEG XL viewport crop (which retains outside pixels)."
            );
        }
        let coded_roi = large.then(|| {
            let a = source_pixel(orientation, il, it, w, h);
            let b = source_pixel(orientation, ir - 1, ib - 1, w, h);
            [
                a.0.min(b.0),
                a.1.min(b.1),
                a.0.max(b.0) + 1,
                a.1.max(b.1) + 1,
            ]
        });
        let fits_narrow = |depth| {
            matches!(
                depth,
                jxl_image::BitDepth::IntegerSample {
                    bits_per_sample: 1..=15
                }
            )
        };
        let narrow = large
            && m.modular_16bit_buffers
            && fits_narrow(m.bit_depth)
            && m.ec_info.iter().all(|ec| fits_narrow(ec.bit_depth));
        let channels = raw_modular(source, image.pool(), coded_roi, narrow)?;
        ensure!(
            channels.len() == channel_count
                && shifts.iter().enumerate().all(|(c, &shift)| {
                    let step = 1usize << shift;
                    channels.dimensions(c) == (fw.div_ceil(step), fh.div_ceil(step))
                }),
            "JPEG XL sample dimensions do not match the original layer"
        );
        writer::append_composed_layer(
            &mut result,
            &canvas,
            Frame {
                duration: frame.duration,
                timecode: frame.timecode,
                name: &frame.name,
                last: frame.is_last,
                rect: Some(rect),
                blending: &blends,
                reference: frame.save_as_reference,
                before_ct: frame.save_before_ct,
            },
            false,
            layer.map_or(&[], |v| &v.patches[..]),
            |c, x, y| {
                let step = 1usize << shifts[c];
                let (sx, sy) = source_pixel(orientation, il + x * step, it + y * step, w, h);
                let lx = ((sx as i64 - x0) as usize) / step;
                let ly = ((sy as i64 - y0) as usize) / step;
                channels.sample(c, lx, ly)
            },
        )?;
    }
    if composition.is_some() {
        let validation = canvas::decode(&result)?;
        ensure!(
            validation.num_loaded_frames() == count
                && validation.num_loaded_keyframes() == image.num_loaded_keyframes()
                && validation.width() as usize == canvas.w
                && validation.height() as usize == canvas.h,
            "Rewritten JPEG XL animation/patch structure failed readback"
        );
    }
    let (temp, mut file) = temporary(target)?;
    let gain = if crop.is_some() && count == 1 && m.animation.is_none() && !l.gray
        && matches!(m.bit_depth, jxl_image::BitDepth::IntegerSample { bits_per_sample: 1..=16 })
    {
        super::jxl_gain::crop_full_resolution(
            source_path, (w,h), [left,top,right,bottom], orientation as u8,
        ).ok().flatten()
    } else {
        None
    };
    crate::look::jxl_edited_metadata::rewrite_with_gain(
        source_path, std::io::Cursor::new(&result), &mut file, gain.as_deref(),
    )?;
    file.sync_all()?;
    drop(file);
    publish(&temp.0, target)
}

pub(super) enum RawPlanes {
    Narrow(Vec<jxl_oxide::AlignedGrid<i16>>),
    Wide(Vec<jxl_oxide::AlignedGrid<i32>>),
}

impl RawPlanes {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Narrow(v) => v.len(),
            Self::Wide(v) => v.len(),
        }
    }

    pub(super) fn dimensions(&self, c: usize) -> (usize, usize) {
        match self {
            Self::Narrow(v) => (v[c].width(), v[c].height()),
            Self::Wide(v) => (v[c].width(), v[c].height()),
        }
    }

    pub(super) fn sample(&self, c: usize, x: usize, y: usize) -> i32 {
        match self {
            Self::Narrow(v) => i32::from(v[c].buf()[y * v[c].width() + x]),
            Self::Wide(v) => v[c].buf()[y * v[c].width() + x],
        }
    }
}

pub(super) fn raw_modular(
    frame: &jxl_oxide::Frame,
    pool: &jxl_oxide::JxlThreadPool,
    coded_roi: Option<[usize; 4]>,
    narrow: bool,
) -> Result<RawPlanes> {
    macro_rules! decode {
        ($sample:ty, $plane:ident) => {{
            let global = frame
                .try_parse_lf_global::<$sample>()
                .context("Missing JPEG XL Modular global data")??;
            ensure!(
                !global.gmodular.is_partial(),
                "Incomplete JPEG XL Modular global data"
            );
            // Palette and squeeze can read or transform samples beyond the selected tiles.
            // For those streams decode the whole backing grid once, never a composed clone.
            let region = coded_roi.filter(|_| {
                !global.gmodular.modular.has_palette() && !global.gmodular.modular.has_squeeze()
            });
            let intersects = |i: usize, per_row: u32, dim: u32| {
                region.is_none_or(|[l, t, r, b]| {
                    let (per_row, dim) = (per_row as usize, dim as usize);
                    let (x, y) = ((i % per_row) * dim, (i / per_row) * dim);
                    x < r && x + dim > l && y < b && y + dim > t
                })
            };
            let ma = global.gmodular.ma_config;
            let mut modular = global
                .gmodular
                .modular
                .into_image()
                .context("Missing JPEG XL Modular image")?;
            let groups = modular.prepare_groups(frame.pass_shifts())?;
            let hdr = frame.header();
            for (i, group) in groups.lf_groups.into_iter().enumerate() {
                if !intersects(i, hdr.lf_groups_per_row(), hdr.lf_group_dim()) {
                    continue;
                }
                let decoded = frame
                    .try_parse_lf_group(None, ma.as_ref(), Some(group), i as u32)
                    .context("Missing JPEG XL low-frequency group")??;
                ensure!(!decoded.partial, "Incomplete JPEG XL low-frequency group");
            }
            for (pass, groups) in groups.pass_groups.into_iter().enumerate() {
                for (group, pixels) in groups.into_iter().enumerate() {
                    if pixels.is_empty()
                        || !intersects(group, hdr.groups_per_row(), hdr.group_dim())
                    {
                        continue;
                    }
                    let mut bits = frame
                        .pass_group_bitstream(pass as u32, group as u32)
                        .context("Missing JPEG XL Modular pass group")??;
                    ensure!(!bits.partial, "Incomplete JPEG XL Modular pass group");
                    jxl_frame::data::decode_pass_group_modular(
                        &mut bits.bitstream,
                        frame.header(),
                        ma.as_ref(),
                        pass as u32,
                        group as u32,
                        pixels,
                        false,
                        frame.alloc_tracker(),
                        pool,
                    )?;
                }
            }
            modular.prepare_subimage()?.finish(pool);
            Ok(RawPlanes::$plane(modular.into_image_channels()))
        }};
    }
    if narrow {
        decode!(i16, Narrow)
    } else {
        decode!(i32, Wide)
    }
}
