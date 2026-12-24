//! DVD subpicture (VobSub) decoder. The optional format pack demuxes a selected
//! track into subtitle-only Matroska as a fallback. Native playback reads DVD SPU directly.
use std::sync::Arc;
use anyhow::{Result, ensure};
use gpui_kit::RenderImage;

const PACKET_LIMIT: usize = 64 * 1024;
const CUE_LIMIT: usize = 25_000;
const CANVAS_LIMIT: u16 = 1024;
type Palette = [[u8; 3]; 16];

pub(super) struct Track {
    canvas: (u16, u16),
    palette: Palette,
    cues: Vec<Cue>,
}

struct Cue {
    start: f64,
    end: f64,
    packet: Vec<u8>,
    control: Control,
}

#[derive(Clone, Default)]
struct Control {
    area: Option<(u16, u16, u16, u16)>,
    field_offsets: Option<(usize, usize)>,
    palette: [u8; 4],
    alpha: [u8; 4],
}

fn be16(bytes: &[u8], index: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(index..index+2)?.try_into().ok()?))
}

fn uint(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || bytes.len() > 8 { return None; }
    Some(bytes.iter().fold(0u64, |sum, &b| (sum << 8) | u64::from(b)))
}

fn nibbles(num: u16) -> [u8; 4] {
    [0, 4, 8, 12].map(|shift| ((num >> shift) & 15) as u8)
}

fn read_header(bytes: &[u8], pos: &mut usize, id: bool) -> Option<(u64, bool)> {
    let first = *bytes.get(*pos)?;
    let bits = first.leading_zeros();
    if bits >= if id { 4 } else { 8 } { return None; }
    let mut n = u64::from(if id { first } else { first & (0x7f >> bits) });
    let end = pos.checked_add(bits as usize + 1)?;
    for &b in bytes.get(*pos+1..end)? { n = (n << 8) | u64::from(b); }
    *pos = end;
    let unknown = !id && n == (1u64 << ((bits + 1) * 7)) - 1;
    Some((n, unknown))
}

fn elements(bytes: &[u8]) -> impl Iterator<Item = (u64, &[u8])> {
    let mut i = 0;
    std::iter::from_fn(move || {
        let (id, _) = read_header(bytes, &mut i, true)?;
        let (n, unknown) = read_header(bytes, &mut i, false)?;
        let next = if unknown { bytes.len() } else { i.checked_add(usize::try_from(n).ok()?)? };
        let data = bytes.get(i..next)?;
        i = next;
        Some((id, data))
    })
}

fn private_header(private: &[u8]) -> ((u16, u16), Palette) {
    let mut canvas = (720, 480);
    let mut palette = [[0; 3]; 16];
    // The authored palette normally comes from the .idx/CodecPrivate. Use a
    // legible greyscale fallback for streams whose source did not retain it.
    for (n, rgb) in palette.iter_mut().enumerate() {
        *rgb = [255u8.saturating_sub(n as u8 * 17); 3];
    }
    for line in String::from_utf8_lossy(private).lines().take(512) {
        if let Some(size) = line.trim().strip_prefix("size:")
            && let Some((w, h)) = size.trim().split_once('x')
            && let (Ok(w), Ok(h)) = (w.parse::<u16>(), h.parse::<u16>())
            && (1..=CANVAS_LIMIT).contains(&w) && (1..=CANVAS_LIMIT).contains(&h)
        {
            canvas = (w, h);
        }
        if let Some(colors) = line.trim().strip_prefix("palette:") {
            for (i, hex) in colors.split(',').take(16).enumerate() {
                if let Ok(color) = u32::from_str_radix(hex.trim(), 16) {
                    let [_, r, g, b] = color.to_be_bytes();
                    palette[i] = [r, g, b];
                }
            }
        }
    }
    (canvas, palette)
}

