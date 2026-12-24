//! Bounded, plain-text subtitle parser for DirectLook's playback overlay.
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};

pub(super) const MAX_BYTES: usize = 8 * 1024 * 1024;
pub(super) const MAX_CUES: usize = 50_000;
pub(super) const MAX_CUE_CHARS: usize = 1_200;

#[derive(Debug, PartialEq)]
pub(super) struct Cue {
    pub(super) start: f64,
    pub(super) end: f64,
    pub(super) text: String,
    // Largest end time up to and including this entry, for fast backwards searches.
    pub(super) max_end: f64,
    pub(super) look: Option<super::ass::Look>,
}

pub(super) struct AssEvent {
    pub data: Vec<u8>,
    pub start: i64,
    pub duration: i64,
}
pub(super) enum AssSource {
    File(Vec<u8>),
    Matroska { header: Vec<u8>, events: Vec<AssEvent> },
}
pub(super) struct AssScript {
    pub source: AssSource,
    pub fonts: Vec<Vec<u8>>,
}

pub(super) enum Captions {
    Text(Vec<Cue>),
    Ass(Vec<Cue>, AssScript),
    Bitmap(super::pgs::Track),
    Dvd(super::vobsub::Track),
}

pub(super) fn read(path: &Path, format_pack: Option<&Path>, preferred: Option<&str>) -> Result<Captions> {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let pair_idx;
    let path = if extension == "sub" {
        pair_idx = path.with_extension("idx");
        if !pair_idx.is_file() {
            bail!("For DVD subtitles, keep the matching .idx beside the .sub file.");
        }
        &pair_idx
    } else { path };
    if matches!(extension.as_str(), "idx" | "sub") {
        return match super::vobsub::read_pair(path, preferred) {
            Ok(track) => Ok(Captions::Dvd(track)),
            Err(native) => match format_pack {
                Some(exe) => extract_dvd(exe, path, 0, true).or(Err(native)),
                None => Err(native),
            },
        };
    }
    if !matches!(extension.as_str(), "srt" | "vtt" | "ass" | "ssa" | "sup" | "ttml" | "dfxp") {
        bail!("Choose an SRT, WebVTT, ASS, SSA, TTML, SUP, or paired IDX/SUB subtitle file.");
    }
    let file = File::open(path).context("Couldn't open the subtitle file")?;
    let mut bytes = Vec::new();
    let limit = if extension == "sup" { super::pgs::FILE_LIMIT } else { MAX_BYTES };
    file.take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .context("Couldn't read the subtitle file")?;
    if extension == "sup" {
        super::pgs::Track::parse(&bytes).map(Captions::Bitmap)
    } else if matches!(extension.as_str(), "ttml" | "dfxp") {
        if bytes.len()>MAX_BYTES { bail!("TTML subtitle file exceeds 8 MiB."); }
        ttml::parse_ttml_local(&decode_text(&bytes)?,path.parent()).map(Captions::Text)
    } else {
        parse_captions(&bytes)
    }
}

/// Find same-name subtitles first, followed by language-specific sidecars such as movie.en.srt.
pub(super) fn sidecars(video: &Path) -> Vec<PathBuf> {
    let Some(name) = video.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let Some(dir) = video.parent() else {
        return Vec::new();
    };
    let mut matches = Vec::new();
    for extension in ["srt", "vtt", "ass", "ssa", "sup", "idx", "ttml", "dfxp"] {
        let file = video.with_extension(extension);
        if file.is_file() {
            matches.push((false, file));
        }
    }
    let stem = name.to_lowercase();
    let prefix = format!("{stem}.");
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.take(8192).flatten() {
            let path = entry.path();
            let Some(s) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_lowercase)
            else {
                continue;
            };
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default();
            if (s == stem || s.starts_with(&prefix))
                && ["srt", "vtt", "ass", "ssa", "sup", "idx", "ttml", "dfxp"].iter().any(|x| ext.eq_ignore_ascii_case(x))
                && entry.file_type().is_ok_and(|kind| kind.is_file())
                && !matches.iter().any(|(_, existing)| {
                    existing.as_os_str().eq_ignore_ascii_case(path.as_os_str())
                })
            {
                matches.push((s != stem, path));
                if matches.len() >= 32 {
                    break;
                }
            }
        }
    }
    // Don't auto-select a DVD index whose companion has been moved or deleted.
    matches.retain(|(_, p)| !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("idx"))
        || p.with_extension("sub").is_file() || p.with_extension("SUB").is_file());
    matches.sort_unstable();
    matches.into_iter().map(|(_, p)| p).collect()
}

