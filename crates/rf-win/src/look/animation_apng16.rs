//! Save original-depth APNG after spatial edits, retaining source color and
//! animation timing. Every output frame is a complete replacement canvas.
use super::{MAX_FRAMES, publish, write_temp};
use crate::look::decode::{apng16_source_hint, visit_native_apng16};
use anyhow::{Context, Result, ensure};
use std::{
    fs::{File, OpenOptions},
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
};

const MAX_PROFILE: usize = 4 << 20;
const MAX_PIXELS: u64 = 4_194_304;
const MAX_TOTAL_PIXELS: u64 = 134_217_728;

pub fn apng16_hint(path: &Path) -> bool {
    apng16_source_hint(path)
}

// The png encoder does not write cICP/mDCV/cLLI via Info. Collect the
// well-defined color chunks verbatim, ensuring they're unique and bounded.
fn color_chunks(file: &File) -> Result<Vec<([u8; 4], Vec<u8>)>> {
    let file_len = file.metadata()?.len();
    ensure!(file_len <= 128 << 20, "APNG exceeds export input limit");
    let mut r = BufReader::new(file.try_clone()?);
    r.rewind()?;
    let mut sig = [0; 8];
    r.read_exact(&mut sig)?;
    ensure!(&sig == b"\x89PNG\r\n\x1a\n", "Not a PNG file");
    let mut colors: Vec<([u8; 4], Vec<u8>)> = Vec::new();
    for _ in 0..4096 {
        let mut h = [0; 8];
        r.read_exact(&mut h)?;
        let n = u32::from_be_bytes(h[..4].try_into()?) as usize;
        let tag: [u8; 4] = h[4..].try_into()?;
        let start = r.stream_position()?;
        ensure!(
            start + n as u64 + 4 <= file_len,
            "Truncated APNG metadata chunk"
        );
        if &tag == b"IDAT" {
            return Ok(colors);
        }
        let known = match &tag {
            b"gAMA" => Some(4),
            b"cHRM" => Some(32),
            b"sRGB" => Some(1),
            b"cICP" => Some(4),
            b"mDCV" => Some(24),
            b"cLLI" => Some(8),
            b"iCCP" => Some(n),
            _ => None,
        };
        if let Some(expected) = known {
            ensure!(
                n > 0
                    && n == expected
                    && n <= MAX_PROFILE
                    && !colors.iter().any(|(k, _)| k == &tag),
                "Invalid or duplicate APNG color metadata"
            );
            let mut data = vec![0; n];
            r.read_exact(&mut data)?;
            let mut expected_crc = [0; 4];
            r.read_exact(&mut expected_crc)?;
            let mut crc = crc32fast::Hasher::new();
            crc.update(&tag);
            crc.update(&data);
            ensure!(
                crc.finalize() == u32::from_be_bytes(expected_crc),
                "Bad APNG color metadata checksum"
            );
            colors.push((tag, data));
        } else {
            r.seek(SeekFrom::Start(start + n as u64 + 4))?;
        }
    }
    anyhow::bail!("Too many APNG header chunks")
}

/// Save a new 16-bit APNG, applying an optional spatial transform to each
/// full-size straight RGBA16 raster. Return a fresh interleaved RGBA16 buffer
/// and new dimensions. No conversion to SDR, 8-bit or a different color space.
pub fn save_apng16(
    source: &Path,
    target: &Path,
    mut transform: impl FnMut(&[u16], u32, u32) -> Result<(Vec<u16>, u32, u32)>,
) -> Result<usize> {
    ensure!(!target.exists(), "Output already exists");
    let file = File::open(source)?;
    let colors = color_chunks(&file)?;
    let (temp, out) = write_temp(target)?;
    let mut out = Some(out);
    let mut writer = None;
    let mut shape = None;
    let mut source_pixels = 0u64;
    let mut output_pixels = 0u64;
    let mut bytes = Vec::new();
    let count = visit_native_apng16(&file, |idx, (source_w, source_h), gray, rgba, fc, actl| {
        source_pixels += u64::from(source_w) * u64::from(source_h);
        ensure!(
            source_pixels <= MAX_TOTAL_PIXELS,
            "APNG source exceeds export pixel budget"
        );
        let (rgba, w, h) = transform(rgba, source_w, source_h)?;
        let pixels = u64::from(w) * u64::from(h);
        ensure!(
            (1..=MAX_PIXELS).contains(&pixels)
                && w <= 8192
                && h <= 8192
                && rgba.len() as u64 == pixels * 4,
            "Invalid original-depth APNG output geometry"
        );
        ensure!(
            shape.replace((w, h)).is_none_or(|old| old == (w, h)),
            "APNG output canvas size changed"
        );
        output_pixels += pixels;
        ensure!(
            output_pixels <= MAX_TOTAL_PIXELS,
            "APNG output exceeds export pixel budget"
        );
        if idx == 0 {
            let mut enc =
                png::Encoder::new(out.take().context("Missing APNG export output")?, w, h);
            enc.set_color(if gray {
                png::ColorType::GrayscaleAlpha
            } else {
                png::ColorType::Rgba
            });
            enc.set_depth(png::BitDepth::Sixteen);
            enc.set_animated(actl.num_frames, actl.num_plays)?;
            enc.set_blend_op(png::BlendOp::Source)?;
            enc.validate_sequence(true);
            let mut png = enc.write_header()?;
            for (kind, data) in &colors {
                png.write_chunk(png::chunk::ChunkType(*kind), data)?;
            }
            writer = Some(png);
        }
        let w = writer.as_mut().context("Missing 16-bit APNG writer")?;
        w.set_frame_delay(fc.delay_num, fc.delay_den)?;
        bytes.clear();
        bytes.try_reserve_exact(pixels as usize * if gray { 4 } else { 8 })?;
        if gray {
            for p in rgba.chunks_exact(4) {
                ensure!(
                    p[0] == p[1] && p[0] == p[2],
                    "A grayscale APNG transform must not change color"
                );
                bytes.extend_from_slice(&p[0].to_be_bytes());
                bytes.extend_from_slice(&p[3].to_be_bytes());
            }
        } else {
            for sample in rgba {
                bytes.extend_from_slice(&sample.to_be_bytes());
            }
        }
        w.write_image_data(&bytes)?;
        Ok(())
    })?;
    ensure!(
        (2..=MAX_FRAMES as usize).contains(&count),
        "Invalid APNG export frame count"
    );
    writer
        .context("No APNG output")
        .and_then(|w| Ok(w.finish()?))?;
    let file = OpenOptions::new().read(true).write(true).open(&temp.0)?;
    file.sync_all()?;
    drop(file);
    publish(&temp.0, target)?;
    Ok(count)
}

