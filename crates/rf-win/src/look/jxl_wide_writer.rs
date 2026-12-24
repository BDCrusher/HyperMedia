//! Bounded lossless Modular writer for unsigned JPEG XL frames and planes.
//! Uses a constant zero predictor and a fixed canonical prefix code so the
//! 31-bit code values never pass through a float or a narrower signed type.
use anyhow::{Result, ensure};
use jxl_oxide::color::{ColourEncoding, Primaries, TransferFunction, WhitePoint};

use super::jxl_edit_limits::{MAX_OUTPUT, dimensions};
const GROUP: usize = 1024;
const LF_GROUP: usize = 8 * GROUP;

#[derive(Clone, Copy)]
pub(super) struct Colour {
    white: u32,
    primaries: u32,
    transfer: u32,
    intent: u32,
}

pub(super) fn colour(profile: &ColourEncoding) -> Option<Colour> {
    let ColourEncoding::Enum(p) = profile else {
        return None;
    };
    Some(Colour {
        white: match p.white_point {
            WhitePoint::D65 => 1,
            WhitePoint::E => 10,
            WhitePoint::Dci => 11,
            _ => return None,
        },
        primaries: match p.primaries {
            Primaries::Srgb => 1,
            Primaries::Bt2100 => 9,
            Primaries::P3 => 11,
            _ => return None,
        },
        transfer: match p.tf {
            TransferFunction::Bt709 => 1,
            TransferFunction::Linear => 8,
            TransferFunction::Srgb => 13,
            TransferFunction::Pq => 16,
            TransferFunction::Dci => 17,
            TransferFunction::Hlg => 18,
            _ => return None,
        },
        intent: p.rendering_intent as u32,
    })
}

#[derive(Default)]
pub(super) struct Bits {
    pub(super) bytes: Vec<u8>,
    bus: u64,
    buffered: u32,
}
impl Bits {
    pub(super) fn put(&mut self, value: u32, count: u32) {
        debug_assert!(count <= 32 && u64::from(value) < 1u64 << count);
        self.bus |= u64::from(value) << self.buffered;
        self.buffered += count;
        while self.buffered >= 8 {
            self.bytes.push(self.bus as u8);
            self.bus >>= 8;
            self.buffered -= 8;
        }
    }
    pub(super) fn align(&mut self) {
        if self.buffered != 0 {
            self.put(0, 8 - self.buffered);
        }
    }
    fn enumerated(&mut self, value: u32) {
        match value {
            0 | 1 => self.put(value, 2),
            2..=17 => {
                self.put(2, 2);
                self.put(value - 2, 4);
            }
            _ => {
                self.put(3, 2);
                self.put(value - 18, 6);
            }
        }
    }
    pub(super) fn size(&mut self, value: usize) {
        let v = value as u32 - 1;
        if v < 512 {
            self.put(0, 2);
            self.put(v, 9);
        } else if v < 8192 {
            self.put(1, 2);
            self.put(v, 13);
        } else {
            self.put(2, 2);
            self.put(v, 18);
        }
    }
}

pub(super) struct Canvas<'a> {
    pub w: usize,
    pub h: usize,
    pub depth: jxl_image::BitDepth,
    pub gray: bool,
    pub orientation: u16,
    pub profile: Option<Colour>,
    pub extras: &'a [jxl_image::ExtraChannelInfo],
    pub animation: Option<&'a jxl_image::AnimationHeader>,
}

#[derive(Default)]
pub(super) struct Frame<'a> {
    pub duration: u32,
    pub timecode: u32,
    pub name: &'a str,
    pub last: bool,
    pub rect: Option<[usize; 4]>, // x, y, width, height on the output canvas
    pub blending: &'a [jxl_oxide::frame::BlendingInfo], // color first, then extra planes
    pub reference: u32,
    pub before_ct: bool,
}

fn half(value: f32) -> Result<u32> {
    // Header fields come from binary16; this is the exact inverse, not a
    // general f32-to-f16 conversion.
    let bits = value.to_bits();
    let sign = (bits >> 16) & 0x8000;
    let abs = value.abs();
    if abs == 0.0 {
        return Ok(sign);
    }
    ensure!(
        value.is_finite() && abs <= 65_504.0,
        "Invalid JPEG XL spot ink"
    );
    if abs < 2f32.powi(-14) {
        Ok(sign | (abs * 16_777_216.0) as u32)
    } else {
        Ok(sign | ((((bits >> 23) & 255) - 112) << 10) | ((bits >> 13) & 1023))
    }
}

