//! Bounded native timed-text extraction for MP4/MOV, including self-contained fragments.
//! Discover captions from headers, without building video/audio sample indexes.
use std::{cell::{Cell, RefCell}, collections::HashSet, fs::File, io::{self, BufReader, Read, Seek, SeekFrom}, path::Path, time::{Duration, Instant}};
use anyhow::{Context as _, Result, bail, ensure};
use filmcraft_isobmff::{ByteSource, Mp4File, Track, TrackKind};
use super::subtitles::{self, Captions, Cue, EmbeddedTrack};

#[path = "subtitle_http.rs"]
mod subtitle_http;

const MAX_INDEX_SAMPLES: u64 = 4_000_000;
const MAX_CAPTION_SAMPLES: u64 = 100_000;
const MAX_MOOV: u64 = 16 * 1024 * 1024;
const MAX_STPP_SAMPLE: u32 = 512 * 1024;
const MAX_STPP_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_STPP_MODEL_BYTES: usize = 24 * 1024 * 1024;

struct Input {
    data: InputData,
    len: u64,
    remaining: Cell<u32>,
    expires: Instant,
}
enum InputData {
    File(RefCell<BufReader<File>>),
    Http(subtitle_http::Source),
}
impl Input {
    fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        let meta = file.metadata()?;
        ensure!(meta.is_file(), "Not a regular local media file");
        Ok(Self { data: InputData::File(RefCell::new(BufReader::new(file))), len: meta.len(),
            remaining: Cell::new(230_000), expires: Instant::now() + Duration::from_secs(15) })
    }
    fn network(url: &str, selecting: bool) -> Result<Self> {
        let expires = Instant::now() + Duration::from_secs(if selecting { 18 } else { 5 });
        let source = subtitle_http::Source::open(url, expires, selecting)?;
        Ok(Self { len: source.len(), data: InputData::Http(source), remaining: Cell::new(230_000), expires })
    }
    fn bytes<const N: usize>(&self, at: u64, end: u64) -> Result<[u8; N]> {
        ensure!(at.checked_add(N as u64).is_some_and(|v| v <= end), "Truncated MP4 subtitle metadata");
        let mut buf = [0; N];
        self.read_at(at, &mut buf)?;
        Ok(buf)
    }
}
impl ByteSource for Input {
    fn len(&self) -> u64 { self.len }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let n = self.remaining.get();
        if n == 0 || buf.len() as u64 > MAX_MOOV || Instant::now() >= self.expires {
            return Err(io::Error::other("MP4 subtitle read budget exceeded"));
        }
        self.remaining.set(n - 1);
        match &self.data {
            InputData::File(file) => {
                let mut f = file.borrow_mut();
                f.seek(SeekFrom::Start(offset))?;
                f.read_exact(buf)
            }
            InputData::Http(source) => source.read_at(offset, buf),
        }
    }
}

#[derive(Clone, Copy)]
struct Atom { kind: [u8; 4], body: u64, end: u64 }
fn atoms(input: &Input, mut at: u64, end: u64) -> Result<Vec<Atom>> {
    let mut out = Vec::new();
    while at < end {
        ensure!(out.len() < 8192, "Too many MP4 boxes");
        let h = input.bytes::<8>(at, end)?;
        let n = u32::from_be_bytes(h[..4].try_into()?);
        let (size, header) = match n {
            0 => (end - at, 8),
            1 => (u64::from_be_bytes(input.bytes::<8>(at + 8, end)?), 16),
            n => (u64::from(n), 8),
        };
        let next = at.checked_add(size).context("MP4 box position overflow")?;
        ensure!(size >= header && next <= end, "Invalid MP4 box length");
        out.push(Atom { kind: h[4..].try_into()?, body: at + header, end: next });
        at = next;
    }
    Ok(out)
}
fn get(atoms: &[Atom], kind: &[u8; 4]) -> Option<Atom> {
    atoms.iter().find(|a| &a.kind == kind).copied()
}
fn children(input: &Input, atom: Atom) -> Result<Vec<Atom>> {
    atoms(input, atom.body, atom.end)
}

pub(super) fn candidate(path: &Path) -> bool {
    path.extension().and_then(|s| s.to_str()).is_some_and(|v|
        ["mp4", "m4v", "mov", "3gp", "3g2"].iter().any(|e| v.eq_ignore_ascii_case(e)))
}

