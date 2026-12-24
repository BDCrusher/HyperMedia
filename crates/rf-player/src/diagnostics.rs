//! Optional process-wide playback diagnostic sink. No files, strings from media,
//! or wall-clock timestamps are collected here.
use std::{sync::OnceLock, time::Instant};
pub struct Sink {
    pub enabled: fn() -> bool,
    pub count: fn(&'static str, u64),
    pub gauge: fn(&'static str, u64),
    pub timing: fn(&'static str, u64),
    pub label: fn(&'static str, &str),
}
static SINK: OnceLock<Sink> = OnceLock::new();
pub fn install(sink: Sink) {
    if SINK.set(sink).is_ok() {
        filmcraft_codecs::gop::set_decoder_timing_hook(|ns| {
            if let Some(sink) = active() { (sink.timing)("video.decoder_call_wall", ns); }
        });
    }
}
fn active() -> Option<&'static Sink> { SINK.get().filter(|sink| (sink.enabled)()) }
pub fn enabled() -> bool { active().is_some() }
pub fn count(key: &'static str, value: u64) {
    if let Some(sink) = active() { (sink.count)(key, value); }
}
pub fn gauge(key: &'static str, value: u64) {
    if let Some(sink) = active() { (sink.gauge)(key, value); }
}
pub fn label(key: &'static str, value: &'static str) {
    if let Some(sink) = active() { (sink.label)(key, value); }
}
pub fn since(key: &'static str, start: Instant) {
    if let Some(sink) = active() { (sink.timing)(key, start.elapsed().as_nanos().min(u64::MAX as u128) as u64); }
}
pub fn timer() -> Option<Instant> { enabled().then(Instant::now) }

/// Global background/foreground FilmCraft totals, including prep and thumbnail probes.
/// Counters are cumulative; subtract a start snapshot for a diagnostic interval.
/// Cache bytes describe retained decoded picture data, not total heap or GPU memory.
#[derive(Debug, Clone, Copy, Default)]
pub struct Snapshot {
    pub decoded_frames: u64,
    pub fed_samples: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_evictions: u64,
    pub skipped_samples: u64,
    pub decoder_restarts: u64,
    pub decode_ns: u64,
    pub cached_bytes: u64,
    pub hw_frames: u64,
    pub hw_sessions: u64,
    pub hw_declines: u64,
    pub hw_fallbacks: u64,
}
pub fn snapshot() -> Snapshot {
    let g = filmcraft_codecs::gop::gop_stats();
    let h = filmcraft_codecs::hw::hw_stats();
    Snapshot {
        decoded_frames: g.frames,
        fed_samples: g.decoded,
        cache_hits: g.hits,
        cache_misses: g.misses,
        cache_evictions: g.evicted,
        skipped_samples: g.skipped,
        decoder_restarts: g.seeks,
        decode_ns: g.decode_ns,
        cached_bytes: filmcraft_codecs::gop::cached_bytes() as u64,
        hw_frames: h.frames,
        hw_sessions: h.sessions,
        hw_declines: h.declined,
        hw_fallbacks: h.fallbacks,
    }
}
/// Do not put container tags or arbitrary codec strings in a shareable report.
pub fn normalized_codec(value: &str) -> &'static str {
    let value = value.split_ascii_whitespace().next().unwrap_or("");
    for (name, canonical) in [
        ("hevc", "HEVC"), ("h265", "HEVC"), ("h.265", "HEVC"), ("h264", "H.264"), ("h.264", "H.264"), ("avc", "H.264"),
        ("av1", "AV1"), ("vp9", "VP9"), ("vp8", "VP8"), ("mpeg2", "MPEG-2"), ("mpeg-2", "MPEG-2"), ("dnxhr", "DNxHR"),
        ("prores", "ProRes"), ("vc1", "VC-1"), ("mjpeg", "MJPEG"), ("opus", "Opus"),
        ("aac", "AAC"), ("mp3", "MP3"), ("flac", "FLAC"), ("vorbis", "Vorbis"), ("pcm", "PCM"),
    ] {
        if value.eq_ignore_ascii_case(name) { return canonical; }
    }
    "Unknown or other"
}

pub fn transfer_name(frame: &crate::Frame) -> &'static str {
    use filmcraft_color::Transfer;
    match frame.color.transfer {
        Transfer::Pq => "PQ",
        Transfer::Hlg => "HLG",
        Transfer::Bt709 => "BT.709",
        Transfer::Srgb => "sRGB",
        Transfer::Linear => "Linear",
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn codec_labels_cannot_include_media_paths() {
        assert_eq!(super::normalized_codec("AV1 (Main Profile)"), "AV1");
        assert_eq!(super::normalized_codec("C:\\secret\\test.mkv"), "Unknown or other");
    }
}