/// Normalize common ISO 639-1 / 639-2 aliases and compare base languages, not regions.
pub(super) fn language_tag(raw: &str) -> Option<String> {
    let s = raw.trim().split(['-', '_']).next()?.to_ascii_lowercase();
    if !matches!(s.len(), 2 | 3) || !s.bytes().all(|c| c.is_ascii_lowercase()) || matches!(s.as_str(), "und" | "zxx") { return None; }
    Some(match s.as_str() {
        "eng" => "en", "jpn" => "ja", "spa" => "es", "fre" | "fra" => "fr", "ger" | "deu" => "de",
        "chi" | "zho" => "zh", "kor" => "ko", "por" => "pt", "ita" => "it", "rus" => "ru",
        "ara" => "ar", "hin" => "hi", "dut" | "nld" => "nl", "pol" => "pl", "tur" => "tr",
        "ukr" => "uk", "swe" => "sv", "dan" => "da", "fin" => "fi", "nor" => "no", "vie" => "vi",
        "tha" => "th", "ind" => "id", "heb" => "he", "ces" | "cze" => "cs", "rum" | "ron" => "ro",
        "ell" | "gre" => "el", _ => &s,
    }.into())
}

pub(super) fn sidecar_language(video: &Path, caption: &Path) -> Option<String> {
    let left = video.file_stem()?.to_str()?.to_ascii_lowercase();
    let right = caption.file_stem()?.to_str()?.to_ascii_lowercase();
    let suffix = right.strip_prefix(&left)?.strip_prefix('.')?;
    language_tag(suffix.split('.').next()?)
}

/// Select the latest-starting active cue. A long cue resumes if a shorter overlapping one ends.
#[cfg(test)]
mod language_tests {
    use super::*;
    #[test]
    fn language_aliases_match_locale_and_only_same_video_sidecars() {
        assert_eq!(language_tag("FRE"), language_tag("fr-CA"));
        assert_eq!(language_tag("pt_BR").as_deref(), Some("pt"));
        assert_eq!(language_tag("und"), None);
        assert_eq!(sidecar_language(Path::new("a.b.mp4"), Path::new("A.B.en-US.forced.srt")).as_deref(), Some("en"));
        assert_eq!(sidecar_language(Path::new("a.b.mp4"), Path::new("A.B.srt")), None);
        assert_eq!(sidecar_language(Path::new("a.b.mp4"), Path::new("different.en.srt")), None);
    }
}

#[cfg(test)]
pub(super) fn at(cues: &[Cue], seconds: f64) -> Option<&Cue> {
    if !seconds.is_finite() || seconds < 0. {
        return None;
    }
    let started = cues.partition_point(|cue| cue.start <= seconds);
    cues[..started]
        .iter()
        .rev()
        .take_while(|cue| cue.max_end > seconds)
        .find(|cue| cue.end > seconds)

}

pub(super) fn active(cues: &[Cue], seconds: f64) -> Vec<&Cue> {
    if !seconds.is_finite() || seconds < 0. { return Vec::new(); }
    let started = cues.partition_point(|cue| cue.start <= seconds);
    let mut visible: Vec<_> = cues[..started].iter().rev().take_while(|cue| cue.max_end > seconds)
        .filter(|cue| cue.end > seconds).take(8).collect();
    visible.sort_by(|a, b| {
        a.look.as_ref().map_or(0, |l| l.layer).cmp(&b.look.as_ref().map_or(0, |l| l.layer))
            .then_with(|| a.start.total_cmp(&b.start))
    });
    visible
}

