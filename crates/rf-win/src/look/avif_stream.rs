//! Bounded native playback of an AVIF timed AV1 track, not the still primary item.
use anyhow::{Context, Result, ensure};
use filmcraft_codecs::video::{DecodedFrame, VideoDecoder, av1_factory};
use filmcraft_frame::PixelData;
use filmcraft_isobmff::{ByteSource, CodecConfig, Mp4File, Track};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    ops::Range,
    os::windows::fs::FileExt,
    path::Path,
};

use super::{
    decode::{Decoded, DecodedSource, bgra_within},
    hdr_avif::{children, exactly},
};
use crate::thumbs::Bgra;

const MAX_FRAMES: usize = 16_384;
const MAX_SAMPLE_BYTES: u32 = 16 << 20;
const MAX_FILE: u64 = 1 << 30;
const MAX_METADATA: u64 = 4 << 20;
const MAX_PIXELS: u64 = 8_388_608;
const MAX_AXIS: u32 = 4096;
const MAX_CACHE: usize = 24 << 20;
const MAX_PENDING_BYTES: usize = 64 << 20;
const MAX_PENDING_FRAMES: usize = 32;
const IDENTITY: [i32; 9] = [65536, 0, 0, 0, 65536, 0, 0, 0, 1073741824];

type Frame = (Bgra, u32);
type Picture = (DecodedFrame, Option<DecodedFrame>);
struct ReadAt(File, u64);
impl ByteSource for ReadAt {
    fn len(&self) -> u64 {
        self.1
    }
    fn read_at(&self, mut offset: u64, mut bytes: &mut [u8]) -> io::Result<()> {
        if offset
            .checked_add(bytes.len() as u64)
            .is_none_or(|end| end > self.1)
        {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        while !bytes.is_empty() {
            let n = self.0.seek_read(bytes, offset)?;
            if n == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            offset += n as u64;
            bytes = &mut bytes[n..];
        }
        Ok(())
    }
}

#[derive(Default)]
struct TrackTags {
    id: u32,
    repeat: bool,
    has_edit: bool,
    auxiliary: Option<u32>,
    is_alpha: bool,
    premultiplied: bool,
}
struct Envelope {
    src: ReadAt,
    ranges: Vec<Range<u64>>,
    tags: Vec<TrackTags>,
}

fn be(data: &[u8], i: usize) -> Result<u32> {
    Ok(u32::from_be_bytes(
        data.get(i..i + 4)
            .context("Truncated AVIF metadata")?
            .try_into()?,
    ))
}
fn once<'a>(boxes: &[([u8; 4], &'a [u8])], key: &[u8; 4]) -> Result<Option<&'a [u8]>> {
    if boxes.iter().any(|(k, _)| k == key) {
        Ok(Some(exactly(boxes, key)?))
    } else {
        Ok(None)
    }
}