fn parse_spu(packet: &[u8], start: f64, duration: Option<f64>) -> Option<Cue> {
    let size = usize::from(be16(packet, 0)?);
    let packet = packet.get(..size)?;
    let mut offset = usize::from(be16(packet, 2)?);
    if !(4..size).contains(&offset) { return None; }
    let pixel_end = offset;
    let mut displayed_at = None;
    let mut finished_at = None;
    let mut control = Control::default();
    for _ in 0..64 {
        let date = f64::from(be16(packet, offset)?) * 1024.0 / 90_000.0;
        let next = usize::from(be16(packet, offset+2)?);
        let mut cmd = offset + 4;
        while let Some(&instruction) = packet.get(cmd) {
            cmd += 1;
            match instruction {
                0x00 | 0x01 => { displayed_at.get_or_insert(date); }
                0x02 => { finished_at = Some(date); }
                0x03 => { control.palette = nibbles(be16(packet, cmd)?); cmd += 2; }
                0x04 => { control.alpha = nibbles(be16(packet, cmd)?); cmd += 2; }
                0x05 => {
                    let a = packet.get(cmd..cmd+6)?;
                    let from = |i: usize| (u16::from(a[i]) << 4) | (u16::from(a[i+1]) >> 4);
                    let to = |i: usize| (u16::from(a[i+1] & 15) << 8) | u16::from(a[i+2]);
                    let (x0, x1, y0, y1) = (from(0), to(0), from(3), to(3));
                    if x0 > x1 || y0 > y1 || x1 >= CANVAS_LIMIT || y1 >= CANVAS_LIMIT { return None; }
                    control.area = Some((x0, x1, y0, y1));
                    cmd += 6;
                }
                0x06 => {
                    let a = usize::from(be16(packet, cmd)?);
                    let b = usize::from(be16(packet, cmd+2)?);
                    if !(4..pixel_end).contains(&a) || !(4..pixel_end).contains(&b) { return None; }
                    control.field_offsets = Some((a, b));
                    cmd += 4;
                }
                0x07 => {
                    // Per-line palette change tables are uncommon; skip their length-prefixed
                    // commands while retaining the author's main palette and alpha.
                    let length = usize::from(be16(packet, cmd)?);
                    if length < 2 { return None; }
                    cmd = cmd.checked_add(length)?;
                }
                0xff => break,
                _ => return None,
            }
        }
        if next <= offset { break; }
        offset = next;
    }
    let (_, _, _, _) = control.area?;
    let (_, _) = control.field_offsets?;
    let begin = displayed_at?;
    let end = finished_at.or(duration).unwrap_or(begin + 5.0);
    if !start.is_finite() || end <= begin { return None; }
    Some(Cue { start: (start + begin).max(0.), end: start + end, packet: packet[..pixel_end].to_vec(), control })
}

fn block(payload: &[u8]) -> Option<(i16, &[u8])> {
    let mut i = 0;
    let (_, unknown) = read_header(payload, &mut i, false)?;
    let offset = be16(payload, i)? as i16;
    let flags = *payload.get(i+2)?;
    // The remuxer writes un-laced subtitle blocks.
    if unknown || flags & 0x06 != 0 { return None; }
    Some((offset, payload.get(i+3..)?))
}

/// Assemble DVD SPU packets using the authored DVD palette.
pub(super) struct PacketDecoder(Track);
impl PacketDecoder {
    pub(super) fn new(private: &[u8]) -> Result<Self> {
        ensure!(private.len() <= 64 * 1024, "DVD subtitle track header is too large.");
        let (canvas, palette) = private_header(private);
        Ok(Self(Track { canvas, palette, cues: Vec::new() }))
    }

