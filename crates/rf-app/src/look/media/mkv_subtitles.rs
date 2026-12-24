//! Read common local Matroska/WebM subtitle tracks without the FFmpeg format pack.
use std::{cell::Cell, fs::File, io::{self, BufReader}, path::Path, time::{Duration, Instant}};
use anyhow::{Context as _, Result, bail};
use filmcraft_matroska::{ByteSource, Codec, OpenOptions, ReadSeekSource, Track, TrackKind};
use super::subtitles::{self, Captions, Cue, EmbeddedTrack};

// Discovery does not scan clusters. Selection indexes block headers off the UI thread and
// reads only the selected track's payloads. This also bounds malformed/remote-drive work.
struct Input {
    file: ReadSeekSource<BufReader<File>>,
    reads: Cell<usize>,
    deadline: Instant,
}
impl Input {
    fn new(path: &Path, seconds: u64) -> Result<Self> {
        Ok(Self { file: ReadSeekSource::new(BufReader::new(File::open(path)?))?,
            reads: Cell::new(0), deadline: Instant::now() + Duration::from_secs(seconds) })
    }
}
impl ByteSource for Input {
    fn len(&self) -> u64 { self.file.len() }
    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
        let count = self.reads.get();
        if count >= 350_000 || bytes.len() > 16 * 1024 * 1024 || Instant::now() >= self.deadline {
            return Err(io::Error::other("Matroska subtitle read budget exceeded"));
        }
        self.reads.set(count + 1);
        self.file.read_at(offset, bytes)
    }
}

fn kind(track: &Track) -> Option<&'static str> {
    if !track.enabled || !track.frames_readable() { return None; }
    match &track.codec {
        Codec::SubRip => Some("subrip"),
        Codec::WebVtt if !matches!(track.codec_id.as_str(), "D_WEBVTT/DESCRIPTIONS" | "D_WEBVTT/METADATA") => Some("webvtt"),
        Codec::Ass { ssa: true, .. } => Some("ssa"),
        Codec::Ass { .. } => Some("ass"),
        _ if track.codec_id == "S_HDMV/PGS" => Some("hdmv_pgs_subtitle"),
        _ if track.codec_id == "S_VOBSUB" => Some("dvd_subtitle"),
        _ if track.codec_id == "S_TEXT/ASCII" => Some("text"),
        _ => None,
    }
}

pub(super) fn discover(path: &Path) -> Vec<EmbeddedTrack> {
    let read = || -> Result<_> {
        if !path.extension().and_then(|s| s.to_str()).is_some_and(|e|
            ["mkv", "mk3d", "webm"].iter().any(|x| e.eq_ignore_ascii_case(x))) { return Ok(Vec::new()); }
        let input = Input::new(path, 3)?;
        let file = filmcraft_matroska::open_with(&input, &OpenOptions { index: false, verify_crc: false })?;
        Ok(file.tracks.iter().filter(|t| t.kind == TrackKind::Subtitle).enumerate().take(64)
            .filter_map(|(index, t)| Some(EmbeddedTrack {
                index, codec: kind(t)?.into(),
                language: t.language_bcp47.as_deref().and_then(subtitles::clean_label)
                    .or_else(|| subtitles::clean_label(&t.language)),
                title: subtitles::clean_label(&t.name),
                native: true, forced: t.forced, default: t.default,
            })).collect())
    };
    read().unwrap_or_default()
}

/// Preserve compatible bitmap and already-styled Matroska subtitles. Count all
/// subtitle entries, including disabled ones: FFmpeg maps them in file order.
pub(super) fn remux_copy_ordinals(path: &Path) -> Result<Vec<usize>> {
    if !path.extension().and_then(|s| s.to_str()).is_some_and(|e|
        ["mkv", "mk3d", "webm"].iter().any(|x| e.eq_ignore_ascii_case(x))) {
        return Ok(Vec::new());
    }
    let input = Input::new(path, 3)?;
    let file = filmcraft_matroska::open_with(&input, &OpenOptions { index: false, verify_crc: false })?;
    let mut copy = Vec::new();
    for (ordinal, track) in file.tracks.iter().filter(|t| t.kind == TrackKind::Subtitle).enumerate() {
        anyhow::ensure!(ordinal < 64, "Too many Matroska subtitle tracks to convert safely");
        if matches!(track.codec_id.as_str(),
            "S_HDMV/PGS" | "S_VOBSUB" | "S_DVBSUB" | "S_TEXT/ASS" | "S_TEXT/SSA" | "S_ASS" | "S_SSA") {
            copy.push(ordinal);
        }
    }
    Ok(copy)
}

