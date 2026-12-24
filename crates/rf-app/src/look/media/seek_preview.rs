//! Small thumbnails generated only while a local video seek bar is hovered.
use std::{
    collections::VecDeque,
    io::Read,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant},
};

use gpui_kit::*;
use super::{FileKind, MediaApp, file_kind};

pub(super) const WIDTH: u32 = 160;
pub(super) const HEIGHT: u32 = 90;
const HOLD: Duration = Duration::from_millis(130);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key(u64, u16);

struct Aim {
    key: Key,
    seconds: f64,
    since: Instant,
}

#[derive(Default)]
pub(super) struct SeekPreviews {
    aim: Option<Aim>,
    // Failed samples are cached too, so holding a pointer on an unsupported file
    // doesn't repeatedly spawn the decoder. Only current-file images are kept.
    cache: VecDeque<(Key, Option<Arc<RenderImage>>)>,
    worker: Option<Task<()>>,
    active: Option<(Key, Arc<AtomicBool>, Arc<AtomicBool>)>,
}

fn target(fraction: f64, duration: f64) -> Option<(u16, f64)> {
    if !fraction.is_finite() || !duration.is_finite() || duration <= 0.0 { return None; }
    let step = (duration / 256.0).max(0.25);
    let slot = (fraction.clamp(0.0, 1.0) * duration / step).round() as u16;
    let last = (duration - 0.08).max(0.0);
    Some((slot, (f64::from(slot) * step).min(last)))
}

impl MediaApp {
    pub(super) fn clear_seek_hover(&mut self) -> bool {
        self.seek_previews.aim = None;
        if let Some((_, stop, native_stop)) = self.seek_previews.active.as_ref() {
            stop.store(true, Ordering::Relaxed);
            native_stop.store(true, Ordering::Relaxed);
        }
        self.layout.seek_hover.take().is_some()
    }

    pub(super) fn reset_seek_previews(&mut self, cx: &mut Context<Self>) {
        self.clear_seek_hover();
        for (_, image) in self.seek_previews.cache.drain(..) {
            if let Some(image) = image { cx.drop_image(image, None); }
        }
    }

    pub(super) fn seek_preview_image(&self) -> Option<Arc<RenderImage>> {
        if !self.player_settings.seek_preview() { return None; }
        let key = self.seek_previews.aim.as_ref()?.key;
        self.seek_previews.cache.iter().find(|(candidate, _)| *candidate == key)?.1.clone()
    }

    pub(super) fn hover_seek(&mut self, fraction: f64, width: f32, cx: &mut Context<Self>) {
        self.layout.seek_hover = Some((fraction, width));
        cx.notify();

        if !self.player_settings.seek_preview() { return; }
        let Some(path) = self.current.as_deref() else { return };
        if file_kind(path) != FileKind::Video || super::super::stream::is_network(path) {
            return;
        }
        let Some((slot, seconds)) = target(fraction, self.status(cx).duration) else { return };
        let key = Key(self.media_revision, slot);
        if self.seek_previews.aim.as_ref().is_some_and(|previous| previous.key == key) { return; }
        self.seek_previews.aim = Some(Aim { key, seconds, since: Instant::now() });
        if let Some((running, stop, native_stop)) = self.seek_previews.active.as_ref()
            && *running != key
        {
            stop.store(true, Ordering::Relaxed);
            native_stop.store(true, Ordering::Relaxed);
        }
        if let Some(index) = self.seek_previews.cache.iter().position(|(candidate, _)| *candidate == key) {
            let entry = self.seek_previews.cache.remove(index).unwrap();
            self.seek_previews.cache.push_back(entry);
            return;
        }
        if self.seek_previews.worker.is_some() { return; }

        self.seek_previews.worker = Some(cx.spawn(async move |entity, cx| {
            loop {
                let next = entity.update(cx, |app, _| {
                    let Some(aim) = app.seek_previews.aim.as_ref().filter(|aim|
                        !app.seek_previews.cache.iter().any(|(key, _)| *key == aim.key)
                    ) else {
                        app.seek_previews.worker = None;
                        return None;
                    };
                    let source = app.converted.as_ref().map(|asset| asset.path.clone()).or_else(|| app.current.clone())?;
                    Some((aim.key, aim.seconds, HOLD.saturating_sub(aim.since.elapsed()), source, app.format_pack.clone()))
                }).ok().flatten();
                let Some((key, seconds, delay, path, ffmpeg)) = next else { break };
                if !delay.is_zero() {
                    cx.background_executor().timer(delay).await;
                    continue;
                }
                let stop = Arc::new(AtomicBool::new(false));
                let native_stop = Arc::new(AtomicBool::new(false));
                if entity.update(cx, |app, _| {
                    app.seek_previews.active = Some((key, stop.clone(), native_stop.clone()));
                }).is_err() { break; }
                let timeout = {
                    let executor = cx.background_executor().clone();
                    let native_stop = native_stop.clone();
                    executor.clone().spawn(async move {
                        executor.timer(Duration::from_millis(550)).await;
                        native_stop.store(true, Ordering::Relaxed);
                    })
                };
                let request_stop = stop.clone();
                let image = cx.background_spawn(async move {
                    sample(&path, seconds, ffmpeg.as_deref(), &request_stop, &native_stop)
                }).await;
                drop(timeout);
                if entity.update(cx, |app, cx| {
                    app.seek_previews.active = None;
                    if app.media_revision != key.0 || stop.load(Ordering::Relaxed) { return; }
                    if app.seek_previews.cache.len() >= app.player_settings.seek_preview_limit()
                        && let Some((_, Some(expired))) = app.seek_previews.cache.pop_front()
                    {
                        cx.drop_image(expired, None);
                    }
                    if image.is_some() { rf_core::diagnostics::count("video.seek_preview_ready", 1); }
                    app.seek_previews.cache.push_back((key, image));
                    if app.seek_previews.aim.as_ref().is_some_and(|aim| aim.key == key) { cx.notify(); }
                }).is_err() { break; }
            }
        }));
    }
}