pub(super) fn decode_text(bytes: &[u8]) -> Result<std::borrow::Cow<'_, str>> {
    if bytes.len() > MAX_BYTES {
        bail!("The subtitle file is larger than 8 MiB.");
    }
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let little = bytes[0] == 0xff;
        let payload = &bytes[2..];
        if payload.len() % 2 != 0 {
            bail!("Truncated UTF-16 subtitle file.");
        }
        let units = payload.chunks_exact(2).map(|pair| {
            let pair = [pair[0], pair[1]];
            if little {
                u16::from_le_bytes(pair)
            } else {
                u16::from_be_bytes(pair)
            }
        });
        Ok(std::borrow::Cow::Owned(char::decode_utf16(units)
            .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()))
    } else {
        std::str::from_utf8(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes))
            .map(std::borrow::Cow::Borrowed)
            .context("Subtitles must be encoded as UTF-8 or UTF-16 with a byte-order mark")
    }
}

fn parse_captions(bytes: &[u8]) -> Result<Captions> {
    let decoded = decode_text(bytes)?;
    let text = decoded.as_ref();
    if text.lines().take(20).any(|line| line.trim().eq_ignore_ascii_case("[Script Info]")) {
        if text.lines().filter(|line| line.trim_start().starts_with("Dialogue:")).take(MAX_CUES+1).count() > MAX_CUES {
            bail!("The subtitle file contains more than 50,000 cues.");
        }
        let fallback=super::ass::parse(text).unwrap_or_default();
        Ok(Captions::Ass(fallback, AssScript {source:AssSource::File(decoded.into_owned().into_bytes()), fonts:Vec::new()}))
    } else {
        parse(text).map(Captions::Text)
    }
}

#[cfg(test)]
fn parse_bytes(bytes: &[u8]) -> Result<Vec<Cue>> {
    match parse_captions(bytes)? {
        Captions::Text(cues) | Captions::Ass(cues, _) => Ok(cues),
        _ => bail!("Expected timed text captions"),
    }
}

/// Normalized by the TTML root canvas, not by the window dimensions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TtmlRegion {
    pub(super) origin: [f32; 2],
    pub(super) extent: [f32; 2],
    pub(super) padding: [f32; 4],
    pub(super) background: Option<u32>,
    pub(super) clip: bool,
}

#[path = "ttml.rs"]
mod ttml;
pub(super) use ttml::animation as ttml_motion;

/// MP4 STPP owns a complete TTML document; it cannot read filesystem/network
/// sidecars. Only resources carried inline in that document are available.
pub(super) fn parse_ttml_embedded(bytes: &[u8], composition_end: f64) -> Result<Vec<Cue>> {
    ttml::parse_ttml_track_sample(&decode_text(bytes)?, composition_end)
}

#[cfg(test)]
use ttml::parse_ttml;
pub(super) use ttml::{RubyAlign, RubyAnnotation, TtmlImage, TtmlLayout, Writing};
pub(super) use ttml::Sideways;

pub(super) fn parse(text: &str) -> Result<Vec<Cue>> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut cues = Vec::new();
    let mut pending: Option<Cue> = None;
    let mut skipping = false;
    let finish = |pending: &mut Option<Cue>, cues: &mut Vec<Cue>| -> Result<()> {
        if let Some(mut cue) = pending.take()
            && !cue.text.trim().is_empty()
        {
            if cues.len() >= MAX_CUES {
                bail!("The subtitle file contains more than 50,000 cues.");
            }
            cue.text = clean(&cue.text);
            if !cue.text.is_empty() {
                cues.push(cue);
            }
        }
        Ok(())
    };
    for line in normalized.lines() {
        if line.trim().is_empty() {
            finish(&mut pending, &mut cues)?;
            skipping = false;
            continue;
        }
        if skipping {
            continue;
        }
        if let Some(cue) = pending.as_mut() {
            if cue.text.len() < 4 * MAX_CUE_CHARS {
                if !cue.text.is_empty() {
                    cue.text.push('\n');
                }
                // Stop at a character boundary and avoid copying megabyte-long malformed lines.
                let remaining = 4 * MAX_CUE_CHARS - cue.text.len();
                cue.text
                    .push_str(&line[..line.floor_char_boundary(remaining.min(line.len()))]);
            }
        } else if matches!(
            line.split_ascii_whitespace().next(),
            Some("WEBVTT" | "STYLE" | "NOTE" | "REGION")
        ) {
            skipping = true;
        } else if let Some((left, right)) = line.split_once("-->")
            && let (Some(start), Some(end)) = (
                time(left.trim()),
                right.split_ascii_whitespace().next().and_then(time),
            )
            && end > start
        {
            pending = Some(Cue {
                start,
                end,
                text: String::new(),
                max_end: end,
                look: None,
            });
        }
    }
    finish(&mut pending, &mut cues)?;
    finish_cues(cues)
}

