//! Document color conversion for DirectLook's SDR canvas.
use image::{DynamicImage, RgbaImage};
use moxcms::{ColorProfile, Layout, TransformOptions};

/// A full-range, identity-matrix RGB PNG may declare its coding independently
/// of any embedded ICC profile. Do not treat video-range or YCbCr as RGB.
pub(in crate::look) fn png_cicp(bytes: &[u8]) -> Option<(u8, u8)> {
    png_cicp_reader(std::io::Cursor::new(bytes))
}

pub(super) fn png_cicp_reader(mut input: impl std::io::Read + std::io::Seek) -> Option<(u8, u8)> {
    let mut signature = [0; 8];
    input.read_exact(&mut signature).ok()?;
    if &signature != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    for _ in 0..1024 {
        let mut header = [0; 8];
        input.read_exact(&mut header).ok()?;
        let len = u32::from_be_bytes(header[..4].try_into().ok()?);
        match &header[4..] {
            b"IDAT" | b"IEND" => return None,
            b"cICP" if len == 4 => {
                let mut tag = [0; 4];
                input.read_exact(&mut tag).ok()?;
                return (tag[2] == 0 && tag[3] == 1).then_some((tag[0], tag[1]));
            }
            _ => {}
        }
        input.seek(std::io::SeekFrom::Current(i64::from(len) + 4)).ok()?;
    }
    None
}

pub(in crate::look) fn convert(
    img: &DynamicImage,
    icc: Option<&[u8]>,
    cicp: Option<(u8, u8)>,
) -> Option<RgbaImage> {
    match cicp {
        Some((primaries @ (1 | 9 | 12), transfer @ (16 | 18))) => {
            return Some(tone_map(img, primaries, transfer));
        }
        Some((1, 13)) => return None, // The raster is already sRGB.
        Some((12, 13)) => return convert_icc(img, &ColorProfile::new_display_p3()),
        Some((p @ (1 | 9 | 12), t @ (1 | 6 | 14 | 15))) | Some((p @ 9, t @ 13)) => {
            return Some(map_rgb16(img, |rgb| sdr_pixel(rgb, p, t)));
        }
        Some(_) => return None, // Don't honor a lower precedence ICC if cICP is unsupported.
        None => {}
    }
    let icc = icc.filter(|p| p.len() <= 4 * 1024 * 1024)?;
    let profile = ColorProfile::new_from_slice(icc).ok()?;
    convert_icc(img, &profile)
}