fn language(input: &Input, atom: Atom) -> Option<String> {
    let v = input.bytes::<1>(atom.body, atom.end).ok()?[0];
    let offset = match v { 0 => 20, 1 => 32, _ => return None };
    let bits = u16::from_be_bytes(input.bytes::<2>(atom.body + offset, atom.end).ok()?);
    let mut chars = String::with_capacity(3);
    for shift in [10, 5, 0] {
        let c = ((bits >> shift) & 31) as u8;
        if !(1..=26).contains(&c) { return None; }
        chars.push(char::from(b'a' - 1 + c));
    }
    (chars != "und").then_some(chars)
}

struct Scan { tracks: Vec<EmbeddedTrack>, media: Vec<Atom> }

fn scan(input: &Input, selecting: bool) -> Result<Scan> {
    let top = atoms(input, 0, input.len)?;
    let mut movies = top.iter().filter(|a| &a.kind == b"moov");
    let moov = *movies.next().context("No MP4 movie metadata")?;
    ensure!(movies.next().is_none() && moov.end - moov.body <= MAX_MOOV, "MP4 movie metadata exceeds subtitle limits");
    let fragmented = top.iter().any(|a| &a.kind == b"moof");
    let media: Vec<_> = top.iter().filter(|a| &a.kind == b"mdat").copied().collect();
    ensure!(!media.is_empty(), "No usable MP4 data boxes");
    let mut found = Vec::new();
    let mut subtitle_ordinal = 0;
    let mut samples = 0u64;
    if selecting && fragmented {
        // The media demuxer collects fragment metadata before parsing it. Bound
        // the aggregate allocation, including trun counts for non-caption tracks.
        let mut fragment_bytes = 0u64;
        for moof in top.iter().filter(|a| &a.kind == b"moof") {
            fragment_bytes += moof.end - moof.body;
            ensure!(fragment_bytes <= 32 * 1024 * 1024, "MP4 subtitle fragment metadata exceeds 32 MiB");
            for traf in children(input, *moof)?.into_iter().filter(|a| &a.kind == b"traf") {
                for run in children(input, traf)?.into_iter().filter(|a| &a.kind == b"trun") {
                    samples += u64::from(u32::from_be_bytes(input.bytes::<4>(run.body+4, run.end)?));
                    ensure!(samples <= MAX_INDEX_SAMPLES, "MP4 subtitle indexing sample budget exceeded");
                }
            }
        }
    }
    let movie = children(input, moov)?;
    let tracks = movie.iter().filter(|a| &a.kind == b"trak");
    for (track_index, track) in tracks.enumerate() {
        ensure!(track_index < 128, "Too many MP4 tracks");
        let track_boxes = children(input, *track)?;
        let Some(mdia) = get(&track_boxes, b"mdia") else { continue; };
        let media_boxes = children(input, mdia)?;
        let Some(hdlr) = get(&media_boxes, b"hdlr") else { continue; };
        let handler = input.bytes::<4>(hdlr.body + 8, hdlr.end)?;
        let is_sub = matches!(&handler, b"text" | b"sbtl" | b"subt" | b"clcp");
        if is_sub { subtitle_ordinal += 1; }
        let Some(minf) = get(&media_boxes, b"minf") else { continue; };
        let Some(stbl) = get(&children(input, minf)?, b"stbl") else { continue; };
        let tables = children(input, stbl)?;
        // The shared demuxer indexes all tracks on selection. Limit its total
        // sample allocation up front, including constant-size audio sample tables.
        let mut track_samples = 0u64;
        let mut any_size = false;
        for table in tables.iter().filter(|a| matches!(&a.kind, b"stsz" | b"stz2")) {
            ensure!(!any_size, "Duplicate MP4 sample-size tables");
            any_size = true;
            track_samples = u64::from(u32::from_be_bytes(input.bytes::<4>(table.body + 8, table.end)?));
            samples += track_samples;
            ensure!(samples <= MAX_INDEX_SAMPLES, "MP4 subtitle indexing sample budget exceeded");
        }
        if !is_sub || (!fragmented && track_samples == 0) || track_samples > MAX_CAPTION_SAMPLES || subtitle_ordinal > 64 { continue; }
        let Some(stsd) = get(&tables, b"stsd").filter(|a| a.end - a.body >= 8) else { continue; };
        let entries = atoms(input, stsd.body + 8, stsd.end)?;
        let codec = match entries.first().map(|a| &a.kind) {
            Some(b"tx3g") => "mov_text",
            Some(b"wvtt") => "webvtt",
            Some(b"stpp") => "ttml",
            _ => continue,
        };
        // A self-contained description references the first data reference.
        // Never let a track point us to a URL or other external media file.
        if !entries.iter().all(|a| input.bytes::<2>(a.body + 6, a.end).ok() == Some([0, 1])) { continue; }
        let title = (hdlr.end - hdlr.body).saturating_sub(24).min(128) as usize;
        let mut name = vec![0; title];
        if !name.is_empty() { input.read_at(hdlr.body + 24, &mut name)?; }
        let name = String::from_utf8_lossy(&name);
        let title = subtitles::clean_label(name.trim_matches('\0')).filter(|v| !matches!(v.as_str(), "SubtitleHandler" | "TextHandler"));
        let default = get(&track_boxes, b"tkhd").and_then(|a| input.bytes::<4>(a.body, a.end).ok())
            .is_some_and(|flags| flags[3] & 1 != 0);
        found.push(EmbeddedTrack { index: subtitle_ordinal - 1, codec: codec.into(),
            language: get(&media_boxes, b"mdhd").and_then(|a| language(input, a)), title,
            native: true, forced: false, default });
    }
    Ok(Scan { tracks: found, media })
}