pub(super) fn finish_cues(mut cues: Vec<Cue>) -> Result<Vec<Cue>> {
    if cues.is_empty() {
        bail!("No readable subtitle cues were found.");
    }
    cues.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut max_end: f64 = 0.;
    for cue in &mut cues {
        max_end = max_end.max(cue.end);
        cue.max_end = max_end;
    }
    Ok(cues)
}

pub(super) fn time(raw: &str) -> Option<f64> {
    let (whole, fraction) = raw.split_once(['.', ','])?;
    if fraction.is_empty() || fraction.len() > 3 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut parts = whole.rsplit(':');
    let seconds = integer(parts.next()?)?;
    let minutes = integer(parts.next()?)?;
    let hours = parts.next().map(integer).unwrap_or(Some(0))?;
    if parts.next().is_some() || hours > 10_000 || minutes >= 60 || seconds >= 60 {
        return None;
    }
    Some(
        (hours * 3600 + minutes * 60 + seconds) as f64
            + f64::from(integer(fraction)?) / 10f64.powi(fraction.len() as i32),
    )
}

fn integer(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Discard WebVTT/HTML presentation tags and render the handful of cue entities as text.
pub(super) fn clean(src: &str) -> String {
    let mut out = String::new();
    let mut rest = src;
    let mut count = 0;
    while !rest.is_empty() && count < MAX_CUE_CHARS {
        if let Some(tag) = rest.strip_prefix('<')
            && let Some(end) = tag.find('>')
            && end <= 128
            && tag[..end]
                .starts_with(|c: char| c == '/' || c.is_ascii_alphabetic() || c.is_ascii_digit())
            && !tag[..end].contains('\n')
        {
            if tag[..end].eq_ignore_ascii_case("br") {
                out.push('\n');
                count += 1;
            }
            rest = &tag[end + 1..];
            continue;
        }
        let entities = [
            ("&amp;", '&'),
            ("&lt;", '<'),
            ("&gt;", '>'),
            ("&quot;", '"'),
            ("&apos;", '\''),
            ("&nbsp;", ' '),
            ("&lrm;", '\u{200e}'),
            ("&rlm;", '\u{200f}'),
        ];
        if rest.starts_with('&')
            && let Some((entity, ch)) = entities.iter().find(|(entity, _)| rest.starts_with(entity))
        {
            out.push(*ch);
            rest = &rest[entity.len()..];
        } else {
            let ch = rest.chars().next().expect("nonempty cue");
            rest = &rest[ch.len_utf8()..];
            if ch.is_control() && !matches!(ch, '\n' | '\t') {
                continue;
            }
            out.push(ch);
        }
        count += 1;
    }
    out.trim().to_owned()
}

const PROTOCOLS: &str = "file,pipe";
const CONTAINERS: &str = "matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,avi,asf,ogg,mpeg,mpegts,flv,dv,rm";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EmbeddedTrack {
    pub(super) index: usize,
    pub(super) codec: String,
    pub(super) language: Option<String>,
    pub(super) title: Option<String>,
    pub(super) native: bool,
    pub(super) forced: bool,
    pub(super) default: bool,
}

fn is_supported_codec(codec: &str) -> bool {
    matches!(
        codec,
        "hdmv_pgs_subtitle"
            | "dvd_subtitle"
            | "ass"
            | "ssa"
            | "subrip"
            | "srt"
            | "text"
            | "webvtt"
            | "mov_text"
            | "microdvd"
            | "subviewer"
            | "subviewer1"
            | "jacosub"
            | "sami"
            | "realtext"
            | "mpl2"
            | "pjs"
            | "vplayer"
            | "stl"
            | "eia_608"
            | "ttml"
            | "scc"
            | "lrc"
    )
}

pub(super) fn clean_label(text: &str) -> Option<String> {
    let label: String = text
        .trim()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(100)
        .collect();
    (!label.is_empty()).then_some(label)
}

pub(super) fn parse_stream_report(report: &str) -> Result<Vec<EmbeddedTrack>> {
    // Work backwards from FFmpeg's output-required sentinel. Accept only the final input report,
    // and require strictly increasing stream indices to ignore duplicate entries.
    if !report.contains("At least one output file must be specified") {
        bail!("The format pack couldn't inspect the video's subtitle tracks.");
    }
    let mut relative = 0;
    let mut current = None;
    let mut count = None;
    let mut tracks: Vec<EmbeddedTrack> = Vec::new();
    for line in report.lines() {
        if line.starts_with("Input #0,") {
            count = Some(0);
            current = None;
            relative = 0;
            tracks.clear();
        } else if let Some(line) = line.strip_prefix("  Stream #0:")
            && let Some(last) = count.as_mut()
        {
            current = None;
            let len = line.bytes().take_while(u8::is_ascii_digit).count();
            let Some(index) = line[..len].parse::<usize>().ok() else {
                continue;
            };
            if index < *last {
                continue;
            }
            *last = index.saturating_add(1);
            let labels = line[len..].trim_start();
            if let Some((specifier, details)) = labels.split_once(": Subtitle: ") {
                let index = relative;
                relative += 1;
                let codec = details
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .next()
                    .unwrap_or_default();
                if is_supported_codec(codec) {
                    let language = specifier
                        .rsplit_once('(')
                        .and_then(|(_, s)| s.strip_suffix(')'))
                        .and_then(clean_label);
                    current = Some(tracks.len());
                    tracks.push(EmbeddedTrack {
                        index,
                        codec: codec.to_owned(),
                        language,
                        title: None,
                        native: false,
                        forced: details.contains(" (forced)"),
                        default: details.contains(" (default)"),
                    });
                }
            }
        } else if let Some(track) = current.and_then(|i| tracks.get_mut(i))
            && line.starts_with("        ")
            && let Some((name, value)) = line.trim().split_once(':')
            && name.trim() == "title"
        {
            track.title = clean_label(value);
        }
    }
    if count.is_none() {
        bail!("No video input was identified.");
    }
    Ok(tracks)
}

/// Read an embedded text track with the already-installed optional format pack.
/// No media is transcoded, and no subtitle file is written next to the media.
pub(super) fn embedded(ffmpeg: &Path, video: &Path, track: usize, codec: &str) -> Result<Captions> {
    if codec == "dvd_subtitle" {
        return extract_dvd(ffmpeg, video, track, false);
    }
    use std::process::Command;
    use std::time::Duration;

    if !video.is_file() {
        bail!("Video file is unavailable.");
    }
    super::formats::prepare(ffmpeg, super::formats::Pack::Extra)?;
    let mut command = Command::new(ffmpeg);
    command
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            PROTOCOLS,
            "-format_whitelist",
            CONTAINERS,
            "-max_alloc",
            "67108864",
            "-i",
        ])
        .arg(video)
        .arg("-map")
        .arg(format!("0:s:{track}")).args(["-vn", "-an", "-dn", "-c:s"]);
    let bitmap = codec == "hdmv_pgs_subtitle";
    if bitmap {
        command.args(["copy", "-f", "sup", "pipe:1"]);
    } else if matches!(codec, "ass" | "ssa") {
        command.args(["ass", "-f", "ass", "pipe:1"]);
    } else {
        command.args(["webvtt", "-f", "webvtt", "pipe:1"]);
    }
    let limit = if bitmap { super::pgs::FILE_LIMIT } else { MAX_BYTES };
    let (status, bytes) = capture(command, false, limit, Duration::from_secs(30))?;
    if !status.success() {
        bail!("No supported embedded subtitle track was found at this index.");
    }
    if bitmap {
        super::pgs::Track::parse(&bytes).map(Captions::Bitmap)
    } else {
        parse_captions(&bytes)
    }
}

