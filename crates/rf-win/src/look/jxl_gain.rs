//! ISO 21496-1 adaptive HDR/SDR reconstruction for JPEG XL v0 jhgm boxes.
use anyhow::{Context, Result, ensure};
use exr::{math::Vec2, meta::attribute::Chromaticities};
use jxl::api::*;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

use super::gain_map::{Map, iso_bmff_map};

const SIG: &[u8; 12] = b"\0\0\0\x0cJXL \x0d\x0a\x87\x0a";
const MAX_INPUT: u64 = 64 << 20;
const MAX_AUX: u64 = 12 << 20;
const MAX_COMPRESSED_ICC: usize = 256 << 10;
const MAX_ICC: usize = 1 << 20;
const MAX_BASE_PIXELS: usize = 12_000_000;
const MAX_GAIN_PIXELS: usize = 2_000_000;
const WHITE_NITS: f32 = 203.;
type Mat = [[f32; 3]; 3];

struct Bundle<'a> {
    map: Map,
    alt: Option<JxlColorProfile>,
    nested: &'a [u8],
}

fn take<'a>(b: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    let part = b.get(..len).context("Truncated JPEG XL gain-map box")?;
    *b = &b[len..];
    Ok(part)
}

fn bundle(mut b: &[u8]) -> Result<Bundle<'_>> {
    ensure!(
        take(&mut b, 1)? == [0],
        "Unsupported JPEG XL gain-map box version"
    );
    let n = u16::from_be_bytes(take(&mut b, 2)?.try_into()?) as usize;
    ensure!(
        (5..=512).contains(&n),
        "Invalid JPEG XL gain metadata length"
    );
    let map = iso_bmff_map(take(&mut b, n)?)?;
    ensure!(
        map.head_base != map.head_alt,
        "JPEG XL gain map requires distinct base and alternate headroom"
    );
    let n = usize::from(take(&mut b, 1)?[0]);
    let encoded_color = take(&mut b, n)?;
    let icc_len = u32::from_be_bytes(take(&mut b, 4)?.try_into()?) as usize;
    ensure!(icc_len <= MAX_COMPRESSED_ICC, "JPEG XL alternate gain-map ICC exceeds its compressed budget");
    let encoded_icc = take(&mut b, icc_len)?;
    let alt = if !encoded_icc.is_empty() {
        let icc = JxlColorProfile::from_raw_bytes(&[], encoded_icc)?;
        if !encoded_color.is_empty()
            && JxlColorProfile::from_raw_bytes(encoded_color, encoded_icc).is_err()
        {
            // Older writers may supply both independent descriptors. Don't silently
            // pick a color space when the two descriptors disagree.
            let other = JxlColorProfile::from_raw_bytes(encoded_color, &[])?;
            ensure!(matrix(&icc)?.iter().flatten().zip(matrix(&other)?.iter().flatten())
                .all(|(a,b)| (a-b).abs() < 0.003), "Conflicting JPEG XL gain-map primaries");
        }
        Some(icc)
    } else if !encoded_color.is_empty() {
        Some(JxlColorProfile::from_raw_bytes(encoded_color, &[])?)
    } else {
        None
    };
    ensure!(
        b.starts_with(&[0xff, 0x0a]),
        "JPEG XL gain map must contain a raw still codestream"
    );
    Ok(Bundle {
        map,
        alt,
        nested: b,
    })
}

#[derive(Clone, Copy)]
struct Payload {
    start: u64,
    size: usize,
    compressed: bool,
}

