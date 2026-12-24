//! Full-size animated WebP playback from a seekable file, independent of the eager preview budget.
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::Path;

use anyhow::{Context, ensure};
use image::{DynamicImage, RgbaImage};
use image_webp::{LoopCount, WebPDecoder};

use super::{Decoded, DecodedSource, color::AnimationColor, webp_exif_fields, orient, shrink, to_bgra};
use crate::thumbs::Bgra;

type Frame = (Bgra, u32);
const MAX_CACHE: usize = 24 * 1024 * 1024;

pub struct WebpStream {
    decoder: WebPDecoder<BufReader<File>>,
    width: u32,
    height: u32,
    max_side: u32,
    orientation: u8,
    color: AnimationColor,
    buffer: Vec<u8>,
    cursor: usize,
    cache: VecDeque<(usize, Frame)>,
    cache_bytes: usize,
}

impl WebpStream {
    pub fn open(path: &Path, max_side: u32) -> anyhow::Result<Option<(Self, Decoded)>> {
        if !path.extension().and_then(|x| x.to_str()).is_some_and(|x| x.eq_ignore_ascii_case("webp")) {
            return Ok(None);
        }
        let mut input = BufReader::with_capacity(64 * 1024, File::open(path)?);
        let mut h = [0; 30];
        let n = input.read(&mut h[..])?;
        if n < h.len() || &h[..4] != b"RIFF" || &h[8..16] != b"WEBPVP8X" || h[20] & 2 == 0 {
            return Ok(None);
        }
        ensure!(input.get_ref().metadata()?.len() <= 1024 * 1024 * 1024, "Animated WebP exceeds 1 GiB");
        input.rewind()?;
        let mut decoder = WebPDecoder::new(input)?;
        let (width, height) = decoder.dimensions();
        ensure!(width > 0 && height > 0 && width <= 8192 && height <= 8192
            && u64::from(width) * u64::from(height) <= 16_000_000, "Animated WebP canvas exceeds the playback limit");
        ensure!(decoder.is_animated() && (1..=16_384).contains(&decoder.num_frames()), "Invalid or excessive WebP frame count");
        if decoder.num_frames() < 2 { return Ok(None); }
        decoder.set_memory_limit(4 * 1024 * 1024);
        let icc = decoder.icc_profile().ok().flatten();
        let (orientation, exif) = decoder.exif_metadata().ok().flatten()
            .map(|b| webp_exif_fields(&b))
            .unwrap_or((1, Vec::new()));
        decoder.set_memory_limit(128 * 1024 * 1024);
        let mut stream = Self {
            buffer: vec![0; decoder.output_buffer_size().context("Invalid WebP pixel length")?],
            decoder, width, height, max_side, orientation, color: AnimationColor::new(icc.as_deref(), None),
            cursor: 0, cache: VecDeque::new(), cache_bytes: 0,
        };
        let first = stream.frame(0, || false)?.context("No WebP frame")?;
        let (width, height) = if (5..=8).contains(&orientation) { (height, width) } else { (width, height) };
        let decoded = Decoded { source: DecodedSource::Image, frames: vec![first], orientation, exif, width, height };
        Ok(Some((stream, decoded)))
    }

    pub fn frame_count(&self) -> usize { self.decoder.num_frames() as usize }

    pub fn loop_plays(&self) -> Option<u16> {
        match self.decoder.loop_count() { LoopCount::Forever => None, LoopCount::Times(n) => Some(n.get()) }
    }

    pub fn frame(&mut self, index: usize, cancelled: impl Fn() -> bool) -> anyhow::Result<Option<Frame>> {
        ensure!(index < self.frame_count(), "WebP frame index is out of range");
        if cancelled() { return Ok(None); }
        if let Some((_, (b, ms))) = self.cache.iter().find(|(i, _)| *i == index) {
            return Ok(Some((Bgra { width: b.width, height: b.height, data: b.data.clone() }, *ms)));
        }
        if index < self.cursor {
            self.decoder.reset_animation();
            self.cursor = 0;
        }
        let mut delay = 0;
        while self.cursor <= index {
            if cancelled() { return Ok(None); }
            delay = match self.decoder.read_frame(&mut self.buffer) {
                Ok(delay) => delay,
                Err(err) => {
                    self.decoder.reset_animation();
                    self.cursor = 0;
                    return Err(err.into());
                }
            };
            self.cursor += 1;
        }
        let pixels = if self.decoder.has_alpha() { self.buffer.clone() } else {
            let mut rgba = Vec::with_capacity((self.width * self.height * 4) as usize);
            for p in self.buffer.chunks_exact(3) { rgba.extend_from_slice(&[p[0], p[1], p[2], 255]); }
            rgba
        };
        let image = RgbaImage::from_raw(self.width, self.height, pixels).context("Invalid WebP frame")?;
        let oriented = orient(DynamicImage::ImageRgba8(image), self.orientation).into_rgba8();
        let mut bgra = to_bgra(shrink(oriented, self.max_side));
        self.color.apply_bgra(&mut bgra.data);
        let delay = delay.max(20);
        if bgra.data.len() <= MAX_CACHE {
            while self.cache_bytes + bgra.data.len() > MAX_CACHE || self.cache.len() >= 5 {
                if let Some((_, (old, _))) = self.cache.pop_front() { self.cache_bytes -= old.data.len(); }
            }
            self.cache_bytes += bgra.data.len();
            self.cache.push_back((index, (Bgra { width: bgra.width, height: bgra.height, data: bgra.data.clone() }, delay)));
        }
        Ok(Some((bgra, delay)))
    }
}