    pub(super) fn push(&mut self, packet: &[u8], start: f64, duration: Option<f64>) -> Result<()> {
        if packet.len() <= PACKET_LIMIT && let Some(mut cue) = parse_spu(packet, start, duration) {
            // An explicit container duration also limits a cue with a late DVD stop command.
            if let Some(duration) = duration { cue.end = cue.end.min(start + duration); }
            if cue.end > cue.start {
                ensure!(self.0.cues.len() < CUE_LIMIT, "Too many DVD subtitle cues.");
                self.0.cues.push(cue);
            }
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<Track> {
        ensure!(!self.0.cues.is_empty(), "The DVD subtitle track contains no readable images.");
        self.0.cues.sort_by(|a, b| a.start.total_cmp(&b.start));
        Ok(self.0)
    }
}

/// Indexed MPEG program-stream sidecars. Seek only to indexed packets; never
/// load the whole companion file, which may contain many interleaved languages.
pub(super) fn read_pair(path: &std::path::Path, preferred: Option<&str>) -> Result<Track> {
    use std::fs::File;
    use std::io::{BufReader, Read, Seek, SeekFrom};
    use anyhow::Context as _;
    let mut idx = Vec::new();
    File::open(path)?.take(4 * 1024 * 1024 + 1).read_to_end(&mut idx)?;
    ensure!(idx.len() <= 4 * 1024 * 1024, "DVD subtitle index is too large.");
    let text = String::from_utf8_lossy(idx.strip_prefix(&[0xef,0xbb,0xbf]).unwrap_or(&idx));
    let (stream, points) = pair_index(&text, preferred)?;
    let companion = File::open(path.with_extension("sub"))
        .or_else(|_| File::open(path.with_extension("SUB")))
        .context("Keep the matching .sub beside the .idx file.")?;
    let length = companion.metadata()?.len();
    let mut reader = BufReader::new(companion);
    let mut decoded = PacketDecoder::new(&idx[..idx.len().min(64 * 1024)])?;
    let mut total = 0usize;
    let mut scanned = 0u64;
    let started = std::time::Instant::now();
    let mut read_buf = Vec::new();
    for (i, &(time, pos)) in points.iter().enumerate() {
        ensure!(started.elapsed().as_secs() < 12, "DVD subtitle indexing timed out.");
        if pos >= length { continue; }
        let endpoint = points.get(i+1).map_or(length, |point| point.1)
            .min(length).min(pos.saturating_add(256 * 1024));
        if endpoint <= pos { continue; }
        scanned += endpoint-pos;
        ensure!(scanned <= 256 * 1024 * 1024, "DVD subtitle scan exceeds the read budget.");
        reader.seek(SeekFrom::Start(pos))?;
        read_buf.resize((endpoint-pos) as usize, 0);
        reader.read_exact(&mut read_buf)?;
        if let Some(packet) = collect_spu(&read_buf, stream) {
            total += packet.len();
            ensure!(total <= 32 * 1024 * 1024, "DVD subtitle track is too large.");
            let next = points.get(i+1).map(|point| point.0-time).filter(|d| *d > 0.);
            decoded.push(&packet, time, next)?;
        }
    }
    decoded.finish()
}

fn idx_time(value: &str) -> Option<f64> {
    let value = value.trim();
    let negative = value.starts_with('-');
    let mut parts = value.trim_start_matches(['-', '+']).split(':');
    let h: u32 = parts.next()?.parse().ok()?;
    let m: u8 = parts.next()?.parse().ok()?;
    let s: u8 = parts.next()?.parse().ok()?;
    let ms: u16 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || m >= 60 || s >= 60 || ms >= 1000 { return None; }
    let t = f64::from(h)*3600. + f64::from(m)*60. + f64::from(s) + f64::from(ms)/1000.;
    Some(if negative { -t } else { t })
}

fn pair_index(text: &str, preferred: Option<&str>) -> Result<(u8, Vec<(f64, u64)>)> {
    let mut langidx = None;
    let mut default = None;
    let mut matched = None;
    let mut stream = None;
    let mut delay = 0.;
    let mut tracks: [Vec<(f64, u64)>; 32] = std::array::from_fn(|_| Vec::new());
    let mut records = 0;
    for line in text.lines() {
        let Some((key, value)) = line.trim().split_once(':') else { continue };
        let value = value.trim();
        match key {
            "langidx" => langidx = value.parse::<usize>().ok().filter(|x| *x<32),
            "id" => {
                stream = value.split_once(',').and_then(|(lang, index)| {
                    let n = index.trim().strip_prefix("index:")?.trim().parse::<usize>().ok()?;
                    if n >= 32 { return None; }
                    default.get_or_insert(n);
                    if preferred.is_some() && super::subtitles::language_tag(lang).as_deref() == preferred {
                        matched.get_or_insert(n);
                    }
                    Some(n)
                });
                delay = 0.;
            }
            "delay" => delay = idx_time(value).unwrap_or(0.),
            "timestamp" => if let Some((time, offset)) = value.split_once(',')
                && let Some(t) = idx_time(time)
                && let Some(pos) = offset.trim().strip_prefix("filepos:")
                    .and_then(|v| u64::from_str_radix(v.trim(), 16).ok()) {
                let n = stream.unwrap_or(0);
                records += 1;
                ensure!(records <= 100_000 && tracks[n].len() < CUE_LIMIT, "Too many indexed DVD subtitles.");
                tracks[n].push((t+delay,pos));
            },
            _ => {}
        }
    }
    let n = matched.into_iter().chain(langidx).chain(default).chain(0..32)
        .find(|&n| !tracks[n].is_empty()).ok_or_else(|| anyhow::anyhow!("The DVD subtitle index has no timestamps."))?;
    let mut points = std::mem::take(&mut tracks[n]);
    points.sort_by_key(|p| p.1);
    points.dedup_by_key(|p| p.1);
    Ok((0x20+n as u8, points))
}

fn collect_spu(mut bytes: &[u8], stream: u8) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(at) = bytes.windows(3).position(|p| p == [0, 0, 1]) {
        bytes = bytes.get(at+3..)?;
        let tag = *bytes.first()?;
        bytes = bytes.get(1..)?;
        match tag {
            0xba => {
                let n = match bytes.first()? & 0xc0 {
                    0x40 => 10 + usize::from(*bytes.get(9)? & 7),
                    0 => 8,
                    _ => return None,
                };
                bytes = bytes.get(n..)?;
            }
            0xb9 => break,
            0xbb..=0xff => {
                let n = usize::from(be16(bytes, 0)?);
                let p = bytes.get(2..2+n)?;
                bytes = bytes.get(2+n..)?;
                if tag != 0xbd || p.len()<3 { continue; }
                let payload = if p[0] & 0xc0 == 0x80 {
                    p.get(3+usize::from(p[2])..)?
                } else {
                    let mut i = p.iter().position(|&b| b!=0xff)?;
                    if p[i] & 0xc0 == 0x40 { i += 2; }
                    i += match *p.get(i)? {
                        0x0f => 1,
                        b if b & 0xf0 == 0x20 => 5,
                        b if b & 0xf0 == 0x30 => 10,
                        _ => continue,
                    };
                    p.get(i..)?
                };
                if payload.first() != Some(&stream) { continue; }
                out.extend_from_slice(&payload[1..]);
                if let Some(n) = be16(&out, 0).map(usize::from) {
                    if n < 4 || n > PACKET_LIMIT { return None; }
                    if n <= out.len() { out.truncate(n); return Some(out); }
                }
            }
            _ => {}
        }
    }
    None
}

impl Track {
    pub(super) fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= super::pgs::FILE_LIMIT, "DVD subtitle track exceeds 32 MiB.");
        let segment = elements(bytes).take(16).find_map(|(id, bytes)| (id == 0x18538067).then_some(bytes))
            .ok_or_else(|| anyhow::anyhow!("The subtitle container is invalid."))?;
        let (mut canvas, mut palette) = private_header(&[]);
        let mut vobsub = false;
        let mut scale = 0.001;
        let mut cues = Vec::new();
        for (id, data) in elements(segment).take(120_000) {
            match id {
                0x1549A966 => {
                    for (id, field) in elements(data).take(32) {
                        if id == 0x2AD7B1 && let Some(ns) = uint(field) {
                            scale = ns as f64 / 1_000_000_000.0;
                        }
                    }
                }
                0x1654AE6B => {
                    for (id, entry) in elements(data).take(8) {
                        if id != 0xAE { continue; }
                        let (mut is_dvd, mut private) = (false, &[][..]);
                        for (key, field) in elements(entry).take(64) {
                            match key {
                                0x86 => is_dvd = field == b"S_VOBSUB",
                                0x63A2 if field.len() < 64 * 1024 => private = field,
                                _ => {}
                            }
                        }
                        if is_dvd {
                            vobsub = true;
                            (canvas, palette) = private_header(private);
                            break;
                        }
                    }
                }
                0x1F43B675 if vobsub => {
                    let mut time = 0;
                    for (key, field) in elements(data).take(50_000) {
                        let (mut packet, mut duration) = (None, None);
                        match key {
                            0xE7 => { time = uint(field).unwrap_or(0); }
                            0xA3 => { packet = block(field); }
                            0xA0 => {
                                for (key, b) in elements(field).take(16) {
                                    match key {
                                        0xA1 => packet = block(b),
                                        0x9B => duration = uint(b).map(|n| n as f64 * scale),
                                        _ => {}
                                    }
                                }
                            }
                            _ => {}
                        }
                        if let Some((offset, packet)) = packet && packet.len() <= PACKET_LIMIT
                            && let Some(cue) = parse_spu(packet, (time as f64 + f64::from(offset)) * scale, duration)
                        {
                            cues.push(cue);
                            ensure!(cues.len() <= CUE_LIMIT, "Too many DVD subtitle cues.");
                        }
                    }
                }
                _ => {}
            }
        }
        ensure!(!cues.is_empty(), "The DVD subtitle track contains no readable images.");
        cues.sort_by(|a, b| a.start.total_cmp(&b.start));
        Ok(Self { canvas, palette, cues })
    }

    pub(super) fn index(&self, seconds: f64) -> Option<usize> {
        if !seconds.is_finite() || seconds < 0.0 { return None; }
        let i = self.cues.partition_point(|c| c.start <= seconds).checked_sub(1)?;
        (seconds < self.cues[i].end).then_some(i)
    }

    pub(super) fn render(&self, index: usize, crop: bool) -> Option<Arc<RenderImage>> {
        let cue = self.cues.get(index)?;
        let (x0, x1, y0, y1) = cue.control.area?;
        let (even, odd) = cue.control.field_offsets?;
        let width = usize::from(x1 - x0 + 1);
        let height = usize::from(y1 - y0 + 1);
        let (w, h) = (self.canvas.0.max(x1 + 1), self.canvas.1.max(y1 + 1));
        let mut pixels = ::image::RgbaImage::new(u32::from(w), u32::from(h));
        let colors = [0, 1, 2, 3].map(|i| {
            let [r, g, b] = self.palette[usize::from(cue.control.palette[i])];
            ::image::Rgba([b, g, r, cue.control.alpha[i] * 17])
        });
        for (field, mut cursor) in [(0, even * 2), (1, odd * 2)] {
            for row in (field..height).step_by(2) {
                let mut x = 0;
                while x < width {
                    let code = run_code(&cue.packet, &mut cursor)?;
                    let length = if code < 4 { width - x } else { usize::from(code >> 2) };
                    if length == 0 || x + length > width { return None; }
                    let color = colors[usize::from(code & 3)];
                    if color.0[3] != 0 {
                        for col in x..x+length {
                            pixels.put_pixel(u32::from(x0) + col as u32, u32::from(y0) + row as u32, color);
                        }
                    }
                    x += length;
                }
                cursor = (cursor + 1) & !1;
            }
        }
        super::pgs::image_for_overlay(pixels, crop)
    }
}

