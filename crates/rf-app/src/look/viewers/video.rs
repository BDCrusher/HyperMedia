//! Video ve ses görüntüleyici (rf-player: FilmCraft çözücüleri, WASAPI ses).
//! Video: kareler pencere boyutuna ölçeklenip arka planda BGRA'ya çevrilir; başlık çubuğu ve
//! kontroller içeriğin üstünde durur, fare durunca gizlenir. Tıklama oynat/duraklat, çift tık
//! tam ekran, tekerlek ses düzeyi (0,04). Ses: 500×300 kart (kapak, başlık/sanatçı/albüm,
//! süre, eşzamanlı şarkı sözü). FilmCraft'ın açamadığı dosyalar Media Foundation ile oynatılır.
//! İsteğe bağlı: RUSTYFILES_RUSTDECODER=1 ile MP4/MOV (H.264, HEVC) kendi motorumuzla (rd_video.rs) oynatılır;
//! açılamayan dosyalar yukarıdaki yollara düşer.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_player::{AudioSink, Player, PlayerState, Presentation, PresentationFrame, diagnostics as diag};
use std::sync::atomic::{AtomicU8,AtomicU64,Ordering as AtomicOrdering};

struct SurfacePicture{
    selected:Presentation,
    outcome:Arc<AtomicU8>,
    since:Instant,
}


pub(crate) fn install_diagnostics() {
    diag::install(diag::Sink {
        enabled: rf_core::diagnostics::enabled,
        count: rf_core::diagnostics::count,
        gauge: rf_core::diagnostics::gauge,
        timing: rf_core::diagnostics::timing,
        label: rf_core::diagnostics::label,
    });
}

#[derive(Clone, Copy)]
struct VideoDiagMetadata {
    codec: &'static str,
    width: u32,
    height: u32,
    fps: f64,
}
impl VideoDiagMetadata {
    fn publish(self) {
        diag::label("video.codec", self.codec);
        diag::gauge("video.source_width", self.width.into());
        diag::gauge("video.source_height", self.height.into());
        if self.fps > 0.0 && self.fps.is_finite() {
            diag::gauge("video.nominal_fps_milli", (self.fps * 1000.0).round() as u64);
        }
    }
}
struct VideoDiag {
    metadata: Option<VideoDiagMetadata>,
    route: &'static str,
    active: bool,
    new_frame: bool,
    image_ready_at: Option<Instant>,
    last_gpui_image: Option<usize>,
    last_active_poll: Option<(Instant, f64)>,
    last_selected_pts: Option<f64>,
    last_playing_submit: Option<Instant>,
    native_totals: Option<[u64; 4]>,
    native_first_picture: Option<Instant>,
    native_seek_after_shown: Option<u64>,
    first_frame: Option<Instant>,
    seek: Option<(Instant, f64)>,
    ready_seek: Option<Instant>,
    last_format: Option<(u32, u32, u64, &'static str)>,
}
impl Default for VideoDiag {
    fn default() -> Self {
        Self {
            metadata: None, route: "Opening", active: false, new_frame: false,
            image_ready_at: None, last_gpui_image: None, last_active_poll: None, last_selected_pts: None,
            last_playing_submit: None, native_totals: None, native_first_picture: None,
            native_seek_after_shown: None, first_frame: None, seek: None, ready_seek: None, last_format: None,
        }
    }
}
impl VideoDiag {
    fn sync(&mut self, embedded: bool) {
        let active = embedded && diag::enabled();
        if self.active == active { return; }
        self.active = active;
        if active { self.publish(); }
        else {
            self.seek = None;
            self.ready_seek = None;
            self.first_frame = None;
            self.last_format = None;
            self.new_frame = false;
            self.image_ready_at = None;
            self.last_gpui_image = None;
            self.native_totals = None;
            self.native_first_picture = None;
            self.native_seek_after_shown = None;
            self.reset_cadence();
        }
    }
    fn reset_cadence(&mut self) {
        self.last_active_poll = None;
        self.last_selected_pts = None;
        self.last_playing_submit = None;
    }
    fn poll(&mut self, state: &PlayerState, active_video: bool, wake: Option<(Instant, Duration)>) {
        if !self.active { return; }
        if !active_video {
            self.reset_cadence();
            return;
        }
        let now = Instant::now();
        diag::count("video.active_polls", 1);
        if let Some((started, requested)) = wake.filter(|(_, requested)| *requested == TICK) {
            let actual = now.saturating_duration_since(started);
            video_duration("video.active_poll_wait_wall", actual);
            video_duration("video.active_poll_wake_late", actual.saturating_sub(requested));
        }
        if let Some((previous, position)) = self.last_active_poll.replace((now, state.position)) {
            let wall = now.saturating_duration_since(previous);
            video_duration("video.active_poll_spacing", wall);
            if let Some((media, wall)) = continuous_clock_window(position, state.position, wall) {
                diag::count("video.clock_continuous_media_ns", media);
                diag::count("video.clock_continuous_wall_ns", wall);
                if media == 0 { diag::count("video.clock_unchanged_active_polls", 1); }
            } else {
                diag::count("video.clock_discontinuous_windows", 1);
            }
        }
    }
    fn native_poll(&mut self, state: &rustdecoder::window::WindowState, first_error: bool) {
        if !self.active { return; }
        let totals = [state.presented, state.shown, state.dropped, state.late];
        let previous = self.native_totals.replace(totals);
        let fresh_picture = previous.is_none_or(|p| state.shown > p[1]);
        if let Some(previous) = previous {
            for (key, amount) in [
                "video.native_swapchain_present_calls", "video.native_pictures_selected",
                "video.native_pictures_passed_over", "video.native_pictures_selected_late",
            ].into_iter().zip(totals.into_iter().zip(previous).map(|(new, old)| new.saturating_sub(old))) {
                if amount > 0 { diag::count(key, amount); }
            }
        }
        if let Some(picture) = state.picture {
            if let Some(started) = self.native_first_picture.take() {
                diag::since("video.native_open_to_observed_first_picture", started);
            }
            if let Some((started, target)) = self.seek
                && self.native_seek_after_shown.is_some_and(|old| state.shown > old)
                && (target - picture).abs() <= 0.5
            {
                self.seek = None;
                self.native_seek_after_shown = None;
                // The transport polls periodically; observed lag includes up to a poll interval.
                diag::since("video.native_seek_to_observed_picture", started);
            }
            if fresh_picture && let Some(audio) = state.audio_position {
                let delta = picture - audio;
                if delta.is_finite() && delta.abs() < 10.0 {
                    video_duration(if delta > 0.0 { "video.native_audio_clock_behind_picture" }
                        else { "video.native_picture_behind_audio_clock" }, Duration::from_secs_f64(delta.abs()));
                }
            }
        }
        if fresh_picture {
            if state.video_size.0 > 0 {
                diag::gauge("video.native_visible_width", state.video_size.0.into());
                diag::gauge("video.native_visible_height", state.video_size.1.into());
            }
            diag::gauge("video.native_swapchain_width", state.size.0.into());
            diag::gauge("video.native_swapchain_height", state.size.1.into());
        }
        if first_error { diag::count("video.native_playback_error", 1); }
    }
    fn publish(&self) {
        diag::label("video.route", self.route);
        if let Some(meta) = self.metadata { meta.publish(); }
    }
}

// Compare active playback clock movement to real wall time. Jumps and long interruptions
// aren't normal clock samples; requested seeks also explicitly reset the interval history.
fn continuous_clock_window(before: f64, after: f64, wall: Duration) -> Option<(u64, u64)> {
    let media = after - before;
    if !media.is_finite() || media < 0.0 || wall.is_zero() || wall > Duration::from_secs(2)
        || media > 4.0 * wall.as_secs_f64() + 0.2
    { return None; }
    Some(((media * 1e9).round() as u64, wall.as_nanos() as u64))
}

/// The GPUI Windows fork normally creates WM_PAINT from its compositor-paced
/// thread. A visible video can otherwise wait for the next wake of that thread
/// even though a new picture is already in the scene's input queue. Invalidate
/// the native update region for real new image work, without a synchronous paint
/// or a standing timer. GPUI still controls throttling and scene submission.
fn request_video_window_paint(owner: isize, report: bool) {
    use std::sync::OnceLock;
    use windows::Win32::{Foundation::HWND, Graphics::Gdi::InvalidateRect,
        UI::WindowsAndMessaging::{IsIconic, IsWindowVisible}};
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if owner == 0 || !*ENABLED.get_or_init(|| std::env::var_os("DIRECTLOOK_DISABLE_NATIVE_PAINT_KICK").is_none()) {
        return;
    }
    let hwnd = HWND(owner as *mut _);
    // SAFETY: the view stores its own GPUI window HWND. No pointer is dereferenced.
    // If a window closes during work these Win32 APIs safely reject an invalid handle.
    unsafe {
        if IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() { return; }
        let requested = InvalidateRect(Some(hwnd), None, false).as_bool();
        if report { diag::count(if requested { "video.native_invalidation_requests" }
            else { "video.native_invalidation_failures" }, 1); }
    }
}

fn video_duration(key: &'static str, duration: Duration) {
    rf_core::diagnostics::timing(key, duration.as_nanos().min(u128::from(u64::MAX)) as u64);
}

#[cfg(test)]
mod cadence_tests {
    #[test]
    fn clock_windows_ignore_jumps_and_keep_stalls_explicit() {
        use super::{Duration, continuous_clock_window};
        let wall = Duration::from_millis(250);
        assert_eq!(continuous_clock_window(1.0, 1.25, wall), Some((250_000_000,250_000_000)));
        assert_eq!(continuous_clock_window(2.0, 2.0, wall), Some((0,250_000_000)));
        assert!(continuous_clock_window(1.0, 9.0, wall).is_none());
        assert!(continuous_clock_window(3.0, 2.0, wall).is_none());
        assert!(continuous_clock_window(0.0, f64::NAN, wall).is_none());
        assert!(continuous_clock_window(0.0, 3.0, Duration::from_secs(3)).is_none());
    }
}

use super::rd_video;
use crate::look::viewer::{Prepared, Probe, Viewer};
use crate::look::config::LookSettings;
use crate::t;

/// Kontroller fare durunca bu kadar sonra gizlenir.
const HIDE_AFTER: Duration = Duration::from_millis(1500);
/// Oynatma döngüsünün yoklama aralığı.
const TICK: Duration = Duration::from_millis(8);
const PAUSED_SEEK_BOOST: Duration = Duration::from_millis(650);
/// While the timeline is dragged the player is sent a new position at most this often (every
/// jump makes it decode from a key frame; the bar itself follows the pointer at once).
const SCRUB_EVERY: Duration = Duration::from_millis(80);
/// After a jump the bar stays on its target this long at most, until the player reports it (the
/// Media Foundation and rustdecoder routes report their position with a delay).
const SEEK_HOLD: Duration = Duration::from_millis(800);

// A pending seek is one-shot. Once the async backend acknowledges it (or
// times out), it must never reappear if normal playback moves past the target.
fn seek_hold_target(hold: &Cell<Option<(f64, Instant)>>, pos: f64, dur: f64, now: Instant) -> Option<f64> {
    let (fraction, at) = hold.get()?;
    if dur <= 0.0 || now.saturating_duration_since(at) >= SEEK_HOLD || (pos - fraction * dur).abs() <= 0.35 {
        hold.set(None);
        None
    } else {
        Some(fraction * dur)
    }
}

#[cfg(test)]
#[test]
fn acknowledged_seek_hold_never_reappears_after_resume() {
    let now = Instant::now();
    let hold = Cell::new(Some((0.5, now)));
    assert_eq!(seek_hold_target(&hold, 12.0, 100.0, now), Some(50.0));
    assert_eq!(seek_hold_target(&hold, 50.1, 100.0, now), None);
    assert_eq!(seek_hold_target(&hold, 52.0, 100.0, now), None);
    hold.set(Some((0.5, now)));
    assert_eq!(seek_hold_target(&hold, 12.0, 100.0, now + SEEK_HOLD), None);
    assert!(hold.get().is_none());
}

/// The music view's window (cover, tags, the waveform timeline and the transport row).
const MUSIC_WINDOW: (f32, f32) = (580.0, 356.0);
/// The waveform's bars.
const WAVE_BARS: usize = 150;

/// How loud the track is along its length: `n` values 0..1 (the loudest 1), from short reads spread over the file at a low sample
/// rate. `None` for a file that cannot be read (a stream, no audio). Blocking: off the UI thread.
fn waveform(path: &std::path::Path, n: usize) -> Option<Vec<f32>> {
    const RATE: u32 = 4000;
    let media = rf_player::open(path).ok()?;
    let dur = media.duration();
    if !(dur > 0.5) {
        return None;
    }
    let total = (dur * f64::from(RATE)) as i64;
    let step = (total / n as i64).max(1);
    let take = (step as usize).clamp(64, RATE as usize / 2);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let v = media.audio(i as i64 * step, take, RATE).ok()?;
        // (the loudness of the stretch: its RMS, which follows what is heard better than the peak)
        let rms = if v.is_empty() { 0.0 } else { (v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32).sqrt() };
        out.push(rms);
    }
    let max = out.iter().copied().fold(0.0f32, f32::max);
    if max <= 0.0 {
        return None;
    }
    Some(out.into_iter().map(|x| (x / max).powf(0.8)).collect())
}

/// The timeline being dragged (GPUI's drag: its moves arrive wherever the pointer goes).
struct SeekDrag;

/// Nothing follows the pointer while the timeline is dragged.
struct SeekGhost;

impl Render for SeekGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[derive(Default)]
pub struct VideoViewer {
    view: Option<Entity<MediaView>>,
    /// The file opened off the UI thread (a network drive), see `Viewer::loader`.
    opened: Option<Opened>,
}

/// The window a video asks for: its picture (pixel aspect applied) with the title bar above and
/// the controls below, which the video's own window must not cover.
fn video_window(width: u32, height: u32, par: (u32, u32)) -> (f32, f32) {
    let par = if par.1 > 0 { par.0 as f32 / par.1 as f32 } else { 1.0 };
    ((width as f32 * par).max(320.0), (height as f32).max(180.0) + f32::from(crate::theme::TITLEBAR_H) + 48.0)
}

/// The route a file plays by and the window it asks for.
pub(crate) struct Opened(Kind, Prepared, bool);

impl Opened {
    pub(crate) fn is_hls(&self)->bool {self.2 && !self.failed_to_open()}
    pub(crate) fn failed_to_open(&self) -> bool { matches!(self.0, Kind::Failed(_)) }
}

