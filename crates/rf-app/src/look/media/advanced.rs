//! Stream labels and chapter metadata, inspected off the UI thread.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use gpui_kit::*;
use super::MediaApp;
use super::subtitles;

const MAX_CHAPTERS: usize = 256;
const MAX_ELEMENTS: usize = 4096;
const MAX_METADATA: u64 = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Chapter {
    pub(super) start: f64,
    pub(super) title: String,
}

#[derive(Default)]
pub(super) struct StreamMetadata {
    pub(super) chapters: Vec<Chapter>,
    pub(super) audio: Vec<Option<String>>,
}

fn text(raw: &str) -> Option<String> {
    let clean: String = raw.trim().chars().filter(|c| !c.is_control()).take(100).collect();
    (!clean.is_empty()).then_some(clean)
}

fn normalize(chapters: &mut Vec<Chapter>) {
    chapters.retain(|c| c.start.is_finite() && c.start >= 0.0);
    chapters.sort_by(|a, b| a.start.total_cmp(&b.start));
    chapters.dedup_by(|a, b| a.start == b.start);
    for (i, chapter) in chapters.iter_mut().enumerate() {
        if chapter.title.is_empty() { chapter.title = format!("Chapter {}", i + 1); }
    }
}

pub(super) fn inspect(path: &Path, ffmpeg: Option<&Path>) -> (StreamMetadata, Vec<subtitles::EmbeddedTrack>) {
    let mut metadata = StreamMetadata::default();
    let mut captions = Vec::new();
    if !path.is_file() { return (metadata, captions); }
    if let Ok(mut file) = File::open(path) {
        if let Ok(size) = file.metadata().map(|m| m.len()) {
            let mut magic = [0; 4];
            if file.read_exact(&mut magic).is_ok() && file.rewind().is_ok() {
                metadata.chapters = if magic == [0x1A, 0x45, 0xDF, 0xA3] {
                    mkv_chapters(&mut file, size).unwrap_or_default()
                } else if path.extension().and_then(|x| x.to_str()).is_some_and(|x|
                    ["mp4", "m4v", "mov", "m4a", "3gp", "3g2"].iter().any(|ext| x.eq_ignore_ascii_case(ext)))
                {
                    mp4_chapters(&mut file, size, 0).unwrap_or_default()
                } else { Vec::new() };
            }
        }
    }
    if let Some(exe) = ffmpeg.filter(|exe| super::formats::prepare(exe, super::formats::Pack::Extra).is_ok()) {
        let mut command = Command::new(exe);
        command.args(["-hide_banner", "-nostdin", "-protocol_whitelist", "file,pipe",
            "-format_whitelist", "matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,avi,asf,ogg,mpeg,mpegts,flv,dv,rm",
            "-max_alloc", "67108864", "-i"]).arg(path);
        if let Ok((_, bytes)) = subtitles::capture(command, true, 1024 * 1024, Duration::from_secs(10)) {
            let report = String::from_utf8_lossy(&bytes);
            let parsed = parse_report(&report);
            captions = subtitles::parse_stream_report(&report).unwrap_or_default();
            if metadata.chapters.is_empty() { metadata.chapters = parsed.chapters; }
            metadata.audio = parsed.audio;
        }
    }
    let mp4 = super::mp4_subtitles::candidate(path);
    if captions.is_empty() {
        captions = if mp4 { super::mp4_subtitles::discover(path) }
            else { super::mkv_subtitles::discover(path) };
    } else if mp4 && captions.iter().any(|c| c.codec == "ttml") {
        // Keep richer STPP presentation than FFmpeg's plain text conversion.
        // Match both the unfiltered subtitle ordinal and codec, retaining the
        // pack's authored language/title/disposition if its report has one.
        for native in super::mp4_subtitles::discover(path).into_iter().filter(|c| c.codec == "ttml") {
            if let Some(track) = captions.iter_mut().find(|c| c.index == native.index && c.codec == native.codec) {
                track.native = true;
                track.title = track.title.take().or(native.title);
                track.language = track.language.take().or(native.language);
                track.default |= native.default;
            }
        }
    } else if !mp4 && captions.iter().any(|c| matches!(c.codec.as_str(), "ass" | "ssa")) {
        // Prefer original ASS packets/attachments for matching MKV tracks even
        // when the optional format pack supplied the stream menu.
        for native in super::mkv_subtitles::discover(path).into_iter()
            .filter(|c| matches!(c.codec.as_str(), "ass" | "ssa")) {
            if let Some(track) = captions.iter_mut().find(|c| c.index == native.index && c.codec == native.codec) {
                *track = native;
            }
        }
    }
    normalize(&mut metadata.chapters);
    (metadata, captions)
}