fn check_track(bytes: &[u8]) -> Result<TrackTags> {
    let boxes = children(bytes)?;
    let hd = exactly(&boxes, b"tkhd")?;
    let id = match hd.first() {
        Some(0) => be(hd, 12)?,
        Some(1) => be(hd, 20)?,
        _ => anyhow::bail!("Unsupported AVIF track header"),
    };
    let mut tags = TrackTags {
        id,
        ..TrackTags::default()
    };
    if let Some(edts) = once(&boxes, b"edts")? {
        let edits = children(edts)?;
        let elst = exactly(&edits, b"elst")?;
        tags.has_edit = true;
        tags.repeat = be(elst, 0)? & 1 != 0;
        ensure!(be(elst, 4)? == 1, "Unsupported AVIF edit list");
    }
    if let Some(tref) = once(&boxes, b"tref")? {
        let refs = children(tref)?;
        if let Some(aux) = once(&refs, b"auxl")? {
            ensure!(aux.len() == 4, "Ambiguous AVIF auxiliary reference");
            tags.auxiliary = Some(be(aux, 0)?);
        }
        tags.premultiplied = once(&refs, b"prem")?.is_some();
    }
    // The general demuxer allows video-sized sample counts. Preflight all
    // tracks, including non-image tracks, before invoking its allocator.
    let media = children(exactly(&boxes, b"mdia")?)?;
    let info = children(exactly(&media, b"minf")?)?;
    let sample = children(exactly(&info, b"stbl")?)?;
    let a = once(&sample, b"stsz")?;
    let b = once(&sample, b"stz2")?;
    ensure!(
        a.is_some() ^ b.is_some(),
        "Expected one AVIF sample-size table"
    );
    ensure!(
        be(a.or(b).unwrap(), 8)? as usize <= MAX_FRAMES,
        "Animated AVIF has too many frames"
    );
    for name in [
        b"stts", b"ctts", b"stsc", b"stss", b"stco", b"co64", b"sbgp", b"sgpd",
    ] {
        if let Some(table) = once(&sample, name)? {
            ensure!(
                table.len() <= 12 * MAX_FRAMES + 32,
                "Animated AVIF table exceeds playback limit"
            );
        }
    }
    if tags.auxiliary.is_some() {
        let stsd = exactly(&sample, b"stsd")?;
        ensure!(be(stsd, 4)? == 1, "Ambiguous AVIF auxiliary sample format");
        let entries = children(stsd.get(8..).context("Truncated AVIF sample description")?)?;
        let av1 = exactly(&entries, b"av01")?;
        let props = children(
            av1.get(78..)
                .context("Truncated AVIF visual sample description")?,
        )?;
        tags.is_alpha =
            exactly(&props, b"auxi")? == b"\0\0\0\0urn:mpeg:mpegB:cicp:systems:auxiliary:alpha\0";
    }
    Ok(tags)
}

fn envelope(path: &Path) -> Result<Option<Envelope>> {
    let mut src = File::open(path)?;
    let len = src.metadata()?.len();
    if len < 16 {
        return Ok(None);
    }
    let mut header = [0u8; 8];
    src.read_exact(&mut header)?;
    let brand_type = &header[4..];
    let ftyp_len = be(&header, 0)? as usize;
    if brand_type != b"ftyp" || !(16..=1024).contains(&ftyp_len) {
        return Ok(None);
    }
    let mut brands = vec![0u8; ftyp_len - 8];
    src.read_exact(&mut brands)?;
    let is_avis = &brands[..4] == b"avis" || brands[8..].chunks_exact(4).any(|b| b == b"avis");
    if !is_avis {
        return Ok(None);
    }
    ensure!(len <= MAX_FILE, "Animated AVIF exceeds 1 GiB");
    let mut offset = ftyp_len as u64;
    let mut tags = None;
    let mut ranges = Vec::new();
    let mut boxes = 0;
    while offset < len {
        boxes += 1;
        ensure!(
            boxes <= 1024 && len - offset >= 8,
            "Invalid top-level AVIF boxes"
        );
        src.seek(SeekFrom::Start(offset))?;
        src.read_exact(&mut header)?;
        let (size, head) = match be(&header, 0)? {
            0 => (len - offset, 8),
            1 => {
                let mut b = [0u8; 8];
                src.read_exact(&mut b)?;
                (u64::from_be_bytes(b), 16)
            }
            n => (u64::from(n), 8),
        };
        ensure!(
            size >= head && size <= len - offset,
            "Invalid AVIF box size"
        );
        let payload = offset + head;
        match &header[4..] {
            b"moov" => {
                ensure!(
                    tags.is_none() && size - head <= MAX_METADATA,
                    "Invalid or oversized AVIF movie metadata"
                );
                let mut movie = vec![0; (size - head) as usize];
                src.read_exact(&mut movie)?;
                let moov = children(&movie)?;
                ensure!(
                    !moov.iter().any(|(k, _)| k == b"mvex"),
                    "Fragmented AVIF is not supported"
                );
                let mut parsed = Vec::new();
                for (_, p) in moov.iter().filter(|(k, _)| k == b"trak") {
                    ensure!(parsed.len() < 8, "Too many AVIF image tracks");
                    parsed.push(check_track(p)?);
                }
                tags = Some(parsed);
            }
            b"mdat" => ranges.push(payload..offset + size),
            b"moof" | b"ftyp" => anyhow::bail!("Unsupported AVIF container"),
            _ => {}
        }
        offset += size;
    }
    ensure!(!ranges.is_empty(), "Missing AVIF sample data");
    Ok(Some(Envelope {
        src: ReadAt(src, len),
        ranges,
        tags: tags.context("Missing AVIF movie metadata")?,
    }))
}