pub(super) fn discover(path: &Path) -> Vec<EmbeddedTrack> {
    if !candidate(path) { return Vec::new(); }
    Input::open(path).and_then(|input| scan(&input, false)).map(|s| s.tracks).unwrap_or_default()
}

/// Only called for explicit direct-URL playback. The movie and its subtitle
/// data come from the same URL; there are no secondary media or track URLs.
pub(super) fn discover_network(url: &str, name: &str) -> Vec<EmbeddedTrack> {
    if !candidate(Path::new(name)) { return Vec::new(); }
    Input::network(url, false).and_then(|input| scan(&input, false))
        .map(|scan| scan.tracks).unwrap_or_default()
}

pub(super) fn read_network(url: &str, name: &str, ordinal: usize) -> Result<Captions> {
    ensure!(candidate(Path::new(name)), "This direct stream is not supported for subtitle extraction.");
    read_input(&Input::network(url, true)?, ordinal)
}

fn timed_text(sample: &[u8]) -> Option<String> {
    let n = u16::from_be_bytes(sample.get(..2)?.try_into().ok()?) as usize;
    let text = sample.get(2..2 + n)?;
    let decoded = if text.starts_with(&[0xfe, 0xff]) || text.starts_with(&[0xff, 0xfe]) {
        if text.len() % 2 != 0 { return None; }
        let little = text[0] == 0xff;
        char::decode_utf16(text[2..].chunks_exact(2).map(|p|
            if little { u16::from_le_bytes([p[0], p[1]]) } else { u16::from_be_bytes([p[0], p[1]]) }))
            .collect::<std::result::Result<String, _>>().ok()?
    } else {
        std::str::from_utf8(text).ok()?.trim_start_matches('\u{feff}').to_owned()
    };
    // TX3G is plain text: angle brackets are literal, not HTML.
    let normalized = decoded.replace("\r\n", "\n").replace('\r', "\n");
    let cleaned: String = normalized.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .take(subtitles::MAX_CUE_CHARS).collect();
    let cleaned = cleaned.trim();
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

fn packet_boxes(mut sample: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let n = u32::from_be_bytes(sample.get(..4)?.try_into().ok()?) as usize;
        let kind = sample.get(4..8)?.try_into().ok()?;
        let (size, head) = match n {
            0 => (sample.len(), 8),
            1 => (usize::try_from(u64::from_be_bytes(sample.get(8..16)?.try_into().ok()?)).ok()?, 16),
            n => (n, 8),
        };
        let body = sample.get(head..size)?;
        sample = &sample[size..];
        Some((kind, body))
    })
}
fn webvtt(sample: &[u8]) -> impl Iterator<Item = String> + '_ {
    packet_boxes(sample).take(64).filter_map(|(kind, box_bytes)| {
        if kind != *b"vttc" { return None; }
        let (_, text) = packet_boxes(box_bytes).take(16).find(|(k, _)| k == b"payl")?;
        let text = subtitles::clean(std::str::from_utf8(text).ok()?);
        (!text.is_empty()).then_some(text)
    })
}

