//! Presentation Graphics (Blu-ray PGS) subtitle display sets and palette RLE.
use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Result, ensure};

pub(super) const FILE_LIMIT: usize = 32 * 1024 * 1024;
type Palette = [[u8; 4]; 256];

pub(super) struct Track(Vec<Frame>);

struct Frame {
    start: f64,
    end: Option<f64>,
    canvas: (u16, u16),
    palette: Arc<Palette>,
    placements: Vec<(Placement, Arc<Object>)>,
}

#[derive(Clone)]
struct Placement {
    id: u16,
    x: u16,
    y: u16,
    crop: Option<(u16, u16, u16, u16)>,
}

struct Object {
    width: u16,
    height: u16,
    rle: Vec<u8>,
}

#[derive(Default)]
struct Composition {
    canvas: (u16, u16),
    palette: u8,
    placements: Vec<Placement>,
}

fn u16_at(b: &[u8], p: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(p..p + 2)?.try_into().ok()?))
}

fn u24_at(b: &[u8], p: usize) -> Option<usize> {
    let data = b.get(p..p + 3)?;
    Some((usize::from(data[0]) << 16) | (usize::from(data[1]) << 8) | usize::from(data[2]))
}

fn u32_at(b: &[u8], p: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(p..p + 4)?.try_into().ok()?))
}

fn composition(b: &[u8]) -> Option<Composition> {
    let canvas = (u16_at(b, 0)?, u16_at(b, 2)?);
    let palette = *b.get(9)?;
    let count = usize::from(*b.get(10)?);
    if canvas.0 == 0 || canvas.1 == 0 || canvas.0 > 4096 || canvas.1 > 2304 || count > 16 { return None; }
    let mut placements = Vec::with_capacity(count);
    let mut i = 11;
    for _ in 0..count {
        let id = u16_at(b, i)?;
        let cropped = b.get(i + 3)? & 0x80 != 0;
        let (x, y) = (u16_at(b, i + 4)?, u16_at(b, i + 6)?);
        i += 8;
        let crop = if cropped {
            let area = (u16_at(b, i)?, u16_at(b, i + 2)?, u16_at(b, i + 4)?, u16_at(b, i + 6)?);
            i += 8;
            Some(area)
        } else { None };
        placements.push(Placement { id, x, y, crop });
    }
    Some(Composition { canvas, palette, placements })
}

fn color(y: u8, cr: u8, cb: u8, a: u8) -> [u8; 4] {
    let l = (f32::from(y) - 16.) * 1.1644;
    let r = f32::from(cr) - 128.;
    let b = f32::from(cb) - 128.;
    let ch = |v: f32| v.round().clamp(0., 255.) as u8;
    [ch(l + 2.1124 * b), ch(l - 0.5329 * r - 0.2133 * b), ch(l + 1.7927 * r), a]
}

/// Shared assembler for SUP sidecars and packetized Matroska PGS.
#[derive(Default)]
pub(super) struct Decoder {
    palettes: HashMap<u8, Arc<Palette>>,
    objects: HashMap<u16, Arc<Object>>,
    in_progress: HashMap<u16, (usize, Object)>,
    current: Option<(f64, Option<f64>, Composition)>,
    frames: Vec<Frame>,
}

impl Decoder {
    fn segment(&mut self, pts: f64, end: Option<f64>, segment: u8, payload: &[u8]) -> Result<()> {
        match segment {
            0x16 => {
                if payload.get(7).is_some_and(|s| s & 0x80 != 0) {
                    self.objects.clear();
                    self.palettes.clear();
                    self.in_progress.clear();
                }
                self.current = composition(payload).map(|c| (pts, end, c));
            }
            0x14 if payload.len() >= 2 => {
                let id = payload[0];
                let table = self.palettes.entry(id).or_insert_with(|| Arc::new([[0; 4]; 256]));
                for entry in payload[2..].chunks_exact(5) {
                    Arc::make_mut(table)[usize::from(entry[0])] = color(entry[1], entry[2], entry[3], entry[4]);
                }
            }
            0x15 => {
                let Some(id) = u16_at(payload, 0) else { return Ok(()); };
                let Some(flags) = payload.get(3).copied() else { return Ok(()); };
                if flags & 0x80 != 0 {
                    let Some(expected) = u24_at(payload, 4).and_then(|n| n.checked_sub(4)) else { return Ok(()); };
                    let (Some(width), Some(height), Some(data)) =
                        (u16_at(payload, 7), u16_at(payload, 9), payload.get(11..)) else { return Ok(()); };
                    if width == 0 || height == 0 || width > 4096 || height > 2304
                        || expected > FILE_LIMIT || data.len() > expected || self.in_progress.len() >= 64 { return Ok(()); }
                    self.in_progress.insert(id, (expected, Object { width, height, rle: data.to_vec() }));
                } else if let Some((expected, object)) = self.in_progress.get_mut(&id) {
                    let data = &payload[4..];
                    if object.rle.len() + data.len() <= *expected { object.rle.extend(data); }
                    else { self.in_progress.remove(&id); }
                }
                if flags & 0x40 != 0 && let Some((expected, object)) = self.in_progress.remove(&id)
                    && object.rle.len() == expected
                {
                    self.objects.insert(id, Arc::new(object));
                }
            }
            0x80 => {
                let Some((start, end, c)) = self.current.take() else { return Ok(()); };
                let palette = self.palettes.get(&c.palette).cloned().unwrap_or_else(|| Arc::new([[0; 4]; 256]));
                let placements = c.placements.into_iter().filter_map(|p| {
                    let object = self.objects.get(&p.id)?.clone();
                    Some((p, object))
                }).collect();
                self.frames.push(Frame { start, end, canvas: c.canvas, palette, placements });
                ensure!(self.frames.len() <= 20_000, "Too many PGS display sets.");
            }
            _ => {}
        }
        Ok(())
    }