fn sample(path: &Path, seconds: f64, fallback: Option<&Path>, stop: &AtomicBool, native_stop: &Arc<AtomicBool>) -> Option<Arc<RenderImage>> {
    use rf_win::localized::is_network;
    if stop.load(Ordering::Relaxed) || is_network(path) { return None; }
    let checked = path.canonicalize().ok()?;
    if is_network(&checked) || !checked.metadata().ok()?.is_file() { return None; }
    let _span = rf_core::diagnostics::Span::new("video.seek_preview");
    let pixels = native(&checked, seconds, native_stop)
        .or_else(|| ffmpeg(fallback?, path, seconds, stop))?;
    Some(Arc::new(RenderImage::new(vec![::image::Frame::new(pixels)])))
}

fn native(path: &Path, seconds: f64, stop: &Arc<AtomicBool>) -> Option<::image::RgbaImage> {
    let media = rf_player::open(path).ok()?;
    let info = media.info().video.as_ref()?;
    // Opening the index is cheap; decoding a GOP for the preview must not
    // create a second UHD-sized frame cache alongside the active player.
    let area = u64::from(info.width) * u64::from(info.height);
    let avc = info.codec.starts_with("H.264") || info.codec.starts_with("AVC");
    let budget = if avc { 2560 * 1440 } else { 1920 * 1080 };
    if area > budget || info.width.max(info.height) > 2560 || area == 0 || stop.load(Ordering::Relaxed) { return None; }
    let frame = media.frame_for_seek_preview(seconds.min((media.duration() - 0.08).max(0.0)), stop).ok()?;
    let (num, den) = info.par;
    let ratio = (f64::from(frame.width) * f64::from(num.max(1)))
        / (f64::from(frame.height.max(1)) * f64::from(den.max(1)));
    let (w, h) = if ratio > f64::from(WIDTH) / f64::from(HEIGHT) {
        (WIDTH, (f64::from(WIDTH) / ratio).round().max(1.0) as u32)
    } else {
        ((f64::from(HEIGHT) * ratio).round().max(1.0) as u32, HEIGHT)
    };
    let picture = ::image::RgbaImage::from_raw(w, h, rf_player::to_bgra(&frame, w, h))?;
    let mut padded = ::image::RgbaImage::from_pixel(WIDTH, HEIGHT, ::image::Rgba([0, 0, 0, 255]));
    ::image::imageops::replace(&mut padded, &picture, i64::from((WIDTH - w) / 2), i64::from((HEIGHT - h) / 2));
    Some(padded)
}

fn ffmpeg(exe: &Path, source: &Path, seconds: f64, stop: &AtomicBool) -> Option<::image::RgbaImage> {
    use windows::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};
    const BYTES: usize = WIDTH as usize * HEIGHT as usize * 4;
    if stop.load(Ordering::Relaxed) { return None; }
    let mut child = Command::new(exe)
        .creation_flags(CREATE_NO_WINDOW.0 | BELOW_NORMAL_PRIORITY_CLASS.0)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-max_alloc", "134217728",
            "-protocol_whitelist", "file,pipe", "-format_whitelist",
            "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,mpeg,mpegts,asf,avi,mjpeg,m4v,h264,hevc,vc1,flv,ogg,dv,rm,yuv4mpegpipe",
            "-threads", "1", "-max_pixels", "9437184", "-ss"])
        .arg(format!("{seconds:.6}")).arg("-i").arg(source)
        .args(["-map", "0:V:0", "-an", "-sn", "-dn", "-frames:v", "1", "-filter_threads", "1", "-vf",
            "scale=160:90:force_original_aspect_ratio=decrease:reset_sar=1,pad=160:90:(ow-iw)/2:(oh-ih)/2",
            "-c:v", "rawvideo", "-pix_fmt", "bgra", "-threads", "1", "-f", "rawvideo", "pipe:1"])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let output = child.stdout.take().expect("piped preview");
    let drain = std::thread::Builder::new().name("directlook-preview-pipe".into()).spawn(move || {
        let mut bytes = Vec::with_capacity(BYTES);
        output.take(BYTES as u64 + 1).read_to_end(&mut bytes).ok()?;
        (bytes.len() == BYTES).then_some(bytes)
    });
    let limit = Instant::now() + Duration::from_millis(1800);
    let success = drain.is_ok() && loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < limit && !stop.load(Ordering::Relaxed) => std::thread::sleep(Duration::from_millis(10)),
            _ => break false,
        }
    };
    if !success {
        let _ = child.kill();
        let _ = child.wait();
    }
    let bytes = drain.ok()?.join().ok().flatten()?;
    if !success { return None; }
    ::image::RgbaImage::from_raw(WIDTH, HEIGHT, bytes)
}

#[cfg(test)]
mod tests {
    use super::target;

    #[test]
    fn hover_buckets_are_coarse_and_never_request_the_end_boundary() {
        assert_eq!(target(0.0, 12.0), Some((0, 0.0)));
        assert_eq!(target(0.50, 12.0), Some((24, 6.0)));
        assert_eq!(target(0.501, 12.0), Some((24, 6.0)));
        assert_eq!(target(1.0, 12.0), Some((48, 11.92)));
        assert_eq!(target(0.50, 3600.0), Some((128, 1800.0)));
        assert_eq!(target(1.0, 0.05), Some((0, 0.0)));
        assert_eq!(target(f64::NAN, 12.0), None);
        assert_eq!(target(0.50, f64::INFINITY), None);
    }
}