/// Open an already addressed non-filesystem stream (HTTP or a Windows media server).
pub(crate) fn open_virtual_media(opened: anyhow::Result<rf_player::Media>, name: String) -> Opened {
    let (kind, prepared) = match opened {
        Ok(media) => match media.info().video.clone() {
            Some(v) => {
                let par = if v.par.1 > 0 { v.par.0 as f32 / v.par.1 as f32 } else { 1.0 };
                let mut p = Prepared::new(((v.width as f32 * par).max(160.0), (v.height as f32).max(90.0)), name);
                p.overlay_titlebar = true;
                p.drag_by_body = false;
                (Kind::Video(media), p)
            }
            None => {
                let mut p = Prepared::new(MUSIC_WINDOW, name);
                p.resizable = false;
                (Kind::Audio(media), p)
            }
        },
        Err(e) => (Kind::Failed(format!("{e:#}")), Prepared::new((520.0, 220.0), name)),
    };
    Opened(kind, prepared, false)
}

/// Opens `path`: reads the container's index (on a network drive this is the slow part) and
/// picks the route it plays by.
pub(crate) fn open_media(path: &std::path::Path) -> Opened {
    install_diagnostics();
    let measured = diag::timer();
    let opened = open_media_inner(path);
    if let Some(started) = measured { diag::since("video.open_probe_wall", started); }
    opened
}

fn open_media_inner(path: &std::path::Path) -> Opened {
    // a file being downloaded: its local stream, through FilmCraft (the hardware routes read files only)
    let network = crate::look::stream::is_network(path);
    if let Some((url, name)) = crate::look::stream::parse(path).or_else(|| crate::look::stream::parse_network(path)) {
        let live=|url:String,name:String,dash:bool| {
            let mut prepared=Prepared::new((960.0,540.0),name);
            prepared.overlay_titlebar=true;
            prepared.drag_by_body=false;
            Opened(Kind::Adaptive(url,dash),prepared,false)
        };
        if crate::look::stream::is_adaptive(path) {
            let dash=crate::look::dash_vod::candidate(&name);
            return live(url,name,dash);
        }
        let mut hls=network && crate::look::hls_vod::candidate(&name);
        let media=if hls { crate::look::hls_vod::open(&url) }
        else if network && crate::look::dash_vod::candidate(&name) {crate::look::dash_vod::open(&url)}
        else if network {
            match rf_player::open_network_stream(&url,&name) {
                Err(e) if e.is::<rf_player::HlsPlaylist>() => {
                    hls=true;
                    crate::look::hls_vod::open(&url)
                }
                outcome=>outcome,
            }
        } else { rf_player::open_stream(&url,&name) };
        if let Err(e)=&media {
            if e.is::<crate::look::hls_vod::LivePlaylist>() {return live(url,name,false);}
            if e.is::<crate::look::dash_vod::LivePlaylist>() {return live(url,name,true);}
        }
        let mut opened=open_virtual_media(media,name);
        opened.2=hls;
        return opened;
    }
    let name = super::file_name(path);
    // An elementary Motion JPEG stream starts with a regular JPEG. The image
    // registry would accept that first picture as a five-second still, so the
    // actual video would never reach the optional FFmpeg fallback.
    if path.extension().and_then(|extension| extension.to_str()).is_some_and(|ext|
        ext.eq_ignore_ascii_case("mjpeg") || ext.eq_ignore_ascii_case("mjpg"))
    {
        return Opened(Kind::Failed("Raw Motion JPEG needs optional FFmpeg playback.".into()),
            Prepared::new((520.0, 220.0), name), false);
    }
    let opened = rf_player::open(path);
    let (kind, prepared) = match opened {
        Ok(media) => match media.info().video.clone() {
            // Integrated HEVC/AV1 uses DXVA when available and preserves GPUI overlays and
            // playback controls, with software decoding as a fallback. Other heavy codecs can
            // still benefit from the Windows player's separate render window.
            Some(v) if !integrated_dxva_codec(&v.codec)
                && too_heavy(v.width, v.height, v.frame_rate.as_f64())
                && rf_win::preview_host::is_playable(path)
                && rf_win::preview_host::mf_decodes(&v.codec) => {
                log::info!("look: {}x{} {} at {:.2} fps is past software decoding, Media Foundation (hardware)", v.width, v.height, v.codec, v.frame_rate.as_f64());
                // the window as for any video: the picture's own size, up to 80 % of the screen
                // (a fixed 960 × 540 was a quarter of a 4K laptop's screen)
                (Kind::Mf(Some(media)), Prepared::new(video_window(v.width, v.height, v.par), name))
            }
            Some(v) => {
                let par = if v.par.1 > 0 { v.par.0 as f32 / v.par.1 as f32 } else { 1.0 };
                let size = ((v.width as f32 * par).max(160.0), (v.height as f32).max(90.0));
                let mut p = Prepared::new(size, name);
                p.overlay_titlebar = true;
                p.drag_by_body = false;
                (Kind::Video(media), p)
            }
            None => {
                let mut p = Prepared::new(MUSIC_WINDOW, name);
                p.resizable = false;
                (Kind::Audio(media), p)
            }
        },
        Err(e) if rf_win::preview_host::is_playable(path) => {
            log::info!("look: rf-player cannot open {}, Media Foundation: {e:#}", path.display());
            diag::label("video.fallback_reason", "Integrated open failed - trying Windows playback");
            (Kind::Mf(None), Prepared::new((960.0, 540.0), name))
        }
        Err(e) => (Kind::Failed(format!("{e:#}")), Prepared::new((520.0, 220.0), name)),
    };
    // opt-in: rustdecoder plays MP4 / MOV with H.264 or HEVC; what it cannot open falls back to
    // `kind` (decided when its decoder opens, see MediaView::rd_opened)
    match kind {
        Kind::Video(_) | Kind::Mf(_) if rd_video::enabled() => match rd_video::probe(path) {
            Some(p) => {
                log::info!("look: rustdecoder route for {}: {} {}x{}", path.display(), p.codec, p.width, p.height);
                let size = video_window(p.width, p.height, (1, 1));
                Opened(Kind::Rd(Box::new(kind), p), Prepared::new(size, super::file_name(path)), false)
            }
            None => {
                log::info!("look: rustdecoder does not take {}, current route", path.display());
                Opened(kind, prepared, false)
            }
        },
        kind => Opened(kind, prepared, false),
    }
}

impl Viewer for VideoViewer {
    fn name(&self) -> &'static str {
        "video"
    }
    fn priority(&self) -> i32 {
        -3
    }
    fn can_handle(&self, f: &Probe) -> bool {
        // `.ts` çoğunlukla TypeScript: yalnız MPEG-TS paket eşitlemesi varsa video
        if f.ext == "ts" && !is_transport_stream(&f.head) {
            return false;
        }
        f.is_file() && (rf_player::can_open(&f.path) || rf_win::preview_host::is_playable(&f.path))
    }
    fn loader(&self) -> Option<fn(&Probe) -> crate::look::viewer::Loaded> {
        Some(|f| Box::new(open_media(&f.path)))
    }
    fn take_loaded(&mut self, loaded: crate::look::viewer::Loaded) {
        self.opened = loaded.downcast::<Opened>().ok().map(|o| *o);
    }
    fn prepare(&mut self, f: &Probe, cx: &mut App) -> Prepared {
        // yalnız dizin okunur (hızlı); ilk karenin çözülebildiği arka planda denenir (MediaView::new)
        let Opened(kind, prepared, _) = self.opened.take().unwrap_or_else(|| open_media(&f.path));
        let path = f.path.clone();
        self.view = Some(cx.new(|cx| MediaView::new(path, kind, cx)));
        prepared
    }
    fn render(&mut self, _window: &mut Window, _cx: &mut App) -> AnyElement {
        self.view.as_ref().map_or_else(|| div().into_any_element(), |v| v.clone().into_any_element())
    }
    fn cleanup(&mut self) {
        self.view = None;
    }
}

/// Pixels per second past which the CPU decoder can't be trusted to play in real time
/// (1080p at 60 fps; 4K at any rate is past it).
const SOFTWARE_PIXEL_RATE: f64 = 1920.0 * 1080.0 * 60.0 * 1.05;

fn integrated_dxva_codec(codec: &str) -> bool {
    let name = codec.split_ascii_whitespace().next().unwrap_or_default();
    name.eq_ignore_ascii_case("hevc") || name.eq_ignore_ascii_case("av1")
}

#[cfg(test)]
#[test]
fn integrated_dxva_uses_filmcraft_codec_names_case_insensitively() {
    for codec in ["HEVC", "hevc", "HeVc", "AV1", "av1", "Av1", "AV1 (Main Profile)", "AV1 (High Profile)", "AV1 (Professional Profile)"] {
        assert!(integrated_dxva_codec(codec), "{codec}");
    }
    for codec in ["H264", "h264", "VP9", "vp9", "prores", ""] {
        assert!(!integrated_dxva_codec(codec), "{codec}");
    }
}

fn too_heavy(width: u32, height: u32, fps: f64) -> bool {
    let fps = if fps > 0.0 { fps } else { 30.0 };
    width as f64 * height as f64 * fps > SOFTWARE_PIXEL_RATE
}

#[cfg(test)]
mod heavy_tests {
    #[test]
    fn past_1080p60_goes_to_hardware() {
        assert!(!super::too_heavy(1920, 1080, 60000.0 / 1001.0));
        assert!(!super::too_heavy(1920, 1080, 60.0));
        assert!(super::too_heavy(3840, 2160, 24.0));
        assert!(super::too_heavy(2160, 3840, 60000.0 / 1001.0));
        assert!(super::too_heavy(2560, 1440, 60.0));
        assert!(!super::too_heavy(1280, 720, 0.0));
    }
}

/// MPEG-TS: 188 baytlık (ya da 4 bayt zaman damgalı 192 baytlık) paketlerin başında 0x47.
pub(crate) fn is_transport_stream(head: &[u8]) -> bool {
    let synced = |start: usize, step: usize| (0..3).all(|k| head.get(start + k * step) == Some(&0x47));
    synced(0, 188) || synced(4, 192)
}

enum Kind {
    Adaptive(String,bool),
    Video(rf_player::Media),
    Audio(rf_player::Media),
    Mf(Option<rf_player::Media>),
    /// rustdecoder first; the boxed kind is the fallback.
    Rd(Box<Kind>, rd_video::Probe),
    Failed(String),
}

fn sink() -> Box<dyn AudioSink> {
    if std::env::var_os("RUSTYFILES_MUTE").is_some() {
        return Box::new(rf_player::NullSink::new(48000, 2));
    }
    rf_player::wasapi_sink().unwrap_or_else(|e| {
        log::warn!("look audio: {e:#}");
        Box::new(rf_player::NullSink::new(48000, 2))
    })
}

fn audio_only_sink()->Box<dyn AudioSink>{
    if std::env::var_os("RUSTYFILES_MUTE").is_none() && std::env::var("HYPERMEDIA_TEST_AUDIO_EVENT_WAIT").as_deref()!=Ok("0"){
        match rf_player::wasapi_sink_event(){
            Ok(sink)=>return sink,
            Err(e)=>log::debug!("event audio unavailable, using normal WASAPI: {e}"),
        }
    }
    sink()
}
pub(crate) fn clock(t: f64) -> String {
    let t = t.max(0.0) as u64;
    if t >= 3600 { format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60) } else { format!("{}:{:02}", t / 60, t % 60) }
}

fn surface_only_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("HYPERMEDIA_TEST_SURFACE_ONLY").as_deref()!=Ok("0"))
}

pub(crate) fn surface_only_windowed_enabled()->bool{
    static ENABLED:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
    *ENABLED.get_or_init(||std::env::var("HYPERMEDIA_TEST_SURFACE_ONLY_WINDOWED").as_deref()!=Ok("0"))
}
fn reuse_video_images() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("DIRECTLOOK_DISABLE_FRAME_REUSE").is_none())
}

/// Compare a few small areas first, so ordinary moving scenes don't scan the
/// whole image. A fast match is never sufficient to skip an upload.
fn same_video_pixels(new: &[u8], old: &[u8]) -> bool {
    if new.len() != old.len() { return false; }
    let n = new.len();
    let samples = [n / 5, n / 2, n - n / 5];
    if n >= 80 && samples.into_iter().any(|i| new[i..i+16] != old[i..i+16]) {
        return false;
    }
    new == old
}

