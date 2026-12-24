//! Bounded JPEG XL first-paint previews. The app still uses its normal color,
//! HDR and animation routes for the authoritative result.
use std::{fs::File, io::Read, path::Path};

use anyhow::{Context, Result, ensure};
use image::{ImageBuffer, Rgba, RgbaImage};
use jxl::api::*;

use super::{self as decode, Decoded, DecodedSource, jxl_stream::{DisplayColor, Raster, is_srgb}};
use crate::thumbs::Bgra;

const CHUNK: usize = 128 << 10;
const MIN_INPUT: usize = 768 << 10;
const MAX_FINAL_INPUT: usize = 48 << 20;
const MAX_PREVIEW_INPUT: usize = 4 << 20;
const BYTE_PIXELS: usize = 12 << 20;
const FLOAT_PIXELS: usize = 8 << 20;

pub fn decode_first(
    path: &Path,
    max_side: u32,
    mut publish: impl FnMut(Bgra),
) -> Result<Option<Decoded>> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len().min(usize::MAX as u64) as usize;
    if len < MIN_INPUT { return Ok(None); }

    let mut options = JxlDecoderOptions::default();
    options.sample_limit = Some(4 * BYTE_PIXELS + 1);
    options.max_profile_level = ProfileLevel::Main10;
    options.alpha_mode = AlphaMode::Unpremultiplied;
    options.high_precision = true;
    let mut decoder = JxlDecoder::new(options);
    let mut source = Vec::new();
    let mut fed = 0;
    let mut parsed = 0;
    let mut limit = len.min(MAX_PREVIEW_INPUT);
    let mut visible = false;
    let mut sent = false;
    let mut raster = None;
    let mut color = None;
    let mut size = (0, 0);
    let mut finish = false;
    loop {
        let mut input = &source[parsed..];
        let event = if let Some(raster) = &mut raster {
            let raster: &mut Raster = raster;
            let pixel_bytes = raster.bytes_per_pixel();
            let mut output = JxlOutputBuffer::new(raster.as_bytes_mut(), size.1, size.0 * pixel_bytes);
            decoder.process(&mut input, Some(std::slice::from_mut(&mut output)), None)?
        } else {
            decoder.process(&mut input, None, None)?
        };
        parsed = source.len() - input.len();
        match event {
            Event::BasicInfo => {
                let h = decoder.basic_info().context("Missing JPEG XL header")?;
                size = h.size;
                let extras = h.extra_channels.len();
                let is_float = matches!(h.bit_depth, JxlBitDepth::Float { .. });
                let animation = h.animation.is_some();
                let plain = extras <= 1 && h.extra_channels.iter().all(|c| c.ec_type == ExtraChannel::Alpha);
                let low = matches!(h.bit_depth, JxlBitDepth::Int { bits_per_sample: 1..=8 });
                let pixels = size.0.checked_mul(size.1).context("JPEG XL dimensions overflow")?;
                ensure!(pixels != 0 && size.0 <= 8192 && size.1 <= 8192 && extras <= 8,
                    "JPEG XL canvas or auxiliary layout exceeds the preview budget");
                decoder.set_pixel_format(JxlPixelFormat::rgba8(extras))?;
                let early_bytes = low && is_srgb(decoder.output_color_profile());
                let fast = early_bytes && plain && !animation
                    && !matches!(decoder.embedded_color_profile(), Some(JxlColorProfile::Icc(_)));
                finish = fast && len <= MAX_FINAL_INPUT;
                if finish {
                    limit = len;
                }
                let mut output = if early_bytes {
                    ensure!(pixels <= BYTE_PIXELS, "JPEG XL preview exceeds the 8-bit surface budget");
                    Raster::Bytes(Vec::new())
                } else {
                    ensure!(pixels <= FLOAT_PIXELS, "JPEG XL preview exceeds the Float32 surface budget");
                    decoder.set_pixel_format(JxlPixelFormat::rgba_f32(extras))?;
                    color = Some(DisplayColor::new(decoder.output_color_profile(), is_float)?);
                    Raster::Float(Vec::new())
                };
                output.allocate(pixels * 4)?;
                raster = Some(output);
            }
            Event::FrameHeader => visible = true,
            Event::NeedMoreInput { .. } => {
                if visible && !sent && fed < len {
                    let raster = raster.as_mut().context("JPEG XL preview needs a canvas")?;
                    let pixel_bytes = raster.bytes_per_pixel();
                    let mut output = JxlOutputBuffer::new(raster.as_bytes_mut(), size.1, size.0 * pixel_bytes);
                    if decoder.flush_pixels(std::slice::from_mut(&mut output), None)? {
                        publish(render(raster, color.as_ref(), size, max_side.min(1024))?);
                        sent = true;
                        if !finish { return Ok(None); }
                    }
                }
                let step = (limit - fed).min(if fed == 0 { CHUNK } else { 2 * CHUNK });
                if step == 0 { return Ok(None); }
                // Only retain the decoder's unconsumed bytes (e.g. a partial section).
                if parsed != 0 {
                    source.copy_within(parsed.., 0);
                    source.truncate(source.len() - parsed);
                    parsed = 0;
                }
                let pos = source.len();
                source.try_reserve_exact(step)?;
                source.resize(pos + step, 0);
                file.read_exact(&mut source[pos..])?;
                fed += step;
            }
            Event::FrameComplete { has_more_frames } => {
                let raster = raster.context("Missing JPEG XL canvas")?;
                let (width, height) = (size.0 as u32, size.1 as u32);
                if finish && !has_more_frames {
                    let Raster::Bytes(pixels) = raster else { unreachable!("final preview uses byte surface"); };
                    let rgba = RgbaImage::from_raw(width, height, pixels).context("Invalid JPEG XL canvas")?;
                    rf_core::diagnostics::label("image.codec", "JPEG XL");
                    return Ok(Some(Decoded {
                        source: DecodedSource::Image,
                        frames: vec![(decode::to_bgra(decode::shrink(rgba, max_side)), 0)],
                        orientation: decoder.basic_info().context("Missing JPEG XL final info")?.orientation as u8,
                        exif: Vec::new(),
                        width,
                        height,
                    }));
                }
                // A short first frame can be ready before the remaining animation's
                // header scan. Don't let the temporary image take over playback.
                if !sent && has_more_frames {
                    publish(render(&raster, color.as_ref(), size, max_side.min(1024))?);
                }
                return Ok(None);
            }
            Event::Complete => return Ok(None),
        }
    }
}