fn ass_time(t: f64) -> String {
    let ms = (t.clamp(0., 36_000_000.0) * 1000.).round() as u64;
    format!("{}:{:02}:{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

fn append_event(script: &mut String, body: &str, start: f64, end: f64) {
    let mut fields = body.splitn(3, ',');
    let (Some(_), Some(layer), Some(body)) = (fields.next(), fields.next(), fields.next()) else { return; };
    if body.splitn(7, ',').count() != 7 { return; }
    let layer = layer.trim().parse::<i32>().unwrap_or(0);
    // Container packets cannot add lines or mutate the [Events] schema.
    let body = body.trim_end_matches(['\0', '\r', '\n']).replace("\r\n", "\\N").replace(['\r', '\n'], "\\N");
    use std::fmt::Write as _;
    let _ = writeln!(script, "Dialogue: {layer},{},{},{body}", ass_time(start), ass_time(end));
}

#[cfg(test)]
pub(super) fn read(path: &Path, ordinal: usize) -> Result<Captions> {
    read_with_fonts(path, ordinal).map(|(captions, _)| captions)
}

pub(super) fn read_with_fonts(path: &Path, ordinal: usize) -> Result<(Captions, Vec<super::ass_fonts::Face>)> {
    let input = Input::new(path, 20)?;
    let file = filmcraft_matroska::open(&input)?;
    let (idx, track) = file.tracks.iter().enumerate().filter(|(_, t)| t.kind == TrackKind::Subtitle)
        .nth(ordinal).context("Subtitle track is unavailable")?;
    kind(track).context("Unsupported Matroska subtitle track")?;
    let pgs = track.codec_id == "S_HDMV/PGS";
    let dvd = track.codec_id == "S_VOBSUB";
    let sample_limit = if pgs { 200_000 } else { subtitles::MAX_CUES };
    if track.samples.len() > sample_limit { bail!("Too many subtitle packets"); }
    // Same media-zero convention as the native Matroska player (earliest audio/video PTS,
    // excluding audio codec delay). Clips remuxed with a nonzero start stay in sync.
    let origin = file.tracks.iter().filter(|t| t.enabled && matches!(t.kind, TrackKind::Video | TrackKind::Audio))
        .filter_map(|t| {
            let (n, d) = t.timebase;
            let first = t.samples.iter().map(|s| s.pts).min()? as f64 * n as f64 / d as f64;
            Some(first + if t.kind == TrackKind::Audio { t.codec_delay_ns as f64 / 1e9 } else { 0. })
        }).reduce(f64::min).unwrap_or(0.).max(0.);
    let mut script = match &track.codec {
        Codec::Ass { header, .. } => {
            let header = std::str::from_utf8(header).context("ASS header is not UTF-8")?;
            if header.len() > 256 * 1024 { bail!("ASS header is too large"); }
            Some(format!("{header}\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"))
        }
        _ => None,
    };
    let (n, d) = track.timebase;
    anyhow::ensure!(n > 0 && d > 0, "Invalid subtitle time base");
    let seconds = n as f64 / d as f64;
    if pgs || dvd {
        let mut bluray = super::pgs::Decoder::default();
        let mut dvd = dvd.then(|| super::vobsub::PacketDecoder::new(&track.codec_private)).transpose()?;
        let mut bytes_read = 0usize;
        for (i, sample) in track.samples.iter().enumerate() {
            let size = sample.size as usize + track.stripped_header().map_or(0, |b| b.len());
            if size > if pgs { 2 * 1024 * 1024 } else { 64 * 1024 } { bail!("A bitmap subtitle packet is too large"); }
            bytes_read += size;
            if bytes_read > super::pgs::FILE_LIMIT { bail!("Bitmap subtitle track exceeds 32 MiB."); }
            let stamp = sample.pts as f64 * seconds - origin;
            let duration = (sample.duration > 0).then(|| sample.duration as f64 * seconds);
            let packet = file.read_sample(&input, idx, i)?;
            if let Some(dvd) = &mut dvd { dvd.push(&packet, stamp, duration)?; }
            else { bluray.block(&packet, stamp, duration.map(|d| stamp + d))?; }
        }
        return if let Some(dvd) = dvd { dvd.finish().map(Captions::Dvd) }
            else { bluray.finish().map(Captions::Bitmap) }.map(|c| (c,Vec::new()));
    }
    let mut order: Vec<_> = (0..track.samples.len()).collect();
    order.sort_by_key(|i| track.samples[*i].pts);
    let mut cues = Vec::new();
    let mut events = Vec::new();
    let mut bytes_read = 0usize;
    for (pos, &i) in order.iter().enumerate() {
        let sample = &track.samples[i];
        let size = sample.size as usize + track.stripped_header().map_or(0, |b| b.len());
        if size > 64 * 1024 { continue; }
        bytes_read += size;
        if bytes_read > subtitles::MAX_BYTES { bail!("Subtitle text exceeds 8 MiB"); }
        let stamp = sample.pts as f64 * seconds - origin;
        let duration = if sample.duration > 0 {
            sample.duration as f64 * seconds
        } else {
            // Untimed final items use a short, finite display time.
            order.get(pos + 1).map_or(2., |next|
                (track.samples[*next].pts.saturating_sub(sample.pts) as f64 * seconds).max(0.))
        };
        let (start, end) = (stamp.max(0.), stamp + duration);
        if end <= start { continue; }
        let packet = file.read_sample(&input, idx, i)?;
        let Ok(body) = std::str::from_utf8(&packet) else { continue; };
        let body = body.trim_end_matches('\0');
        if let Some(script) = &mut script {
            append_event(script, body, start, end);
            let start_ms=(start*1000.).round() as i64;
            let end_ms=(end*1000.).round() as i64;
            if end_ms>start_ms && body.splitn(9,',').count()==9 {
                events.push(subtitles::AssEvent {data:body.as_bytes().to_vec(),start:start_ms,duration:end_ms-start_ms});
            }
            if script.len() > subtitles::MAX_BYTES { bail!("ASS subtitle script exceeds 8 MiB"); }
        } else {
            let text = subtitles::clean(&body.replace("\r\n", "\n").replace('\r', "\n"));
            if !text.is_empty() { cues.push(Cue { start, end, text, max_end: end, look: None }); }
        }
    }
    if let (Some(script),Codec::Ass { header,.. }) = (script,&track.codec) {
        let cues=super::ass::parse(&script).unwrap_or_default();
        let refs=super::ass_fonts::referenced(&cues);
        let (faces, fonts)=ass_attachments(&file, &input, path, &refs);
        return Ok((Captions::Ass(cues,subtitles::AssScript {
            source:subtitles::AssSource::Matroska {header:header.to_vec(),events},fonts
        }),faces));
    }
    subtitles::finish_cues(cues).map(|c|(Captions::Text(c),Vec::new()))
}

fn ass_attachments(
    file: &filmcraft_matroska::MkvFile, input: &Input, path: &Path,
    refs: &std::collections::HashSet<String>,
) -> (Vec<super::ass_fonts::Face>,Vec<Vec<u8>>) {
    use sha2::{Digest, Sha256};
    use super::ass_fonts::{CLIP_LIMIT, FILE_LIMIT};
    let mut loaded=Vec::new();
    let mut scope=Sha256::new();
    scope.update(path.as_os_str().as_encoded_bytes());
    let mut remaining=CLIP_LIMIT;
    for entry in file.attachments.iter().take(32) {
        let ext=Path::new(&entry.name).extension().and_then(|s|s.to_str()).unwrap_or_default();
        if !["ttf","otf"].iter().any(|e|ext.eq_ignore_ascii_case(e)) {continue;}
        let Ok(len)=usize::try_from(entry.data_size) else {continue};
        if !(12..=FILE_LIMIT).contains(&len) || len>remaining
            || entry.data_offset.checked_add(entry.data_size).is_none_or(|end|end>input.len()) {continue;}
        let mut bytes=vec![0;len];
        if input.read_at(entry.data_offset,&mut bytes).is_err(){break;}
        remaining-=len;
        scope.update((len as u64).to_be_bytes());
        scope.update(&bytes);
        loaded.push(bytes);
    }
    let scope=scope.finalize();
    let faces=loaded.iter().filter_map(|bytes|super::ass_fonts::isolate(bytes,&scope,refs)).collect();
    (faces,loaded)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ass_packet_rebuild_keeps_layer_style_text_and_cannot_inject_events() {
        let mut script = String::new();
        append_event(&mut script, "1,2,Default,Singer,0,0,0,,{\\i1}hello, there\nFormat: name", 1.025, 3.);
        assert_eq!(script, "Dialogue: 2,0:00:01.025,0:00:03.000,Default,Singer,0,0,0,,{\\i1}hello, there\\NFormat: name\n");
        let before = script.clone();
        append_event(&mut script, "1,2,incomplete", 0., 1.);
        assert_eq!(script, before);
    }

    #[test]
    fn native_bitmap_respects_expiry_clear_and_dvd_palette_timing() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/subtitles");
        for (name, end) in [("bitmap-split.mkv", 1.375), ("bitmap-duration.mkv", 1.225)] {
            let path = fixtures.join(name);
            let entries = discover(&path);
            assert_eq!(entries.len(), 1);
            assert!(entries[0].native);
            assert_eq!(entries[0].codec, "hdmv_pgs_subtitle");
            let Captions::Bitmap(bitmap) = read(&path, 0).unwrap() else { panic!("expected PGS") };
            assert!(bitmap.index(0.49).is_none());
            let frame = bitmap.index(0.5).expect("visible frame");
            assert!(bitmap.render(frame, false).is_some());
            assert!(bitmap.render(frame, true).is_some());
            assert_eq!(bitmap.index(end - 0.01), Some(frame));
            assert!(bitmap.index(end + 0.001).is_none());
            assert_eq!(bitmap.index(0.8), Some(frame)); // after seeking backwards
        }
        let disk = fixtures.join("bitmap-dvd.mkv");
        let entries = discover(&disk);
        assert!(entries[0].native);
        assert_eq!(entries[0].codec, "dvd_subtitle");
        assert_eq!(entries[0].language.as_deref(), Some("jpn"));
        let Captions::Dvd(track) = read(&disk, 0).unwrap() else { panic!("expected DVD SPU") };
        assert!(track.index(0.49).is_none());
        let frame = track.index(0.75).expect("visible DVD frame");
        assert!(track.render(frame, false).is_some());
        assert!(track.render(frame, true).is_some());
        assert!(track.index(1.151).is_none());
    }

    #[test]
    fn packaged_fixtures_expose_native_tracks_without_a_pack() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/subtitles");
        let mkv = fixtures.join("multi.mkv");
        let tracks = discover(&mkv);
        assert_eq!(tracks.len(), 2);
        assert!(tracks[0].native && tracks[0].forced && tracks[0].default);
        assert_eq!(tracks[0].language.as_deref(), Some("eng"));
        assert_eq!(tracks[1].codec, "ass");
        let Captions::Text(srt) = read(&mkv, 0).unwrap() else { panic!("expected text"); };
        assert!(subtitles::at(&srt, 0.49).is_none());
        assert_eq!(subtitles::at(&srt, 0.5).unwrap().text, "Native caption one");
        assert!(subtitles::at(&srt, 1.6).is_none());
        let Captions::Ass(ass,raw) = read(&mkv, 1).unwrap() else { panic!("expected ASS"); };
        let subtitles::AssSource::Matroska{events,..}=raw.source else {panic!("expected timed original ASS packets");};
        assert!(!events.is_empty() && events[0].duration>0);
        let styled = subtitles::at(&ass, 1.2).unwrap();
        assert_eq!(styled.text, "Native styled, caption");
        assert!(styled.look.is_some());
        assert!(read(&mkv, 2).is_err());
        let shifted = fixtures.join("nonzero-origin.mkv");
        let Captions::Text(shifted) = read(&shifted, 0).unwrap() else { panic!("expected shifted text"); };
        assert!((shifted[0].start - 0.5).abs() < 1e-7);
        assert!((shifted[0].end - 1.5).abs() < 1e-7);
        let webm = fixtures.join("text.webm");
        assert_eq!(discover(&webm)[0].codec, "webvtt");
        let Captions::Text(vtt) = read(&webm, 0).unwrap() else { panic!("expected VTT"); };
        assert_eq!(subtitles::at(&vtt, 0.75).unwrap().text, "Native WebVTT");
    }
}