fn bgra_image(w: u32, h: u32, data: Vec<u8>) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(w, h, data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum VideoScale { #[default] Fit, Fill, Wide, Classic, Square, Custom(u16, u16) }

struct LivePlayback {
    dash:bool,
    engine:rf_player::adaptive::AdaptivePlayer,
    _projection:crate::look::adaptive_hls::Projection,
    serial:Option<u64>,
    live:bool,
    bitrate:Option<u32>,
}
pub struct MediaView {
    live:Option<LivePlayback>,
    video_scale: VideoScale,
    path: PathBuf,
    embedded: bool,
    high_resources:bool,
    open_embedded_picture: Cell<bool>,
    video: bool,
    mf: bool,
    mf_attempted: bool,
    mf_fallback: Option<rf_player::Media>,
    failed: Option<String>,
    player: Option<Player>,
    state: PlayerState,
    image: Option<Arc<RenderImage>>,
    native_picture: Option<SurfacePicture>,
    native_viewport: Option<Arc<AtomicU64>>,
    native_capture_source: Option<rf_player::Media>,
    last_native_draw: Option<Instant>,
    pending_native_size: Option<Instant>,
    /// Bir önceki kare: GPU dokusu bir kare sonra bırakılır (o an çizimde olabilir).
    previous: Option<Arc<RenderImage>>,
    shown_pts: f64,
    shown_target: (u32, u32),
    converting: bool,
    render_owner: isize,
    surface_only_window: Option<AnyWindowHandle>,
    surface_only_allowed: bool,
    /// Kare çevrilecek boyut (aygıt pikseli).
    target: (u32, u32),
    volume: f32,
    muted: bool,
    looping: bool,
    controls: bool,
    hovered_controls: bool,
    bar: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Where this view is in the window (below the title bar when that is not an overlay): the
    /// video's own window goes inside it, never over the title bar.
    area: Rc<Cell<Option<Bounds<Pixels>>>>,
    meta: Vec<(&'static str, String)>,
    cover: Option<Arc<RenderImage>>,
    music_backdrop: Option<Arc<RenderImage>>,
    music_art_ready: bool,
    /// The track's loudness along its length (0..1, [`WAVE_BARS`] of them): the music view's timeline. Empty until read (or for a
    /// stream).
    wave: Arc<Vec<f32>>,
    lyrics: Vec<(f64, String)>,
    opened_at: Instant,
    first_frame_logged: bool,
    diag: VideoDiag,
    mf_rect: Option<[i32; 4]>,
    mf_owner: isize,
    embedded_picture_hidden: bool,
    /// Görüntü boyutu (piksel en-boyu uygulanmış).
    dims: (f32, f32),
    mf_state: Option<rf_win::preview_host::MediaState>,
    /// rustdecoder route chosen (its window may still be opening).
    rd_mode: bool,
    rd: Option<rd_video::RdVideo>,
    /// What to play when rustdecoder cannot open the file.
    rd_fallback: Option<Kind>,
    rd_opening: bool,
    rd_rect: Option<[i32; 4]>,
    rd_state: Option<rustdecoder::window::WindowState>,
    /// The video's own window reported a double click: the next render toggles fullscreen (it
    /// has the window).
    want_fullscreen: bool,
    /// The timeline is being dragged: the fraction under the pointer, which the bar shows
    /// instead of the player's position.
    scrub: Option<f64>,
    /// The fraction last sent to the player during the drag, and when.
    scrub_sent: Option<(f64, Instant)>,
    /// Playback was paused for the drag and goes on when it ends.
    scrub_resume: bool,
    /// The last jump's target and time: the bar stays there until the player reports it.
    seek_hold: Cell<Option<(f64, Instant)>>,
    /// A bounded wake bypasses the slow paused timer without periodic idle work.
    transport_until: Option<Instant>,
    frame_wake: Option<futures::channel::mpsc::Sender<()>>,
    frame_seek: Option<(Instant, f64)>,
    frame_epoch: u64,
    /// How long Media Foundation gets to open the file before it counts as unsupported.
    mf_wait: Duration,
    _hide: Option<Task<()>>,
    _tasks: Vec<Task<()>>,
}

impl MediaView {
    fn new(path: PathBuf, kind: Kind, cx: &mut Context<Self>) -> Self {
        let s = cx.global::<LookSettings>();
        Self::build(path, kind, false, s.look_volume.clamp(0.0, 1.0), false, s.look_loop, false, cx)
    }

    pub(crate) fn embedded(path: PathBuf, opened: Opened, volume: f32, muted: bool, high_resources:bool, cx: &mut Context<Self>) -> Self {
        Self::build(path, opened.0, true, volume, muted, false, high_resources, cx)
    }

    fn build(path: PathBuf, kind: Kind, embedded: bool, volume: f32, muted: bool, looping: bool, high_resources:bool, cx: &mut Context<Self>) -> Self {
        let mut v = Self {
            path: path.clone(),
            embedded,
            high_resources,
            open_embedded_picture: Cell::new(false),
            live:None,
            video_scale: VideoScale::Fit,
            video: false,
            mf: false,
            mf_attempted: false,
            mf_fallback: None,
            failed: None,
            player: None,
            state: PlayerState::default(),
            image: None,
            native_picture: None,
            native_viewport: None,
            native_capture_source: None,
            last_native_draw: None,
            pending_native_size: None,
            previous: None,
            shown_pts: f64::NAN,
            shown_target: (0, 0),
            converting: false,
            render_owner: 0,
            surface_only_window: None,
            surface_only_allowed: false,
            target: (0, 0),
            volume,
            muted,
            looping,
            controls: true,
            hovered_controls: false,
            bar: Default::default(),
            area: Default::default(),
            meta: Vec::new(),
            cover: None,
            music_backdrop: None,
            music_art_ready: false,
            wave: Arc::new(Vec::new()),
            lyrics: Vec::new(),
            opened_at: Instant::now(),
            first_frame_logged: false,
            diag: VideoDiag::default(),
            mf_rect: None,
            mf_owner: 0,
            embedded_picture_hidden: false,
            dims: (16.0, 9.0),
            mf_state: None,
            rd_mode: false,
            rd: None,
            rd_fallback: None,
            rd_opening: false,
            rd_rect: None,
            rd_state: None,
            want_fullscreen: false,
            scrub: None,
            scrub_sent: None,
            scrub_resume: false,
            seek_hold: Cell::new(None),
            transport_until: None,
            frame_wake: None,
            frame_seek: None,
            frame_epoch: 0,
            // a network drive needs longer than a local disk to hand over the file's header
            mf_wait: if rf_win::drives::slow_to_read(&path) { Duration::from_secs(20) } else { Duration::from_secs(2) },
            _hide: None,
            _tasks: Vec::new(),
        };
        install_diagnostics();
        v.start_kind(kind, cx);
        if !v.video && v.failed.is_none() {
            v.load_audio_info(cx);
        }
        // pencere kapanınca: ses durur, GPU dokuları bırakılır
        cx.on_release(|v: &mut Self, cx| {
            v.player = None;
            v.live = None;
            v.rd = None;
            if v.mf {
                rf_win::preview_host::detach_for_hide();
                rf_win::sta::run_preview(|_| rf_win::preview_host::hide());
            }
            for img in [v.image.take(), v.previous.take(), v.cover.take(), v.music_backdrop.take()].into_iter().flatten() {
                cx.drop_image(img, None);
            }
        })
        .detach();
        if !embedded {
            v.arm_hide(cx);
        }
        v
    }

    fn start_adaptive(&mut self,url:String,dash:bool,cx:&mut Context<Self>) {
        use rf_player::adaptive::{AdaptiveOptions,AdaptivePhase,AdaptivePlayer};
        self.video=true;
        self.diag.route=if dash {"Windows adaptive DASH"} else {"Windows adaptive HLS"};
        if self.diag.active {self.diag.publish();self.diag.first_frame=Some(self.opened_at);}
        let start=(|| -> anyhow::Result<LivePlayback>{
            let projection=crate::look::adaptive_hls::Projection::start(&url,dash)?;
            let options=AdaptiveOptions{
                autoplay:true, muted:self.muted || std::env::var_os("RUSTYFILES_MUTE").is_some(), volume:f64::from(self.volume),
            };
            let engine=if dash {AdaptivePlayer::open_adaptive_dash(projection.port(),projection.prefix(),options)}
                else {AdaptivePlayer::open_adaptive_hls(projection.port(),projection.prefix(),options)}?;
            Ok(LivePlayback {dash,engine,_projection:projection,serial:None,live:false,bitrate:None})
        })();
        match start {
            Ok(live)=>self.live=Some(live),
            Err(_)=>{self.failed=Some("Could not start the Windows adaptive player.".into());return;}
        }
        let (notify,mut signal)=futures::channel::mpsc::channel(0);
        self.frame_wake=Some(notify);
        self._tasks.push(cx.spawn(async move |this,cx| {
            use futures::{FutureExt,StreamExt};
            let mut delay=Duration::from_millis(34);
            loop {
                let timer=cx.background_executor().timer(delay).fuse();
                let update=signal.next().fuse();
                futures::pin_mut!(timer,update);
                futures::select_biased! {
                    signal=update=>if signal.is_none(){break;},
                    _=timer=>{},
                }
                let outcome=this.update(cx, |view,cx| {
                    let live=view.live.as_mut()?;
                    let st=live.engine.snapshot();
                    if matches!(st.phase,AdaptivePhase::Failed|AdaptivePhase::Closed) {
                        view.failed=Some(st.error.unwrap_or_else(||"The adaptive stream closed.".into()));
                        view.live.take();
                        diag::count("video.open_failed",1);
                        cx.notify();
                        return None;
                    }
                    let playing=matches!(st.phase,AdaptivePhase::Playing|AdaptivePhase::Buffering);
                    let ended=matches!(st.phase,AdaptivePhase::Ended);
                    let duration=st.duration.unwrap_or(0.0);
                    let position=if duration>0.0 {st.position.clamp(0.0,duration)} else {0.0};
                    let changed=live.live!=st.is_live || live.bitrate!=st.playback_bitrate
                        || view.state.playing!=playing || view.state.ended!=ended
                        || (view.state.position-position).abs()>0.04 || (!playing && view.state.position!=position)
                        || view.state.duration!=duration;
                    if view.diag.active && live.live!=st.is_live && st.is_live{diag::label("video.hls_mode","Live");}
                    if view.diag.active && let Some(bitrate)=st.playback_bitrate {diag::gauge("video.hls_bitrate",u64::from(bitrate));}
                    live.live=st.is_live;
                    live.bitrate=st.playback_bitrate;
                    let _=seek_hold_target(&view.seek_hold,position,duration,Instant::now());
                    view.state=PlayerState {playing,position,duration,ended};
                    let mut frame_changed=false;
                    if !view.embedded_picture_hidden && let Some(frame)=live.engine.frame().filter(|f|Some(f.serial)!=live.serial) {
                        live.serial=Some(frame.serial);
                        let mut pixels=frame.rgba.to_vec();
                        for pixel in pixels.chunks_exact_mut(4) {pixel.swap(0,2);}
                        if let Some(image)=bgra_image(frame.width,frame.height,pixels) {
                            view.dims=(frame.width as f32,frame.height as f32);
                            if let Some(old)=view.previous.take(){cx.drop_image(old,None);}
                            view.previous=view.image.replace(image);
                            frame_changed=true;
                            if view.diag.active {view.diag.new_frame=true;diag::count("video.images_ready",1);}
                        }
                    }
                    if changed || frame_changed {cx.notify();}
                    Some(if view.transition_pending(){Duration::from_millis(16)}
                        else if playing && !view.embedded_picture_hidden {Duration::from_millis(34)}
                        else{Duration::from_millis(150)})
                });
                match outcome {Ok(Some(next))=>delay=next,_=>break,}
            }
        }));
    }

    /// Starts what `kind` says: the rf-player route, Media Foundation, the audio card, or waits
    /// for rustdecoder's window (opened by the first `render`, which knows where it goes).
    fn start_kind(&mut self, kind: Kind, cx: &mut Context<Self>) {
        self.diag.sync(self.embedded);
        match kind {
            Kind::Adaptive(url,dash)=>self.start_adaptive(url,dash,cx),
            Kind::Video(media) | Kind::Audio(media) => {
                self.video = media.info().has_video();
                if let Some(i) = media.info().video.as_ref() {
                    let par = if i.par.1 > 0 { i.par.0 as f32 / i.par.1 as f32 } else { 1.0 };
                    self.dims = ((i.width as f32 * par).max(1.0), (i.height as f32).max(1.0));
                    self.diag.metadata = Some(VideoDiagMetadata {
                        codec: diag::normalized_codec(&i.codec),
                        width: i.width,
                        height: i.height,
                        fps: i.frame_rate.as_f64(),
                    });
                }
                self.diag.route = if self.video { "FilmCraft integrated video" } else { "Integrated audio" };
                if self.diag.active {
                    self.diag.publish();
                    if self.video { self.diag.first_frame = Some(self.opened_at); }
                }
                let try_native = self.video && self.embedded && !self.high_resources && matches!(self.video_scale,VideoScale::Fit)
                    && std::env::var("HYPERMEDIA_TEST_LOCAL_P010").as_deref()!=Ok("0")
                    && rf_player::LocalP010::eligible(&media)
                    && self.path.is_absolute() && !self.path.to_string_lossy().starts_with(r"\\") && self.path.extension().and_then(|e|e.to_str()).is_some_and(|e|e.eq_ignore_ascii_case("mp4") || e.eq_ignore_ascii_case("mkv") && std::env::var("HYPERMEDIA_TEST_LOCAL_NV12_MKV_AVC").as_deref()==Ok("1"))
                    && media.info().video.as_ref().is_some_and(|v|
                        (matches!(diag::normalized_codec(&v.codec),"HEVC")
                            && ((v.width,v.height)==(3840,2160) || ((v.width,v.height)==(1920,1080)
                                && std::env::var("HYPERMEDIA_TEST_LOCAL_P010_FHD").as_deref()!=Ok("0")) || ((v.width,v.height)==(2560,1440) && std::env::var("HYPERMEDIA_TEST_LOCAL_P010_QHD").as_deref()==Ok("1")) || ((v.width,v.height)==(1280,720)&&std::env::var("HYPERMEDIA_TEST_LOCAL_P010_HD").as_deref()!=Ok("0"))))
                        || (matches!(diag::normalized_codec(&v.codec),"H.264"|"H264")
                            && ((v.width,v.height)==(1920,1080)||((v.width,v.height)==(1280,720)&&std::env::var_os("HYPERMEDIA_TEST_LOCAL_NV12_HD").as_deref()==Some(std::ffi::OsStr::new("1"))))
                            && std::env::var("HYPERMEDIA_TEST_LOCAL_NV12_H264").as_deref()==Ok("1"))
                        || (matches!(diag::normalized_codec(&v.codec),"AV1")
                            && ((v.width,v.height)==(1920,1080)||((v.width,v.height)==(1280,720)&&std::env::var_os("HYPERMEDIA_TEST_LOCAL_NV12_HD").as_deref()==Some(std::ffi::OsStr::new("1"))))
                            && std::env::var("HYPERMEDIA_TEST_LOCAL_NV12_AV1").as_deref()==Ok("1"))
                        || (matches!(diag::normalized_codec(&v.codec),"VP9")
                            && ((v.width,v.height)==(1920,1080)||((v.width,v.height)==(1280,720)&&std::env::var_os("HYPERMEDIA_TEST_LOCAL_NV12_HD").as_deref()==Some(std::ffi::OsStr::new("1"))))
                            && std::env::var("HYPERMEDIA_TEST_LOCAL_NV12_VP9").as_deref()==Ok("1")));
                let (volume, looping) = (self.volume, self.looping);
                let mut p=if try_native{
                    let viewport=Arc::new(AtomicU64::new(0));
                    self.native_viewport=Some(viewport.clone());
                    self.native_capture_source=Some(media.clone());
                    let indexed_media=media.clone();
                    Player::new_lazy_audio_with_surfaces(media,sink,Box::new(move||{
                        if std::env::var("HYPERMEDIA_TEST_SINGLE_D3D_DEVICE").as_deref()!=Ok("0"){rf_player::configure_test_device(gpui_kit::test_video_device());}
                        match rf_player::LocalP010::from_media(&indexed_media,viewport){
                            Ok(producer)=>Some(Box::new(producer) as Box<dyn rf_player::VideoSurfaceSource>),
                            Err(e)=>{log::debug!("4K native presentation unavailable: {e}");None}
                        }
                    }))
                }else{
                    if self.video{self.probe_first_frame(media.clone(),cx);}
                    Player::new_lazy_audio_resource_mode(media,self.high_resources && self.path.is_file(),if self.video {sink} else {audio_only_sink})
                };
                p.set_volume(volume);
                p.set_mute(self.muted);
                p.set_loop(looping);
                p.play();
                self.player = Some(p);
                self.tick(cx);
            }
            Kind::Mf(fallback) => {
                self.video = true;
                if let Some(i) = fallback.as_ref().and_then(|media| media.info().video.as_ref()) {
                    self.diag.metadata = Some(VideoDiagMetadata {
                        codec: diag::normalized_codec(&i.codec), width: i.width, height: i.height, fps: i.frame_rate.as_f64(),
                    });
                }
                self.mf_fallback = fallback;
                self.start_mf(cx);
            }
            Kind::Rd(fallback, probe) => {
                self.rd_mode = true;
                self.video = true;
                self.controls = true;
                self.dims = (probe.width.max(1) as f32, probe.height.max(1) as f32);
                self.diag.route = "rustdecoder D3D11 output (experimental separate window)";
                self.diag.metadata = Some(VideoDiagMetadata {
                    codec: diag::normalized_codec(probe.codec), width: probe.width, height: probe.height, fps: 0.0,
                });
                if self.diag.active { self.diag.publish(); }
                self.rd_fallback = Some(*fallback);
            }
            Kind::Failed(e) => {
                if self.diag.active { diag::count("video.open_failed", 1); }
                self.failed = Some(e);
            },
        }
    }

    /// Opens rustdecoder's popup over `rect` on a background thread.
    fn rd_open(&mut self, owner: isize, rect: [i32; 4], cx: &mut Context<Self>) {
        self.rd_opening = true;
        let path = self.path.clone();
        let s = rd_video::Settings { volume: self.volume, muted: self.muted, looping: self.looping };
        let job = cx.background_spawn(async move { rd_video::RdVideo::open(&path, owner, rect, &s) });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let r = job.await;
            // the viewer may be gone by now: the window then goes down with `r`
            let _ = this.update(cx, |v, cx| v.rd_opened(r, cx));
        }));
    }

    fn rd_opened(&mut self, r: Result<rd_video::RdVideo, String>, cx: &mut Context<Self>) {
        self.rd_opening = false;
        match r {
            Ok(rd) => {
                log::info!("look: rustdecoder opened {}", self.path.display());
                if let Some(rect) = self.rd_rect {
                    rd.reposition(rect);
                }
                if self.embedded {
                    rd.set_volume(self.volume);
                    rd.set_muted(self.muted);
                }
                rd.set_visible(!self.embedded_picture_hidden);
                self.rd = Some(rd);
                self.diag.sync(self.embedded);
                if self.diag.active {
                    // The renderer hasn't been polled yet; preserve initial counters if filming at open.
                    self.diag.native_totals = Some([0; 4]);
                    self.diag.native_first_picture = Some(self.opened_at);
                    diag::label("video.native_presentation", "Direct3D11 native swap chain");
                }
                self.poll_rd(cx);
            }
            Err(e) => {
                log::info!("look: rustdecoder cannot play {}: {e}; falling back", self.path.display());
                if self.diag.active { diag::label("video.fallback_reason", "rustdecoder failed to open"); }
                self.rd_mode = false;
                self.rd_rect = None;
                if let Some(kind) = self.rd_fallback.take() {
                    self.opened_at = Instant::now();
                    self.start_kind(kind, cx);
                }
            }
        }
        cx.notify();
    }

    /// Takes the window's state and events (clicks, the wheel) into the controls.
    fn poll_rd(&mut self, cx: &mut Context<Self>) {
        let (notify,mut signal)=futures::channel::mpsc::channel(0);
        self.frame_wake=Some(notify);
        self._tasks.push(cx.spawn(async move |this, cx| {
            use futures::{FutureExt,StreamExt};
            let mut wait=Duration::from_millis(80);
            loop {
            let timer=cx.background_executor().timer(wait).fuse();
            let update=signal.next().fuse();
            futures::pin_mut!(timer,update);
            futures::select_biased! {
                signal=update=>if signal.is_none(){break;},
                _=timer=>{},
            }
            let alive = this.update(cx, |v, cx| {
                let Some(rd) = v.rd.as_ref() else { return false };
                let st = rd.state();
                let events = rd.take_events();
                v.diag.sync(v.embedded);
                if v.diag.active {
                    if v.diag.native_totals.is_none() {
                        diag::label("video.native_presentation", "Direct3D11 native swap chain");
                    }
                    let first_error = st.error.is_some() && v.rd_state.as_ref().is_none_or(|old| old.error.is_none());
                    v.diag.native_poll(&st, first_error);
                }
                let coarse = |s: &rustdecoder::window::WindowState| ((s.position * 10.0) as i64, s.playing, s.ended, (s.duration * 10.0) as i64);
                if v.rd_state.as_ref().is_none_or(|o| coarse(o) != coarse(&st) || (!st.playing && o.position != st.position)) {
                    cx.notify();
                }
                // the size on show (pixel aspect ratio and rotation applied) replaces what the
                // container index said, so the popup's rectangle has the picture's shape
                if st.video_size.0 > 0 && st.video_size.1 > 0 {
                    let shown = (st.video_size.0 as f32, st.video_size.1 as f32);
                    if shown != v.dims {
                        v.dims = shown;
                        cx.notify();
                    }
                }
                let _=seek_hold_target(&v.seek_hold,st.position,st.duration,Instant::now());
                v.rd_state = Some(st);
                for e in events {
                    match e {
                        // the popup swallows the pointer, so what the viewer's own root does for the
                        // other routes (click plays, double click is fullscreen, the wheel is the
                        // volume, moving shows the controls) is done here from the popup's events
                        rustdecoder::window::WindowEvent::Click | rustdecoder::window::WindowEvent::DoubleClick
                            if v.embedded && v.area.get().is_some_and(|area| f32::from(area.size.height) <= 100.) => {
                            v.open_embedded_picture.set(true);
                            cx.notify();
                        }
                        rustdecoder::window::WindowEvent::Click => v.toggle_play(cx),
                        // the second half of a double click: its first click's toggle is taken back
                        rustdecoder::window::WindowEvent::DoubleClick => {
                            v.toggle_play(cx);
                            v.want_fullscreen = true;
                            cx.notify();
                        }
                        rustdecoder::window::WindowEvent::Wheel(d) => {
                            v.set_volume(v.volume + 0.04 * d as f32 / 120.0, cx);
                            v.show_controls(cx);
                        }
                        rustdecoder::window::WindowEvent::MouseMove => v.show_controls(cx),
                        rustdecoder::window::WindowEvent::Leave => v.arm_hide(cx),
                        rustdecoder::window::WindowEvent::Closed => {}
                    }
                }
                wait=if v.transition_pending(){Duration::from_millis(16)}else{Duration::from_millis(80)};
                true
            });
            if !alive.unwrap_or(false) {
                break;
            }
            }
        }));
    }

    /// FilmCraft bazı biçimleri (ör. 4:2:2 HEVC) açar ama karesini çözemez: ilk kare arka planda
    /// denenir, olmazsa Media Foundation'a (o da yoksa açıklamaya) geçilir.
    fn probe_first_frame(&mut self, media: rf_player::Media, cx: &mut Context<Self>) {
        let probe = cx.background_spawn(async move { media.frame_at(0.0).err().map(|e| format!("{e:#}")) });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let Some(err) = probe.await else { return };
            let _ = this.update(cx, |v, cx| {
                v.player = None;
                if !v.mf_attempted && rf_win::preview_host::is_playable(&v.path) {
                    log::info!("look: rf-player cannot decode {}, Media Foundation: {err}", v.path.display());
                    if v.diag.active { diag::label("video.fallback_reason", "Integrated first frame failed - trying Windows playback"); }
                    v.opened_at = Instant::now();
                    v.start_mf(cx);
                } else {
                    v.failed = Some(err);
                }
                cx.notify();
            });
        }));
    }

    fn load_audio_info(&mut self, cx: &mut Context<Self>) {
        let p = self.path.clone();
        let work = cx.background_spawn(async move {
            let meta = rf_win::props::media_props(&p);
            let lyrics = crate::look::lyrics::sidecar(&p).unwrap_or_default();
            (meta, lyrics)
        });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let (meta, lyrics) = work.await;
            if std::env::var_os("RUSTYFILES_LOOK_TRACE").is_some() {
                eprintln!("look: ses bilgisi {meta:?}, {} söz satırı", lyrics.len());
            }
            let _ = this.update(cx, |v, cx| {
                v.meta = meta;
                v.lyrics = lyrics;
                cx.notify();
            });
        }));
        // the cover: the file's own picture only (a song without one gets the view's own art, never its type's icon); and the
        // waveform the timeline is drawn as
        let p = self.path.clone();
        let embedded = self.embedded;
        let art = cx.background_spawn(async move {
            let cover = super::music_art::embedded(&p, 400).or_else(|| rf_win::thumbs::picture_only(&p, 400));
            let wave = if embedded { None } else { waveform(&p, WAVE_BARS) };
            let backdrop = if embedded { cover.as_ref().and_then(|cover| {
                // Blur once when the cover arrives. A cropped square texture keeps the drift
                // and cover proportions faithful without rendering a full-window live blur.
                let pixels = ::image::ImageBuffer::<::image::Rgba<u8>, &[u8]>::from_raw(cover.width,cover.height,cover.data.as_slice())?;
                let edge = cover.width.min(cover.height);
                let square = ::image::imageops::crop_imm(&pixels, (cover.width - edge) / 2, (cover.height - edge) / 2, edge, edge);
                let tiny = ::image::imageops::resize(&*square, 192, 192, ::image::imageops::FilterType::Triangle);
                let data = ::image::imageops::blur(&tiny, 12.5).into_raw();
                bgra_image(192, 192, data)
            }) } else { None };
            (cover, wave, backdrop)
        });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let (cover, wave, backdrop) = art.await;
            let _ = this.update(cx, |v, cx| {
                if let Some(c) = cover.and_then(|cover| bgra_image(cover.width, cover.height, cover.data)) {
                    v.cover = Some(c);
                }
                v.music_backdrop = backdrop;
                v.music_art_ready = true;
                if let Some(w) = wave {
                    v.wave = Arc::new(w);
                }
                cx.notify();
            });
        }));
    }

    /// Oynatma döngüsü: yeni kare varsa arka planda çevrilir; durum güncellenir.
    fn tick(&mut self, cx: &mut Context<Self>) {
        let (notify, mut signal) = futures::channel::mpsc::channel(0);
        self.frame_wake = Some(notify);
        self._tasks.push(cx.spawn(async move |this, cx| {
            use futures::{FutureExt, StreamExt};
            // A stationary preview does not need to wake at animation speed. Poll quickly
            // only while playing or until the first frame of a new preview has arrived.
            const STILL_POLL: Duration = Duration::from_millis(100);
            let mut wait = TICK;
            loop {
                let meter = diag::timer().map(|at| (at, wait));
                let timer = cx.background_executor().timer(wait).fuse();
                let update = signal.next().fuse();
                futures::pin_mut!(timer, update);
                let wake = futures::select_biased! {
                    signal = update => if signal.is_some() { None } else { break },
                    _ = timer => meter,
                };
                let job = this.update(cx, |v, cx| {
                    v.diag.sync(v.embedded);
                    let p = v.player.as_ref()?;
                    let st = p.state();
                    // No UI wait for a video texture. Permanent device/import errors,
                    // or repeat no-draw while a paused image is visible, route to CPU.
                    if let Some(pic)=v.native_picture.as_ref(){
                        let status=pic.outcome.load(AtomicOrdering::Acquire);
                        if status==1 {v.last_native_draw=Some(Instant::now());}
                        let overdue=st.playing && v.last_native_draw.is_some_and(|at|at.elapsed()>=Duration::from_millis(350))
                            && v.render_owner!=0 && unsafe {
                                !windows::Win32::UI::WindowsAndMessaging::IsIconic(
                                    windows::Win32::Foundation::HWND(v.render_owner as *mut _),
                                ).as_bool()
                            };
                        if status==2 || overdue {
                            if p.reject_surface(&pic.selected){
                                diag::count("video.gpu_surface_fallback",1);
                                diag::label("video.gpu_surface_fallback_reason",
                                    if status==2{"renderer rejected texture"}else{"renderer did not draw in time"});
                            }
                            v.native_picture=None;
                            v.pending_native_size=None;
                            v.last_native_draw=None;
                            v.shown_pts=f64::NAN;
                            cx.notify();
                        }
                    }
                    // Do not use window focus as a visibility proxy: a video on another monitor
                    // should keep rendering while a different window is active.
                    let minimized = v.render_owner != 0 && unsafe {
                        // SAFETY: IsIconic only queries the Win32 handle on this UI thread.
                        windows::Win32::UI::WindowsAndMessaging::IsIconic(
                            windows::Win32::Foundation::HWND(v.render_owner as *mut _),
                        ).as_bool()
                    };
                    let active_video = !minimized && st.playing && v.video;
                    v.diag.poll(&st, active_video, wake);
                    if v.diag.active && active_video && v.render_owner != 0 {
                        // SAFETY: no pointer dereference; no identifiers or window titles are exported.
                        let foreground = unsafe {
                            windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow().0 as isize
                        } == v.render_owner;
                        diag::count(if foreground { "video.playing_polls_foreground" }
                            else { "video.playing_polls_background" }, 1);
                    }
                    if v.frame_seek.is_some_and(|(at, _)| at.elapsed() >= PAUSED_SEEK_BOOST) {
                        v.frame_seek = None;
                    }
                    wait = if minimized {
                        Duration::from_millis(150)
                    } else if st.playing && v.video || v.frame_seek.is_some()
                        || (v.video && v.target.0 != 0 && v.image.is_none()
                            && v.opened_at.elapsed() < Duration::from_secs(2))
                    {
                        TICK
                    } else if st.playing {
                        // The visible audio timeline only changes in 100ms steps.
                        Duration::from_millis(50)
                    } else {
                        STILL_POLL
                    };
                    let coarse = |s: &PlayerState| ((s.position * 10.0) as i64, s.playing, s.ended, (s.duration * 10.0) as i64);
                    // Always repaint the exact final paused/seek position, even
                    // when it is in the same 100ms display bucket as the last sample.
                    if coarse(&st) != coarse(&v.state) || (!st.playing && st.position != v.state.position) {
                        cx.notify();
                    }
                    v.state = st;
                    if minimized || !v.video || v.converting || v.target.0 == 0 {
                        if active_video && v.diag.active {
                            diag::count(if v.target.0 == 0 { "video.active_polls_no_target" }
                                else { "video.active_polls_conversion_busy" }, 1);
                        }
                        return Some(None);
                    }
                    let Some(presentation) = p.current_presentation() else {
                        if active_video && v.diag.active { diag::count("video.active_polls_no_picture", 1); }
                        return Some(None);
                    };
                    let f=match &presentation.frame{
                        PresentationFrame::Cpu(f)=>{
                            if v.native_picture.take().is_some(){v.shown_pts=f64::NAN;v.last_native_draw=None;}
                            v.pending_native_size=None;
                            f.clone()
                        }
                        PresentationFrame::Surface(surface)=>{
                            if presentation.generation!=p.presentation_generation(){return Some(None);}
                            if !v.embedded || !matches!(v.video_scale,VideoScale::Fit) {
                                if p.reject_surface(&presentation){
                                    diag::count("video.gpu_surface_fallback",1);
                                    diag::label("video.gpu_surface_fallback_reason","unsupported video fit");
                                }
                                v.native_picture=None;
                                v.pending_native_size=None;
                                v.shown_pts=f64::NAN;
                                cx.notify();
                                return Some(None);
                            }
                            if (surface.width,surface.height)!=v.target {
                                // Early layout can settle (e.g. after the interactive controls
                                // finish measuring). Do not stretch a previous-size surface or
                                // permanently disable the GPU on the first in-flight frame.
                                diag::count("video.gpu_surface_stale_size",1);
                                diag::gauge("video.native_received_width",u64::from(surface.width));
                                diag::gauge("video.native_requested_width",u64::from(v.target.0));
                                // A paused producer does not fill a new viewport by
                                // itself: request the exact same source PTS without
                                // restarting audio or giving up the native decoder.
                                if !v.state.playing && p.refresh_paused_surface(&presentation) {
                                    diag::count("video.native_paused_viewport_refresh",1);
                                    v.pending_native_size=None;
                                    return Some(None);
                                }                                let since=*v.pending_native_size.get_or_insert_with(Instant::now);
                                if since.elapsed()>=Duration::from_millis(240){
                                    if p.reject_surface(&presentation){
                                        diag::count("video.gpu_surface_fallback",1);
                                        diag::label("video.gpu_surface_fallback_reason","video tile size did not settle");
                                    }
                                    v.native_picture=None;
                                    v.pending_native_size=None;
                                    v.shown_pts=f64::NAN;
                                    cx.notify();
                                }
                                return Some(None);
                            }
                            v.pending_native_size=None;
                            let same=v.native_picture.as_ref().is_some_and(|old|
                                old.selected.generation==presentation.generation &&
                                matches!(&old.selected.frame,PresentationFrame::Surface(prior)
                                    if prior.ready_key==surface.ready_key && prior.pts==surface.pts &&
                                       prior.resource.same(&surface.resource)));
                            if same && !active_video && !minimized
                                && v.native_picture.as_ref().is_some_and(|pic| pic.outcome.load(AtomicOrdering::Acquire)==0
                                    && pic.since.elapsed()>=Duration::from_millis(180))
                            {
                                if p.reject_surface(&presentation){
                                    diag::count("video.gpu_surface_fallback",1);
                                    diag::label("video.gpu_surface_fallback_reason","paused texture did not draw");
                                }
                                v.native_picture=None;
                                v.shown_pts=f64::NAN;
                                cx.notify();
                                return Some(None);
                            }
                            if !same{
                                let pts=surface.pts.seconds();
                                v.shown_pts=pts;
                                v.shown_target=v.target;
                                if v.frame_seek.is_some_and(|(_,target)|(target-pts).abs()<=0.15){
                                    v.frame_seek=None;
                                }
                                if let Some((at,target))=v.diag.seek
                                    && (target-pts).abs()<=0.5 {
                                    v.diag.seek=None;
                                    v.diag.ready_seek=Some(at);
                                }
                                v.last_native_draw.get_or_insert_with(Instant::now);
                                let outcome=Arc::new(AtomicU8::new(0));
                                let replace=v.state.playing && v.embedded && v.surface_only_allowed &&
                                    v.frame_seek.is_none() && surface_only_enabled();
                                let replaced=replace && v.native_picture.as_ref()
                                    .zip(v.surface_only_window).is_some_and(|(old,win)| {
                                        let tex=gpui_kit::WinGpuSurface{resource:match &surface.resource {rf_player::VideoSurfaceResource::Shared(h)=>gpui_kit::WinGpuSurfaceResource::Shared(h.clone()),rf_player::VideoSurfaceResource::Local(t)=>gpui_kit::WinGpuSurfaceResource::Local(t.clone())},width:surface.width,
                                            height:surface.height,adapter:surface.adapter,ready_key:surface.ready_key,
                                            outcome:Some(outcome.clone()),native_planes:surface.native_planes.map(|p|gpui_kit::WinGpuPlanes{source_width:p.source_width,source_height:p.source_height,bits:p.bits,packed:p.packed,visible_width:p.visible_width,visible_height:p.visible_height,levels:p.levels,coeffs:p.coeffs})};
                                        win.update(cx, |_,window,_| (window.is_fullscreen()||surface_only_windowed_enabled()) &&
                                            window.replace_win_gpu_surface(&old.outcome,tex)).unwrap_or(false)
                                    });
                                let direct_presented=replaced && outcome.load(AtomicOrdering::Acquire)==1;
                                v.native_picture=Some(SurfacePicture{selected:presentation,
                                    outcome,since:Instant::now()});
                                v.diag.new_frame=true;
                                if replaced {
                                    v.record_native_submit();
                                    diag::count("video.surface_only_replacements",1);
                                } else {
                                    cx.notify();
                                }
                                // GPUI's invalidator already requests a presentation. In the
                                // experiment, keep explicit paint for paused/seek/first/fallback
                                // pictures and let ordinary continuous playback follow demand.
                                static DEMAND_ONLY:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
                                let demand_only=*DEMAND_ONLY.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_NATIVE_DEMAND_ONLY").as_deref()==Some(std::ffi::OsStr::new("1")));
                                let ordinary=active_video && v.frame_seek.is_none() &&
                                    v.diag.ready_seek.is_none() && v.last_native_draw.is_some_and(|at|at.elapsed()<Duration::from_millis(100));
                                if v.render_owner!=0 && !direct_presented && (!demand_only || !ordinary) {
                                    unsafe {let _=windows::Win32::Graphics::Gdi::InvalidateRect(
                                        Some(windows::Win32::Foundation::HWND(v.render_owner as *mut _)),None,false);}
                                }else if demand_only && ordinary{
                                    diag::count("video.native_demand_only_frames",1);
                                }
                            }
                            return Some(None);
                        }
                    };
                    if f.presentation_time() == v.shown_pts && (!v.embedded || v.target == v.shown_target) {
                        if active_video && v.diag.active { diag::count("video.active_polls_same_picture", 1); }
                        return Some(None);
                    }
                    v.converting = true;
                    let meter = v.diag.active.then(|| (Instant::now(), v.diag.seek));
                    let bits = if meter.is_some() {
                        match &f.planes {
                            rf_player::Planes::Yuv16 { bits, .. } => *bits as u64,
                            rf_player::Planes::Yuv8 { .. } | rf_player::Planes::Rgba8(_) => 8,
                            rf_player::Planes::RgbaF32(_) => 0, // Internal expanded samples; source depth unavailable.
                        }
                    } else { 0 };
                    if meter.is_some() {
                        diag::count("video.selected_for_conversion", 1);
                        if active_video && f.pts.is_finite() {
                            if let Some(previous) = v.diag.last_selected_pts.replace(f.pts) {
                                let step = f.pts - previous;
                                if step > 0.0 && step < 2.0 {
                                    video_duration("video.selected_picture_pts_step", Duration::from_secs_f64(step));
                                }
                            }
                        }
                        let transfer = diag::transfer_name(&f);
                        if v.diag.last_format != Some((f.width, f.height, bits, transfer)) {
                            v.diag.last_format = Some((f.width, f.height, bits, transfer));
                            diag::gauge("video.decoded_width", f.width.into());
                            diag::gauge("video.decoded_height", f.height.into());
                            if bits > 0 { diag::gauge("video.decoded_bit_depth", bits); }
                            diag::label("video.decoded_transfer", transfer);
                        }
                    }
                    // Keep the last image alive while the worker compares it, without
                    // copying pixels. Preserve size and seek generation checks.
                    // Keep exact reuse for both HD and 4K: the matched 4K follow-up
                    // found that disabling it increased CPU and could slow seeking.
                    let prior = if v.target == v.shown_target && reuse_video_images() {
                        v.image.clone()
                    } else { None };
                    Some(Some((f, v.target, meter, v.frame_epoch, prior, v.frame_seek.is_some())))
                });
                let Ok(Some(job)) = job else { break };
                let Some((frame, (w, h), meter, epoch, prior, explicit_seek)) = job else { continue };
                let pts = frame.presentation_time();
                let (data, bytes, identical, finished) = cx.background_spawn(async move {
                    let start = meter.map(|(selected, _)| {
                        diag::since("video.bgra_worker_start_delay", selected);
                        Instant::now()
                    });
                    let data = rf_player::to_bgra(&frame, w, h);
                    let finished = start.map(|start| {
                        let done = Instant::now();
                        video_duration("video.bgra_scale_convert", done.saturating_duration_since(start));
                        done
                    });
                    let bytes = data.len() as u64;
                    let identical = prior.as_ref().and_then(|old| old.as_bytes(0))
                        .is_some_and(|old| same_video_pixels(&data, old));
                    (if identical { None } else { Some(data) }, bytes, identical, finished)
                }).await;
                if let Some(at) = finished { diag::since("video.bgra_completion_to_ui", at); }
                if let Some((started, _)) = meter { diag::since("video.bgra_worker_wall", started); }
                let img = data.and_then(|data| bgra_image(w, h, data));
                if this
                    .update(cx, |v, cx| {
                        v.converting = false;
                        // A conversion already in flight when a new seek arrives must not
                        // briefly replace the new target with a stale picture.
                        if v.frame_epoch != epoch {
                            if v.diag.active { diag::count("video.conversion_superseded_on_seek", 1); }
                            return;
                        }
                        if (identical || img.is_some()) && v.frame_seek.is_some_and(|(_, at)| (at - pts).abs() <= 0.15) {
                            v.frame_seek = None;
                        }
                        v.shown_pts = pts;
                        v.shown_target = (w, h);
                        if identical {
                            if v.diag.active { diag::count("video.identical_image_reuses", 1); }
                        } else {
                            if let Some(old) = v.previous.take() {
                                cx.drop_image(old, None);
                            }
                            v.previous = std::mem::replace(&mut v.image, img);
                        }
                        if let Some((conversion_started, seek)) = meter.filter(|_| v.diag.active && diag::enabled()) {
                            if v.image.is_some() {
                                if v.diag.new_frame { diag::count("video.image_replaced_before_renderer", 1); }
                                v.diag.new_frame = true;
                                v.diag.image_ready_at = Some(Instant::now());
                                diag::count("video.images_ready", 1);
                                diag::count("video.bgra_bytes_produced", bytes);
                                diag::gauge("video.bgra_frame_bytes", bytes);
                                diag::gauge("video.output_width", w.into());
                                diag::gauge("video.output_height", h.into());
                                diag::since("video.frame_select_to_image_ready", conversion_started);
                                if let Some((at, target)) = seek
                                    && v.diag.seek.is_some_and(|(latest, _)| latest == at)
                                    && (target - pts).abs() <= 0.5
                                {
                                    v.diag.seek = None;
                                    v.diag.ready_seek = Some(at);
                                }
                            } else {
                                diag::count("video.image_creation_failed", 1);
                            }
                        }
                        if !v.first_frame_logged {
                            v.first_frame_logged = true;
                            crate::look::trace::mark("ilk video karesi");
                        }
                        // GPUI still updates the clock and overlays. Only new pixels
                        // or an explicit seek need the additional Win32 paint request.
                        let force_paint = !identical || v.diag.ready_seek.is_some()
                            || !v.state.playing || explicit_seek;
                        cx.notify();
                        if v.image.is_some() && force_paint {
                            request_video_window_paint(v.render_owner, v.diag.active);
                        } else if identical && !force_paint && v.diag.active {
                            diag::count("video.redundant_native_paint_requests_skipped", 1);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    /// The Media Foundation route: Windows draws the video in a window of its own over ours.
    /// Clicks on the picture land there, so that window tells us what they did.
    fn start_mf(&mut self, cx: &mut Context<Self>) {
        self.diag.route = "Windows Media Foundation window (internal frame stages not instrumented)";
        if self.diag.active { self.diag.publish(); }
        self.mf = true;
        self.mf_attempted = true;
        self.controls = true;
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        rf_win::preview_host::set_media_events(move |e| {
            let _ = tx.unbounded_send(e);
        });
        self._tasks.push(cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            use rf_win::preview_host::MediaEvent;
            while let Some(e) = rx.next().await {
                let alive = this.update(cx, |v, cx| {
                    match e {
                        // the button follows at once (the state is otherwise polled)
                        MediaEvent::Playing(_) => {
                            // This is an asynchronous *request*, not a stopped
                            // clock. Let the real MF snapshot acknowledge it.
                            v.kick_transport();
                        }
                        MediaEvent::DoubleClick => v.want_fullscreen = true,
                        MediaEvent::OpenEmbeddedPicture => v.open_embedded_picture.set(true),
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
        self.poll_mf(cx);
    }

    fn poll_mf(&mut self, cx: &mut Context<Self>) {
        let (notify,mut signal)=futures::channel::mpsc::channel(0);
        self.frame_wake=Some(notify);
        self._tasks.push(cx.spawn(async move |this, cx| {
            use futures::{FutureExt,StreamExt};
            let mut wait=Duration::from_millis(250);
            loop {
            let timer=cx.background_executor().timer(wait).fuse();
            let update=signal.next().fuse();
            futures::pin_mut!(timer,update);
            futures::select_biased! {
                signal=update=>if signal.is_none(){break;},
                _=timer=>{},
            }
            let (tx, rx) = futures::channel::oneshot::channel();
            rf_win::sta::run_preview(move |_| {
                let _ = tx.send(rf_win::preview_host::media_transport_state());
            });
            let st = rx.await.ok().flatten();
            let gone = this.update(cx, |v, cx| {
                wait=if v.transition_pending(){Duration::from_millis(16)}else{Duration::from_millis(250)};
                // A failed position read is not a seek to zero.
                let changed = st.is_some() && v.mf_state != st;
                if let Some(snapshot)=st{
                    let _=seek_hold_target(&v.seek_hold,snapshot.position,snapshot.duration,Instant::now());
                    v.mf_state=Some(snapshot);
                }
                if st.is_some_and(|s| s.duration > 0.0) {
                    v.mf_fallback = None;
                }
                // A registered decoder doesn't guarantee the Windows player can open this file.
                // Keep the indexed FilmCraft source and retry once instead of giving up.
                if v.failed.is_none() && v.opened_at.elapsed() > v.mf_wait && v.mf_state.is_none_or(|s| s.duration <= 0.0) {
                    v.mf = false;
                    v.mf_rect = None;
                    v.mf_state = None;
                    rf_win::preview_host::detach_for_hide();
                    rf_win::sta::run_preview(|_| rf_win::preview_host::hide());
                    if let Some(media) = v.mf_fallback.take() {
                        log::info!("look: Windows player did not open the file; retrying with FilmCraft");
                        if v.diag.active { diag::label("video.fallback_reason", "Windows player did not open - retrying FilmCraft"); }
                        v.opened_at = Instant::now();
                        v.start_kind(Kind::Video(media), cx);
                    } else {
                        v.failed = Some(t!("Bu biçim desteklenmiyor (ne FilmCraft ne de Windows çözebildi)").to_string());
                        v.video = false;
                    }
                    cx.notify();
                    return true;
                }
                if changed {
                    cx.notify();
                }
                v.failed.is_some()
            });
            if gone.unwrap_or(true) {
                break;
            }
            }
        }));
    }

    fn arm_hide(&mut self, cx: &mut Context<Self>) {
        self._hide = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HIDE_AFTER).await;
            let _ = this.update(cx, |v, cx| {
                // (hover is not reported while the timeline is dragged: the drag keeps them up)
                if !v.hovered_controls && v.scrub.is_none() && v.video && !v.mf {
                    v.controls = false;
                    cx.notify();
                }
            });
        }));
    }

    fn show_controls(&mut self, cx: &mut Context<Self>) {
        if !self.controls {
            self.controls = true;
            cx.notify();
        }
        self.arm_hide(cx);
    }

    fn kick_transport(&mut self) {
        self.transport_until = Some(Instant::now() + Duration::from_millis(500));
        if let Some(sender) = &mut self.frame_wake { let _ = sender.try_send(()); }
    }

    fn transition_pending(&self) -> bool {
        self.transport_until.is_some_and(|until| Instant::now() < until)
    }

    pub(crate) fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if let Some(live)=&self.live {
            use rf_player::adaptive::AdaptivePhase;
            if matches!(live.engine.snapshot().phase,AdaptivePhase::Playing|AdaptivePhase::Buffering){
                live.engine.pause();
            } else {
                live.engine.play();
            }
            self.kick_transport();
            cx.notify();
            return;
        }
        if self.rd_mode {
            if let Some(rd) = &self.rd {
                rd.toggle();
            }
            self.kick_transport();
            return;
        }
        if self.mf {
            // decided by the player's own thread from its real state (our copy is polled, up to
            // 250 ms old: a second press decided from it repeated the first command); the button
            // follows its event (see `start_mf`)
            rf_win::sta::run_preview(|_| {
                rf_win::preview_host::media_toggle();
            });
            return;
        }
        if let Some(p) = &mut self.player {
            if p.requested_playing() {
                p.pause();
            } else {
                p.play();
            }
            self.state = p.state();
        }
        self.kick_transport();
        cx.notify();
    }

    /// The timeline is pressed or dragged to `f` (0..1): the bar goes there at once, the player
    /// follows (at most every `SCRUB_EVERY`, and once more when the drag ends).
    fn scrub_to(&mut self, f: f64, cx: &mut Context<Self>) {
        let f = f.clamp(0.0, 1.0);
        if self.scrub.is_none() {
            self.scrub_sent = None;
            self.scrub_resume = false;
            // our own player would play a scrap of sound after every jump: it waits for the
            // drag to end (its picture follows a jump while paused too)
            if let Some(p) = self.player.as_mut().filter(|p| p.requested_playing()) {
                p.pause();
                self.scrub_resume = true;
            }
        }
        self.scrub = Some(f);
        if self.scrub_sent.is_none_or(|(_, at)| at.elapsed() >= SCRUB_EVERY) {
            self.scrub_sent = Some((f, Instant::now()));
            self.seek_fraction(f);
        }
        self.show_controls(cx);
        cx.notify();
    }

    /// The button is up: the player goes to where the drag ended and plays on if it was playing.
    fn end_scrub(&mut self, cx: &mut Context<Self>) {
        let Some(f) = self.scrub.take() else { return };
        if self.scrub_sent.take().is_none_or(|(sent, _)| sent != f) {
            self.seek_fraction(f);
        }
        if std::mem::take(&mut self.scrub_resume) {
            if let Some(p) = &mut self.player {
                p.play();
            }
        }
        self.kick_transport();
        self.arm_hide(cx);
        cx.notify();
    }

    pub(crate) fn resume_from(&mut self, f: f64, cx: &mut Context<Self>) {
        self.seek_fraction(f);
        if let Some(live)=&self.live {live.engine.play();}
        else if self.rd_mode {
            if let Some(rd) = &self.rd && !rd.state().playing { rd.toggle(); }
        } else if self.mf {
            rf_win::sta::run_preview(|_| rf_win::preview_host::media_resume());
        } else if let Some(p) = &mut self.player {
            p.play();
        }
        self.kick_transport();
        cx.notify();
    }

    pub(crate) fn take_embedded_picture_open(&self) -> bool {
        self.open_embedded_picture.replace(false)
    }

    pub(crate) fn can_scale(&self) -> bool { self.video && !self.mf && !self.rd_mode }

    pub(crate) fn set_video_scale(&mut self, scale: VideoScale, cx: &mut Context<Self>) {
        self.video_scale = scale;
        cx.notify();
    }

    pub(crate) fn video_area(&self) -> Option<Size<Pixels>> { self.area.get().map(|area| area.size) }

    pub(crate) fn video_pixel_size(&self) -> Option<(f32, f32)> {
        if !self.video || self.failed.is_some() { return None; }
        if self.mf {
            return self.mf_state.and_then(|state| state.video_size)
                .map(|(w, h)| (w as f32, h as f32));
        }
        (self.dims.0 > 0. && self.dims.1 > 0.).then_some(self.dims)
    }

    pub(crate) fn can_capture(&self) -> bool {
        self.can_scale() && if let Some(pic)=&self.native_picture {
            self.native_capture_source.is_some() && pic.outcome.load(AtomicOrdering::Acquire)==1
        }else{self.image.is_some()}
    }

    pub(crate) fn capture_frame(&self) -> Option<rf_player::FrameCapture> {
        if !self.can_capture() { return None; }
        if let Some(pic)=&self.native_picture {
            let PresentationFrame::Surface(surface)=&pic.selected.frame else{return None;};
            // Bind the captured picture when the command is invoked, not when a
            // save dialog later closes or when the export worker eventually runs.
            return Some(rf_player::FrameCapture::Indexed{
                source:self.native_capture_source.clone()?,pts:surface.pts,
            });
        }
        self.player.as_ref()?.current_frame().map(rf_player::FrameCapture::Materialized)
    }

    pub(crate) fn audio_tracks(&self) -> &[String] {
        self.player.as_ref().map_or(&[], Player::audio_tracks)
    }

    pub(crate) fn set_audio_track(&mut self, track: usize) -> bool {
        self.player.as_mut().is_some_and(|player| player.set_audio_track(track))
    }

    pub(crate) fn set_audio_delay(&mut self, millis: i32) -> bool {
        let Some(player) = self.player.as_mut() else { return false };
        if player.audio_tracks().is_empty() { return false; }
        player.set_audio_delay(millis);
        true
    }

    pub(crate) fn speed_limits(&self) -> Option<(f64, f64)> {
        if self.mf {
            self.mf_state?.rate_limits
                .filter(|(lo, hi)| hi > lo)
                .map(|(lo, hi)| (f64::from(lo), f64::from(hi)))
        } else {
            (self.player.is_some() && !self.rd_mode).then_some((0.5, 2.0))
        }
    }

    pub(crate) fn reported_speed(&self) -> Option<f64> {
        self.mf.then_some(self.mf_state).flatten().map(|s| f64::from(s.speed))
    }

    pub(crate) fn set_speed(&mut self, speed: f64) {
        if self.mf {
            let path = self.path.clone();
            rf_win::sta::run_preview(move |_| rf_win::preview_host::media_set_rate_for(&path, speed as f32));
        } else if let Some(p) = &mut self.player {
            p.set_speed(speed);
        }
    }

    pub(crate) fn can_step_video_frame(&self, forward: bool) -> bool {
        self.video && !self.mf && !self.rd_mode
            && self.player.as_ref().is_some_and(|player| player.can_step_frame(forward))
    }

    pub(crate) fn step_video_frame(&mut self, forward: bool) -> bool {
        if !self.video || self.mf || self.rd_mode { return false; }
        let Some(player) = &mut self.player else { return false; };
        let Some(position) = player.step_frame(forward) else { return false; };
        self.state = player.state();
        self.seek_hold.set(None);
        self.frame_epoch = self.frame_epoch.wrapping_add(1);
        self.frame_seek = Some((Instant::now(), position));
        if let Some(sender) = &mut self.frame_wake { let _ = sender.try_send(()); }
        true
    }

    pub(crate) fn seek_fraction(&mut self, f: f64) {
        if !f.is_finite() { return; }
        let f = f.clamp(0.0, 1.0);
        if let Some(live)=&self.live {
            if self.state.duration>0.0 && live.engine.seek(f*self.state.duration) {
                self.seek_hold.set(Some((f,Instant::now())));
                self.kick_transport();
            }
            return;
        }
        // FilmCraft commits the exact seek target synchronously under its
        // control lock. Only asynchronous external routes need a temporary hold.
        self.seek_hold.set((self.rd_mode || self.mf).then(||(f,Instant::now())));
        self.diag.sync(self.embedded);
        if self.diag.active && self.video {
            self.diag.reset_cadence();
            diag::count("video.seek_requests", 1);
            if let Some(p) = &self.player {
                if self.diag.seek.is_some() || self.diag.ready_seek.is_some() {
                    diag::count("video.seek_superseded_before_renderer", 1);
                }
                self.diag.ready_seek = None;
                self.diag.seek = Some((Instant::now(), f * p.state().duration));
            } else if self.rd_mode && let Some(state) = &self.rd_state {
                self.diag.seek = Some((Instant::now(), f * state.duration));
                self.diag.native_seek_after_shown = Some(state.shown);
            }
        }
        if self.rd_mode {
            if let Some(rd) = &self.rd {
                rd.seek_fraction(f);
            }
        } else if self.mf {
            rf_win::sta::run_preview(move |_| rf_win::preview_host::media_seek(f));
        } else if let Some(p) = &mut self.player {
            let state = p.state();
            let paused = !p.requested_playing();
            p.seek(f * state.duration);
            self.state = p.state();
            if self.video {
                self.frame_epoch = self.frame_epoch.wrapping_add(1);
                self.frame_seek = paused.then(|| (Instant::now(), f * state.duration));
            }
        }
        self.kick_transport();
    }

    fn set_volume(&mut self, v: f32, cx: &mut Context<Self>) {
        self.volume = v.clamp(0.0, 1.0);
        if let Some(live)=&self.live {live.engine.set_volume(f64::from(self.volume));}
        if let Some(p) = &mut self.player {
            p.set_volume(self.volume);
        }
        if let Some(rd) = &self.rd {
            rd.set_volume(self.volume);
        }
        if self.embedded {
            self.update_mf_audio();
        } else {
            crate::look::config::update(cx, |s| s.look_volume = self.volume);
        }
        cx.notify();
    }

    fn update_mf_audio(&self) {
        if self.mf {
            let (volume, muted) = (self.volume, self.muted);
            rf_win::sta::run_preview(move |_| rf_win::preview_host::media_set_audio(volume, muted));
        }
    }

    pub(crate) fn surface_only_allowed(&self) -> bool { self.surface_only_allowed }
    pub(crate) fn set_surface_only_allowed(&mut self, allowed: bool) {
        self.surface_only_allowed=allowed;
    }

    fn record_native_submit(&mut self) {
        if self.diag.active && std::mem::take(&mut self.diag.new_frame){
            diag::count("video.images_submitted_to_gpui",1);
            diag::count("video.native_surface_submitted_to_gpui",1);
            if self.state.playing{
                let now=Instant::now();
                if let Some(previous)=self.diag.last_playing_submit.replace(now){
                    video_duration("video.active_gpui_submit_spacing",now.saturating_duration_since(previous));
                }
            }else{self.diag.last_playing_submit=None;}
            if let Some(at)=self.diag.first_frame.take(){
                diag::since("video.viewer_start_to_first_gpui_submit",at);
            }
            if let Some(at)=self.diag.ready_seek.take(){
                diag::since("video.seek_to_matching_gpui_submit",at);
            }
        }
    }

    pub(crate) fn set_embedded_picture_hidden(&mut self, hidden: bool) {
        if !self.embedded || !self.video || self.embedded_picture_hidden == hidden { return; }
        self.embedded_picture_hidden = hidden;
        if let Some(rd) = &self.rd { rd.set_visible(!hidden); }
        if self.mf && self.mf_owner != 0 {
            let path = self.path.clone();
            let owner = self.mf_owner;
            rf_win::sta::run_preview(move |_| rf_win::preview_host::media_set_picture_visible(owner, &path, !hidden));
        }
    }

    pub(crate) fn set_embedded_audio(&mut self, volume: f32, muted: bool, cx: &mut Context<Self>) {
        self.muted = muted;
        if let Some(live)=&self.live {live.engine.set_muted(muted || std::env::var_os("RUSTYFILES_MUTE").is_some());}
        if let Some(p) = &mut self.player {
            p.set_mute(muted);
        }
        if let Some(rd) = &self.rd {
            rd.set_muted(muted);
        }
        self.set_volume(volume, cx);
    }

    pub(crate) fn report_memory_metrics(&self) {
        if !diag::enabled(){return}
        if let Some(player)=&self.player{player.report_memory_metrics();}
        else{
            for key in ["memory.container_sample_tables_heap_bytes","memory.audio_packet_index_heap_bytes","memory.video_presentation_index_heap_bytes",
                "memory.native_decode_order_heap_bytes","memory.video_queue_cpu_referenced_bytes","memory.video_queue_metadata_heap_bytes","memory.video_current_cpu_referenced_bytes"]{
                diag::gauge(key,0);
            }
        }
        fn bytes(image:&Option<Arc<RenderImage>>)->u64 { image.as_ref().and_then(|v|v.as_bytes(0)).map_or(0,|b|b.len() as u64) }
        diag::gauge("memory.video_visual_current_pixels_bytes",bytes(&self.image));
        diag::gauge("memory.video_visual_previous_pixels_bytes",bytes(&self.previous));
        diag::gauge("memory.music_cover_pixels_bytes",bytes(&self.cover));
        diag::gauge("memory.music_backdrop_pixels_bytes",bytes(&self.music_backdrop));
        diag::gauge("memory.music_waveform_heap_bytes",self.wave.capacity().saturating_mul(std::mem::size_of::<f32>()) as u64);
    }

    pub(crate) fn music_artwork(&self) -> Option<(Option<Arc<RenderImage>>, Option<Arc<RenderImage>>)> {
        (self.music_art_ready || self.failed()).then(|| (self.cover.clone(), self.music_backdrop.clone()))
    }

    pub(crate) fn music_caption(&self) -> (Option<String>, String) {
        let get = |label| self.meta.iter().find(|(name, _)| *name == label).map(|(_, value)| value.clone());
        (get("Baslik"), [get("Sanat\u{00e7}i"), get("Alb\u{00fc}m")].into_iter().flatten().collect::<Vec<_>>().join(" · "))
    }

    /// Native audio-only render clock; unsupported backends continue using
    /// the original lyric interpolation. The seek-hold and slider stay separate.
    pub(crate) fn lyric_position(&self) -> Option<f64> {
        (!self.video && !self.rd_mode && !self.mf).then(|| self.player.as_ref().map(|p| p.lyric_position())).flatten()
    }

    pub(crate) fn status(&self) -> PlayerState {
        // Read the native clock snapshot on demand, rather than displaying a
        // cached position from before an acknowledged pause or freshly issued seek.
        let state = if self.rd_mode {
            self.rd.as_ref().map(|rd|rd.state()).or_else(||self.rd_state.clone())
                .map(|s|PlayerState{playing:s.playing,position:s.position,duration:s.duration,ended:s.ended})
                .unwrap_or_default()
        } else if self.mf {
            self.mf_state.map(|s|PlayerState{playing:s.playing,position:s.position,duration:s.duration,ended:s.ended})
                .unwrap_or_default()
        } else if let Some(p)=&self.player {
            p.state()
        } else if let Some(live)=&self.live {
            use rf_player::adaptive::AdaptivePhase;
            let s=live.engine.snapshot();
            let duration=s.duration.unwrap_or(0.0);
            PlayerState{playing:matches!(s.phase,AdaptivePhase::Playing|AdaptivePhase::Buffering),
                position:if duration>0.0{s.position.clamp(0.0,duration)}else{0.0},duration,
                ended:matches!(s.phase,AdaptivePhase::Ended)}
        } else {
            self.state
        };
        if let Some(position)=seek_hold_target(&self.seek_hold,state.position,state.duration,Instant::now()) {
            PlayerState{position,ended:false,..state}
        } else { state }
    }

    // Opt-in real app validation: record the actual rendered slider position,
    // timestamp and command state. No files or logging in normal use.
    pub(crate) fn trace_transport(&self, status:PlayerState, shown:f64) {
        static TRACE:std::sync::OnceLock<Option<PathBuf>>=std::sync::OnceLock::new();
        let Some(path)=TRACE.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_TRANSPORT_TRACE").map(PathBuf::from)) else{return;};
        use std::io::Write;
        static START:std::sync::OnceLock<Instant>=std::sync::OnceLock::new();
        let desired=self.player.as_ref().map_or(status.playing,Player::requested_playing);
        if let Ok(mut file)=std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _=writeln!(file,"{:.6},{},{},{:.9},{:.9},{:.9}",START.get_or_init(Instant::now).elapsed().as_secs_f64(),
                u8::from(desired),u8::from(status.playing),status.position,shown,status.duration);
        }
    }

    pub(crate) fn failed(&self) -> bool {
        self.failed.is_some()
    }

    fn render_controls(&self, light_text: bool, cx: &mut Context<Self>) -> AnyElement {
        let status=self.status();
        let (playing,dur)=(status.playing,status.duration);
        let pos=self.scrub.map_or(status.position,|f|f*dur);
        let shown=if dur>0.0 {(pos/dur).clamp(0.0,1.0)}else{0.0};
        self.trace_transport(status,pos);
        let frac = shown as f32;
        let scrubbing = self.scrub.is_some();
        // (paused only for the drag: the button keeps saying what happens when it ends)
        let playing = playing || self.scrub_resume;
        let fg: Hsla = if light_text { white().into() } else { rgb(0x1a1a1a).into() };
        let track: Hsla = if light_text { hsla(0., 0., 1., 0.3) } else { hsla(0., 0., 0., 0.2) };
        let accent = cx.global::<gpui_kit::component::Theme>().primary;
        let bar = self.bar.clone();
        let btn = |id: &'static str, icon: L, active: bool| {
            div()
                .id(id)
                .size(px(30.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .when(active, |d| d.bg(hsla(0., 0., 1., 0.18)))
                .hover(|s| s.bg(hsla(0., 0., 1., 0.12)))
                .child(Icon::new(icon).size(px(16.)).text_color(fg))
        };
        h_flex()
            .id("look-media-controls")
            .w_full()
            .gap_2()
            .px_3()
            .py_2()
            .items_center()
            .text_color(fg)
            .text_xs()
            .on_hover(cx.listener(|v, h: &bool, _, _| v.hovered_controls = *h))
            // A press on the controls stops here. The picture behind them toggles play on every
            // press: reaching it, a click on the pause button paused on the press and played
            // again on the release, and the loop and mute buttons paused the video too.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(btn("media-play", if playing { L::Pause } else { L::Play }, false).on_click(cx.listener(|v, _, _, cx| v.toggle_play(cx))))
            .child(div().w(px(84.)).flex_shrink_0().child(format!("{} / {}", clock(pos), clock(dur))))
            .child(
                div()
                    .id("media-seek")
                    .flex_1()
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child({
                        let bar = bar.clone();
                        canvas(move |b, _, _| bar.set(Some(b)), |_, _, _, _| {}).absolute().size_full()
                    })
                    .group("media-seek")
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .h(px(4.))
                            .rounded(px(2.))
                            .bg(track)
                            .child(div().h_full().w(relative(frac)).rounded(px(2.)).bg(accent))
                            // the handle: there while the pointer is on the timeline or drags it
                            .child(
                                div()
                                    .absolute()
                                    .top(px(-4.))
                                    .left(relative(frac))
                                    .ml(px(-6.))
                                    .size(px(12.))
                                    .rounded_full()
                                    .bg(fg)
                                    .when(!scrubbing, |d| d.opacity(0.).group_hover("media-seek", |s| s.opacity(1.))),
                            ),
                    )
                    .on_mouse_down(MouseButton::Left, cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                        if let Some(b) = bar.get() {
                            v.scrub_to((f32::from(ev.position.x - b.origin.x) / f32::from(b.size.width).max(1.0)) as f64, cx);
                        }
                        cx.stop_propagation();
                    }))
                    // dragging: the moves keep coming when the pointer leaves the thin bar (and
                    // the window); the button going up anywhere ends it
                    .on_drag(SeekDrag, |_, _, _, cx| cx.new(|_| SeekGhost))
                    .on_drag_move(cx.listener(|v, ev: &DragMoveEvent<SeekDrag>, _, cx| {
                        if v.scrub.is_none() {
                            return;
                        }
                        if ev.event.pressed_button != Some(MouseButton::Left) {
                            v.end_scrub(cx);
                            return;
                        }
                        let b = ev.bounds;
                        v.scrub_to((f32::from(ev.event.position.x - b.origin.x) / f32::from(b.size.width).max(1.0)) as f64, cx);
                    }))
                    .on_mouse_up(MouseButton::Left, cx.listener(|v, _: &MouseUpEvent, _, cx| v.end_scrub(cx)))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(|v, _: &MouseUpEvent, _, cx| v.end_scrub(cx))),
            )
            .when(!self.mf, |d| {
                d.child(btn("media-loop", L::RotateCw, self.looping).on_click(cx.listener(|v, _, _, cx| {
                    v.looping = !v.looping;
                    if let Some(p) = &mut v.player {
                        p.set_loop(v.looping);
                    }
                    if let Some(rd) = &v.rd {
                        rd.set_looping(v.looping);
                    }
                    let on = v.looping;
                    crate::look::config::update(cx, |s| s.look_loop = on);
                    cx.notify();
                })))
                .child(btn("media-mute", if self.muted { L::Minus } else { L::Music }, self.muted).on_click(cx.listener(|v, _, _, cx| {
                    v.muted = !v.muted;
                    let m = v.muted;
                    if let Some(p) = &mut v.player {
                        p.set_mute(m);
                    }
                    if let Some(rd) = &v.rd {
                        rd.set_muted(m);
                    }
                    cx.notify();
                })))
                .child(div().w(px(34.)).text_right().child(format!("{:.0}%", self.volume * 100.0)))
            })
            .into_any_element()
    }
}

impl Render for MediaView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_owner = crate::look::window::hwnd_of(window);
        self.surface_only_window = Some(window.window_handle());
        self.diag.sync(self.embedded);
        let p = crate::theme::Palette::for_window(window);
        if let Some(e) = &self.failed {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .p_4()
                .child(div().text_color(p.text).child(t!("Bu dosya oynatılamıyor")))
                .child(div().text_xs().text_color(p.text_secondary).child(e.clone()))
                .into_any_element();
        }
        if self.embedded && !self.video {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(p.tile_bg)
                .child(match self.cover.clone() {
                    Some(cover) => img(cover).size_full().object_fit(ObjectFit::Cover).into_any_element(),
                    None => Icon::new(L::Music).size(px(34.0)).text_color(p.accent).into_any_element(),
                })
                .into_any_element();
        }
        if !self.video {
            return self.render_audio(window, cx);
        }
        // video: alana sığan dikdörtgen (this view's own area as last laid out; the whole
        // window until then)
        let (ox, oy, aw, ah) = match self.area.get() {
            Some(b) => (f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height)),
            None => {
                let v = window.viewport_size();
                (0.0, 0.0, f32::from(v.width), f32::from(v.height))
            }
        };
        let (vw, vh) = self.dims;
        let s = (aw / vw).min(ah / vh);
        let (dw, dh) = ((vw * s).floor(), (vh * s).floor());
        let scale = window.scale_factor();
        // converted on the CPU at most at the video's own size: a larger window is filled by the
        // GPU stretching the picture (a 1080p clip full screen on 4K was scaled to 33 MB a frame)
        let k = ((vw / (dw * scale)).min(vh / (dh * scale))).min(1.0);
        self.target = (((dw * scale * k) as u32).max(2), ((dh * scale * k) as u32).max(2));
        if let Some(viewport)=&self.native_viewport {
            viewport.store(((u64::from(self.target.0))<<32)|u64::from(self.target.1),AtomicOrdering::Release);
        }
        let controls = !self.embedded && (self.controls || self.mf);
        if std::mem::take(&mut self.want_fullscreen) && (!self.embedded || ah > 100.0) {
            window.toggle_fullscreen();
        }
        let mut root = div()
            .id("look-media")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(black())
            .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| {
                // a drag of the timeline whose button-up never arrived
                if v.scrub.is_some() && ev.pressed_button != Some(MouseButton::Left) {
                    v.end_scrub(cx);
                }
                if !v.embedded {
                    v.show_controls(cx);
                }
            }))
            .on_scroll(cx.listener(|v, ev: &ScrollEvent, _, cx| {
                let dy = match ev.delta {
                    ScrollDelta::Pixels(p) => f32::from(p.y) / 100.0,
                    ScrollDelta::Lines(l) => l.y / 3.0,
                };
                if !v.embedded {
                    v.set_volume(v.volume + 0.04 * dy, cx);
                    v.show_controls(cx);
                }
            }))
            // A click on the picture plays / pauses at once. A double click is fullscreen: its
            // second press takes the first one's toggle back, so playback is as it was. (The
            // click count keeps growing while clicks come quickly: every even one is a second.)
            .on_mouse_down(MouseButton::Left, cx.listener(move |v, ev: &MouseDownEvent, window, cx| {
                // Full DirectLook owns click and drag behavior on its expanded video surface.
                if v.embedded { return; }
                v.toggle_play(cx);
                if ev.click_count % 2 == 0 {
                    window.toggle_fullscreen();
                }
            }));
        // the video's own window (Media Foundation, rustdecoder) goes over this rectangle (screen
        // pixels); the controls stay at the bottom
        // (inside this view: the title bar above it stays visible and draggable; the video's
        // window covered it when placed over the whole window)
        let (wx, wy) = (f32::from(window.bounds().origin.x) + ox, f32::from(window.bounds().origin.y) + oy);
        let controls_height = if self.embedded { 0.0 } else { 48.0 };
        let video_area_height = (ah - controls_height).max(1.0);
        let rect = [
            ((wx + (aw - dw) / 2.0) * scale) as i32,
            ((wy + (video_area_height - dh.min(video_area_height)) / 2.0) * scale) as i32,
            ((wx + (aw + dw) / 2.0) * scale) as i32,
            ((wy + (video_area_height + dh.min(video_area_height)) / 2.0) * scale) as i32,
        ];
        let area = self.area.clone();
        root = root.child(
            canvas(
                move |b, window, _| {
                    if area.get() != Some(b) {
                        area.set(Some(b));
                        window.refresh();
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        );
        let video_position_known = !self.embedded || self.area.get().is_some();
        if self.rd_mode && video_position_known {
            if self.rd_rect != Some(rect) {
                self.rd_rect = Some(rect);
                if let Some(rd) = &self.rd {
                    rd.reposition(rect);
                } else if !self.rd_opening && self.rd_fallback.is_some() {
                    let owner = crate::look::window::hwnd_of(window);
                    self.rd_open(owner, rect, cx);
                }
            }
        } else if self.mf && video_position_known {
            if self.mf_rect != Some(rect) {
                let first = self.mf_rect.is_none();
                self.mf_rect = Some(rect);
                let owner = crate::look::window::hwnd_of(window);
                self.mf_owner = owner;
                let path = self.path.clone();
                let audio = self.embedded.then_some((self.volume, self.muted));
                let picture_opens_app = self.embedded && ah <= 100.0;
                let r = windows::Win32::Foundation::RECT { left: rect[0], top: rect[1], right: rect[2], bottom: rect[3] };
                if first {
                    rf_win::preview_host::begin_show(owner);
                }
                rf_win::sta::run_preview(move |_| {
                    if first {
                        rf_win::preview_host::media_play(owner, &path, Some(r));
                        if let Some((volume, muted)) = audio {
                            rf_win::preview_host::media_set_audio(volume, muted);
                        }
                    } else {
                        rf_win::preview_host::media_reposition(r);
                    }
                    rf_win::preview_host::media_set_picture_opens_app(&path, picture_opens_app);
                });
            }
        } else if let Some(pic)=self.native_picture.as_ref()
            && let PresentationFrame::Surface(surface)=&pic.selected.frame
        {
            // Same GPUI z-order as CPU presentation. Never ask the renderer to
            // resample these surfaces: production of exact viewport size is upstream.
            let w=surface.width as f32/scale;
            let h=surface.height as f32/scale;
            let tex=gpui_kit::WinGpuSurface{resource:match &surface.resource {rf_player::VideoSurfaceResource::Shared(h)=>gpui_kit::WinGpuSurfaceResource::Shared(h.clone()),rf_player::VideoSurfaceResource::Local(t)=>gpui_kit::WinGpuSurfaceResource::Local(t.clone())}, width:surface.width,
                height:surface.height, adapter:surface.adapter, ready_key:surface.ready_key,
                outcome:Some(pic.outcome.clone()),native_planes:surface.native_planes.map(|p|gpui_kit::WinGpuPlanes{source_width:p.source_width,source_height:p.source_height,bits:p.bits,packed:p.packed,visible_width:p.visible_width,visible_height:p.visible_height,levels:p.levels,coeffs:p.coeffs})};
            self.record_native_submit();
            root=root.child(canvas(|_,_,_|(),move|bounds,_,window,_|{
                let origin=point(px((f32::from(bounds.origin.x)*scale).round()/scale),
                    px((f32::from(bounds.origin.y)*scale).round()/scale));
                let aligned=Bounds::new(origin,size(px(w),px(h)));
                window.paint_win_gpu_surface(aligned,tex);
            }).absolute().left(px((aw-w)/2.)).top(px((ah-h)/2.)).w(px(w)).h(px(h)));
        } else if let Some(img) = self.image.clone() {
            if self.diag.active && std::mem::take(&mut self.diag.new_frame) {
                // GPUI receives the image; this is not evidence that DWM displayed the frame.
                diag::count("video.images_submitted_to_gpui", 1);
                if self.diag.last_gpui_image.replace(img.id.0) != Some(img.id.0) {
                    diag::count("video.new_images_submitted_to_gpui", 1);
                    if let Some(pixels) = img.as_bytes(0) {
                        diag::count("video.new_image_bytes_for_gpui", pixels.len() as u64);
                    }
                }
                if let Some(at) = self.diag.image_ready_at.take() {
                    diag::since("video.image_ready_to_gpui_submit", at);
                }
                if self.state.playing {
                    let now = Instant::now();
                    if let Some(previous) = self.diag.last_playing_submit.replace(now) {
                        video_duration("video.active_gpui_submit_spacing", now.saturating_duration_since(previous));
                    }
                } else { self.diag.last_playing_submit = None; }
                if let Some(at) = self.diag.first_frame.take() {
                    diag::since("video.viewer_start_to_first_gpui_submit", at);
                }
                if let Some(at) = self.diag.ready_seek.take() {
                    diag::since("video.seek_to_matching_gpui_submit", at);
                }
            }
            let picture = gpui_kit::img(img).absolute();
            root = root.child(if self.embedded {
                match self.video_scale {
                    VideoScale::Fit => picture.inset_0().size_full().object_fit(ObjectFit::Contain),
                    VideoScale::Fill => picture.inset_0().size_full().object_fit(ObjectFit::Cover),
                    choice => {
                        let aspect = match choice {
                            VideoScale::Wide => 16. / 9.,
                            VideoScale::Classic => 4. / 3.,
                            VideoScale::Custom(w, h) => f32::from(w) / f32::from(h.max(1)),
                            _ => 1.,
                        };
                        let width = aw.min(ah * aspect);
                        let height = width / aspect;
                        picture.left(px((aw - width) / 2.)).top(px((ah - height) / 2.))
                            .w(px(width)).h(px(height)).object_fit(ObjectFit::Fill)
                    }
                }
            } else {
                picture
                    .left(px(((aw - dw) / 2.0).floor()))
                    .top(px(((ah - dh) / 2.0).floor()))
                    .w(px(dw))
                    .h(px(dh))
                    .object_fit(ObjectFit::Fill)
            });
        }
        if let Some(live)=&self.live {
            let label=if live.live {"LIVE / AUTO"}else if live.dash {"DASH / AUTO"}else{"HLS / AUTO"};
            let text=live.bitrate.map_or_else(||label.to_owned(),|bitrate|format!("{label}  {} kb/s",bitrate/1000));
            let badge=div().id("adaptive-live-badge").absolute().top(px(36.)).left(px(12.)).px_2().py_1()
                .rounded(px(5.)).text_xs().text_color(white()).bg(hsla(0.,0.,0.,0.75)).child(text);
            root=root.child(if live.live {
                badge.cursor_pointer().on_click(cx.listener(|this,_,_,_|{
                    if let Some(stream)=&this.live {stream.engine.go_live();}
                }))
            } else {badge});
        }
        if controls {
            root = root.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .bg(linear_gradient(0., linear_color_stop(hsla(0., 0., 0., 0.7), 0.), linear_color_stop(hsla(0., 0., 0., 0.0), 1.)))
                    .pt_6()
                    .child(self.render_controls(true, cx)),
            );
        }
        root.into_any_element()
    }
}