fn origin(mp4: &Mp4File) -> f64 {
    let Some(video) = mp4.tracks.iter().find(|t| t.kind == TrackKind::Video) else { return 0.; };
    // Match the native video opener: only unedited video can be rebased, and an
    // audio stream starting earlier limits the shift.
    if !video.edits.is_empty() || video.timescale == 0 { return 0.; }
    let first = video.samples.iter().map(|s| s.pts).min().unwrap_or(0).saturating_add(video.edit_offset);
    mp4.tracks.iter().filter(|t| t.kind == TrackKind::Audio && t.timescale > 0)
        .fold(first.max(0) as f64 / f64::from(video.timescale),
            |shift, a| shift.min(a.edit_offset.max(0) as f64 / f64::from(a.timescale)))
}

#[derive(Debug)]
struct Span { media_start: f64, media_end: f64, movie_start: f64 }
fn edits(track: &Track, movie_scale: u32) -> Result<Vec<Span>> {
    if track.edits.is_empty() { return Ok(Vec::new()); }
    ensure!(movie_scale > 0 && track.timescale > 0 && track.edits.len() <= 16, "Invalid or complex MP4 subtitle edit list");
    let mut base = 0.;
    let mut out = Vec::new();
    for e in &track.edits {
        let duration = e.segment_duration as f64 / f64::from(movie_scale);
        if e.media_time != -1 {
            ensure!(e.media_rate == 65536 && e.media_time >= 0, "Nonlinear subtitle edits require optional FFmpeg");
            let start = e.media_time as f64 / f64::from(track.timescale);
            if duration > 0. {
                out.push(Span { media_start: start, media_end: start + duration, movie_start: base });
            }
        }
        base += duration;
    }
    Ok(out)
}

pub(super) fn read(path: &Path, ordinal: usize) -> Result<Captions> {
    ensure!(candidate(path), "Not an MP4 subtitle container");
    read_input(&Input::open(path)?, ordinal)
}