fn parse_report(report: &str) -> StreamMetadata {
    let mut out = StreamMetadata::default();
    let Some((_, body)) = report.rsplit_once("\nInput #0,")
        .or_else(|| report.strip_prefix("Input #0,").map(|body| ("", body))) else { return out };
    if !body.contains("At least one output file must be specified") { return out; }
    enum Current { Audio(usize), Chapter(usize), None }
    let mut current = Current::None;
    for line in body.lines() {
        if let Some(rest) = line.strip_prefix("  Chapters:") {
            let _ = rest;
            current = Current::None;
        } else if let Some(chapter) = line.strip_prefix("    Chapter #0:") {
            current = Current::None;
            if out.chapters.len() == MAX_CHAPTERS { continue; }
            let time = chapter.split_once("start ").and_then(|(_, v)| v.split(',').next())
                .and_then(|v| v.trim().parse::<f64>().ok());
            if let Some(start) = time {
                current = Current::Chapter(out.chapters.len());
                out.chapters.push(Chapter { start, title: String::new() });
            }
        } else if let Some(stream) = line.strip_prefix("  Stream #0:") {
            current = Current::None;
            if let Some((prefix, _)) = stream.split_once(": Audio: ")
                && out.audio.len() < 64
            {
                current = Current::Audio(out.audio.len());
                out.audio.push(prefix.rsplit_once('(').and_then(|(_, l)| l.strip_suffix(')')).and_then(text));
            }
        } else if line.starts_with("        ")
            && let Some((key, value)) = line.trim().split_once(':')
            && key.trim() == "title"
            && let Some(label) = text(value)
        {
            match current {
                Current::Audio(i) => out.audio[i] = Some(label),
                Current::Chapter(i) => out.chapters[i].title = label,
                Current::None => {}
            }
        }
    }
    out
}

fn u32_at(r: &mut impl Read) -> Option<u32> {
    let mut bytes = [0; 4];
    r.read_exact(&mut bytes).ok()?;
    Some(u32::from_be_bytes(bytes))
}

fn u64_at(r: &mut impl Read) -> Option<u64> {
    let mut bytes = [0; 8];
    r.read_exact(&mut bytes).ok()?;
    Some(u64::from_be_bytes(bytes))
}

fn byte(r: &mut impl Read) -> Option<u8> {
    let mut bytes = [0; 1];
    r.read_exact(&mut bytes).ok()?;
    Some(bytes[0])
}

fn bounded_string(r: &mut impl Read, len: usize) -> Option<String> {
    if len > 1024 { return None; }
    let mut bytes = vec![0; len];
    r.read_exact(&mut bytes).ok()?;
    text(&String::from_utf8_lossy(&bytes))
}

// Nero chapter list, used by MP4/MOV muxers. Skip directly across media atoms.
fn mp4_chapters(r: &mut (impl Read + Seek), end: u64, depth: usize) -> Option<Vec<Chapter>> {
    for _ in 0..MAX_ELEMENTS {
        let pos = r.stream_position().ok()?;
        if end.saturating_sub(pos) < 8 { break; }
        let length = u64::from(u32_at(r)?);
        let kind = u32_at(r)?.to_be_bytes();
        let next = match length {
            0 => end,
            1 => pos.checked_add(u64_at(r)?)?,
            n => pos.checked_add(n)?,
        };
        let start = r.stream_position().ok()?;
        if next < start || next > end { return None; }
        if kind == *b"chpl" && depth > 0 && next - start <= MAX_METADATA {
            return mp4_chpl(&mut r.take(next - start));
        }
        if depth < 2 && matches!(&kind, b"moov" | b"udta")
            && let Some(found) = mp4_chapters(r, next, depth + 1)
            && !found.is_empty()
        {
            return Some(found);
        }
        r.seek(SeekFrom::Start(next)).ok()?;
    }
    None
}