impl Bits {
    pub(super) fn u32_code(&mut self, value: u32, options: [(u32, u32); 4]) -> Result<()> {
        for (index, (base, n)) in options.into_iter().enumerate() {
            if value >= base && u64::from(value - base) < (1u64 << n) {
                self.put(index as u32, 2);
                self.put(value - base, n);
                return Ok(());
            }
        }
        anyhow::bail!("Value cannot be written in the JPEG XL header")
    }

    fn name(&mut self, value: &str) -> Result<()> {
        self.u32_code(value.len().try_into()?, [(0, 0), (0, 4), (16, 5), (48, 10)])?;
        for b in value.bytes() {
            self.put(u32::from(b), 8);
        }
        Ok(())
    }

    fn depth(&mut self, depth: jxl_image::BitDepth) -> Result<()> {
        use jxl_image::BitDepth::*;
        match depth {
            IntegerSample {
                bits_per_sample: bits @ 1..=31,
            } => {
                self.put(0, 1);
                self.u32_code(bits, [(8, 0), (10, 0), (12, 0), (1, 6)])
            }
            FloatSample {
                bits_per_sample: bits,
                exp_bits: exp @ 2..=8,
            } if (exp + 3..=exp + 24).contains(&bits) => {
                self.put(1, 1);
                self.u32_code(bits, [(32, 0), (16, 0), (24, 0), (1, 6)])?;
                self.put(exp - 1, 4);
                Ok(())
            }
            _ => anyhow::bail!("Invalid JPEG XL sample depth"),
        }
    }
}

fn extra_header(out: &mut Bits, ec: &jxl_image::ExtraChannelInfo) -> Result<()> {
    use jxl_image::ExtraChannelType::*;
    let kind = match ec.ty {
        Alpha { .. } => 0,
        Depth => 1,
        SpotColour { .. } => 2,
        SelectionMask => 3,
        Black => 4,
        Cfa { .. } => 5,
        Thermal => 6,
        Optional => 16,
        NonOptional => anyhow::bail!("Unrecognized required JPEG XL channel"),
    };
    out.put(0, 1);
    out.enumerated(kind);
    out.depth(ec.bit_depth)?;
    out.u32_code(ec.dim_shift, [(0, 0), (3, 0), (4, 0), (1, 3)])?;
    out.name(&ec.name)?;
    match ec.ty {
        Alpha { alpha_associated } => out.put(u32::from(alpha_associated), 1),
        SpotColour {
            red,
            green,
            blue,
            solidity,
        } => {
            for value in [red, green, blue, solidity] {
                out.put(half(value)?, 16);
            }
        }
        Cfa { cfa_channel } => out.u32_code(cfa_channel, [(1, 0), (0, 2), (3, 4), (19, 8)])?,
        _ => {}
    }
    Ok(())
}

pub(super) struct PreservedColor<'a> {
    pub encoded: &'a [u8],
    pub bundle: std::ops::Range<usize>,
    pub icc: std::ops::Range<usize>,
}

impl PreservedColor<'_> {
    fn append(&self, out: &mut Bits, range: std::ops::Range<usize>) -> Result<()> {
        let mut reader = jxl_bitstream::Bitstream::new(self.encoded);
        reader.skip_bits(range.start)?;
        let mut remaining = range.len();
        while remaining != 0 {
            let take = remaining.min(16);
            out.put(reader.read_bits(take)?, take as u32);
            remaining -= take;
        }
        Ok(())
    }
}

pub(super) fn header(canvas: &Canvas<'_>) -> Result<Vec<u8>> {
    write_header(canvas, None, None)
}

pub(super) fn header_with_color(
    canvas: &Canvas<'_>,
    tone: &jxl_oxide::color::ToneMapping,
    color: Option<PreservedColor<'_>>,
) -> Result<Vec<u8>> {
    write_header(canvas, Some(tone), color)
}