    /// Matroska strips the SUP sync word and clocks. A Block can carry one
    /// segment or a display set assembled by common muxers. Consume in file
    /// order so the palette, damaged frames and continuation flags stay local.
    pub(super) fn block(&mut self, mut bytes: &[u8], start: f64, end: Option<f64>) -> Result<()> {
        while !bytes.is_empty() {
            ensure!(bytes.len() >= 3, "Truncated Matroska PGS segment header.");
            let len = usize::from(u16::from_be_bytes([bytes[1], bytes[2]]));
            let Some(payload) = bytes.get(3..3 + len) else { anyhow::bail!("Truncated Matroska PGS segment data."); };
            self.segment(start, end, bytes[0], payload)?;
            bytes = &bytes[3 + len..];
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<Track> {
        ensure!(self.frames.iter().any(|f| !f.placements.is_empty()), "No PGS subtitle images were found.");
        self.frames.sort_by(|a, b| a.start.total_cmp(&b.start));
        Ok(Track(self.frames))
    }
}

impl Track {
    pub(super) fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= FILE_LIMIT, "PGS subtitle track exceeds 32 MiB.");
        let mut decoder = Decoder::default();
        let mut i = 0;
        while let Some(h) = bytes.get(i..i + 13) {
            ensure!(&h[..2] == b"PG", "Invalid PGS subtitle header.");
            let pts = f64::from(u32_at(h, 2).expect("complete header")) / 90_000.0;
            let segment = h[10];
            let length = usize::from(u16_at(h, 11).expect("complete header"));
            i += 13;
            let Some(payload) = bytes.get(i..i + length) else { break; };
            i += length;
            decoder.segment(pts, None, segment, payload)?;
        }
        decoder.finish()
    }

    pub(super) fn index(&self, seconds: f64) -> Option<usize> {
        if !seconds.is_finite() || seconds < 0.0 { return None; }
        let i = self.0.partition_point(|frame| frame.start <= seconds).checked_sub(1)?;
        let frame = &self.0[i];
        (!frame.placements.is_empty() && frame.end.is_none_or(|end| seconds < end)).then_some(i)
    }

    pub(super) fn render(&self, index: usize, crop: bool) -> Option<Arc<gpui_kit::RenderImage>> {
        let f = self.0.get(index)?;
        let (width, height) = f.canvas;
        let scale = f64::min(1., f64::min(1280. / f64::from(width), 720. / f64::from(height)));
        let pixels_w = (f64::from(width) * scale).round().max(1.) as u32;
        let pixels_h = (f64::from(height) * scale).round().max(1.) as u32;
        let mut rgba = ::image::RgbaImage::new(pixels_w, pixels_h);
        for (p, obj) in &f.placements {
            let indices = obj.decode()?;
            let (left, top, w, h) = p.crop.unwrap_or((0, 0, obj.width, obj.height));
            let box_x = (f64::from(p.x) * scale).round() as u32;
            let box_y = (f64::from(p.y) * scale).round() as u32;
            let box_w = (f64::from(w) * scale).round().max(1.) as u32;
            let box_h = (f64::from(h) * scale).round().max(1.) as u32;
            for y in 0..box_h.min(pixels_h.saturating_sub(box_y)) {
                for x in 0..box_w.min(pixels_w.saturating_sub(box_x)) {
                    let iy = u32::from(top) + ((y * u32::from(h)) / box_h);
                    let ix = u32::from(left) + ((x * u32::from(w)) / box_w);
                    if ix >= u32::from(obj.width) || iy >= u32::from(obj.height) { continue; }
                    let color = f.palette[usize::from(indices[(iy * u32::from(obj.width) + ix) as usize])];
                    if color[3] != 0 { rgba.put_pixel(box_x + x, box_y + y, ::image::Rgba(color)); }
                }
            }
        }
        image_for_overlay(rgba, crop)
    }
}