fn scan(mut input: impl Read + Seek, len: u64) -> Result<Option<Payload>> {
    if len < SIG.len() as u64 || len > MAX_INPUT {
        return Ok(None);
    }
    let mut sig = [0; 12];
    input.read_exact(&mut sig)?;
    if &sig != SIG {
        return Ok(None);
    }
    let mut offset = 12u64;
    let mut found = None;
    for _ in 0..4096 {
        if offset == len {
            return Ok(found);
        }
        ensure!(len - offset >= 8, "Truncated JPEG XL container box");
        input.seek(SeekFrom::Start(offset))?;
        let mut h = [0; 8];
        input.read_exact(&mut h)?;
        let (size, head) = match u32::from_be_bytes(h[..4].try_into()?) {
            0 => (len - offset, 8),
            1 => {
                let mut large = [0; 8];
                input.read_exact(&mut large)?;
                (u64::from_be_bytes(large), 16)
            }
            n => (u64::from(n), 8),
        };
        ensure!(
            (head..=len - offset).contains(&size),
            "Invalid JPEG XL box size"
        );
        if &h[4..] == b"jhgm" {
            ensure!(
                found.is_none() && size - head <= MAX_AUX,
                "Duplicate or oversized JPEG XL gain-map box"
            );
            found = Some(Payload {
                start: offset + head,
                size: (size - head) as usize,
                compressed: false,
            });
        } else if &h[4..] == b"brob" && size - head >= 4 {
            let mut kind = [0; 4];
            input.read_exact(&mut kind)?;
            if &kind == b"jhgm" {
                ensure!(
                    found.is_none() && (5..=MAX_AUX + 4).contains(&(size - head)),
                    "Duplicate or oversized compressed JPEG XL gain-map box"
                );
                found = Some(Payload {
                    start: offset + head + 4,
                    size: (size - head - 4) as usize,
                    compressed: true,
                });
            }
        }
        offset += size;
    }
    anyhow::bail!("Too many JPEG XL container boxes")
}

fn brotli(input: &[u8], limit: usize, prefix: bool) -> Result<Vec<u8>> {
    use brotli_decompressor::{BrotliDecompressStream, BrotliResult, BrotliState, StandardAlloc};
    // Strict RFC 7932, excluding the optional larger-window extension.
    // Consume exactly one stream for rendering/export, and never allocate
    // outputs above MAX_AUX, even for tiny malicious expansion payloads.
    let mut state = BrotliState::new_strict(
        StandardAlloc::default(),
        StandardAlloc::default(),
        StandardAlloc::default(),
    );
    let mut available = input.len();
    let mut offset = 0;
    let mut total = 0;
    let mut data = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        let mut room = (limit - data.len() + usize::from(!prefix)).min(chunk.len());
        let mut used = 0;
        let status = BrotliDecompressStream(
            &mut available,
            &mut offset,
            input,
            &mut room,
            &mut used,
            &mut chunk,
            &mut total,
            &mut state,
        );
        ensure!(
            used <= limit - data.len(),
            "JPEG XL gain-map Brotli expansion exceeds the byte budget"
        );
        if data.capacity() - data.len() < used {
            let target = data
                .capacity()
                .saturating_mul(2)
                .min(limit)
                .max(data.len() + used);
            data.try_reserve_exact(target - data.len())?;
        }
        data.extend_from_slice(&chunk[..used]);
        match status {
            BrotliResult::ResultSuccess => {
                ensure!(
                    prefix || available == 0,
                    "Trailing bytes in JPEG XL gain-map Brotli stream"
                );
                return Ok(data);
            }
            BrotliResult::NeedsMoreOutput if prefix && data.len() == limit => return Ok(data),
            BrotliResult::NeedsMoreOutput if used != 0 => {}
            BrotliResult::NeedsMoreInput if prefix => return Ok(data),
            _ => anyhow::bail!("Invalid or truncated JPEG XL gain-map Brotli stream"),
        }
    }
}

pub(super) fn has_gain_box(path:&Path)->bool {
    let check=||->Result<bool>{
        let mut file=File::open(path)?;
        let len=file.metadata()?.len();
        Ok(scan(&mut file,len)?.is_some())
    };
    // A damaged/ambiguous gain box must not be silently dropped on resize.
    check().unwrap_or(true)
}

pub(super) fn hint(path: &Path) -> bool { hint_with_direction(path).is_some() }

fn hint_with_direction(path: &Path) -> Option<bool> {
    let read = || -> Result<Option<bool>> {
        let mut f = File::open(path)?;
        let len = f.metadata()?.len();
        let Some(payload) = scan(&mut f, len)? else {
            return Ok(None);
        };
        // Read only a bounded portion of the gain-map box, not the nested image.
        const PREFIX: usize = 777 + MAX_COMPRESSED_ICC;
        let mut bytes = vec![
            0;
            payload
                .size
                .min(if payload.compressed { PREFIX + (64 << 10) } else { PREFIX })
        ];
        f.seek(SeekFrom::Start(payload.start))?;
        f.read_exact(&mut bytes)?;
        if payload.compressed {
            bytes = brotli(&bytes, PREFIX, true)?;
        }
        let b = bundle(&bytes)?;
        if let Some(alt) = &b.alt {
            let _ = matrix(alt)?;
        }
        Ok(Some(b.map.head_base > b.map.head_alt))
    };
    read().ok().flatten()
}