fn read_input(input: &Input, ordinal: usize) -> Result<Captions> {
    let Scan { tracks, media } = scan(input, true)?;
    ensure!(tracks.iter().any(|t| t.index == ordinal), "No supported MP4 subtitle track at this index");
    let movie = filmcraft_isobmff::open(input)?;
    let (index, track) = movie.tracks.iter().enumerate().filter(|(_, t)| t.kind == TrackKind::Subtitle)
        .nth(ordinal).context("MP4 subtitle track is missing")?;
    ensure!(track.timescale > 0 && track.samples.len() as u64 <= MAX_CAPTION_SAMPLES, "Invalid subtitle timeline");
    let spans = edits(track, movie.timescale)?;
    let shift = origin(&movie);
    let mut cues = Vec::new();
    let mut consumed = 0u64;
    let mut image_bytes = 0u64;
    let mut model_bytes = 0usize;
    let mut images = HashSet::new();
    for (i, sample) in track.samples.iter().enumerate() {
        let Some(entry) = sample.description_index.checked_sub(1).and_then(|n| track.entries.get(n as usize)) else { continue; };
        let stpp = entry.format.0 == *b"stpp";
        if sample.size == 0 || sample.duration == 0
            || sample.size > if stpp { MAX_STPP_SAMPLE } else { 64 * 1024 } { continue; }
        if !matches!(&entry.format.0, b"tx3g" | b"wvtt" | b"stpp") || entry.data_reference_index != 1 { continue; }
        let bytes = u64::from(sample.size);
        let containing = media.partition_point(|a| a.body <= sample.offset);
        ensure!(containing > 0 && sample.offset.checked_add(bytes).is_some_and(|end|
            end <= media[containing-1].end), "Subtitle sample outside local MP4 media");
        consumed += bytes;
        ensure!(consumed <= subtitles::MAX_BYTES as u64, "MP4 subtitle data exceeds 8 MiB");
        let packet = movie.read_sample(input, index, i)?;
        let start = sample.pts as f64 / f64::from(track.timescale);
        let end = sample.pts.saturating_add(i64::from(sample.duration)) as f64 / f64::from(track.timescale);
        // ISO/IEC 14496-30 Amd 1: the TTML document is on the track's composition
        // clock, even inside movie fragments. Clip it to the sample's period first,
        // then apply edits and the playback timeline origin. Never add sample PTS.
        let mut add = |text: String, look: Option<super::ass::Look>, media_start: f64, media_end: f64| -> Result<()> {
            let media_start = media_start.max(start);
            let media_end = media_end.min(end);
            if media_end <= media_start { return Ok(()); }
            let mut push = |from: f64, to: f64, edit_offset:f64| -> Result<()> {
                let start = (from - shift).max(0.);
                let end = to - shift;
                if end > start {
                    ensure!(cues.len() < subtitles::MAX_CUES, "Too many MP4 subtitle cues");
                    if stpp {
                        model_bytes += text.len() + std::mem::size_of::<Cue>() + look.as_ref().map_or(0, |look|
                            std::mem::size_of_val(look.runs.as_slice()) + look.font.len()
                                + look.runs.iter().filter_map(|run| run.font.as_ref()).map(String::len).sum::<usize>()
                                + look.ttml_layout.as_ref().map_or(0,|layout|layout.animations.iter().map(|t|t.allocation()).sum::<usize>()));
                        ensure!(model_bytes <= MAX_STPP_MODEL_BYTES, "MP4 TTML layout budget exceeded");
                    }
                    if let Some(image) = look.as_ref().and_then(|l| l.ttml_image.as_ref()) {
                        // Keep an aggregate decoded-pixel cap across TTML documents.
                        // The same Arc can be reused by many cues without adding cost.
                        let id = std::sync::Arc::as_ptr(image) as usize;
                        if images.insert(id) {
                            image_bytes += u64::from(image.width) * u64::from(image.height) * 4;
                            ensure!(image_bytes <= MAX_STPP_IMAGE_BYTES, "MP4 TTML image budget exceeded");
                        }
                    }
                    let mut look=look.clone();
                    if let Some(layout)=look.as_mut().and_then(|l|l.ttml_layout.as_mut()).filter(|l|!l.animations.is_empty()) {
                        layout.motion_clock=shift-edit_offset;
                    }
                    cues.push(Cue { start, end, text: text.clone(), max_end: end, look });
                }
                Ok(())
            };
            if track.edits.is_empty() {
                push(media_start, media_end, 0.)?;
            } else {
                for span in &spans {
                    let a = media_start.max(span.media_start);
                    let b = media_end.min(span.media_end);
                    if b > a {
                        let base = span.movie_start - span.media_start;
                        push(a + base, b + base, base)?;
                    }
                }
            }
            Ok(())
        };
        match &entry.format.0 {
            b"tx3g" => {
                if let Some(text) = timed_text(&packet) { add(text, None, start, end)?; }
            }
            b"wvtt" => {
                for text in webvtt(&packet) { add(text, None, start, end)?; }
            }
            b"stpp" if end>0. => {
                if let Ok(document) = subtitles::parse_ttml_embedded(&packet, end) {
                    for cue in document { add(cue.text, cue.look, cue.start, cue.end)?; }
                }
            }
            _ => {}
        }
    }
    if cues.is_empty() { bail!("No readable MP4 subtitle cues found"); }
    subtitles::finish_cues(cues).map(Captions::Text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tx3g_ignores_style_atoms_and_handles_utf16() {
        assert_eq!(timed_text(b"\0\x03<3!garbage").as_deref(), Some("<3!"));
        assert_eq!(timed_text(&[0, 6, 0xfe, 0xff, 0x65, 0xe5, 0x67, 0x2c]).as_deref(), Some("\u{65e5}\u{672c}"));
        assert_eq!(timed_text(b"\0\0"), None);
        assert_eq!(timed_text(b"\0\x05ab"), None);
    }
    #[test]
    fn webvtt_payload_and_empty_sample() {
        assert_eq!(webvtt(b"\0\0\0\x13vttc\0\0\0\x0bpaylHi!\0\0\0\x08vtte").collect::<Vec<_>>(), ["Hi!"]);
        assert_eq!(webvtt(b"\0\0\0\x08vtte").count(), 0);
        assert_eq!(webvtt(b"\0\0\0\x04vttc").count(), 0);
    }
    #[test]
    fn plays_local_fragmented_timed_text() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/subtitles/fragmented-text.mp4");
        assert_eq!(discover(&path).len(), 2);
        let Captions::Text(subs) = read(&path, 0).unwrap() else { panic!("expected tx3g"); };
        assert!(subtitles::at(&subs, 0.49).is_none());
        assert_eq!(subtitles::at(&subs, 0.55).unwrap().text, "Native caption one");
        assert!(subtitles::at(&subs, 1.5).is_none());
        let Captions::Text(subs) = read(&path, 1).unwrap() else { panic!("expected tx3g"); };
        assert_eq!(subtitles::at(&subs, 1.17).unwrap().text, "\u{65e5}\u{672c}\u{8a9e} subtitles");
    }
    #[test]
    fn stpp_documents_use_track_time_and_clip_to_sample_validity() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/subtitles");
        for (name,begin,end) in [("stpp-classic.mp4",0.54,1.15),
            ("stpp-fragmented.mp4",0.54,1.15),("stpp-sample-window.mp4",0.65,0.95),
            ("stpp-untimed-window.mp4",0.65,0.95),("stpp-styled.mp4",0.65,0.95),
            ("stpp-edited.mp4",0.4,0.95)] {
            let file=folder.join(name);
            let found=discover(&file);
            assert_eq!(found.len(),1,"{name}");
            assert!(found[0].native);
            assert_eq!(found[0].codec,"ttml");
            let Captions::Text(cues)=read(&file,0).unwrap() else {panic!("expected styled TTML")};
            assert!(subtitles::at(&cues,begin-0.002).is_none(),"{name}");
            let cue=subtitles::at(&cues,begin+0.002).unwrap_or_else(||panic!("{name}: {cues:?}"));
            assert_eq!(cue.text,"Native TTML captions in an MP4 track","{name}");
            if name=="stpp-styled.mp4" { assert!(cue.look.as_ref().is_some_and(|look| look.region.is_some()),"{name}"); }
            assert!(subtitles::at(&cues,end+0.002).is_none(),"{name}");
        }
    }

    #[test]
    fn container_tracks_and_presentation_intervals() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/subtitles/timed-text.mp4");
        let tracks = discover(&path);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].language.as_deref(), Some("eng"));
        assert_eq!(tracks[1].language.as_deref(), Some("jpn"));
        assert!(tracks.iter().all(|t| t.native));
        let Captions::Text(subs) = read(&path, 0).unwrap() else { panic!("expected tx3g"); };
        assert!(subtitles::at(&subs, 0.490).is_none());
        assert_eq!(subtitles::at(&subs, 0.55).unwrap().text, "Native caption one");
        assert!(subtitles::at(&subs, 1.5).is_none());
        let Captions::Text(subs) = read(&path, 1).unwrap() else { panic!("expected tx3g"); };
        assert_eq!(subtitles::at(&subs, 1.17).unwrap().text, "\u{65e5}\u{672c}\u{8a9e} subtitles");
        assert!(read(&path, 2).is_err());
        let edited = path.with_file_name("edited-text.mp4");
        let Captions::Text(subs) = read(&edited, 0).unwrap() else { panic!("expected edited tx3g"); };
        assert!(subtitles::at(&subs, 0.39).is_none());
        assert_eq!(subtitles::at(&subs, 0.4).unwrap().text, "Native caption one");
        assert!(subtitles::at(&subs, 1.31).is_none());

        let vtt = path.with_file_name("webvtt.mp4");
        assert_eq!(discover(&vtt)[0].codec, "webvtt");
        let Captions::Text(subs) = read(&vtt, 0).unwrap() else { panic!("expected MP4 WebVTT"); };
        assert_eq!(subtitles::at(&subs, 0.75).unwrap().text, "MP4 WebVTT caption one");
        assert!(subtitles::at(&subs, 1.51).is_none());
    }
}
