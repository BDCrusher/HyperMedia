//! Animated APNG/WebP copies from the composed, SDR-managed image stream.
use anyhow::{Context, Result, ensure};
use image::Delay;
use std::{
    fs::{File, OpenOptions},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use super::decode::{AnimationRepeat, visit_timed_animation_large};
use crate::thumbs::Bgra;

#[derive(Clone, Copy)]
pub enum Kind {
    Apng,
    Webp,
}

/// Compression of the composed frames in animated WebP output.
#[derive(Clone, Copy)]
pub enum WebpCompression {
    Lossless,
    Lossy { quality: u8 },
    MatchSource { quality: u8 },
}

/// Encode a whole still WebP with VP8 pixels and a separate lossless alpha plane.
pub fn encode_lossy_webp(rgba: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>> {
    ensure!(quality <= 100, "WebP quality must be between 0 and 100");
    ensure!(
        width > 0 && height > 0 && width <= WEBP_LIMIT && height <= WEBP_LIMIT,
        "Lossy WebP dimensions are out of range"
    );
    ensure!(
        u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "Lossy WebP exceeds the per-frame pixel limit"
    );
    let config = webp_rust::LossyEncodingConfig {
        quality: f32::from(quality),
        ..Default::default()
    };
    webp_rust::encoder::encode_lossy_rgba_to_webp_with_config(
        width as usize,
        height as usize,
        rgba,
        &config,
    )
    .map_err(|error| anyhow::anyhow!("Lossy WebP encode: {error}"))
}

const MAX_BYTES: u64 = 256 << 20;
const MAX_LONG_WEBP_BYTES: u64 = 2 << 30;
const MAX_FRAMES: u32 = 512;
const MAX_PIXELS: u64 = 16_777_216;
const RGB_LIMIT: u32 = 16_384;
const WEBP_LIMIT: u32 = 16_383;
static SERIAL: AtomicU64 = AtomicU64::new(0);

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct BoundedWriter {
    out: BufWriter<File>,
    written: u64,
    limit: u64,
    disk: PathBuf,
    check_at: u64,
}
impl Write for BoundedWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.written.saturating_add(data.len() as u64) > self.limit {
            return Err(io::Error::other(format!(
                "Animated image exceeds {} MiB output limit",
                self.limit >> 20
            )));
        }
        if self.written.saturating_add(data.len() as u64) >= self.check_at {
            let reserve = 512 * 1024 * 1024;
            let free = free_space(&self.disk)?;
            if free < reserve + data.len() as u64 {
                return Err(io::Error::other(
                    "Not enough free space for animation export",
                ));
            }
            self.check_at = self
                .written
                .saturating_add((free - reserve).min(16 * 1024 * 1024));
        }
        let n = self.out.write(data)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

pub(super) fn free_space(dir: &Path) -> io::Result<u64> {
    use windows::{Win32::Storage::FileSystem::GetDiskFreeSpaceExW, core::PCWSTR};
    let wide = dir.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let mut free = 0;
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), None, None) }
        .map_err(io::Error::other)?;
    Ok(free)
}

fn write_temp(target: &Path) -> Result<(Temp, BoundedWriter)> {
    write_temp_with_limit(target, MAX_BYTES)
}