fn write_header(
    canvas: &Canvas<'_>,
    tone: Option<&jxl_oxide::color::ToneMapping>,
    color: Option<PreservedColor<'_>>,
) -> Result<Vec<u8>> {
    let &Canvas {
        w,
        h,
        depth,
        gray,
        orientation,
        profile,
        extras,
        animation,
    } = canvas;
    dimensions(w, h)?;
    ensure!(
        (1..=8).contains(&orientation),
        "Invalid JPEG XL orientation"
    );
    ensure!(
        extras.len() <= 8,
        "Exact JPEG XL export supports at most eight extra channels"
    );
    let mut out = Bits::default();
    out.put(0x0aff, 16);
    out.put(0, 1);
    out.size(h);
    out.put(0, 3);
    out.size(w);
    let tone = tone.filter(|t| {
        t.intensity_target != 255.0
            || t.min_nits != 0.0
            || t.relative_to_max_display
            || t.linear_below != 0.0
    });
    let fields = orientation != 1 || animation.is_some() || tone.is_some();
    out.put(0, 1);
    out.put(u32::from(fields), 1);
    if fields {
        out.put(u32::from(orientation) - 1, 3);
        out.put(0, 2); // no intrinsic size or preview
        out.put(u32::from(animation.is_some()), 1);
        if let Some(a) = animation {
            out.u32_code(a.tps_numerator, [(100, 0), (1000, 0), (1, 10), (1, 30)])?;
            out.u32_code(a.tps_denominator, [(1, 0), (1001, 0), (1, 8), (1, 10)])?;
            out.u32_code(a.num_loops, [(0, 0), (0, 3), (0, 16), (0, 32)])?;
            out.put(u32::from(a.have_timecodes), 1);
        }
    }
    out.depth(depth)?;
    out.put(0, 1); // wide Modular buffers
    out.u32_code(extras.len() as u32, [(0, 0), (1, 0), (2, 4), (1, 12)])?;
    for extra in extras {
        extra_header(&mut out, extra)?;
    }
    out.put(0, 1); // no XYB
    if let Some(color) = &color {
        color.append(&mut out, color.bundle.clone())?;
    } else {
        out.put(0, 1);
        out.put(0, 1); // explicit structured color; no embedded ICC
        let profile = profile.ok_or_else(|| anyhow::anyhow!("JPEG XL color profile missing"))?;
        out.enumerated(u32::from(gray));
        out.enumerated(profile.white);
        if !gray {
            out.enumerated(profile.primaries);
        }
        out.put(0, 1);
        out.enumerated(profile.transfer);
        out.enumerated(profile.intent);
    }
    if fields {
        out.put(u32::from(tone.is_none()), 1);
        if let Some(t) = tone {
            out.put(half(t.intensity_target)?, 16);
            out.put(half(t.min_nits)?, 16);
            out.put(u32::from(t.relative_to_max_display), 1);
            out.put(half(t.linear_below)?, 16);
        }
    }
    out.put(0, 2);
    out.put(1, 1); // no extensions; default upsampling weights
    if let Some(color) = &color {
        color.append(&mut out, color.icc.clone())?;
    }
    out.align();
    Ok(out.bytes)
}

pub(super) fn append_frame(
    stream: &mut Vec<u8>,
    canvas: &Canvas<'_>,
    frame: Frame<'_>,
    sample: impl FnMut(usize, usize, usize) -> i32,
) -> Result<()> {
    append_composed_layer(stream, canvas, frame, false, &[], sample)
}