fn extract_dvd(exe: &Path, input: &Path, track: usize, sidecar: bool) -> Result<Captions> {
    use std::process::Command;
    use std::time::Duration;
    if !input.is_file() { bail!("The subtitle input is unavailable."); }
    if sidecar && !input.with_extension("sub").is_file() {
        bail!("The .idx file needs its matching .sub file beside it.");
    }
    super::formats::prepare(exe, super::formats::Pack::Extra)?;
    let mut command = Command::new(exe);
    command.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-copyts",
        "-protocol_whitelist", PROTOCOLS, "-max_alloc", "67108864"]);
    if sidecar {
        command.args(["-format_whitelist", "vobsub,mpeg", "-f", "vobsub"]);
    } else {
        command.args(["-format_whitelist", CONTAINERS]);
    }
    command.arg("-i").arg(input).arg("-map").arg(format!("0:s:{track}"))
        .args(["-vn", "-an", "-dn", "-map_metadata", "-1", "-map_chapters", "-1",
            "-c:s", "copy", "-f", "matroska", "pipe:1"]);
    let (status, bytes) = capture(command, false, super::pgs::FILE_LIMIT, Duration::from_secs(30))?;
    if !status.success() { bail!("Unable to demux the DVD subtitle stream."); }
    super::vobsub::Track::parse(&bytes).map(Captions::Dvd)
}