fn convert_icc(img: &DynamicImage, source: &ColorProfile) -> Option<RgbaImage> {
    // Work in the source's channel layout, including grayscale profiles.
    // Restore the input alpha explicitly rather than relying on profile semantics.
    let dest = ColorProfile::new_srgb();
    let (w, h) = (img.width(), img.height());
    let n = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    let output = match img {
        DynamicImage::ImageLuma16(buf) => {
            let tx = source
                .create_transform_16bit(
                    Layout::Gray,
                    &dest,
                    Layout::Rgba,
                    TransformOptions::default(),
                )
                .ok()?;
            let mut dst = vec![0u16; n];
            tx.transform(buf.as_raw(), &mut dst).ok()?;
            dst.chunks_exact(4)
                .flat_map(|rgb| {
                    [
                        quantize16(rgb[0]),
                        quantize16(rgb[1]),
                        quantize16(rgb[2]),
                        255,
                    ]
                })
                .collect()
        }
        DynamicImage::ImageLumaA16(buf) => {
            let tx = source
                .create_transform_16bit(
                    Layout::GrayAlpha,
                    &dest,
                    Layout::Rgba,
                    TransformOptions::default(),
                )
                .ok()?;
            let mut dst = vec![0u16; n];
            tx.transform(buf.as_raw(), &mut dst).ok()?;
            dst.chunks_exact(4)
                .zip(buf.as_raw().chunks_exact(2))
                .flat_map(|(rgb, src)| {
                    [
                        quantize16(rgb[0]),
                        quantize16(rgb[1]),
                        quantize16(rgb[2]),
                        quantize16(src[1]),
                    ]
                })
                .collect()
        }
        DynamicImage::ImageRgb16(buf) => {
            let f = source
                .create_transform_16bit(
                    Layout::Rgb,
                    &dest,
                    Layout::Rgba,
                    TransformOptions::default(),
                )
                .ok()?;
            let mut dst = vec![0u16; n];
            f.transform(buf.as_raw(), &mut dst).ok()?;
            dst.chunks_exact(4)
                .flat_map(|rgb| {
                    [
                        quantize16(rgb[0]),
                        quantize16(rgb[1]),
                        quantize16(rgb[2]),
                        255,
                    ]
                })
                .collect()
        }
        DynamicImage::ImageRgba16(buf) => {
            let f = source
                .create_transform_16bit(
                    Layout::Rgba,
                    &dest,
                    Layout::Rgba,
                    TransformOptions::default(),
                )
                .ok()?;
            // Many megapixels may carry an ICC profile. Reuse a small
            // transform buffer instead of holding a second wide raster.
            let mut rgba = Vec::with_capacity(n);
            let mut scratch = [0u16; 8192];
            for src in buf.as_raw().chunks(scratch.len()) {
                let dst = &mut scratch[..src.len()];
                f.transform(src, dst).ok()?;
                rgba.extend(dst.chunks_exact(4).zip(src.chunks_exact(4))
                    .flat_map(|(rgb, px)| [quantize16(rgb[0]), quantize16(rgb[1]),
                        quantize16(rgb[2]), quantize16(px[3])]));
            }
            rgba
        }
        _ => {
            let (layout, buf, alpha): (Layout, &[u8], Option<usize>) = match img {
                DynamicImage::ImageLuma8(p) => (Layout::Gray, p.as_raw(), None),
                DynamicImage::ImageLumaA8(p) => (Layout::GrayAlpha, p.as_raw(), Some(1)),
                DynamicImage::ImageRgb8(p) => (Layout::Rgb, p.as_raw(), None),
                DynamicImage::ImageRgba8(p) => (Layout::Rgba, p.as_raw(), Some(3)),
                _ => return None,
            };
            let f = source
                .create_transform_8bit(layout, &dest, Layout::Rgba, TransformOptions::default())
                .ok()?;
            let mut dst = vec![0; n];
            f.transform(buf, &mut dst).ok()?;
            for (i, p) in dst.chunks_exact_mut(4).enumerate() {
                p[3] = alpha.map_or(255, |a| buf[i * (a + 1) + a]);
            }
            dst
        }
    };
    RgbaImage::from_raw(w, h, output)
}

fn quantize16(x: u16) -> u8 {
    ((u32::from(x) + 128) / 257) as u8
}

fn decode_hdr(e: f32, transfer: u8) -> f32 {
    if transfer == 16 {
        // SMPTE ST 2084 EOTF, absolute cd/mÂ² (10,000 nit mastering scale).
        let p = e.powf(32.0 / 2523.0);
        10_000.0
            * ((p - 3424.0 / 4096.0).max(0.0) / (2413.0 / 128.0 - (2392.0 / 128.0) * p))
                .powf(16384.0 / 2610.0)
    } else if e <= 0.5 {
        e * e / 3.0
    } else {
        // ARIB STD-B67 inverse OETF; OOTF applied per pixel below.
        (((e - 0.559_910_7) / 0.178_832_77).exp() + 0.284_668_92) / 12.0
    }
}

fn dot(a: [f32; 3], x: [f32; 3]) -> f32 {
    a[0] * x[0] + a[1] * x[1] + a[2] * x[2]
}

pub(in crate::look) fn hdr_linear_nits(rgb: [f32; 3], primaries: u8, transfer: u8) -> [f32; 3] {
    linear_primaries_to_srgb(hdr_source_linear_nits(rgb,primaries,transfer), primaries)
}

/// Decode PQ/HLG into display-referred nits in the original primaries.
pub(in crate::look) fn hdr_source_linear_nits(rgb: [f32; 3], primaries: u8, transfer: u8) -> [f32; 3] {
    apply_hdr_ootf(rgb.map(|n| decode_hdr(n, transfer)), primaries, transfer)
}