fn loop_count(movie: &Mp4File, track: &Track, tags: &TrackTags) -> Result<Option<u16>> {
    // ISO image-sequence repetition is signaled by the low elst flag.
    // When unspecified, loop, as with most image viewers.
    if !tags.has_edit {
        return Ok(None);
    }
    let [edit] = track.edits.as_slice() else {
        anyhow::bail!("Invalid AVIF sequence timing");
    };
    ensure!(
        movie.timescale > 0 && edit.media_time == 0 && edit.media_rate == 65536,
        "Unsupported AVIF edit timing"
    );
    if !tags.repeat {
        return Ok(Some(1));
    }
    if matches!(
        track.tkhd_duration,
        0xffff_ffff | 0x7fff_ffff_ffff_ffff | u64::MAX
    ) {
        return Ok(None);
    }
    ensure!(
        edit.segment_duration != 0 && track.tkhd_duration != 0,
        "Invalid AVIF repetition length"
    );
    let plays = track.tkhd_duration.div_ceil(edit.segment_duration);
    Ok(Some(u16::try_from(plays).unwrap_or(u16::MAX)))
}

fn frame_delay(delta: u32, timescale: u32) -> u32 {
    ((u64::from(delta) * 1000 + u64::from(timescale) / 2) / u64::from(timescale))
        .clamp(1, u64::from(u32::MAX)) as u32
}

struct AlphaTrack {
    index: usize,
    decoder: Box<dyn VideoDecoder>,
    frames: BTreeMap<i64, DecodedFrame>,
}

fn open_alpha(
    movie: &Mp4File,
    tags: &[TrackTags],
    color: &Track,
    ranges: &[Range<u64>],
    width: u32,
    height: u32,
) -> Result<Option<AlphaTrack>> {
    let mut linked = tags
        .iter()
        .filter(|v| v.auxiliary == Some(color.id) && v.is_alpha);
    let Some(meta) = linked.next() else {
        return Ok(None);
    };
    ensure!(linked.next().is_none(), "Multiple AVIF alpha tracks");
    let (i, t) = movie
        .tracks
        .iter()
        .enumerate()
        .find(|(_, t)| t.id == meta.id)
        .context("Missing AVIF alpha track")?;
    ensure!(
        t.handler.0 == *b"auxv"
            && t.matrix == IDENTITY
            && t.entries.len() == 1
            && t.timescale == color.timescale
            && t.samples.len() == color.samples.len(),
        "Unaligned AVIF alpha track"
    );
    let entry = &t.entries[0];
    let v = entry.video.as_ref().context("Invalid AVIF alpha entry")?;
    ensure!(
        matches!(&entry.codec,CodecConfig::Av1(cfg) if cfg.monochrome)
            && entry.data_reference_index == 1
            && v.clean_aperture.is_none()
            && v.pixel_aspect.is_none_or(|(a, b)| a == b && a != 0)
            && (u32::from(v.width), u32::from(v.height)) == (width, height),
        "Unsupported animated AVIF alpha geometry"
    );
    for (a, c) in t.samples.iter().zip(&color.samples) {
        ensure!(
            a.pts == c.pts
                && a.dts == c.dts
                && a.duration == c.duration
                && (!c.is_sync || a.is_sync)
                && a.description_index == 1
                && (1..=MAX_SAMPLE_BYTES).contains(&a.size)
                && a.offset
                    .checked_add(u64::from(a.size))
                    .is_some_and(|end| ranges.iter().any(|r| a.offset >= r.start && end <= r.end)),
            "Unsafe or unaligned AVIF alpha sample"
        );
    }
    let decoder = av1_factory(entry).context("No native AV1 alpha decoder")??;
    Ok(Some(AlphaTrack {
        index: i,
        decoder,
        frames: BTreeMap::new(),
    }))
}