/// Save only one of the two pipes, close it when its limit is reached, and terminate on timeout.
pub(super) fn capture(
    mut command: std::process::Command,
    stderr: bool,
    limit: usize,
    timeout: std::time::Duration,
) -> Result<(std::process::ExitStatus, Vec<u8>)> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    command
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(if stderr {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stderr(if stderr {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    let mut child = command
        .spawn()
        .context("Couldn't start the DirectLook format pack")?;
    let output: Box<dyn Read + Send> = if stderr {
        Box::new(child.stderr.take().expect("piped stderr"))
    } else {
        Box::new(child.stdout.take().expect("piped stdout"))
    };
    // Consume output while FFmpeg runs so it can't deadlock on a full pipe.
    let reader = match std::thread::Builder::new()
        .name("directlook-captions".into())
        .spawn(move || {
            let mut bytes = Vec::new();
            output
                .take((limit + 1) as u64)
                .read_to_end(&mut bytes)
                .map(|_| bytes)
        }) {
        Ok(reader) => reader,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error).context("Couldn't read the subtitle data");
        }
    };
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(40))
            }
            result => {
                let _ = child.kill();
                let _ = child.wait();
                break result
                    .context("Couldn't wait for the subtitle extractor")
                    .and_then(|_| anyhow::bail!("The subtitle track took too long to load."));
            }
        }
    };
    let bytes = reader
        .join()
        .map_err(|_| anyhow::anyhow!("The subtitle reader stopped unexpectedly"))?
        .context("Couldn't read the subtitle output")?;
    if bytes.len() > limit {
        bail!("The subtitle output exceeded its size limit.");
    }
    Ok((status?, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srt_orders_cues_and_preserves_overlaps_after_seek() {
        let s = "2\r\n00:00:03,100 --> 00:00:04,000\r\n<i>Later</i> &amp; shorter\r\n\r\n1\r\n00:00:01,000 --> 00:00:06,000\r\nEarlier\r\nline two\r\n";
        let cues = parse(s).unwrap();
        assert_eq!(at(&cues, 0.99).map(|cue| cue.text.as_str()), None);
        assert_eq!(at(&cues, 1.0).map(|cue| cue.text.as_str()), Some("Earlier\nline two"));
        assert_eq!(at(&cues, 3.1).map(|cue| cue.text.as_str()), Some("Later & shorter"));
        assert_eq!(at(&cues, 4.0).map(|cue| cue.text.as_str()), Some("Earlier\nline two"));
        assert_eq!(at(&cues, 6.0).map(|cue| cue.text.as_str()), None);
    }

    #[test]
    fn vtt_accepts_settings_and_ignores_notes() {
        let s = b"\xef\xbb\xbfWEBVTT\n\nNOTE hidden\n00:00.000 --> 00:02.000\nignore\n\ncue-id\n01:02.500 --> 01:03.750 align:start position:10%\n<v Narrator>Hello &lt;world&gt;\n";
        let cues = parse_bytes(s).unwrap();
        assert_eq!(cues.len(), 1);
        assert_eq!(at(&cues, 62.5).map(|cue| cue.text.as_str()), Some("Hello <world>"));
    }

    #[test]
    fn utf16_and_bad_times() {
        for little in [true, false] {
            let mut bytes = if little {
                vec![0xff, 0xfe]
            } else {
                vec![0xfe, 0xff]
            };
            for unit in "1\r00:00:01,000 --> 00:00:02,000\r¡Hola!\r".encode_utf16() {
                bytes.extend(if little {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                });
            }
            assert_eq!(at(&parse_bytes(&bytes).unwrap(), 1.5).map(|cue| cue.text.as_str()), Some("¡Hola!"));
        }
        assert!(parse("00:00:61,000 --> 00:00:05,000\nFailure").is_err());
    }

    #[test]
    fn ffmpeg_report_retains_relative_indexes_after_unsupported_bitmap_captions() {
        let report = "Input #0, matroska,webm, from 'movie.mkv':\n  Stream #0:0: Video: h264\n  Stream #0:1: Subtitle: dvb_subtitle\n  Stream #0:2[0x4](eng): Subtitle: subrip (default)\n      Metadata:\n        title           : English dialogue\n  Stream #0:3(deu): Subtitle: ass\nAt least one output file must be specified\n";
        let tracks = parse_stream_report(report).unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].index, 1);
        assert_eq!(tracks[0].language.as_deref(), Some("eng"));
        assert_eq!(tracks[0].title.as_deref(), Some("English dialogue"));
        assert_eq!(tracks[1].index, 2);
        assert_eq!(tracks[1].language.as_deref(), Some("deu"));
    }

    #[test]
    fn huge_line_is_bounded_at_character_boundary() {
        let s = format!("00:00:01.000 --> 00:00:02.000\n{}", "☀️".repeat(3000));
        let cues = parse(&s).unwrap();
        assert!(cues[0].text.chars().count() <= MAX_CUE_CHARS);
    }
}

