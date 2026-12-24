//! Bounded, ICC-managed JPEG XL CMYK still preview.
use anyhow::{Context, bail, ensure};
use jxl::api::*;
use moxcms::{ColorProfile, DataColorSpace, Layout, RenderingIntent, TransformOptions};
use std::{fs::File, io::Read, path::Path};
const HEADER_LIMIT: u64 = 4 * 1024 * 1024;
const MAX_INPUT: u64 = 64 * 1024 * 1024;
const MAX_PIXELS: usize = 4_194_304;
const ICC_LIMIT: usize = 4 * 1024 * 1024;

fn decoder_options() -> JxlDecoderOptions {
    let mut o = JxlDecoderOptions::default();
    o.max_profile_level = ProfileLevel::Main10;
    o.sample_limit = Some(64 * 1024 * 1024);
    o.alpha_mode = AlphaMode::AsIs;
    o.high_precision = true;
    o.render_spot_colors = false;
    o
}

pub fn has_cmyk_profile(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut bytes = Vec::new();
    for cap in [32 * 1024, 256 * 1024, HEADER_LIMIT as usize] {
        let need = (cap - bytes.len()) as u64;
        if file.by_ref().take(need).read_to_end(&mut bytes).is_err() {
            return false;
        }
        let mut input = bytes.as_slice();
        let mut d = JxlDecoder::new(decoder_options());
        match d.process(&mut input, None, None) {
            Ok(Event::BasicInfo) => {
                return d
                    .embedded_color_profile()
                    .is_some_and(JxlColorProfile::is_cmyk);
            }
            Ok(Event::NeedMoreInput { .. }) if bytes.len() == cap => {}
            _ => return false,
        }
    }
    false
}

pub(super) struct Preview {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub orientation: u8,
}
pub(super) fn decode(path: &Path) -> anyhow::Result<Preview> {
    decode_with_cms(path, None)
}