impl MediaView {
    fn render_audio(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let lyric = crate::look::lyrics::line_at(&self.lyrics, self.state.position).map(str::to_string);
        let cover = self.cover.clone();
        self.render_audio_inner(cover, window, cx, lyric)
    }

    /// The music view: the cover (or the view's own art), the title, artist and album from the tags, the line of the lyrics being
    /// sung, then the waveform as the timeline and the transport row under it.
    fn render_audio_inner(&mut self, cover: Option<Arc<RenderImage>>, window: &mut Window, cx: &mut Context<Self>, lyric: Option<String>) -> AnyElement {
        let p = crate::theme::Palette::for_window(window);
        // (the system's accent, as the app's selection: DirectLook's own theme colour is a neutral grey)
        let accent = p.accent;
        let field = |k: &str| self.meta.iter().find(|(l, _)| *l == k).map(|(_, v)| v.clone()).filter(|v| !v.trim().is_empty());
        let title = field("Başlık").unwrap_or_else(|| {
            // (no title tag: the file's name without its extension)
            let n = super::file_name(&self.path);
            std::path::Path::new(&n).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(n)
        });
        let artist = field("Sanatçı");
        let album = field("Albüm");
        let art = div()
            .size(px(132.))
            .flex_shrink_0()
            .rounded(px(10.))
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .map(|d| match cover {
                Some(c) => d.child(gpui_kit::img(c).size_full().object_fit(ObjectFit::Cover)).into_any_element(),
                // the view's own art: the accent's tint with a note, quiet enough to sit beside any title
                None => d
                    .bg(accent.opacity(0.16))
                    .border_1()
                    .border_color(accent.opacity(0.28))
                    .child(Icon::new(L::Music).size(px(48.)).text_color(accent))
                    .into_any_element(),
            });
        let head = h_flex()
            .gap_4()
            .items_center()
            .child(art)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    // (a title of one long word, a file's name with no spaces, cannot wrap: it is cut with "…" on one line)
                    .map(|d| {
                        let t = div().text_xl().font_weight(FontWeight::SEMIBOLD).text_color(p.text).overflow_hidden();
                        if title.contains(char::is_whitespace) { d.child(t.line_clamp(2).child(title)) } else { d.child(t.truncate().child(title)) }
                    })
                    .when_some(artist, |d, a| d.child(div().text_sm().text_color(p.text_secondary).truncate().child(a)))
                    .when_some(album, |d, a| d.child(div().text_xs().text_color(p.text_tertiary).truncate().child(a)))
                    .when_some(lyric, |d, l| d.child(div().pt_2().text_sm().text_color(accent).child(l))),
            );
        v_flex().size_full().px_5().pt_4().pb_3().gap_3().child(head).child(div().flex_1()).child(self.render_music_transport(&p, accent, cx)).into_any_element()
    }

    /// Where the playback is: (playing, position, duration) from whichever route plays.
    fn play_state(&self) -> (bool, f64, f64) {
        let s=self.status();
        (s.playing,s.position,s.duration)
    }

    /// The music view's timeline (the waveform: the played part in the accent) and its transport row: the times at the ends,
    /// loop, back 10 s, the round play button, forward 10 s, the volume.
    fn render_music_transport(&self, p: &crate::theme::Palette, accent: Hsla, cx: &mut Context<Self>) -> AnyElement {
        let status=self.status();
        let (playing,dur)=(status.playing,status.duration);
        let pos=self.scrub.map_or(status.position,|f|f*dur);
        let shown=if dur>0.0 {(pos/dur).clamp(0.0,1.0)}else{0.0};
        self.trace_transport(status,pos);
        let playing = playing || self.scrub_resume;
        let bar = self.bar.clone();
        let rest = p.text.opacity(0.22);
        // the waveform (or, until it is read, a thin line) with the played part in the accent
        let line: AnyElement = if self.wave.is_empty() {
            div().w_full().h(px(4.)).rounded_full().bg(rest).child(div().h_full().w(relative(shown as f32)).rounded_full().bg(accent)).into_any_element()
        } else {
            let n = self.wave.len();
            let mut row = h_flex().size_full().items_center().gap(px(2.));
            for (i, &a) in self.wave.iter().enumerate() {
                let played = (i as f64 + 0.5) / n as f64 <= shown;
                row = row.child(div().flex_1().h(relative(0.12 + 0.88 * a)).rounded_full().bg(if played { accent } else { rest }));
            }
            row.into_any_element()
        };
        let timeline = div()
            .id("music-seek")
            .w_full()
            .h(px(44.))
            .flex()
            .items_center()
            .cursor_pointer()
            .child({
                let bar = bar.clone();
                canvas(move |b, _, _| bar.set(Some(b)), |_, _, _, _| {}).absolute().size_full()
            })
            .child(line)
            .on_mouse_down(MouseButton::Left, cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                if let Some(b) = bar.get() {
                    v.scrub_to((f32::from(ev.position.x - b.origin.x) / f32::from(b.size.width).max(1.0)) as f64, cx);
                }
                cx.stop_propagation();
            }))
            .on_drag(SeekDrag, |_, _, _, cx| cx.new(|_| SeekGhost))
            .on_drag_move(cx.listener(|v, ev: &DragMoveEvent<SeekDrag>, _, cx| {
                if v.scrub.is_none() {
                    return;
                }
                if ev.event.pressed_button != Some(MouseButton::Left) {
                    v.end_scrub(cx);
                    return;
                }
                let b = ev.bounds;
                v.scrub_to((f32::from(ev.event.position.x - b.origin.x) / f32::from(b.size.width).max(1.0)) as f64, cx);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|v, _: &MouseUpEvent, _, cx| v.end_scrub(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|v, _: &MouseUpEvent, _, cx| v.end_scrub(cx)));
        let hover = p.hover;
        let quiet = p.text_secondary;
        let small = move |id: &'static str, icon: L, on: bool| {
            div()
                .id(id)
                .size(px(32.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .when(on, |d| d.bg(accent.opacity(0.16)))
                .hover(move |s| s.bg(hover))
                .child(Icon::new(icon).size(px(16.)).text_color(if on { accent } else { quiet }))
        };
        let play = div()
            .id("music-play")
            .size(px(46.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .cursor_pointer()
            .bg(accent)
            .hover(|s| s.opacity(0.9))
            .child(Icon::new(if playing { L::Pause } else { L::Play }).size(px(20.)).text_color(white()))
            .on_click(cx.listener(|v, _, _, cx| v.toggle_play(cx)));
        let volume = self.volume;
        let vol_bar: Rc<Cell<Option<Bounds<Pixels>>>> = Default::default();
        let vb = vol_bar.clone();
        let volume_row = h_flex()
            .gap_2()
            .items_center()
            .child(small("music-mute", if self.muted || volume == 0.0 { L::VolumeX } else { L::Volume2 }, self.muted).on_click(cx.listener(|v, _, _, cx| {
                v.muted = !v.muted;
                let m = v.muted;
                if let Some(p) = &mut v.player {
                    p.set_mute(m);
                }
                if let Some(rd) = &v.rd {
                    rd.set_muted(m);
                }
                cx.notify();
            })))
            .child(
                div()
                    .id("music-volume")
                    .relative()
                    .w(px(84.))
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(canvas(move |b, _, _| vb.set(Some(b)), |_, _, _, _| {}).absolute().size_full())
                    .child(div().w_full().h(px(4.)).rounded_full().bg(rest).child(div().h_full().w(relative(volume)).rounded_full().bg(if self.muted { p.text_tertiary } else { quiet })))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                        if let Some(b) = vol_bar.get() {
                            v.set_volume(f32::from(ev.position.x - b.origin.x) / f32::from(b.size.width).max(1.0), cx);
                        }
                        cx.stop_propagation();
                    })),
            );
        v_flex()
            .id("look-music-transport")
            .w_full()
            .gap_1()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(timeline)
            .child(h_flex().text_xs().text_color(p.text_tertiary).child(clock(pos)).child(div().flex_1()).child(clock(dur)))
            .child(
                h_flex()
                    .pt_1()
                    .items_center()
                    .child(h_flex().flex_1().child(small("music-loop", L::Repeat, self.looping).on_click(cx.listener(|v, _, _, cx| {
                        v.looping = !v.looping;
                        if let Some(p) = &mut v.player {
                            p.set_loop(v.looping);
                        }
                        if let Some(rd) = &v.rd {
                            rd.set_looping(v.looping);
                        }
                        let on = v.looping;
                        crate::look::config::update(cx, |s| s.look_loop = on);
                        cx.notify();
                    }))))
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(small("music-back", L::RotateCcw, false).on_click(cx.listener(|v, _, _, cx| v.jump_by(-10.0, cx))))
                            .child(play)
                            .child(small("music-fwd", L::RotateCw, false).on_click(cx.listener(|v, _, _, cx| v.jump_by(10.0, cx)))),
                    )
                    .child(h_flex().flex_1().justify_end().child(volume_row)),
            )
            .into_any_element()
    }

    /// Back or forward by `by` seconds (the music view's buttons).
    fn jump_by(&mut self, by: f64, cx: &mut Context<Self>) {
        let (_, pos, dur) = self.play_state();
        if dur > 0.0 {
            self.seek_fraction(((pos + by) / dur).clamp(0.0, 1.0));
            cx.notify();
        }
    }
}