fn render(raster: &Raster, color: Option<&DisplayColor>, (width, height): (usize, usize), side: u32) -> Result<Bgra> {
    let (w, h) = decode::fit(width as u32, height as u32, side);
    let pixels = match raster {
        Raster::Bytes(pixels) => {
            let input = ImageBuffer::<Rgba<u8>, _>::from_raw(width as u32, height as u32, pixels.as_slice())
                .context("Invalid JPEG XL byte preview")?;
            image::imageops::resize(&input, w, h, image::imageops::FilterType::Triangle)
        }
        Raster::Float(samples) => {
            // Sample a small preview grid before doing the profile/transfer math.
            // Don't mix nonlinear colors or turn the partial result into export data.
            let (w, h) = (w as usize, h as usize);
            let mut picked = Vec::new();
            picked.try_reserve_exact(w * h * 4)?;
            let center = |i: usize, src: usize, dst: usize| ((2 * i + 1) * src / (2 * dst)).min(src - 1);
            for y in 0..h {
                for x in 0..w {
                    let i = (center(y, height, h) * width + center(x, width, w)) * 4;
                    picked.extend_from_slice(&samples[i..i + 4]);
                }
            }
            let rgba = color.context("Missing JPEG XL preview color transform")?.display(&picked)?;
            RgbaImage::from_raw(w as u32, h as u32, rgba).context("Invalid JPEG XL precision preview")?
        }
    };
    Ok(decode::to_bgra(pixels))
}