pub(super) fn decode_with_cms(path: &Path, bin: Option<&Path>) -> anyhow::Result<Preview> {
    let file = File::open(path)?;
    ensure!(
        file.metadata()?.len() <= MAX_INPUT,
        "CMYK JPEG XL exceeds the compressed input limit"
    );
    let mut data = Vec::new();
    file.take(MAX_INPUT + 1).read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 <= MAX_INPUT,
        "CMYK JPEG XL exceeds the compressed input limit"
    );
    let mut input = data.as_slice();
    let mut d = JxlDecoder::new(decoder_options());
    ensure!(
        d.process(&mut input, None, None)? == Event::BasicInfo,
        "Missing CMYK JPEG XL header"
    );
    let info = d.basic_info().context("Missing CMYK JPEG XL dimensions")?;
    ensure!(
        info.uses_original_profile && info.animation.is_none(),
        "CMYK JPEG XL preview requires one still encoded in its original profile"
    );
    let (w, h) = info.size;
    let orientation = info.orientation as u8;
    let len = w
        .checked_mul(h)
        .filter(|&n| (1..=MAX_PIXELS).contains(&n) && w <= 8192 && h <= 8192)
        .context("CMYK JPEG XL exceeds the preview canvas budget")?;
    ensure!(
        info.extra_channels
            .iter()
            .filter(|e| e.ec_type == ExtraChannel::Black)
            .count()
            == 1,
        "CMYK JPEG XL must contain one actual Black plane"
    );
    ensure!(
        !info
            .extra_channels
            .iter()
            .any(|e| e.ec_type == ExtraChannel::SpotColor),
        "CMYK plus spot-ink composite is not supported"
    );
    let alpha_indices: Vec<_> = info
        .extra_channels
        .iter()
        .enumerate()
        .filter(|(_, e)| e.ec_type == ExtraChannel::Alpha)
        .collect();
    ensure!(
        alpha_indices.len() <= 1 && alpha_indices.iter().all(|(_, e)| !e.alpha_associated),
        "CMYK associated or multiple alpha channels are not supported"
    );
    let alpha_index = alpha_indices.first().map(|(i, _)| *i);
    let profile = d
        .embedded_color_profile()
        .filter(|p| p.is_cmyk())
        .context("No authentic CMYK profile")?;
    let JxlColorProfile::Icc(icc) = profile else {
        bail!("No embedded CMYK ICC profile")
    };
    ensure!(
        icc.len() <= ICC_LIMIT,
        "CMYK ICC profile exceeds the size limit"
    );
    let icc = icc.clone();
    let profile = ColorProfile::new_from_slice(&icc)?;
    ensure!(
        profile.color_space == DataColorSpace::Cmyk,
        "ICC profile has an incompatible color model"
    );
    let mut fmt = JxlPixelFormat::cmyk8(info.extra_channels.len());
    fmt.color_data_format = Some(JxlDataFormat::f32());
    if let Some(index) = alpha_index {
        fmt.extra_channel_format[index] = Some(JxlDataFormat::f32());
    }
    d.set_pixel_format(fmt)?;
    let mut cmyk = vec![f32::NAN; len * 4];
    let mut alpha = alpha_index.map(|_| vec![f32::NAN; len]);
    let mut decoded = false;
    for _ in 0..2048 {
        let mut outputs = vec![JxlOutputBuffer::new(samples_to_bytes(&mut cmyk), h, w * 16)];
        if let Some(alpha) = &mut alpha {
            outputs.push(JxlOutputBuffer::new(samples_to_bytes(alpha), h, w * 4));
        }
        match d.process(&mut input, Some(&mut outputs), None)? {
            Event::FrameHeader => {}
            Event::FrameComplete {
                has_more_frames: false,
            } => {
                decoded = true;
                break;
            }
            _ => bail!("CMYK JPEG XL did not produce one complete still"),
        }
    }
    ensure!(decoded, "CMYK JPEG XL preview exceeded its frame budget");
    ensure!(
        cmyk.iter().all(|v| v.is_finite())
            && alpha
                .as_ref()
                .is_none_or(|a| a.iter().all(|v| v.is_finite())),
        "CMYK JPEG XL produced incomplete/nonfinite samples"
    );
    if let Some(bin) = bin
        && let Ok(rgba) = super::jxl_animation_export::cmyk_to_srgb(
            bin, &icc, &mut cmyk, alpha.as_deref())
    {
        rf_core::diagnostics::label("image.cmyk_cms", "bundled libjxl");
        return Ok(Preview { width: w as u32, height: h as u32, rgba, orientation });
    }
    rf_core::diagnostics::label("image.cmyk_cms", "native ICC fallback");
    let mut opts = TransformOptions::default();
    opts.rendering_intent = RenderingIntent::RelativeColorimetric;
    let tx =
        profile.create_transform_f32(Layout::Rgba, &ColorProfile::new_srgb(), Layout::Rgb, opts)?;

    // ICC color conversion is bounded in-place on the input, with a small
    // reusable RGB output slab; the preview carries straight alpha.
    let bit = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    let mut rgba = Vec::with_capacity(len * 4);
    let mut rgb = [0.; 2048 * 3];
    for (chunk, pixels) in cmyk.chunks_mut(2048 * 4).enumerate() {
        for sample in pixels.iter_mut() {
            // The JPEG XL CMYK convention is inverted relative to ICC:
            // 1 is no ink in JPEG XL; 0 is no ink at the ICC transform.
            *sample = 1. - sample.clamp(0., 1.);
        }
        let rgb = &mut rgb[..pixels.len() / 4 * 3];
        tx.transform(pixels, rgb)?;
        for (i, pixel) in rgb.chunks_exact(3).enumerate() {
            rgba.extend_from_slice(&[
                bit(pixel[0]),
                bit(pixel[1]),
                bit(pixel[2]),
                alpha.as_ref().map_or(255, |a| bit(a[chunk * 2048 + i])),
            ]);
        }
    }
    Ok(Preview {
        width: w as u32,
        height: h as u32,
        rgba,
        orientation,
    })
}

fn samples_to_bytes(samples: &mut [f32]) -> &mut [u8] {
    // f32 can hold any bit pattern; the mutable byte view exclusively borrows
    // the allocation and retains its four-byte alignment for the decoder.
    unsafe { std::slice::from_raw_parts_mut(samples.as_mut_ptr().cast::<u8>(), samples.len() * 4) }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Requires independent Windows RSWOP and LittleCMS fixture files"]
    fn profiled_cmyk_with_alpha_matches_lcms_reference() {
        let source =
            std::env::var_os("DIRECTLOOK_CMYK_QA_JXL").expect("path to the generated CMYKA JXL");
        let expected = std::env::var_os("DIRECTLOOK_CMYK_QA_RGB")
            .expect("path to the external LittleCMS RGB result");
        assert!(has_cmyk_profile(Path::new(&source)));
        let preview = decode(Path::new(&source)).unwrap();
        assert_eq!(
            (preview.width, preview.height, preview.orientation),
            (2, 2, 1)
        );
        let rgb: Vec<_> = preview
            .rgba
            .chunks_exact(4)
            .flat_map(|p| p[..3].iter().copied())
            .collect();
        let alpha: Vec<_> = preview.rgba.chunks_exact(4).map(|p| p[3]).collect();
        assert_eq!(rgb, std::fs::read(expected).unwrap());
        assert_eq!(alpha, [20, 180, 64, 255]);
    }
}