fn write_temp_with_limit(target: &Path, limit: u64) -> Result<(Temp, BoundedWriter)> {
    let parent = target.parent().context("Missing animation output folder")?;
    for _ in 0..64 {
        let id = SERIAL.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(
            ".directlook-animation-{}-{id}.tmp",
            std::process::id()
        ));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => {
                return Ok((
                    Temp(path),
                    BoundedWriter {
                        out: BufWriter::new(f),
                        written: 0,
                        limit,
                        disk: parent.into(),
                        check_at: 0,
                    },
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!("Could not create a new animation temporary file")
}

fn publish(temp: &Path, target: &Path) -> Result<()> {
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let from = wide(temp);
    let to = wide(target);
    use windows::{
        Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW},
        core::PCWSTR,
    };
    // No REPLACE_EXISTING: a concurrently created target cannot get clobbered.
    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    }?;
    Ok(())
}

fn plays(repeat: AnimationRepeat) -> u32 {
    match repeat {
        AnimationRepeat::Infinite => 0,
        AnimationRepeat::Once => 1,
        AnimationRepeat::More(n) => u32::from(n) + 1,
    }
}

fn dimensions((w, h): (u32, u32), pixels: &[u8], kind: Kind) -> Result<()> {
    let cells = u64::from(w) * u64::from(h);
    let max = if matches!(kind, Kind::Webp) {
        WEBP_LIMIT
    } else {
        RGB_LIMIT
    };
    ensure!(
        w <= max
            && h <= max
            && (1..=MAX_PIXELS).contains(&cells)
            && pixels.len() as u64 == cells * 4,
        "Invalid or oversized transformed animation frame"
    );
    Ok(())
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn apng_delay(delay: Delay) -> Result<(u16, u16)> {
    let (n, d) = delay.numer_denom_ms();
    let mut n = u64::from(n);
    let mut d = u64::from(d) * 1000;
    let factor = gcd(n, d);
    n /= factor;
    d /= factor;
    let max = u64::from(u16::MAX);
    if n <= max && d <= max {
        return Ok((n as u16, d as u16));
    }
    ensure!(n <= d * max, "Frame duration exceeds the APNG limit");
    let denom = max.min(d.saturating_mul(max) / n).max(1);
    let num = (n * denom + d / 2) / d;
    Ok((num.clamp(1, max) as u16, denom as u16))
}

fn read_be(reader: &mut File) -> Result<u32> {
    let mut b = [0; 4];
    reader.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}

fn finish_apng(file: &mut File, count: usize) -> Result<()> {
    // PNG supports a frame count up front, while a composed stream only knows
    // its final count at EOF. Patch just the fixed-size acTL and its CRC.
    file.seek(SeekFrom::Start(8))?;
    let len = file.metadata()?.len();
    for _ in 0..64 {
        let n = read_be(file)?;
        let mut tag = [0; 4];
        file.read_exact(&mut tag)?;
        let p = file.stream_position()?;
        ensure!(p + u64::from(n) + 4 <= len, "Invalid exported APNG chunk");
        if tag == *b"acTL" {
            ensure!(
                n == 8 && read_be(file)? == MAX_FRAMES,
                "Invalid APNG control chunk"
            );
            let play = read_be(file)?;
            let mut control = [0u8; 8];
            control[..4].copy_from_slice(&(count as u32).to_be_bytes());
            control[4..].copy_from_slice(&play.to_be_bytes());
            let mut crc = crc32fast::Hasher::new();
            crc.update(&tag);
            crc.update(&control);
            file.seek(SeekFrom::Start(p))?;
            file.write_all(&control)?;
            file.write_all(&crc.finalize().to_be_bytes())?;
            return Ok(());
        }
        ensure!(tag != *b"IDAT", "Missing APNG header");
        file.seek(SeekFrom::Start(p + u64::from(n) + 4))?;
    }
    anyhow::bail!("Missing APNG animation count")
}

fn le24(n: u32) -> Result<[u8; 3]> {
    let [a, b, c, d] = n.to_le_bytes();
    ensure!(d == 0, "Animated WebP exceeds 24-bit size or duration");
    Ok([a, b, c])
}

fn webp_header(out: &mut impl Write, w: u32, h: u32, repeat: AnimationRepeat) -> Result<()> {
    let count =
        u16::try_from(plays(repeat)).context("Loop count exceeds the animated WebP limit")?;
    out.write_all(b"RIFF\0\0\0\0WEBPVP8X")?;
    out.write_all(&10u32.to_le_bytes())?;
    out.write_all(&[0x02, 0, 0, 0])?; // animation; patched if alpha is present
    out.write_all(&le24(w - 1)?)?;
    out.write_all(&le24(h - 1)?)?;
    out.write_all(b"ANIM")?;
    out.write_all(&6u32.to_le_bytes())?;
    out.write_all(&[0, 0, 0, 0])?; // transparent canvas
    out.write_all(&count.to_le_bytes())?;
    Ok(())
}

/// Validate a still encoder output and extract contiguous ALPH/VP8 or VP8L.
fn webp_frame_payload(encoded: &[u8], lossy: bool) -> Result<&[u8]> {
    ensure!(
        encoded.len() >= 20 && &encoded[..4] == b"RIFF" && &encoded[8..12] == b"WEBP",
        "Invalid encoded WebP RIFF wrapper"
    );
    let mut chunks = &encoded[12..];
    if chunks.starts_with(b"VP8X") {
        ensure!(
            chunks.len() >= 18 && &chunks[4..8] == [10, 0, 0, 0],
            "Invalid WebP VP8X"
        );
        chunks = &chunks[18..];
    }
    let advance = |data: &[u8]| -> Result<usize> {
        ensure!(data.len() >= 8, "Truncated encoded WebP chunk");
        let size = usize::try_from(u32::from_le_bytes(data[4..8].try_into()?))?;
        8usize
            .checked_add(size)
            .and_then(|n| n.checked_add(size & 1))
            .context("Encoded WebP chunk too large")
    };
    let mut image = chunks;
    if lossy && image.starts_with(b"ALPH") {
        image = image
            .get(advance(image)?..)
            .context("Truncated encoded WebP alpha")?;
    }
    let expected = if lossy { b"VP8 " } else { b"VP8L" };
    ensure!(
        image.starts_with(expected) && advance(image)? == image.len(),
        "Invalid encoded WebP image payload"
    );
    Ok(chunks)
}

fn next_webp_chunk(reader: &mut File, end: u64) -> Result<([u8; 4], u64, u64)> {
    let start = reader.stream_position()?;
    ensure!(end.saturating_sub(start) >= 8, "Truncated WebP chunk");
    let mut header = [0; 8];
    reader.read_exact(&mut header)?;
    let size = u64::from(u32::from_le_bytes(header[4..].try_into()?));
    let payload_end = start + 8 + size;
    let next = payload_end + (size & 1);
    ensure!(next <= end, "WebP chunk exceeds its container");
    Ok((header[..4].try_into()?, payload_end, next))
}

fn webp_source_modes(path: &Path) -> Result<Vec<bool>> {
    let mut reader = File::open(path)?;
    let mut header = [0; 12];
    reader.read_exact(&mut header)?;
    ensure!(
        &header[..4] == b"RIFF" && &header[8..] == b"WEBP",
        "Invalid WebP source wrapper"
    );
    let end = u64::from(u32::from_le_bytes(header[4..8].try_into()?)) + 8;
    ensure!(
        (12..=reader.metadata()?.len()).contains(&end),
        "Invalid WebP source size"
    );
    let mut modes = Vec::new();
    let mut chunk_budget = 8192usize;
    while reader.stream_position()? < end {
        chunk_budget = chunk_budget
            .checked_sub(1)
            .context("Too many WebP chunks")?;
        let (kind, frame_end, next) = next_webp_chunk(&mut reader, end)?;
        if kind == *b"ANMF" {
            ensure!(
                modes.len() < MAX_FRAMES as usize,
                "WebP has too many frames"
            );
            ensure!(
                frame_end.saturating_sub(reader.stream_position()?) >= 16,
                "Truncated WebP frame"
            );
            reader.seek(SeekFrom::Current(16))?;
            let mut mode = None;
            while reader.stream_position()? < frame_end {
                chunk_budget = chunk_budget
                    .checked_sub(1)
                    .context("Too many WebP chunks")?;
                let (subkind, _, subnext) = next_webp_chunk(&mut reader, frame_end)?;
                if subkind == *b"VP8 " || subkind == *b"VP8L" {
                    ensure!(
                        mode.replace(subkind == *b"VP8 ").is_none(),
                        "Ambiguous WebP frame compression"
                    );
                }
                reader.seek(SeekFrom::Start(subnext))?;
            }
            modes.push(mode.context("Missing WebP frame image")?);
        }
        reader.seek(SeekFrom::Start(next))?;
    }
    Ok(modes)
}

fn webp_frame(
    out: &mut impl Write,
    w: u32,
    h: u32,
    pixels: &[u8],
    delay: Delay,
    quality: Option<u8>,
) -> Result<()> {
    let (n, d) = delay.numer_denom_ms();
    let ms = (u64::from(n) + u64::from(d) / 2) / u64::from(d);
    let time = le24(u32::try_from(ms)?)?;
    let encoded = if let Some(quality) = quality {
        encode_lossy_webp(pixels, w, h, quality)?
    } else {
        let mut encoded = Vec::new();
        image_webp::WebPEncoder::new(&mut encoded).encode(
            pixels,
            w,
            h,
            image_webp::ColorType::Rgba8,
        )?;
        encoded
    };
    let chunks = webp_frame_payload(&encoded, quality.is_some())?;
    out.write_all(b"ANMF")?;
    out.write_all(&u32::try_from(16 + chunks.len())?.to_le_bytes())?;
    out.write_all(&[0; 6])?; // full frame, x=y=0
    out.write_all(&le24(w - 1)?)?;
    out.write_all(&le24(h - 1)?)?;
    out.write_all(&time)?;
    out.write_all(&[2])?; // replace canvas, no blend
    out.write_all(chunks)?;
    Ok(())
}

/// Save a new animated file without overwriting the source/destination.
/// The transform gets composed original-size BGRA and returns straight RGBA.
pub fn save(
    source: &Path,
    target: &Path,
    kind: Kind,
    transform: impl FnMut(&Bgra) -> Result<(Vec<u8>, u32, u32)>,
) -> Result<usize> {
    save_large(source, target, kind, false, transform)
}
pub fn save_large(
    source: &Path,
    target: &Path,
    kind: Kind,
    large: bool,
    transform: impl FnMut(&Bgra) -> Result<(Vec<u8>, u32, u32)>,
) -> Result<usize> {
    save_with_webp_compression(
        source,
        target,
        kind,
        large,
        WebpCompression::Lossless,
        transform,
    )
}

pub fn save_with_webp_compression(
    source: &Path,
    target: &Path,
    kind: Kind,
    large: bool,
    compression: WebpCompression,
    mut transform: impl FnMut(&Bgra) -> Result<(Vec<u8>, u32, u32)>,
) -> Result<usize> {
    ensure!(!target.exists(), "Output already exists");
    // Full composed lossless frames may be much larger than a lossy,
    // rectangle-coded WebP source. Bound disk independently of decode RAM.
    let output_limit = if large {
        if matches!(kind, Kind::Webp) {
            u64::from(u32::MAX) + 8
        } else {
            u64::MAX
        }
    } else if source
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("webp"))
    {
        MAX_LONG_WEBP_BYTES
    } else {
        MAX_BYTES
    };
    let src_webp = source
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("webp"));
    let source_modes = if matches!(
        (kind, compression),
        (Kind::Webp, WebpCompression::MatchSource { .. })
    ) && src_webp
    {
        Some(webp_source_modes(source)?)
    } else {
        None
    };
    let source_lossy = matches!(
        (kind, compression),
        (Kind::Webp, WebpCompression::MatchSource { .. })
    ) && !src_webp
        && super::source_compression::detect(source) == Some(false);
    let (temp, out) = write_temp_with_limit(target, output_limit)?;
    let mut out = Some(out);
    let mut png = None;
    let mut shape = None;
    let mut alpha = false;
    let count = visit_timed_animation_large(source, large, |idx, frame, delay, repeat| {
        let (rgba, w, h) = transform(frame)?;
        dimensions((w, h), &rgba, kind)?;
        ensure!(
            shape.replace((w, h)).is_none_or(|old| old == (w, h)),
            "Animation canvas size changed"
        );
        match kind {
            Kind::Apng => {
                if idx == 0 {
                    let mut e =
                        png::Encoder::new(out.take().context("Missing animation output")?, w, h);
                    e.set_color(png::ColorType::Rgba);
                    e.set_depth(png::BitDepth::Eight);
                    e.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
                    e.set_animated(MAX_FRAMES, plays(repeat))?;
                    e.set_blend_op(png::BlendOp::Source)?;
                    png = Some(e.write_header()?);
                }
                let writer = png.as_mut().context("Missing APNG encoder")?;
                let (n, d) = apng_delay(delay)?;
                writer.set_frame_delay(n, d)?;
                writer.write_image_data(&rgba)?;
            }
            Kind::Webp => {
                alpha |= rgba.chunks_exact(4).any(|p| p[3] < 255);
                let out = out.as_mut().context("Missing animated WebP encoder")?;
                if idx == 0 {
                    webp_header(out, w, h, repeat)?;
                }
                let quality = match compression {
                    WebpCompression::Lossless => None,
                    WebpCompression::Lossy { quality } => Some(quality),
                    WebpCompression::MatchSource { quality } => {
                        if let Some(modes) = &source_modes {
                            modes
                                .get(idx)
                                .context("WebP frame compression does not match decoded frames")?
                                .then_some(quality)
                        } else {
                            source_lossy.then_some(quality)
                        }
                    }
                };
                webp_frame(out, w, h, &rgba, delay, quality)?;
            }
        }
        Ok(())
    })?;
    ensure!(
        (2..=MAX_FRAMES as usize).contains(&count),
        "Invalid animation export frame count"
    );
    if let Some(writer) = png {
        writer.finish()?;
    }
    if let Some(mut writer) = out {
        writer.flush()?;
    }
    let mut file = OpenOptions::new().read(true).write(true).open(&temp.0)?;
    match kind {
        Kind::Apng => finish_apng(&mut file, count)?,
        Kind::Webp => {
            let len = file.metadata()?.len();
            ensure!(
                (34..=output_limit).contains(&len),
                "Invalid animated WebP output size"
            );
            file.seek(SeekFrom::Start(4))?;
            file.write_all(&u32::try_from(len - 8)?.to_le_bytes())?;
            if alpha {
                file.seek(SeekFrom::Start(20))?;
                file.write_all(&[0x12])?;
            }
        }
    }
    file.sync_all()?;
    drop(file);
    publish(&temp.0, target)?;
    Ok(count)
}