pub(super) fn append_composed_layer(
    stream: &mut Vec<u8>,
    canvas: &Canvas<'_>,
    frame: Frame<'_>,
    reference_only: bool,
    patches: &[jxl_frame::data::PatchRef],
    mut sample: impl FnMut(usize, usize, usize) -> i32,
) -> Result<()> {
    use jxl_oxide::frame::BlendMode;
    let &Canvas {
        w: cw,
        h: ch,
        depth,
        gray,
        extras,
        animation,
        ..
    } = canvas;
    let [left, top, w, h] = frame.rect.unwrap_or([0, 0, cw, ch]);
    dimensions(w, h)?;
    ensure!(
        if reference_only {
            left == 0
                && top == 0
                && !frame.last
                && frame.before_ct
                && patches.is_empty()
                && frame.blending.is_empty()
        } else {
            (left <= cw && top <= ch && w <= cw - left && h <= ch - top)
                || (left == cw && top == 0 && w == 1 && h == 1)
        },
        "JPEG XL output frame is outside its canvas"
    );
    let cropped = (left, top, w, h) != (0, 0, cw, ch);
    let mode = frame
        .blending
        .first()
        .map_or(BlendMode::Replace, |f| f.mode);
    let resets = !cropped && mode == BlendMode::Replace;
    ensure!(
        frame.blending.is_empty() || frame.blending.len() == extras.len() + 1,
        "Unexpected JPEG XL blend layer count"
    );
    let mut planes = vec![(depth, 0); if gray { 1 } else { 3 }];
    planes.extend(extras.iter().map(|ec| (ec.bit_depth, ec.dim_shift)));
    ensure!(
        planes.iter().all(|&(_, shift)| shift <= 3),
        "Unsupported JPEG XL extra-plane sampling"
    );
    ensure!(
        stream.len() < MAX_OUTPUT,
        "JPEG XL output already reached the byte budget"
    );
    let budget = MAX_OUTPUT - stream.len();
    let mut group = Bits::default();
    if !patches.is_empty() {
        write_patches(&mut group, patches, extras, w, h)?;
    }
    group.put(1, 1);
    group.put(1, 1); // default dequantization, global tree present
    // Global MA tree: one zero-predictor leaf, all six distributions share a
    // single symbol 0. Leaf selector, offset and multiplier all encode zero.
    group.put(0, 1);
    group.put(1, 1);
    group.put(0, 2); // no LZ77; single cluster map
    group.put(1, 1);
    group.put(0, 4);
    group.put(0, 1); // prefix, split exponent 0, implicit one-symbol tree
    // Pixel alphabet: 64 symbols, each length 6. Code-length table only has
    // symbol 6, so all 64 lengths are implicit after the table.
    group.put(0, 1);
    group.put(1, 1);
    group.put(0, 4);
    fixed_uint_table(&mut group);
    group_header(&mut group);
    let across = w.div_ceil(GROUP);
    let down = h.div_ceil(GROUP);
    let mut sections = Vec::new();
    if across == 1 && down == 1 {
        pixels(&mut group, [0, 0, w, h], &planes, |_, _| true, &mut sample)?;
        group.align();
        sections.push(group.bytes);
    } else {
        // The first full-resolution channel exceeds the group dimensions.
        // Shift 1-2 planes follow the full-resolution pass groups; shift 3
        // is stored in the LF group. No full-resolution planes in LF global.
        group.align();
        sections.push(group.bytes);
        let mut used = sections[0].len();
        let has_lf_samples = planes.iter().any(|&(_, shift)| shift == 3);
        for gy in 0..h.div_ceil(LF_GROUP) {
            for gx in 0..w.div_ceil(LF_GROUP) {
                let mut low = Bits::default();
                if has_lf_samples {
                    let left = gx * LF_GROUP;
                    let top = gy * LF_GROUP;
                    group_header(&mut low);
                    pixels(
                        &mut low,
                        [left, top, (left + LF_GROUP).min(w), (top + LF_GROUP).min(h)],
                        &planes,
                        |_, shift| shift == 3,
                        &mut sample,
                    )?;
                    low.align();
                }
                used += low.bytes.len();
                ensure!(
                    used <= budget,
                    "Exact JPEG XL export exceeds the 256 MiB output budget"
                );
                sections.push(low.bytes);
            }
        }
        sections.push(Vec::new()); // empty HF global
        for gy in 0..down {
            for gx in 0..across {
                let left = gx * GROUP;
                let top = gy * GROUP;
                let mut part = Bits::default();
                group_header(&mut part);
                pixels(
                    &mut part,
                    [left, top, (left + GROUP).min(w), (top + GROUP).min(h)],
                    &planes,
                    |_, shift| shift < 3,
                    &mut sample,
                )?;
                part.align();
                used += part.bytes.len();
                ensure!(
                    used <= budget,
                    "Exact JPEG XL export exceeds the 256 MiB output budget"
                );
                sections.push(part.bytes);
            }
        }
    }

    let mut out = Bits::default();
    out.put(0, 1);
    out.put(if reference_only { 2 } else { 0 }, 2);
    out.put(1, 1); // Modular
    if patches.is_empty() {
        out.put(0, 2);
    } else {
        out.put(1, 2);
        out.put(1, 4); // compact u64 flags: 1 + 1 == PATCHES
    }
    out.put(0, 1);
    out.put(0, 2); // no color upsampling
    for _ in extras {
        out.put(0, 2); // no extra-channel upsampling
    }
    out.put(3, 2); // 1024px groups
    if !reference_only {
        out.put(0, 2); // one pass
    }
    out.put(u32::from(cropped), 1);
    if cropped {
        let options = [(0, 8), (256, 11), (2304, 14), (18688, 30)];
        if !reference_only {
            out.u32_code((left * 2) as u32, options)?;
            out.u32_code((top * 2) as u32, options)?;
        }
        for v in [w, h] {
            out.u32_code(v as u32, options)?;
        }
    }
    if reference_only {
        out.put(frame.reference, 2);
        out.put(1, 1); // before color transform; patch references only
    } else {
        for i in 0..=extras.len() {
            let blend = frame.blending.get(i);
            let mode = blend.map_or(BlendMode::Replace, |b| b.mode);
            out.u32_code(mode as u32, [(0, 0), (1, 0), (2, 0), (3, 2)])?;
            if let Some(b) = blend {
                if !extras.is_empty() && mode.use_alpha() {
                    out.u32_code(b.alpha_channel, [(0, 0), (1, 0), (2, 0), (3, 3)])?;
                }
                if (!extras.is_empty() && mode.use_alpha()) || mode == BlendMode::Mul {
                    out.put(u32::from(b.clamp), 1);
                }
            }
            if !resets {
                out.put(blend.map_or(0, |b| b.source), 2);
            }
        }
        if let Some(a) = animation {
            out.u32_code(frame.duration, [(0, 0), (1, 0), (0, 8), (0, 32)])?;
            if a.have_timecodes {
                out.put(frame.timecode, 32);
            }
        }
        out.put(u32::from(frame.last), 1);
        if !frame.last {
            out.put(frame.reference, 2);
            if resets && (frame.duration == 0 || frame.reference != 0) {
                out.put(u32::from(frame.before_ct), 1);
            }
        }
    }
    out.name(frame.name)?;
    out.put(0, 1);
    out.put(0, 1);
    out.put(0, 2);
    out.put(0, 2);
    out.put(0, 2); // no filters/extensions
    out.put(0, 1);
    out.align(); // unpermuted TOC
    for part in &sections {
        toc_length(&mut out, part.len() as u32);
    }
    out.align();
    let len = out.bytes.len() + sections.iter().map(Vec::len).sum::<usize>();
    ensure!(
        len <= budget,
        "Exact JPEG XL export exceeds the 256 MiB output budget"
    );
    let needed = stream.len() + len;
    if needed > stream.capacity() {
        let reserve = needed
            .max(stream.capacity().saturating_mul(2))
            .min(MAX_OUTPUT);
        stream.try_reserve_exact(reserve - stream.len())?;
    }
    stream.append(&mut out.bytes);
    for mut part in sections {
        stream.append(&mut part);
    }
    Ok(())
}