fn apply_alpha(rgba: &mut [u8], f: DecodedFrame, w: u32, h: u32) -> Result<()> {
    ensure!(
        (f.frame.width, f.frame.height) == (w, h)
            && !f.draft
            && f.frame.color.range == filmcraft_color::Range::Full,
        "Invalid AVIF alpha plane"
    );
    let n = rgba.len() / 4;
    match f.frame.data {
        PixelData::Yuv8 { planes, .. } if planes[0].as_slice().len() == n => {
            for (p, a) in rgba.chunks_exact_mut(4).zip(planes[0].iter()) {
                p[3] = *a;
            }
        }
        PixelData::Yuv16 {
            planes,
            bits: bits @ (10 | 12),
            ..
        } if planes[0].as_slice().len() == n => {
            let max = (1u32 << bits) - 1;
            for (p, a) in rgba.chunks_exact_mut(4).zip(planes[0].iter()) {
                p[3] = ((u32::from(*a).min(max) * 255 + max / 2) / max) as u8;
            }
        }
        _ => anyhow::bail!("Unsupported AVIF alpha pixel layout"),
    }
    Ok(())
}
pub struct AvifStream {
    movie: Mp4File,
    src: ReadAt,
    track: usize,
    presentation: Vec<(i64, usize)>,
    reorder: bool,
    last_output: Option<usize>,
    pending: BTreeMap<usize, (Picture, usize)>,
    pending_bytes: usize,
    decoder: Box<dyn VideoDecoder>,
    alpha: Option<AlphaTrack>,
    colors: BTreeMap<i64, DecodedFrame>,
    loop_count: Option<u16>,
    width: u32,
    height: u32,
    max_side: u32,
    next_sample: usize,
    flushed: bool,
    cache: VecDeque<(usize, Frame)>,
    cache_bytes: usize,
}