fn run_code(data: &[u8], cursor: &mut usize) -> Option<u16> {
    let mut read = || {
        let byte = *data.get(*cursor / 2)?;
        let n = if *cursor % 2 == 0 { byte >> 4 } else { byte & 15 };
        *cursor += 1;
        Some(u16::from(n))
    };
    let mut code = read()?;
    if code < 4 {
        code = (code << 4) | read()?;
        if code < 16 {
            code = (code << 4) | read()?;
            if code < 64 { code = (code << 4) | read()?; }
        }
    }
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dvd_rle_nibbles_and_eol() {
        let mut n = 0;
        assert_eq!(run_code(&[0xF3, 0x4C, 0x00, 0x02], &mut n), Some(15));
        assert_eq!(run_code(&[0xF3, 0x4C, 0x00, 0x02], &mut n), Some(0x34));
        assert_eq!(run_code(&[0xF3, 0x4C, 0x00, 0x02], &mut n), Some(0xC));
        assert_eq!(run_code(&[0xF3, 0x4C, 0x00, 0x02], &mut n), Some(2));
    }

    #[test]
    fn authored_canvas_palette() {
        let (canvas, palette) = private_header(b"size: 720x576\npalette: 123456, FFEEDD\n");
        assert_eq!(canvas, (720, 576));
        assert_eq!(palette[0], [0x12, 0x34, 0x56]);
        assert_eq!(palette[1], [0xff, 0xee, 0xdd]);
    }
}