fn apply_hdr_ootf(mut rgb: [f32; 3], primaries: u8, transfer: u8) -> [f32; 3] {
    if transfer == 18 {
        let luma = match primaries {
            9 => [0.2627, 0.6780, 0.0593],
            12 => [0.2290, 0.6917, 0.0793],
            _ => [0.2126, 0.7152, 0.0722],
        };
        let scale = 1_000.0 * dot(luma, rgb).max(0.0).powf(0.2);
        rgb = rgb.map(|n| n * scale);
    }
    rgb
}

fn linear_primaries_to_srgb(rgb: [f32; 3], primaries: u8) -> [f32; 3] {
    match primaries {
        9 => [
            dot([1.66049, -0.58764, -0.07285], rgb),
            dot([-0.12455, 1.13290, -0.00835], rgb),
            dot([-0.01815, -0.10058, 1.11873], rgb),
        ],
        12 => [
            dot([1.22494, -0.22494, 0.0], rgb),
            dot([-0.04206, 1.04206, 0.0], rgb),
            dot([-0.01964, -0.07864, 1.09828], rgb),
        ],
        _ => rgb,
    }
}

pub(in crate::look) fn srgb_byte(linear: f32) -> u8 {
    let l = linear.clamp(0.0, 1.0);
    let encoded = if l <= 0.003_130_8 {
        12.92 * l
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round() as u8
}

fn sdr_pixel(rgb: [f32; 3], primaries: u8, transfer: u8) -> [u8; 3] {
    // H.273 transfer codes: BT.709/170M, BT.2020 10-/12-bit and sRGB.
    // Decode the transfer before transforming the D65 primary matrix.
    let linear = rgb.map(|v| {
        if transfer == 13 {
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        } else {
            let (alpha, beta) = (1.099_296_8, 0.018_053_97);
            if v < 4.5 * beta { v / 4.5 } else { ((v + alpha - 1.0) / alpha).powf(1.0 / 0.45) }
        }
    });
    linear_primaries_to_srgb(linear, primaries).map(srgb_byte)
}

fn tone_map_pixel(rgb: [f32; 3], primaries: u8, transfer: u8) -> [u8; 3] {
    tone_map_nits(hdr_linear_nits(rgb, primaries, transfer))
}

pub(in crate::look) fn tone_map_nits(srgb: [f32; 3]) -> [u8; 3] {
    // Luminance-preserving soft shoulder above SDR mid-high range; shift
    // out-of-gamut components toward gray instead of hard-clipping saturation.
    let y = dot([0.2126, 0.7152, 0.0722], srgb).max(0.0) / 200.0;
    let mapped = if y <= 0.7 {
        y
    } else {
        0.7 + 0.3 * ((y - 0.7) / (y - 0.4))
    };
    if y <= f32::EPSILON {
        return [0; 3];
    }
    let rgb = srgb.map(|v| v * (mapped / (y * 200.0)));
    let saturation = rgb.into_iter().fold(1.0f32, |sat, v| {
        if v < 0.0 {
            sat.min(mapped / (mapped - v))
        } else if v > 1.0 {
            sat.min((1.0 - mapped) / (v - mapped))
        } else {
            sat
        }
    });
    rgb.map(|v| srgb_byte(mapped + (v - mapped) * saturation))
}

pub(super) fn tone_map(img: &DynamicImage, primaries: u8, transfer: u8) -> RgbaImage {
    if let Some(src) = img.as_rgba16() && src.as_raw().len() >= 65536 {
        use std::sync::OnceLock;
        static PQ: OnceLock<Vec<f32>> = OnceLock::new();
        static HLG: OnceLock<Vec<f32>> = OnceLock::new();
        let lut = if transfer == 16 { &PQ } else { &HLG };
        // One exact entry for every input code, not interpolated or reduced
        // precision. Keep the same matrix, OOTF, gamut map and quantization.
        let lut = lut.get_or_init(|| (0..=65535).map(|v| decode_hdr(v as f32 / 65535.0, transfer)).collect());
        let out = src.as_raw().chunks_exact(4).flat_map(|p| {
            let linear = [lut[p[0] as usize], lut[p[1] as usize], lut[p[2] as usize]];
            let [r, g, b] = tone_map_nits(linear_primaries_to_srgb(apply_hdr_ootf(linear, primaries, transfer), primaries));
            [r, g, b, quantize16(p[3])]
        }).collect();
        return RgbaImage::from_raw(src.width(), src.height(), out).expect("same RGBA dimensions");
    }
    map_rgb16(img, |rgb| tone_map_pixel(rgb, primaries, transfer))
}

fn map_rgb16(img: &DynamicImage, map: impl Fn([f32; 3]) -> [u8; 3]) -> RgbaImage {
    // Borrow already-RGBA16 sources instead of allocating a second full image.
    let owned;
    let src = match img.as_rgba16() {
        Some(src) => src,
        None => {
            owned = img.to_rgba16();
            &owned
        }
    };
    RgbaImage::from_fn(src.width(), src.height(), |x, y| {
        let [r, g, b, a] = src.get_pixel(x, y).0;
        let [r, g, b] = map([r, g, b].map(|v| f32::from(v) / 65535.0));
        image::Rgba([r, g, b, quantize16(a)])
    })
}

// Build once per animation rather than reconstructing an ICC transform for every frame.
pub(super) struct AnimationColor {
    icc: Option<std::sync::Arc<moxcms::Transform8BitExecutor>>,
    coded: Option<(u8, u8)>,
}

impl AnimationColor {
    pub(super) fn new(icc: Option<&[u8]>, cicp: Option<(u8, u8)>) -> Self {
        let (profile, coded) = match cicp {
            Some((p @ (1 | 9 | 12), t @ (1 | 6 | 14 | 15 | 16 | 18))) | Some((p @ 9, t @ 13)) => {
                (None, Some((p, t)))
            }
            Some((12, 13)) => (Some(ColorProfile::new_display_p3()), None),
            Some(_) => (None, None),
            None => (
                icc.filter(|p| p.len() <= 4 * 1024 * 1024)
                    .and_then(|p| ColorProfile::new_from_slice(p).ok()),
                None,
            ),
        };
        let icc = profile.and_then(|profile| {
            profile
                .create_transform_8bit(
                    Layout::Rgba,
                    &ColorProfile::new_srgb(),
                    Layout::Rgba,
                    TransformOptions::default(),
                )
                .ok()
        });
        Self { icc, coded }
    }

    pub(super) fn is_active(&self) -> bool {
        self.icc.is_some() || self.coded.is_some()
    }

    pub(super) fn apply_bgra(&self, data: &mut [u8]) {
        if let Some((p, t)) = self.coded {
            for pixel in data.chunks_exact_mut(4) {
                let source = [pixel[2], pixel[1], pixel[0]].map(|v| f32::from(v) / 255.0);
                let [r, g, b] = if matches!(t, 16 | 18) {
                    tone_map_pixel(source, p, t)
                } else {
                    sdr_pixel(source, p, t)
                };
                pixel[..3].copy_from_slice(&[b, g, r]);
            }
        } else if let Some(icc) = &self.icc {
            // Bound temporary storage independent of total animation/frame size.
            let mut rgba = [0; 4096];
            let mut converted = [0; 4096];
            for chunk in data.chunks_mut(rgba.len()) {
                let rgba = &mut rgba[..chunk.len()];
                let converted = &mut converted[..chunk.len()];
                for (src, dst) in chunk.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
                    dst.copy_from_slice(&[src[2], src[1], src[0], src[3]]);
                }
                if icc.transform(rgba, converted).is_err() {
                    return;
                }
                for (src, dst) in converted.chunks_exact(4).zip(chunk.chunks_exact_mut(4)) {
                    dst[..3].copy_from_slice(&[src[2], src[1], src[0]]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_hdr_lookup_agrees_with_reference_for_pq_and_hlg() {
        let src = image::ImageBuffer::from_fn(257, 71, |x,y| {
            image::Rgba([(x*251+y*139) as u16, (x*499+y*167) as u16,
                (x*883+y*347) as u16, (x*129+y*197) as u16])
        });
        let img = DynamicImage::ImageRgba16(src);
        for p in [1, 9, 12] {
            for t in [16, 18] {
                let slow = map_rgb16(&img, |rgb| tone_map_pixel(rgb,p,t));
                assert_eq!(tone_map(&img,p,t), slow, "primaries {p}, transfer {t}");
            }
        }
    }

    #[test]
    fn manages_16_bit_grayscale_alpha() {
        let source = DynamicImage::ImageLumaA16(image::ImageBuffer::from_pixel(
            1,
            1,
            image::LumaA([32768u16, 45000]),
        ));
        let profile = ColorProfile::new_gray_with_gamma(1.0).encode().unwrap();
        let dst = convert(&source, Some(&profile), None).unwrap();
        let [r, g, b, a] = dst.get_pixel(0, 0).0;
        assert_eq!(r, g);
        assert_eq!(g, b);
        assert!(r > 128);
        assert_eq!(a, quantize16(45000));
    }

    #[test]
    fn animation_uses_the_same_profile_transform_without_changing_alpha() {
        let profile = ColorProfile::new_display_p3().encode().unwrap();
        let transform = AnimationColor::new(Some(&profile), None);
        let source = [98, 128, 153, 71];
        let mut frame = source.repeat(1100); // cross the scratch chunk boundary
        transform.apply_bgra(&mut frame);
        assert_ne!(frame[..3], source[..3]);
        assert_eq!(frame[3], 71);
        assert_eq!(frame[..4], frame[frame.len() - 4..]);

        let hdr = AnimationColor::new(None, Some((9, 16)));
        let mut frame = [128, 128, 128, 71];
        hdr.apply_bgra(&mut frame);
        assert_ne!(frame[0], 128);
        assert_eq!(frame[3], 71);
    }

    #[test]
    fn converts_full_range_sdr_cicp_in_still_and_animation() {
        // Neutral BT.709 code 0.5 is approximately 0.260 in linear light,
        // approximately 140 in the sRGB byte curve, not the original 128.
        let gray = sdr_pixel([0.5; 3], 1, 1);
        assert_eq!(gray, [139; 3]);

        let before = image::Rgba([190, 127, 60, 71]);
        let image = DynamicImage::ImageRgba8(RgbaImage::from_pixel(1, 1, before));
        for (p, t) in [(1, 1), (9, 14), (9, 15), (9, 13)] {
            let still = convert(&image, None, Some((p, t))).unwrap();
            let after = still.get_pixel(0, 0).0;
            let mut animation = [before[2], before[1], before[0], before[3]];
            AnimationColor::new(None, Some((p, t))).apply_bgra(&mut animation);
            assert_ne!(after[..3], before.0[..3]);
            assert_eq!(animation, [after[2], after[1], after[0], 71]);
            assert_eq!(after[3], 71);
        }
    }

    #[test]
    fn honors_only_full_range_rgb_png_cicp() {
        let png = |matrix, full| {
            let mut data = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x04cICP".to_vec();
            data.extend([9, 16, matrix, full, 0, 0, 0, 0]);
            data
        };
        assert_eq!(png_cicp(&png(0, 1)), Some((9, 16)));
        assert_eq!(png_cicp(&png(9, 1)), None);
        assert_eq!(png_cicp(&png(0, 0)), None);
    }

    #[test]
    fn hdr_reference_points_and_monotonic_gray() {
        assert!((decode_hdr(0.5080784, 16) - 100.0).abs() < 0.02);
        assert!((decode_hdr(1.0, 16) - 10_000.0).abs() < 0.1);
        assert!((decode_hdr(1.0, 18) - 1.0).abs() < 0.00001);
        for transfer in [16, 18] {
            let sample = |t| tone_map_pixel([t; 3], 9, transfer);
            assert_eq!(sample(0.0), [0; 3]);
            assert!(sample(0.25) < sample(0.50));
            assert!(sample(0.50) < sample(0.75));
            assert!(sample(0.75) < sample(1.0));
        }
    }

    #[test]
    fn p3_to_srgb_is_a_real_transform_and_preserves_alpha() {
        let rgba = image::RgbaImage::from_pixel(1, 1, image::Rgba([153, 128, 98, 71]));
        let converted = convert(
            &DynamicImage::ImageRgba8(rgba.clone()),
            None,
            Some((12, 13)),
        )
        .unwrap();
        assert_ne!(
            &converted.get_pixel(0, 0).0[..3],
            &rgba.get_pixel(0, 0).0[..3]
        );
        assert_eq!(converted.get_pixel(0, 0).0[3], 71);
    }
}