/// Export composed native APNG16 frames as standalone PNG16 files.
/// A selected index only decodes through that frame. Bulk output is rolled back
/// on error, and a preexisting destination is never replaced.
pub fn save_apng16_png_frames(
    source: &Path,
    only: Option<usize>,
    mut destination: impl FnMut(usize) -> std::path::PathBuf,
    mut transform: impl FnMut(&[u16], u32, u32) -> Result<(Vec<u16>, u32, u32)>,
) -> Result<usize> {
    use crate::look::decode::visit_native_apng16_through;

    let file = File::open(source)?;
    let colors = color_chunks(&file)?;
    let mut written = Vec::new();
    let mut total_pixels = 0;
    let mut output_pixels = 0;
    let result = visit_native_apng16_through(&file, only, |idx, (w, h), gray, rgba, _, _| {
        total_pixels += u64::from(w) * u64::from(h);
        ensure!(
            total_pixels <= MAX_TOTAL_PIXELS,
            "APNG exceeds export pixel budget"
        );
        if only.is_some_and(|n| n != idx) {
            return Ok(());
        }
        let target = destination(idx);
        ensure!(!target.exists(), "Output already exists");
        let (rgba, w, h) = transform(rgba, w, h)?;
        let pixels = u64::from(w) * u64::from(h);
        ensure!(
            (1..=MAX_PIXELS).contains(&pixels)
                && w <= 8192
                && h <= 8192
                && rgba.len() as u64 == pixels * 4,
            "Invalid 16-bit PNG output geometry"
        );
        output_pixels += pixels;
        ensure!(
            output_pixels <= MAX_TOTAL_PIXELS,
            "APNG output exceeds export pixel budget"
        );
        let (temp, out) = write_temp(&target)?;
        let mut enc = png::Encoder::new(out, w, h);
        enc.set_color(if gray {
            png::ColorType::GrayscaleAlpha
        } else {
            png::ColorType::Rgba
        });
        enc.set_depth(png::BitDepth::Sixteen);
        let mut png = enc.write_header()?;
        for (kind, data) in &colors {
            png.write_chunk(png::chunk::ChunkType(*kind), data)?;
        }
        {
            use std::io::Write;
            let mut rows = png.stream_writer_with_size(32 * 1024)?;
            let mut bytes = Vec::with_capacity(w as usize * if gray { 4 } else { 8 });
            for row in rgba.chunks_exact(w as usize * 4) {
                bytes.clear();
                for sample in row.chunks_exact(4) {
                    if gray {
                        ensure!(
                            sample[0] == sample[1] && sample[0] == sample[2],
                            "A grayscale PNG transform must not change color"
                        );
                        bytes.extend_from_slice(&sample[0].to_be_bytes());
                        bytes.extend_from_slice(&sample[3].to_be_bytes());
                    } else {
                        for v in sample {
                            bytes.extend_from_slice(&v.to_be_bytes());
                        }
                    }
                }
                rows.write_all(&bytes)?;
            }
            rows.finish()?;
        }
        png.finish()?;
        let out = OpenOptions::new().read(true).write(true).open(&temp.0)?;
        out.sync_all()?;
        drop(out);
        publish(&temp.0, &target)?;
        written.push(target);
        Ok(())
    });
    match result {
        Ok(_) => Ok(written.len()),
        Err(error) => {
            for path in written {
                let _ = std::fs::remove_file(path);
            }
            Err(error)
        }
    }
}