#[cfg(test)]
mod ttml_tests {
    use super::*;

    #[test]
    fn ttml_local_captions_decode_entities_breaks_and_parent_clips() {
        let cues = parse_ttml(r#"<tt xmlns="http://www.w3.org/ns/ttml"><body begin="100ms" end="2s">
          <div begin="200ms"><p begin="00:00:00.200" dur="8s">Hello &amp; <span>hi</span><br/> Line two</p></div>
        </body></tt>"#).unwrap();
        assert!(active(&cues, 0.49).is_empty());
        assert_eq!(at(&cues, 0.51).unwrap().text, "Hello & hi\nLine two");
        assert!(active(&cues, 2.).is_empty());
    }

    #[test]
    fn ttml_sequential_frames_tick_and_utf16() {
        let doc = r#"<tt xmlns:ttp="http://www.w3.org/ns/ttml#parameter" ttp:frameRate="50" ttp:tickRate="100">
        <body><div timeContainer="seq"><p begin="25f" dur="25t">One</p><p dur="250ms">Two</p></div></body></tt>"#;
        let bytes: Vec<_> = [0xff, 0xfe].into_iter().chain(doc.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        let cues = parse_ttml(&decode_text(&bytes).unwrap()).unwrap();
        assert_eq!((cues[0].start, cues[0].end), (0.5, 0.75));
        assert_eq!((cues[1].start, cues[1].end), (0.75, 1.0));
    }

    #[test]
    fn ttml_rejects_dtd_and_unbounded_text() {
        assert!(parse_ttml(r#"<!DOCTYPE tt [<!ENTITY xx "invalid">]><tt><body><p end="1s">&xx;</p></body></tt>"#).is_err());
        assert!(parse_ttml("<tt><body><p>Never ends</p></body></tt>").is_err());
    }
}