#[cfg(test)]
mod sidecar_tests {
    use super::*;

    #[test]
    fn idx_language_default_preference_and_numeric_delay() {
        let input = "langidx: 3\nid: en, index: 0\ntimestamp: 00:00:00:500, filepos: 0\n\
                     id: ja, index: 3\ndelay: +00:00:00:250\ntimestamp: 00:00:00:500, filepos: 800\n";
        assert_eq!(pair_index(input, None).unwrap(), (0x23, vec![(0.75,0x800)]));
        assert_eq!(pair_index(input, Some("en")).unwrap(), (0x20, vec![(0.5,0)]));
        assert!(pair_index("id: en, index: 55", None).is_err());
    }

    #[test]
    fn sidecar_pair_keeps_interleaved_languages_and_display_end() {
        use super::super::subtitles::{self, Captions};
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/subtitles");
        let idx = folder.join("idx-sidecar.idx");
        let Captions::Dvd(track) = subtitles::read(&idx, None, None).unwrap() else { panic!("expected DVD"); };
        assert!(track.index(0.499).is_none());
        assert!(track.render(track.index(0.5).unwrap(), true).is_some());
        assert!(track.index(1.15).is_none());
        let Captions::Dvd(track) = subtitles::read(&idx.with_extension("sub"), None, Some("fr")).unwrap() else { panic!("expected DVD"); };
        assert!(track.index(0.6).is_some());
    }
    #[test]
    fn mpeg_pes_joins_our_stream_and_rejects_truncation() {
        let pack = [0,0,1,0xba,0x44,0,4,0,4,1,1,0x89,0xc3,0xf8];
        fn pes(n: u8, payload: &[u8]) -> Vec<u8> {
            let mut p = vec![0,0,1,0xbd,0,(4+payload.len()) as u8,0x80,0,0,n];
            p.extend_from_slice(payload);
            p
        }
        let bytes: Vec<_> = [pack.to_vec(), pes(0x21,&[0,8,7,7,7,7,7,7]),
            pes(0x20,&[0,8,1]), pack.to_vec(), pes(0x20,&[2,3,4,5,6])].concat();
        assert_eq!(collect_spu(&bytes,0x20).unwrap(), [0,8,1,2,3,4,5,6]);
        assert!(collect_spu(&bytes[..bytes.len()-1],0x20).is_none());
        assert!(collect_spu(&bytes,0x22).is_none());
    }
}