pub(super) fn image_for_overlay(mut pixels: ::image::RgbaImage, crop: bool) -> Option<Arc<gpui_kit::RenderImage>> {
    if crop {
        // A native Windows video popup cannot be overpainted by GPUI. In that
        // route the captions sit below the picture, tightly cropped to content.
        let (mut left, mut top, mut right, mut bottom) = (pixels.width(), pixels.height(), 0, 0);
        for (x, y, rgba) in pixels.enumerate_pixels() {
            if rgba.0[3] == 0 { continue; }
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + 1);
            bottom = bottom.max(y + 1);
        }
        if left >= right || top >= bottom { return None; }
        pixels = ::image::imageops::crop_imm(&pixels, left, top, right - left, bottom - top).to_image();
    }
    Some(Arc::new(gpui_kit::RenderImage::new(vec![::image::Frame::new(pixels)])))
}

impl Object {
    fn decode(&self) -> Option<Vec<u8>> {
        let (w, h) = (usize::from(self.width), usize::from(self.height));
        let mut pixels = vec![0; w * h];
        let mut stream = self.rle.iter().copied();
        let (mut x, mut y) = (0usize, 0usize);
        while let Some(c) = stream.next() {
            if y >= h { break; }
            let (count, color) = if c != 0 {
                (1, c)
            } else {
                let flags = stream.next()?;
                if flags == 0 { x = 0; y += 1; continue; }
                let mut count = usize::from(flags & 0x3f);
                if flags & 0x40 != 0 { count = (count << 8) | usize::from(stream.next()?); }
                let color = if flags & 0x80 != 0 { stream.next()? } else { 0 };
                (count, color)
            };
            if x + count > w || count == 0 { return None; }
            pixels[y * w + x..y * w + x + count].fill(color);
            x += count;
        }
        Some(pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rle_decodes_palette_runs_and_transparent_runs() {
        let object = Object { width: 4, height: 2, rle: vec![1, 2, 0, 2, 0, 0, 0, 0x84, 3, 0, 0] };
        assert_eq!(object.decode().unwrap(), [1, 2, 0, 0, 3, 3, 3, 3]);
        assert!(Object { width: 1, height: 1, rle: vec![0, 0x82, 3] }.decode().is_none());
    }
    #[test]
    fn parses_complete_display_set_until_clear() {
        fn chunk(out: &mut Vec<u8>, at: u32, kind: u8, payload: &[u8]) {
            out.extend(b"PG");
            out.extend(at.to_be_bytes());
            out.extend(at.to_be_bytes());
            out.push(kind);
            out.extend((payload.len() as u16).to_be_bytes());
            out.extend(payload);
        }
        let mut bytes = Vec::new();
        let pcs = [0, 8, 0, 4, 0, 0, 0, 0x80, 0, 1, 1, 0, 4, 0, 0, 0, 2, 0, 1];
        chunk(&mut bytes, 90_000, 0x16, &pcs);
        chunk(&mut bytes, 90_000, 0x14, &[1, 0, 1, 235, 128, 128, 255]);
        chunk(&mut bytes, 90_000, 0x15, &[0, 4, 0, 0xc0, 0, 0, 8, 0, 2, 0, 1, 1, 1, 0, 0]);
        chunk(&mut bytes, 90_000, 0x80, &[]);
        let mut clear = pcs[..11].to_vec();
        clear[10] = 0;
        chunk(&mut bytes, 180_000, 0x16, &clear);
        chunk(&mut bytes, 180_000, 0x80, &[]);
        let track = Track::parse(&bytes).unwrap();
        assert_eq!(track.index(0.99), None);
        let first = track.index(1.).unwrap();
        assert!(track.render(first, false).is_some());
        assert_eq!(track.index(2.), None);
    }

    #[test]
    fn composition_accepts_clear_and_placement() {
        let b = [0x07, 0x80, 0x04, 0x38, 0, 0, 0, 0, 0, 2, 1, 0, 3, 0, 0, 0, 5, 0, 9];
        let p = composition(&b).unwrap();
        assert_eq!((p.canvas, p.palette), ((1920, 1080), 2));
        assert_eq!((p.placements[0].id, p.placements[0].x, p.placements[0].y), (3, 5, 9));
        let mut clear = b;
        clear[10] = 0;
        assert!(composition(&clear[..11]).unwrap().placements.is_empty());
    }
}