fn mp4_chpl(r: &mut impl Read) -> Option<Vec<Chapter>> {
    let version_flags = u32_at(r)?;
    let version = version_flags >> 24;
    if version > 1 { return None; }
    if version == 1 { u32_at(r)?; }
    let count = usize::from(byte(r)?);
    let mut chapters = Vec::with_capacity(count);
    for _ in 0..count {
        let start = u64_at(r)? as f64 / 10_000_000.0;
        let len = usize::from(byte(r)?);
        let mut label = vec![0; len];
        r.read_exact(&mut label).ok()?;
        chapters.push(Chapter { start, title: text(&String::from_utf8_lossy(&label)).unwrap_or_default() });
    }
    Some(chapters)
}

// EBML element headers are variable-width big-endian integers. Only the size removes the width bit.
fn ebml_integer(r: &mut impl Read, is_id: bool) -> Option<(u64, bool)> {
    let first = byte(r)?;
    let tail = first.leading_zeros();
    if tail >= if is_id { 4 } else { 8 } { return None; }
    let mut value = u64::from(if is_id { first } else { first & (0x7f >> tail) });
    for _ in 0..tail { value = (value << 8) | u64::from(byte(r)?); }
    Some((value, !is_id && value == (1u64 << (7 * (tail + 1))) - 1))
}

fn ebml_element(r: &mut (impl Read + Seek), end: u64) -> Option<(u64, u64, bool)> {
    if r.stream_position().ok()? >= end { return None; }
    let (id, _) = ebml_integer(r, true)?;
    let (size, unknown) = ebml_integer(r, false)?;
    let body = r.stream_position().ok()?;
    let next = if unknown { end } else { body.checked_add(size)? };
    (body <= end && next <= end).then_some((id, next, unknown))
}

fn mkv_chapters(r: &mut (impl Read + Seek), end: u64) -> Option<Vec<Chapter>> {
    for _ in 0..16 {
        let (id, next, _) = ebml_element(r, end)?;
        if id == 0x18538067 {
            for _ in 0..MAX_ELEMENTS {
                let (sub, after, unknown) = ebml_element(r, next)?;
                if sub == 0x1043A770 && !unknown && after - r.stream_position().ok()? <= MAX_METADATA {
                    let mut chapters = Vec::new();
                    mkv_entries(r, after, &mut chapters, 0);
                    return Some(chapters);
                }
                if unknown { return None; }
                r.seek(SeekFrom::Start(after)).ok()?;
            }
            break;
        }
        r.seek(SeekFrom::Start(next)).ok()?;
    }
    None
}