// A single clustered prefix histogram, same 64-symbol integer coding used
// by the Modular writer, with all ten patch contexts mapped to it.
fn write_patches(
    out: &mut Bits,
    refs: &[jxl_frame::data::PatchRef],
    extras: &[jxl_image::ExtraChannelInfo],
    w: usize,
    h: usize,
) -> Result<()> {
    let max_refs = (w * h / 16).min(1 << 24);
    ensure!(
        refs.len() <= max_refs
            && refs.iter().map(|r| r.patch_targets.len()).sum::<usize>() <= 4 * max_refs,
        "Selected JPEG XL area is too small to retain all clipped patch records exactly"
    );
    out.put(0, 1); // no LZ77
    out.put(1, 1); // simple cluster map
    out.put(0, 2); // all context IDs zero
    out.put(1, 1); // prefix, split exponent zero
    out.put(0, 4);
    fixed_uint_table(out);
    let nalpha = extras.iter().filter(|ec| ec.is_alpha()).count();
    let varint = |out: &mut Bits, v: u32| {
        if v == 0 {
            out.put(0, 6);
        } else {
            let tail = v.ilog2();
            out.put((tail + 1).reverse_bits() >> 26, 6);
            out.put(v - (1u32 << tail), tail);
        }
    };
    let signed = |v: i32| ((v as u32) << 1) ^ ((v >> 31) as u32);
    varint(out, refs.len() as u32);
    for entry in refs {
        ensure!(
            entry.ref_idx < 4
                && entry.width > 0
                && entry.height > 0
                && !entry.patch_targets.is_empty(),
            "Invalid rewritten JPEG XL patch reference"
        );
        for v in [
            entry.ref_idx,
            entry.x0,
            entry.y0,
            entry.width - 1,
            entry.height - 1,
            entry.patch_targets.len() as u32 - 1,
        ] {
            varint(out, v);
        }
        let mut previous = None;
        for target in &entry.patch_targets {
            ensure!(
                target.blending.len() == extras.len() + 1
                    && target.x >= 0
                    && target.y >= 0
                    && target.x as usize + entry.width as usize <= w
                    && target.y as usize + entry.height as usize <= h,
                "Rewritten JPEG XL patch lies outside its retained layer"
            );
            let (x, y) = (target.x, target.y);
            let (dx, dy) = previous.map_or((x as u32, y as u32), |(px, py)| {
                (signed(x - px), signed(y - py))
            });
            varint(out, dx);
            varint(out, dy);
            previous = Some((x, y));
            for blend in &target.blending {
                let mode = blend.mode as u32;
                varint(out, mode);
                if mode >= 4 && nalpha >= 2 {
                    varint(out, blend.alpha_channel);
                }
                if mode >= 3 {
                    varint(out, u32::from(blend.clamp));
                }
            }
        }
    }
    Ok(())
}