/// Encode opaque SDR video frames one at a time, without an intermediate video or image sequence.
pub fn save_video_frames(
    target: &Path, kind: &str, shape: (u32, u32), count: u32, fps: u16, large: bool,
    mut frame: impl FnMut(u32) -> Result<Vec<u8>>,
) -> Result<()> {
    let (w, h) = shape;
    let cap = if !large { MAX_BYTES } else if kind == "webp" { u64::from(u32::MAX) + 8 } else { u64::MAX };
    let (stage, mut output) = write_temp_with_limit(target, cap)?;
    let repeat = AnimationRepeat::Infinite;
    let millis = |i| (i * 1000 + u32::from(fps) / 2) / u32::from(fps);
    match kind {
        "png" => {
            let mut png = png::Encoder::new(output, w, h);
            png.set_color(png::ColorType::Rgba);
            png.set_depth(png::BitDepth::Eight);
            png.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
            png.set_animated(count, 0)?;
            png.set_blend_op(png::BlendOp::Source)?;
            png.set_compression(png::Compression::Fast);
            let mut writer = png.write_header()?;
            writer.set_frame_delay(1, fps)?;
            for i in 0..count { writer.write_image_data(&frame(i)?)?; }
            writer.finish()?;
        }
        "gif" => {
            let mut gif = image::codecs::gif::GifEncoder::new_with_speed(&mut output, 10);
            gif.set_repeat(image::codecs::gif::Repeat::Infinite)?;
            let centis = |i| (i * 100 + u32::from(fps) / 2) / u32::from(fps);
            for i in 0..count {
                let pixels = image::RgbaImage::from_raw(w, h, frame(i)?).context("Invalid video frame")?;
                let duration = Delay::from_numer_denom_ms((centis(i+1)-centis(i))*10, 1);
                gif.encode_frame(image::Frame::from_parts(pixels, 0, 0, duration))?;
            }
            drop(gif);
            output.flush()?;
        }
        "webp" => {
            webp_header(&mut output, w, h, repeat)?;
            for i in 0..count {
                let rgba = frame(i)?;
                let delay = Delay::from_numer_denom_ms(millis(i+1)-millis(i), 1);
                webp_frame(&mut output, w, h, &rgba, delay, Some(85))?;
            }
            output.flush()?;
        }
        _ => anyhow::bail!("Unknown animation format"),
    }
    let mut file = OpenOptions::new().read(true).write(true).open(&stage.0)?;
    if kind == "webp" {
        let bytes = file.metadata()?.len();
        file.seek(SeekFrom::Start(4))?;
        file.write_all(&u32::try_from(bytes - 8)?.to_le_bytes())?;
    }
    file.sync_all()?;
    drop(file);
    publish(&stage.0, target)
}