#[cfg(test)]
mod borrowed_backdrop_tests {
    use image::{RgbaImage,Rgba,ImageBuffer,imageops};
    #[test]
    fn borrowed_crop_and_resize_match_previous_owned_copies() {
        for (w,h) in [(400u32,400u32),(400,200),(197,400),(1,1),(403,401)] {
            let cover=RgbaImage::from_fn(w,h,|x,y|Rgba([(x*3+y) as u8,(y*11+x) as u8,(x^y) as u8,((x+y)%255) as u8]));
            let edge=w.min(h);
            let old=RgbaImage::from_raw(w,h,cover.as_raw().clone()).unwrap();
            let square=imageops::crop_imm(&old,(w-edge)/2,(h-edge)/2,edge,edge).to_image();
            let old=imageops::blur(&imageops::resize(&square,192,192,imageops::FilterType::Triangle),12.5);
            let borrowed=ImageBuffer::<Rgba<u8>,&[u8]>::from_raw(w,h,cover.as_raw().as_slice()).unwrap();
            let view=imageops::crop_imm(&borrowed,(w-edge)/2,(h-edge)/2,edge,edge);
            let new=imageops::blur(&imageops::resize(&*view,192,192,imageops::FilterType::Triangle),12.5);
            assert_eq!(old.into_raw(),new.into_raw(),"{w}×{h}");
        }
    }
}