fn mkv_entries(r: &mut (impl Read + Seek), end: u64, chapters: &mut Vec<Chapter>, depth: usize) {
    if depth >= 8 { return; }
    for _ in 0..MAX_ELEMENTS {
        if chapters.len() >= MAX_CHAPTERS { return; }
        let Some((id, next, false)) = ebml_element(r, end) else { return };
        match id {
            0x45B9 => mkv_entries(r, next, chapters, depth + 1), // EditionEntry
            0xB6 => {
                let mut title = String::new();
                let mut start = None;
                let mut hidden = false;
                let mut enabled = true;
                let Some(body) = r.stream_position().ok() else { return };
                for _ in 0..256 {
                    let Some((sub, after, false)) = ebml_element(r, next) else { break };
                    let len = after.saturating_sub(r.stream_position().unwrap_or(after));
                    let uint = |r: &mut dyn Read| {
                        let mut b = [0; 8];
                        let len = usize::try_from(len).ok()?;
                        if len == 0 || len > 8 { return None; }
                        r.read_exact(&mut b[8-len..]).ok()?;
                        Some(u64::from_be_bytes(b))
                    };
                    match sub {
                        0x91 => start = uint(r).map(|n| n as f64 / 1_000_000_000.0),
                        0x98 => hidden = uint(r) == Some(1),
                        0x4598 => enabled = uint(r) != Some(0),
                        0x80 if title.is_empty() => {
                            for _ in 0..32 {
                                let Some((key, at, false)) = ebml_element(r, after) else { break };
                                if key == 0x85 {
                                    let size = at.saturating_sub(r.stream_position().unwrap_or(at));
                                    title = bounded_string(r, size as usize).unwrap_or_default();
                                    break;
                                }
                                if r.seek(SeekFrom::Start(at)).is_err() { return; }
                            }
                        }
                        _ => {}
                    }
                    if r.seek(SeekFrom::Start(after)).is_err() { return; }
                }
                if let Some(start) = start && !hidden && enabled { chapters.push(Chapter { start, title }); }
                if enabled && !hidden && r.seek(SeekFrom::Start(body)).is_ok() {
                    mkv_entries(r, next, chapters, depth + 1);
                }
            }
            _ => {}
        }
        if r.seek(SeekFrom::Start(next)).is_err() { return; }
    }
}

// Treat values just below a boundary due to a floating-point seek round trip
// as that boundary. In a long chapter, Previous first restarts it.
fn relative_chapter(chapters: &[Chapter], position: f64, duration: f64, forward: bool) -> Option<f64> {
    if chapters.is_empty() || !position.is_finite() || !duration.is_finite() || duration <= 0.0 {
        return None;
    }
    let chapters = &chapters[..chapters.partition_point(|c| c.start < duration)];
    if chapters.is_empty() { return None; }
    let at = position.clamp(0.0, duration);
    let after = chapters.partition_point(|c| c.start <= at + 1e-8);
    let target = if forward {
        chapters.get(after)?.start
    } else if after == 0 {
        0.0
    } else if at - chapters[after - 1].start > 2.0 {
        chapters[after - 1].start
    } else {
        after.checked_sub(2).map_or(0.0, |index| chapters[index].start)
    };
    ((target - at).abs() > 1e-8).then_some(target)
}

impl MediaApp {
    pub(super) fn relative_chapter_target(&self, forward: bool, cx: &App) -> Option<f64> {
        let status = self.status(cx);
        relative_chapter(&self.playback.streams.chapters, status.position, status.duration, forward)
            .map(|time| time / status.duration)
    }

    pub(super) fn skip_chapter(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let Some(target) = self.relative_chapter_target(forward, cx) else { return false };
        self.seek(target, cx);
        true
    }

    pub(super) fn choose_audio_track(&mut self, track: usize, cx: &mut Context<Self>) {
        if let Some(media) = &self.media
            && media.update(cx, |view, _| view.set_audio_track(track))
        {
            self.playback.audio_selected = track;
            cx.notify();
        }
    }

    pub(super) fn shift_sync(&mut self, captions: bool, delta: Option<i32>, cx: &mut Context<Self>) {
        let old = if captions { self.playback.subtitle_delay } else { self.playback.audio_delay };
        let next = delta.map_or(0, |d| old.saturating_add(d).clamp(-10_000, 10_000));
        if captions {
            self.playback.subtitle_delay = next;
        } else if let Some(media) = &self.media
            && media.update(cx, |view, _| view.set_audio_delay(next))
        {
            self.playback.audio_delay = next;
        }
        cx.notify();
    }

    pub(super) fn jump_chapter(&mut self, index: usize, cx: &mut Context<Self>) {
        let duration = self.status(cx).duration;
        if duration.is_finite() && duration > 0.0
            && let Some(chapter) = self.playback.streams.chapters.get(index)
            && chapter.start <= duration
        {
            self.seek(chapter.start / duration, cx);
        }
    }