fn fixed_uint_table(out: &mut Bits) {
    out.put(1, 1);
    out.put(5, 4);
    out.put(31, 5);
    out.put(0, 2);
    for symbol in [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15] {
        if symbol == 6 {
            out.put(7, 4);
        } else {
            out.put(0, 2);
        }
    }
}

fn group_header(group: &mut Bits) {
    group.put(1, 1); // use global tree
    group.put(1, 1); // default weighted predictor
    group.put(0, 2); // no transforms
}

fn pixels(
    group: &mut Bits,
    rect: [usize; 4],
    planes: &[(jxl_image::BitDepth, u32)],
    include: impl Fn(usize, u32) -> bool,
    sample: &mut impl FnMut(usize, usize, usize) -> i32,
) -> Result<()> {
    let [left, top, right, bottom] = rect;
    let mut max_bits = 0usize;
    for (channel, &(depth, shift)) in planes.iter().enumerate() {
        if include(channel, shift) {
            let step = 1usize << shift;
            let samples =
                (right.div_ceil(step) - left / step) * (bottom.div_ceil(step) - top / step);
            // Zigzag + the prefix symbol needs at most depth + 6 bits.
            let depth = match depth {
                jxl_image::BitDepth::IntegerSample { bits_per_sample }
                | jxl_image::BitDepth::FloatSample {
                    bits_per_sample, ..
                } => bits_per_sample,
            };
            max_bits += samples * (depth as usize + 6);
        }
    }
    group.bytes.try_reserve_exact(max_bits.div_ceil(8) + 1)?;
    for (channel, &(depth, shift)) in planes.iter().enumerate() {
        if !include(channel, shift) {
            continue;
        }
        let step = 1usize << shift;
        use jxl_image::BitDepth::*;
        for y in (top / step)..bottom.div_ceil(step) {
            for x in (left / step)..right.div_ceil(step) {
                let n = sample(channel, x, y);
                let valid = match depth {
                    IntegerSample { bits_per_sample: k } => n >= 0 && (n as u32) < 1u32 << k,
                    FloatSample {
                        bits_per_sample: k, ..
                    } => k == 32 || (n as u32) < 1u32 << k,
                };
                ensure!(
                    valid,
                    "JPEG XL plane {channel} sample is outside the original depth at ({x}, {y})"
                );
                let v = ((n as u32) << 1) ^ ((n >> 31) as u32);
                if v == 0 {
                    group.put(0, 6);
                } else {
                    let tail = v.ilog2();
                    group.put((tail + 1).reverse_bits() >> 26, 6);
                    group.put(v - (1u32 << tail), tail);
                }
            }
        }
    }
    Ok(())
}

fn toc_length(out: &mut Bits, len: u32) {
    for (option, (base, width)) in [(0, 10), (1024, 14), (17408, 22), (4211712, 30)]
        .into_iter()
        .enumerate()
    {
        if (base..base + (1u32 << width)).contains(&len) {
            out.put(option as u32, 2);
            out.put(len - base, width);
            return;
        }
    }
    unreachable!("group sizes bounded by GROUP and channel count");
}