impl AvifStream {
    pub fn open(path: &Path, max_side: u32) -> Result<Option<(Self, Decoded)>> {
        if !path
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| x.eq_ignore_ascii_case("avif") || x.eq_ignore_ascii_case("avifs"))
        {
            return Ok(None);
        }
        let Some(Envelope { src, ranges, tags }) = envelope(path)? else {
            return Ok(None);
        };
        let movie = filmcraft_isobmff::open(&src)?;
        let mut candidates = movie.tracks.iter().enumerate().filter_map(|(i, t)| {
            let meta = tags.iter().find(|v| v.id == t.id)?;
            (meta.auxiliary.is_none()
                && matches!(&t.handler.0, b"pict" | b"vide")
                && t.enabled
                && t.entries
                    .first()
                    .is_some_and(|e| matches!(&e.codec, CodecConfig::Av1(_))))
            .then_some((i, t, meta))
        });
        let Some((index, track, meta)) = candidates.next() else {
            return Ok(None);
        };
        ensure!(
            candidates.next().is_none(),
            "Ambiguous AVIF timed color tracks"
        );
        if track.samples.len() < 2 {
            return Ok(None);
        }
        ensure!(
            !meta.premultiplied,
            "Premultiplied animated AVIF is not supported"
        );
        ensure!(
            track.matrix == IDENTITY
                && track.timescale != 0
                && track.entries.len() == 1
                && track.samples.len() <= MAX_FRAMES
                && track.samples[0].is_sync,
            "Unsupported AVIF track layout"
        );
        let entry = &track.entries[0];
        let v = entry.video.as_ref().context("Invalid AVIF visual entry")?;
        ensure!(
            entry.data_reference_index == 1
                && v.clean_aperture.is_none()
                && v.pixel_aspect.is_none_or(|(a, b)| a == b && a != 0),
            "Unsupported AVIF sample geometry"
        );
        let (width, height) = (u32::from(v.width), u32::from(v.height));
        ensure!(
            width > 0
                && height > 0
                && width <= MAX_AXIS
                && height <= MAX_AXIS
                && u64::from(width) * u64::from(height) <= MAX_PIXELS,
            "Animated AVIF canvas exceeds playback limit"
        );
        let mut prev_dts = None;
        for s in &track.samples {
            ensure!(
                s.duration != 0
                    && s.dts >= 0
                    && s.pts >= 0
                    && prev_dts.is_none_or(|p| s.dts > p)
                    && s.description_index == 1
                    && (1..=MAX_SAMPLE_BYTES).contains(&s.size)
                    && s.offset
                        .checked_add(u64::from(s.size))
                        .is_some_and(|end| ranges
                            .iter()
                            .any(|r| s.offset >= r.start && end <= r.end)),
                "Invalid or unsupported AVIF timed sample"
            );
            prev_dts = Some(s.dts);
        }
        let mut presentation: Vec<_> = track
            .samples
            .iter()
            .enumerate()
            .map(|(i, s)| (s.pts, i))
            .collect();
        presentation.sort_unstable();
        ensure!(
            presentation.windows(2).all(|w| w[1].0 > w[0].0),
            "Duplicate AVIF presentation timestamps"
        );
        let reorder = presentation.iter().enumerate().any(|(i, &(_, s))| i != s);
        let loop_count = loop_count(&movie, track, meta)?;
        let decoder = av1_factory(entry).context("No native AV1 decoder")??;
        let alpha = open_alpha(&movie, &tags, track, &ranges, width, height)?;
        let mut stream = Self {
            src,
            movie,
            track: index,
            presentation,
            reorder,
            last_output: None,
            pending: BTreeMap::new(),
            pending_bytes: 0,
            decoder,
            alpha,
            colors: BTreeMap::new(),
            loop_count,
            width,
            height,
            max_side: max_side.clamp(1, MAX_AXIS),
            next_sample: 0,
            flushed: false,
            cache: VecDeque::new(),
            cache_bytes: 0,
        };
        let first = stream
            .frame(0, || false)?
            .context("Missing first animated AVIF frame")?;
        // No eager all-frame decoding; one output frame primes both UI and stream.
        let decoded = Decoded {
            source: DecodedSource::Image,
            frames: vec![first],
            orientation: 1,
            exif: Vec::new(),
            width,
            height,
        };
        Ok(Some((stream, decoded)))
    }

    pub fn frame_count(&self) -> usize {
        self.movie.tracks[self.track].samples.len()
    }
    pub fn loop_plays(&self) -> Option<u16> {
        self.loop_count
    }
    pub fn original_frame_timing(&self, index: usize) -> Option<(u32, u32)> {
        let t = &self.movie.tracks[self.track];
        let &(pts, sample) = self.presentation.get(index)?;
        let delta = self.presentation.get(index + 1)
            .map(|&(next, _)| next.saturating_sub(pts).min(i64::from(u32::MAX)) as u32)
            .unwrap_or(t.samples[sample].duration);
        Some((delta, t.timescale))
    }
    pub fn backend_name(&self) -> &str {
        self.decoder.name()
    }

    fn cached(&self, index: usize) -> Option<Frame> {
        self.cache
            .iter()
            .find(|(i, _)| *i == index)
            .map(|(_, (b, d))| {
                (
                    Bgra {
                        width: b.width,
                        height: b.height,
                        data: b.data.clone(),
                    },
                    *d,
                )
            })
    }

    fn picture_index(&self, pts: i64) -> Result<usize> {
        self.presentation
            .binary_search_by_key(&pts, |&(p, _)| p)
            .ok()
            .context("Unexpected AVIF frame timestamp")
    }

    fn render(&self, idx: usize, (f, alpha): Picture) -> Result<Frame> {
        let t = &self.movie.tracks[self.track];
        ensure!(
            f.frame.width == self.width && f.frame.height == self.height && !f.draft,
            "Decoded AVIF frame geometry changed"
        );
        let mut pixels = f.frame.to_rgba8();
        if let Some(alpha) = alpha {
            apply_alpha(&mut pixels, alpha, self.width, self.height)?;
        }
        let rgba = image::RgbaImage::from_raw(self.width, self.height, pixels)
            .context("Invalid AVIF pixel buffer")?;
        let delta = self
            .presentation
            .get(idx + 1)
            .map(|&(pts, _)| pts.saturating_sub(f.pts).min(i64::from(u32::MAX)) as u32)
            .unwrap_or(t.samples[self.presentation[idx].1].duration);
        let delay = frame_delay(delta, t.timescale);
        Ok((bgra_within(rgba, self.max_side), delay))
    }

    fn remember(&mut self, index: usize, f: &Frame) {
        if f.0.data.len() > MAX_CACHE || self.cache.iter().any(|(i, _)| *i == index) {
            return;
        }
        while self.cache.len() >= 5 || self.cache_bytes + f.0.data.len() > MAX_CACHE {
            if let Some((_, (b, _))) = self.cache.pop_front() {
                self.cache_bytes -= b.data.len();
            }
        }
        self.cache_bytes += f.0.data.len();
        self.cache.push_back((
            index,
            (
                Bgra {
                    width: f.0.width,
                    height: f.0.height,
                    data: f.0.data.clone(),
                },
                f.1,
            ),
        ));
    }

    fn picture_bytes(f: &DecodedFrame) -> usize {
        match &f.frame.data {
            PixelData::Rgba8(p) => p.as_slice().len(),
            PixelData::RgbaF32(p) => p.as_slice().len().saturating_mul(4),
            PixelData::Yuv8 { planes, alpha, .. } => planes
                .iter()
                .map(|p| p.as_slice().len())
                .sum::<usize>()
                .saturating_add(alpha.as_ref().map_or(0, |p| p.as_slice().len())),
            PixelData::Yuv16 { planes, alpha, .. } => planes
                .iter()
                .map(|p| p.as_slice().len())
                .sum::<usize>()
                .saturating_add(alpha.as_ref().map_or(0, |p| p.as_slice().len()))
                .saturating_mul(2),
        }
    }

    // FilmCraft/AV1 can release a batch when frame workers catch up. Retain
    // native planes in presentation order, convert only a requested picture,
    // and evict the furthest future first so the next playback call won't
    // rewind an entire GOP just because the converted-frame cache is small.
    fn stage(&mut self, index: usize, picture: Picture) {
        let bytes = Self::picture_bytes(&picture.0)
            .saturating_add(picture.1.as_ref().map_or(0, Self::picture_bytes));
        if bytes > MAX_PENDING_BYTES || self.pending.contains_key(&index) {
            return;
        }
        while self.pending.len() >= MAX_PENDING_FRAMES
            || self.pending_bytes + bytes > MAX_PENDING_BYTES
        {
            let Some((&last, _)) = self.pending.last_key_value() else {
                break;
            };
            if last < index {
                return;
            }
            if let Some((_, (_, b))) = self.pending.pop_last() {
                self.pending_bytes -= b;
            }
        }
        self.pending_bytes += bytes;
        self.pending.insert(index, (picture, bytes));
    }

    fn pop_picture(&mut self, index: usize) -> Option<Picture> {
        let (p, bytes) = self.pending.remove(&index)?;
        self.pending_bytes -= bytes;
        Some(p)
    }

    fn finish(
        &mut self,
        index: usize,
        picture: Picture,
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<Frame>> {
        if cancelled() {
            self.stage(index, picture);
            return Ok(None);
        }
        let frame = self.render(index, picture)?;
        self.remember(index, &frame);
        Ok(Some(frame))
    }

    fn reset(&mut self, sample: usize) {
        self.decoder.reset();
        self.colors.clear();
        self.pending.clear();
        self.pending_bytes = 0;
        if let Some(alpha) = &mut self.alpha {
            alpha.decoder.reset();
            alpha.frames.clear();
        }
        self.next_sample = sample;
        self.flushed = false;
        self.last_output = None;
    }

    fn decode_pair(&mut self, sample: Option<usize>) -> Result<Vec<Picture>> {
        let pts = sample.map(|i| self.movie.tracks[self.track].samples[i].pts);
        let get = |track: usize, decoder: &mut dyn VideoDecoder| -> Result<Vec<DecodedFrame>> {
            match sample.zip(pts) {
                Some((i, pts)) => {
                    Ok(decoder.decode(&self.movie.read_sample(&self.src, track, i)?, pts)?)
                }
                None => Ok(decoder.flush()),
            }
        };
        let colors = get(self.track, self.decoder.as_mut())?;
        let Some(alpha) = &mut self.alpha else {
            return Ok(colors.into_iter().map(|f| (f, None)).collect());
        };
        for f in colors {
            ensure!(
                self.colors.insert(f.pts, f).is_none(),
                "Duplicate AVIF color frame timestamp"
            );
        }
        for f in get(alpha.index, alpha.decoder.as_mut())? {
            ensure!(
                alpha.frames.insert(f.pts, f).is_none(),
                "Duplicate AVIF alpha frame timestamp"
            );
        }
        let matched: Vec<_> = self
            .colors
            .keys()
            .filter(|pts| alpha.frames.contains_key(pts))
            .copied()
            .collect();
        let result = matched
            .into_iter()
            .filter_map(|pts| self.colors.remove(&pts).zip(alpha.frames.remove(&pts)))
            .map(|(color, alpha)| (color, Some(alpha)))
            .collect();
        ensure!(
            self.colors.len() + alpha.frames.len() <= 4,
            "AVIF alpha decoder fell out of sync"
        );
        if sample.is_none() {
            ensure!(
                self.colors.is_empty() && alpha.frames.is_empty(),
                "Missing AVIF alpha or color frame"
            );
        }
        Ok(result)
    }

    pub fn frame(&mut self, index: usize, cancelled: impl Fn() -> bool) -> Result<Option<Frame>> {
        ensure!(index < self.frame_count(), "AVIF frame index out of range");
        if cancelled() {
            return Ok(None);
        }
        if let Some(f) = self.cached(index) {
            return Ok(Some(f));
        }
        while self
            .pending
            .first_key_value()
            .is_some_and(|(&i, _)| i < index)
        {
            if let Some((_, (_, bytes))) = self.pending.pop_first() {
                self.pending_bytes -= bytes;
            }
        }
        if let Some(p) = self.pop_picture(index) {
            return self.finish(index, p, cancelled);
        }
        let key = if self.reorder {
            0
        } else {
            self.movie.tracks[self.track].sync_sample_before(self.presentation[index].1)
        };
        if self.flushed || self.last_output.is_some_and(|i| i >= index) || key > self.next_sample {
            self.reset(key);
        }
        while !self.flushed {
            if cancelled() {
                return Ok(None);
            }
            let sample = (self.next_sample < self.frame_count()).then_some(self.next_sample);
            let output = self.decode_pair(sample);
            if output.is_err() {
                self.reset(key);
            }
            let pics = output?;
            if sample.is_some() {
                self.next_sample += 1;
            } else {
                self.flushed = true;
            }
            let mut wanted = None;
            for p in pics {
                let i = self.picture_index(p.0.pts)?;
                self.last_output = Some(self.last_output.map_or(i, |old| old.max(i)));
                if i == index {
                    wanted = Some(p);
                } else if i > index {
                    self.stage(i, p);
                }
            }
            if let Some(p) = wanted {
                return self.finish(index, p, cancelled);
            }
        }
        anyhow::bail!("Timed AVIF decoder did not return the requested frame")
    }
}