    pub(super) fn current_chapter(&self, at: f64) -> Option<&Chapter> {
        let chapters = &self.playback.streams.chapters;
        chapters.partition_point(|c| c.start <= at).checked_sub(1).and_then(|i| chapters.get(i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn chapter_navigation_respects_boundaries_and_does_not_wrap() {
        let chapters = [1.0, 4.25, 10.0, 20.0, 21.0]
            .map(|start| Chapter { start, title: String::new() });
        let nav = |at, forward| relative_chapter(&chapters, at, 20.0, forward);
        assert_eq!(nav(0.0, true), Some(1.0));
        assert_eq!(nav(1.0 - 1e-10, true), Some(4.25));
        assert_eq!(nav(4.25, true), Some(10.0));
        assert_eq!(nav(10.0, true), None);
        assert_eq!(nav(0.0, false), None);
        assert_eq!(nav(0.5, false), Some(0.0));
        assert_eq!(nav(1.0, false), Some(0.0));
        assert_eq!(nav(5.0, false), Some(1.0));
        assert_eq!(nav(8.0, false), Some(4.25));
        assert_eq!(nav(10.0, false), Some(4.25));
        assert_eq!(nav(20.0, false), Some(10.0));
        assert_eq!(nav(f64::NAN, true), None);
        assert_eq!(relative_chapter(&[], 5.0, 20.0, false), None);
        assert_eq!(relative_chapter(&chapters, 0.5, 0.75, false), None);
    }

    #[test]
    fn mp4_chapter_titles_and_times() {
        let mut body = vec![1, 0, 0, 0, 0, 0, 0, 0, 2];
        for (time, label) in [(0u64, "Intro"), (75_000_000, "Second")] {
            body.extend(time.to_be_bytes());
            body.push(label.len() as u8);
            body.extend(label.as_bytes());
        }
        fn atom(name: &[u8], value: Vec<u8>) -> Vec<u8> {
            let mut result = (value.len() as u32 + 8).to_be_bytes().to_vec();
            result.extend(name);
            result.extend(value);
            result
        }
        let bytes = atom(b"moov", atom(b"udta", atom(b"chpl", body)));
        let size = bytes.len() as u64;
        let result = mp4_chapters(&mut Cursor::new(bytes), size, 0).unwrap();
        assert_eq!(result[1], Chapter { start: 7.5, title: "Second".into() });
    }

    #[test]
    fn ffmpeg_metadata_stays_in_audio_order() {
        let report = "Input #0, matroska,webm, from 'video.mkv':\n  Chapters:\n    Chapter #0:0: start 1.250000, end 4.000000\n      Metadata:\n        title : Intro\n  Stream #0:0: Video: vp9\n  Stream #0:1(eng): Audio: opus\n  Stream #0:2: Subtitle: ass\n  Stream #0:3(jpn): Audio: aac\n      Metadata:\n        title : Original\nAt least one output file must be specified";
        let result = parse_report(report);
        assert_eq!(result.audio, [Some("eng".into()), Some("Original".into())]);
        assert_eq!(result.chapters, [Chapter { start: 1.25, title: "Intro".into() }]);
    }

    #[test]
    fn matroska_chapter_time_is_nanoseconds() {
        fn e(id: &[u8], body: &[u8]) -> Vec<u8> {
            let mut out = id.to_vec();
            out.push(0x80 | body.len() as u8);
            out.extend(body);
            out
        }
        let mut entry = e(&[0x91], &2_000_000_000u32.to_be_bytes());
        entry.extend(e(&[0x80], &e(&[0x85], b"Credits")));
        let edition = e(&[0x45, 0xB9], &e(&[0xB6], &entry));
        let chapters = e(&[0x10, 0x43, 0xA7, 0x70], &edition);
        let bytes = e(&[0x18, 0x53, 0x80, 0x67], &chapters);
        let result = mkv_chapters(&mut Cursor::new(&bytes), bytes.len() as u64).unwrap();
        assert_eq!(result, [Chapter { start: 2., title: "Credits".into() }]);
    }
}