fn multiply(m: Mat, v: [f32; 3]) -> [f32; 3] {
    m.map(|row| (0..3).map(|i| row[i] * v[i]).sum())
}

fn inverse(m: Mat) -> Result<Mat> {
    let [a, b, c] = m.map(|r| r.map(f64::from));
    let cross = |a: [f64; 3], b: [f64; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let cols = [cross(b, c), cross(c, a), cross(a, b)];
    let det = (0..3).map(|i| a[i] * cols[0][i]).sum::<f64>();
    ensure!(
        det.is_finite() && det.abs() > 1.0e-6,
        "Ambiguous gain-map color matrix"
    );
    Ok(std::array::from_fn(|i| {
        std::array::from_fn(|j| (cols[j][i] / det) as f32)
    }))
}

fn matrix_icc(bytes: &[u8]) -> Result<moxcms::ColorProfile> {
    ensure!(bytes.len() <= MAX_ICC, "JPEG XL gain-map ICC exceeds its decoded budget");
    let profile = moxcms::ColorProfile::new_from_slice(bytes)?;
    ensure!(profile.lut_a_to_b_perceptual.is_none() && profile.lut_a_to_b_colorimetric.is_none()
        && profile.lut_a_to_b_saturation.is_none() && profile.lut_b_to_a_perceptual.is_none()
        && profile.lut_b_to_a_colorimetric.is_none() && profile.lut_b_to_a_saturation.is_none(),
        "JPEG XL gain-map ICC needs a matrix RGB color space, not a LUT");
    super::gain_map::basis(&profile)?;
    Ok(profile)
}

fn matrix(profile: &JxlColorProfile) -> Result<Mat> {
    if let JxlColorProfile::Icc(bytes) = profile {
        let basis = super::gain_map::basis(&matrix_icc(bytes)?)?;
        let srgb = super::gain_map::basis(&moxcms::ColorProfile::new_srgb())?;
        return Ok((srgb.inverse() * basis).v.map(|r| r.map(|v| v as f32)));
    }
    let JxlColorProfile::Simple(JxlColorEncoding::RgbColorSpace {
        white_point,
        primaries,
        ..
    }) = profile
    else {
        anyhow::bail!("Gain-map color space needs a structured RGB profile")
    };
    let [(rx, ry), (gx, gy), (bx, by)] = match primaries {
        JxlPrimaries::SRGB => [(0.640, 0.330), (0.300, 0.600), (0.150, 0.060)],
        _ => primaries.to_xy_coords(),
    };
    let (wx, wy) = white_point.to_xy_coords();
    let c = Chromaticities {
        red: Vec2(rx, ry),
        green: Vec2(gx, gy),
        blue: Vec2(bx, by),
        white: Vec2(wx, wy),
    };
    super::hdr_viewer::chromaticities_to_rec709(c, c.white)
}

struct Raster {
    width: usize,
    height: usize,
    channels: usize,
    orientation: u8,
    samples: Vec<f32>,
}
impl Raster {
    fn sample(&self, x: usize, y: usize) -> [f32; 4] {
        let i = (y * self.width + x) * self.channels;
        if self.channels == 1 {
            return [self.samples[i], self.samples[i], self.samples[i], 1.];
        }
        [
            self.samples[i],
            self.samples[i + 1],
            self.samples[i + 2],
            *self
                .samples
                .get(i + 3)
                .filter(|_| self.channels == 4)
                .unwrap_or(&1.),
        ]
    }
}

fn raster(bytes: &[u8], gain: bool) -> Result<(Raster, JxlColorProfile)> {
    let cap = if gain {
        MAX_GAIN_PIXELS
    } else {
        MAX_BASE_PIXELS
    };
    let mut opts = JxlDecoderOptions::default();
    opts.sample_limit = Some(cap * 4 + 1);
    opts.adjust_orientation = false;
    opts.max_profile_level = ProfileLevel::Main10;
    opts.high_precision = true;
    opts.alpha_mode = AlphaMode::Unpremultiplied;
    let mut d = JxlDecoder::new(opts);
    let mut input = bytes;
    ensure!(
        d.process(&mut input, None, None)? == Event::BasicInfo,
        "Invalid JPEG XL image headers"
    );
    let info = d
        .basic_info()
        .context("Missing JPEG XL image layout")?
        .clone();
    let (w, h) = info.size;
    let pixels = w
        .checked_mul(h)
        .filter(|&n| (1..=cap).contains(&n))
        .context("JPEG XL gain-map pixel budget exceeded")?;
    ensure!(
        w <= 8192
            && h <= 8192
            && info.animation.is_none()
            && matches!(
                info.bit_depth,
                JxlBitDepth::Int {
                    bits_per_sample: 1..=16
                }
            ),
        "Unsupported JPEG XL gain-map image dimensions, animation or bit depth"
    );
    ensure!(
        if gain {
            info.extra_channels.is_empty()
        } else {
            info.extra_channels.len() <= 1
                && info
                    .extra_channels
                    .iter()
                    .all(|e| e.ec_type == ExtraChannel::Alpha)
        },
        "Unexpected JPEG XL gain-map extra channel"
    );
    let profile = d
        .embedded_color_profile()
        .context("Missing JPEG XL gain-map source profile")?
        .clone();
    let gray = matches!(
        &profile,
        JxlColorProfile::Simple(JxlColorEncoding::GrayscaleColorSpace { .. })
    );
    ensure!(!gray || gain, "JPEG XL gain-map base must use RGB color");
    ensure!(
        matches!(
            &profile,
            JxlColorProfile::Simple(
                JxlColorEncoding::RgbColorSpace { .. }
                    | JxlColorEncoding::GrayscaleColorSpace { .. }
            )
        ) || (!gain && matches!(&profile, JxlColorProfile::Icc(_))),
        "JPEG XL gain map needs an explicit RGB or grayscale profile"
    );
    let mut format = if gain {
        JxlPixelFormat::rgb_f32(0)
    } else {
        JxlPixelFormat::rgba_f32(info.extra_channels.len())
    };
    if gray {
        format.color_type = JxlColorType::Grayscale;
    }
    let channels = format.color_type.samples_per_pixel();
    d.set_pixel_format(format)?;
    ensure!(
        d.output_color_profile() == Some(&profile),
        "JPEG XL decoder changed gain-map sample encoding"
    );
    let n = pixels * channels;
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(n)
        .context("Could not allocate JPEG XL gain-map raster")?;
    samples.resize(n, 0.0f32);
    // The initialized f32 array is borrowed as bytes; all 32-bit float bit
    // patterns are valid and the decoder uses native endianness.
    let bytes = unsafe { std::slice::from_raw_parts_mut(samples.as_mut_ptr().cast::<u8>(), n * 4) };
    loop {
        let mut output = JxlOutputBuffer::new(bytes, h, w * channels * 4);
        match d.process(&mut input, Some(std::slice::from_mut(&mut output)), None)? {
            Event::FrameHeader => {}
            Event::FrameComplete {
                has_more_frames: false,
            } => break,
            _ => anyhow::bail!("Incomplete or multi-frame JPEG XL gain map"),
        }
    }
    ensure!(
        samples
            .iter()
            .all(|&v| v.is_finite() && (-0.25..=1.25).contains(&v)),
        "Invalid JPEG XL gain-map sample"
    );
    if channels == 4 {
        ensure!(
            samples.chunks_exact(4).all(|p| (0. ..=1.).contains(&p[3])),
            "Invalid JPEG XL gain-map alpha"
        );
    }
    Ok((
        Raster {
            width: w,
            height: h,
            channels,
            orientation: info.orientation as u8,
            samples,
        },
        profile,
    ))
}

fn pixel_xy(o: u8, x: usize, y: usize, w: usize, h: usize) -> (usize, usize) {
    match o {
        2 => (w - 1 - x, y),
        3 => (w - 1 - x, h - 1 - y),
        4 => (x, h - 1 - y),
        5 => (y, x),
        6 => (y, h - 1 - x),
        7 => (w - 1 - y, h - 1 - x),
        8 => (w - 1 - y, x),
        _ => (x, y),
    }
}

enum BaseTransfer {
    Structured(JxlTransferFunction),
    Icc(Box<[[f32; 4097]; 3]>),
}

fn icc_sdr_transfer(profile: &moxcms::ColorProfile) -> Result<BaseTransfer> {
    let mut curves = Box::new([[0.; 4097]; 3]);
    for (lut, curve) in curves.iter_mut().zip([&profile.red_trc,&profile.green_trc,&profile.blue_trc]) {
        let evaluator = curve.as_ref().context("Missing JPEG XL gain-map ICC transfer curve")?.make_linear_evaluator()?;
        let mut previous = -1.;
        for (i,result) in lut.iter_mut().enumerate() {
            let value = evaluator.evaluate_value(i as f32 / 4096.);
            ensure!((0. ..=1.01).contains(&value) && value >= previous,
                "JPEG XL gain-map ICC SDR curve is outside its expected range");
            *result = value;
            previous = value;
        }
        ensure!(lut[0] <= 0.001 && (lut[4096] - 1.).abs() <= 0.01, "Invalid JPEG XL gain-map ICC SDR endpoints");
    }
    Ok(BaseTransfer::Icc(curves))
}

pub(super) struct Image {
    base: Raster,
    gain: Raster,
    map: Map,
    transfer: BaseTransfer,
    base_to_709: Mat,
    base_to_work: Option<Mat>,
    work_to_709: Mat,
}

impl Image {
    pub(super) fn read(bytes: &[u8]) -> Result<Option<Self>> {
        let Some(payload) = scan(std::io::Cursor::new(bytes), bytes.len() as u64)? else {
            return Ok(None);
        };
        let start = payload.start as usize;
        let mut data = std::borrow::Cow::Borrowed(&bytes[start..start + payload.size]);
        if payload.compressed {
            data = std::borrow::Cow::Owned(brotli(&data, MAX_AUX as usize, false)?);
        }
        let b = bundle(&data)?;
        let (base, p) = raster(bytes, false)?;
        let (gain, _) = raster(b.nested, true)?;
        ensure!(
            gain.orientation == 1,
            "Nested JPEG XL gain-map orientation must be identity"
        );
        let base_to_709 = matrix(&p)?;
        let reverse = b.map.head_base > b.map.head_alt;
        let transfer = match &p {
            JxlColorProfile::Simple(JxlColorEncoding::RgbColorSpace { transfer_function, .. }) => {
                ensure!(if reverse {
                    *transfer_function == JxlTransferFunction::PQ
                } else {
                    matches!(transfer_function, JxlTransferFunction::SRGB | JxlTransferFunction::BT709
                        | JxlTransferFunction::Linear | JxlTransferFunction::Gamma(_))
                }, "Gain-map JPEG XL requires a PQ HDR base or a supported SDR base");
                if let JxlTransferFunction::Gamma(gamma) = transfer_function {
                    ensure!(gamma.is_finite() && *gamma > 0., "Invalid JPEG XL gain-map gamma");
                }
                BaseTransfer::Structured(transfer_function.clone())
            }
            JxlColorProfile::Icc(bytes) if !reverse => icc_sdr_transfer(&matrix_icc(bytes)?)?,
            _ => anyhow::bail!("JPEG XL gain-map base must use supported RGB color signaling"),
        };
        let alt = b.alt.as_ref().map(matrix).transpose()?;
        ensure!(
            !reverse || b.map.use_base_space || alt.is_some(),
            "Reverse JPEG XL gain map needs a known math color space"
        );
        let (work_to_709, base_to_work) = match (b.map.use_base_space, alt) {
            (false, Some(work)) => {
                let inv = inverse(work)?;
                let transform = std::array::from_fn(|r| {
                    std::array::from_fn(|c| (0..3).map(|k| inv[r][k] * base_to_709[k][c]).sum())
                });
                (work, Some(transform))
            }
            _ => (base_to_709, None),
        };
        Ok(Some(Self {
            base,
            gain,
            map: b.map,
            transfer,
            base_to_709,
            base_to_work,
            work_to_709,
        }))
    }

    pub(super) fn dimensions(&self) -> (u32, u32) {
        let (w, h) = (self.base.width as u32, self.base.height as u32);
        if self.base.orientation >= 5 {
            (h, w)
        } else {
            (w, h)
        }
    }

    pub(super) fn weight(&self, display_nits: f32) -> f32 {
        let weight = self.map.weight(display_nits);
        if self.map.head_base > self.map.head_alt {
            1. - weight
        } else {
            weight
        }
    }

    fn gain_at(&self, x: usize, y: usize) -> [f32; 3] {
        let axis = |v: usize, b: usize, g: usize| {
            (((v as f32 + 0.5) * g as f32 / b as f32) - 0.5).clamp(0., (g - 1) as f32)
        };
        let gx = axis(x, self.base.width, self.gain.width);
        let gy = axis(y, self.base.height, self.gain.height);
        let (x0, y0) = (gx as usize, gy as usize);
        let (x1, y1) = (
            (x0 + 1).min(self.gain.width - 1),
            (y0 + 1).min(self.gain.height - 1),
        );
        let [a, b, c, d] =
            [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| self.gain.sample(x, y));
        let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
        std::array::from_fn(|i| {
            lerp(
                lerp(a[i], b[i], gx.fract()),
                lerp(c[i], d[i], gx.fract()),
                gy.fract(),
            )
        })
    }

    pub(super) fn straight_nits(&self, x: u32, y: u32, weight: f32) -> ([f32; 3], f32) {
        let (x, y) = pixel_xy(
            self.base.orientation,
            x as usize,
            y as usize,
            self.base.width,
            self.base.height,
        );
        let [r, g, b, a] = self.base.sample(x, y);
        let rgb = [r, g, b].map(|v| v.clamp(0., 1.));
        let base = match &self.transfer {
            BaseTransfer::Icc(curves) => std::array::from_fn(|c| {
                let n = rgb[c] * 4096.;
                let i = n as usize;
                let j = (i + 1).min(4096);
                curves[c][i] + (curves[c][j] - curves[c][i]) * n.fract()
            }),
            BaseTransfer::Structured(transfer) => rgb.map(|v| {
            match transfer {
                JxlTransferFunction::SRGB => {
                    if v <= 0.04045 {
                        v / 12.92
                    } else {
                        ((v + 0.055) / 1.055).powf(2.4)
                    }
                }
                JxlTransferFunction::BT709 => {
                    if v < 0.081 {
                        v / 4.5
                    } else {
                        ((v + 0.099) / 1.099).powf(1. / 0.45)
                    }
                }
                JxlTransferFunction::PQ => {
                    super::decode::color::hdr_source_linear_nits([v; 3], 1, 16)[0] / WHITE_NITS
                }
                JxlTransferFunction::Gamma(gamma) => v.powf(1. / gamma),
                _ => v,
            }
            }),
        };
        // Public weight is the HDR rendition fraction in both directions.
        // Reverse maps keep HDR/SDR ratios, so their exponent is W - 1.
        let exponent = if self.map.head_base > self.map.head_alt {
            weight - 1.
        } else {
            weight
        };
        let rgb = if exponent == 0. {
            multiply(self.base_to_709, base)
        } else {
            let work = self.base_to_work.map_or(base, |m| multiply(m, base));
            multiply(
                self.work_to_709,
                self.map.apply(work, self.gain_at(x, y), exponent),
            )
        };
        (rgb.map(|v| v * WHITE_NITS), a)
    }

    pub(super) fn rec709_nits(&self, x: u32, y: u32, weight: f32) -> [f32; 3] {
        let (rgb, a) = self.straight_nits(x, y, weight);
        rgb.map(|v| v * a)
    }
}


pub(super) fn crop_full_resolution(
    path: &Path,
    (w, h): (usize, usize),
    [left, top, right, bottom]: [usize; 4],
    orientation: u8,
) -> Result<Option<Vec<u8>>> {
    use super::jxl_wide_writer as writer;
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let Some(payload) = scan(&mut file, len)? else { return Ok(None); };
    let mut data = vec![0; payload.size];
    file.seek(SeekFrom::Start(payload.start))?;
    file.read_exact(&mut data)?;
    if payload.compressed { data = brotli(&data, MAX_AUX as usize, false)?; }
    let b = bundle(&data)?;
    if let Some(alt) = &b.alt { let _ = matrix(alt)?; }
    let prefix = data.len() - b.nested.len();
    let header = super::jxl_uint_tiff::canvas::Header::parse(b.nested)?;
    let info = &header.image;
    let depth = match info.metadata.bit_depth {
        jxl_image::BitDepth::IntegerSample { bits_per_sample: 1..=16 } => info.metadata.bit_depth,
        _ => return Ok(None),
    };
    // A subsampled map has different half-pixel neighborhoods at new edges.
    // Don't preserve it by slicing and changing the authored HDR math.
    if (info.size.width as usize, info.size.height as usize) != (w, h)
        || info.metadata.orientation != 1 || info.metadata.xyb_encoded
        || info.metadata.animation.is_some() || !info.metadata.ec_info.is_empty()
    { return Ok(None); }
    let output = writer::Canvas {
        w: right-left, h: bottom-top, depth,
        gray: info.metadata.colour_encoding.colour_space() == jxl_oxide::color::ColourSpace::Grey,
        orientation: 1,
        profile: writer::colour(&info.metadata.colour_encoding),
        extras: &[],
        animation: None,
    };
    if output.profile.is_none() { return Ok(None); }
    let (gain, profile) = raster(b.nested, true)?;
    ensure!(gain.channels == if output.gray { 1 } else { 3 }, "Gain raster changed channel layout");
    let max = ((1u32 << depth.bits_per_sample()) - 1) as f32;
    // CSS/UI selection is in the transformed display coordinates; the inner
    // codestream follows the exact same orientation and crop as its base.
    let mut nested = writer::header_with_color(&output, &info.metadata.tone_mapping, None)?;
    writer::append_frame(&mut nested, &output, writer::Frame {
        duration:0, timecode:0, name:"",last:true,rect:None,
        blending:&[],reference:0,before_ct:false,
    }, |c,x,y| {
        let (sx,sy)=pixel_xy(orientation,left+x,top+y,w,h);
        (gain.samples[(sy*w+sx)*gain.channels+c]*max).round() as i32
    })?;
    if prefix.checked_add(nested.len()).is_none_or(|len| len > MAX_AUX as usize) { return Ok(None); }
    // Fail closed if the encoded gain plane or its signaling did not round-trip.
    let (round_trip, round_profile) = raster(&nested, true)?;
    ensure!(round_profile == profile && (round_trip.width,round_trip.height) == (output.w,output.h),
        "Edited gain raster changed its signaling or dimensions");
    for y in 0..output.h {
        for x in 0..output.w {
            let (sx,sy)=pixel_xy(orientation,left+x,top+y,w,h);
            let a=(sy*w+sx)*gain.channels;
            let z=(y*output.w+x)*gain.channels;
            ensure!(round_trip.samples[z..z+gain.channels] == gain.samples[a..a+gain.channels],
                "Edited gain raster changed normalized sample values");
        }
    }
    data.truncate(prefix);
    data.extend_from_slice(&nested);
    Ok(Some(data))
}

/// The authored alternative of a *reverse* gain map is preferable to tone
/// mapping the HDR base when presenting a normal SDR image.
pub(super) fn reverse_sdr(path: &Path, max_side: u32) -> Result<Option<super::decode::Decoded>> {
    if hint_with_direction(path) != Some(true) { return Ok(None); }
    let mut bytes = Vec::new();
    File::open(path)?.take(MAX_INPUT + 1).read_to_end(&mut bytes)?;
    let Some(img) = Image::read(&bytes)? else { return Ok(None); };
    let (width, height) = img.dimensions();
    let rgba = image::RgbaImage::from_fn(width, height, |x,y| {
        let (rgb, alpha) = img.straight_nits(x,y,0.);
        let [r,g,b] = rgb.map(|n| super::decode::color::srgb_byte(n / WHITE_NITS));
        image::Rgba([r,g,b,(alpha * 255.).round() as u8])
    });
    rf_core::diagnostics::label("image.codec", "JPEG XL (reverse gain map: authored SDR)");
    Ok(Some(super::decode::Decoded{
        source: super::decode::DecodedSource::Image,
        frames: vec![(super::decode::to_bgra(super::decode::shrink(rgba,max_side)),0)],
        orientation: img.base.orientation, exif:Vec::new(), width,height,
    }))
}