// Native-depth APNG is separate from SDR transcoding.
#[path = "animation_apng16.rs"]
mod apng16;
pub use apng16::{apng16_hint, save_apng16, save_apng16_png_frames};

#[cfg(test)]
mod webp_tests {
    use super::*;
    #[test]
    fn mixed_alpha_and_lossless() {
        let pixels: Vec<u8> = (0..256)
            .flat_map(|i| {
                [
                    i as u8,
                    (i * 3) as u8,
                    35,
                    if i < 200 { i as u8 } else { 255 },
                ]
            })
            .collect();
        let lossy = encode_lossy_webp(&pixels, 16, 16, 80).unwrap();
        let chunks = webp_frame_payload(&lossy, true).unwrap();
        assert!(chunks.starts_with(b"ALPH"));
        let decoded = webp_rust::decode(&lossy).unwrap();
        assert!(
            pixels
                .chunks_exact(4)
                .zip(decoded.rgba().chunks_exact(4))
                .all(|(a, b)| a[3] == b[3])
        );
        let mut lossless = Vec::new();
        image_webp::WebPEncoder::new(&mut lossless)
            .encode(&pixels, 16, 16, image_webp::ColorType::Rgba8)
            .unwrap();
        let lossless_chunks = webp_frame_payload(&lossless, false).unwrap();
        assert!(lossless_chunks.starts_with(b"VP8L"));
        let mut container =
            b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x12\0\0\0\x0f\0\0\x0f\0\0ANIM\x06\0\0\0\0\0\0\0\x02\0"
                .to_vec();
        for (frame_chunks, delay) in [(chunks, 40u8), (lossless_chunks, 70u8)] {
            container.extend_from_slice(b"ANMF");
            container.extend_from_slice(&((16 + frame_chunks.len()) as u32).to_le_bytes());
            container.extend_from_slice(&[0, 0, 0, 0, 0, 0, 15, 0, 0, 15, 0, 0, delay, 0, 0, 2]);
            container.extend_from_slice(frame_chunks);
        }
        let len = container.len() as u32 - 8;
        container[4..8].copy_from_slice(&len.to_le_bytes());
        let path =
            std::env::temp_dir().join(format!("directlook-webp-mixed-{}.webp", std::process::id()));
        std::fs::write(&path, &container).unwrap();
        let modes = webp_source_modes(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(modes.unwrap(), vec![true, false]);
        let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(container)).unwrap();
        assert!(decoder.is_animated());
        assert_eq!(decoder.num_frames(), 2);
        let mut buf = vec![0; 1024];
        assert_eq!(decoder.read_frame(&mut buf).unwrap(), 40);
        assert_eq!(decoder.read_frame(&mut buf).unwrap(), 70);
        assert_eq!(buf, pixels);
    }
}
