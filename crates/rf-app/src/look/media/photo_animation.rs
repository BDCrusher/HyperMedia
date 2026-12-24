//! A decoder with a small memory budget and one frame in flight, off the UI thread.
use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use rf_win::look::avif_stream::AvifStream;
use rf_win::{
    look::decode::{Decoded, GifApngStream, JxlStream, WebpStream},
    thumbs::Bgra,
};

pub(super) trait Decoder: Send {
    fn frame(
        &mut self,
        index: usize,
        cancel: &dyn Fn() -> bool,
    ) -> anyhow::Result<Option<(Bgra, u32)>>;
}

macro_rules! photo_decoder {
    ($t:ty) => {
        impl Decoder for $t {
            fn frame(
                &mut self,
                index: usize,
                cancel: &dyn Fn() -> bool,
            ) -> anyhow::Result<Option<(Bgra, u32)>> {
                <$t>::frame(self, index, cancel)
            }
        }
    };
}
photo_decoder!(WebpStream);
photo_decoder!(JxlStream);
photo_decoder!(GifApngStream);
photo_decoder!(AvifStream);

pub(in crate::look) fn open(path: &Path, max_side: u32) -> Option<(Playback, Decoded)> {
    open_resource_mode(path,max_side,false)
}
pub(super) fn open_resource_mode(path:&Path,max_side:u32,high_resources:bool)->Option<(Playback,Decoded)>{
    let ext = Probe::ext_of(path);
    macro_rules! stream {
        ($decoder:ty, $codec:literal) => {
            if let Ok(Some((decoder, first))) = <$decoder>::open(path, max_side) {
                let delay = first.frames.first()?.1;
                let count = decoder.frame_count();
                let loops = decoder.loop_plays();
                let mut playback=Playback::new(decoder,delay,count,loops,$codec);playback.enable_cache(high_resources);return Some((playback,first));
            }
        };
    }
    if ext == "avif" { stream!(AvifStream, "AVIF"); }
    if ext == "webp" {
        stream!(WebpStream, "WebP");
    }
    if ext == "jxl" {
        if let Ok(Some((decoder, first))) = JxlStream::open(path, max_side) {
            let starts: Arc<[u64]> = frame_starts(decoder.display_delays()).into();
            let loops = decoder.loop_plays();
            let mut stream = Playback::new(decoder, first.frames.first()?.1, starts.len()-1,
                loops, "JPEG XL");
            stream.enable_cache(high_resources);
            stream.clock = Some(starts);
            return Some((stream, first));
        }
    }
    if ext == "gif" {
        stream!(GifApngStream, "GIF");
    }
    if ext == "png" || ext == "apng" {
        stream!(GifApngStream, "APNG");
    }
    None
}

fn frame_starts(delays: &[u32]) -> Vec<u64> {
    let mut starts = Vec::with_capacity(delays.len()+1);
    starts.push(0);
    for &delay in delays {
        starts.push(starts.last().copied().unwrap_or(0) + u64::from(delay.max(1)));
    }
    starts
}

/// JPEG XL decoding may miss a deadline on large images. Never extend the
/// animation timeline to wait for it. Skip late presentation frames instead.
pub(in crate::look) struct AnimationClock {
    starts: Arc<[u64]>,
    epoch: Instant,
    next: u64,
    loops: Option<u16>,
}
impl AnimationClock {
    fn new(starts: Arc<[u64]>, offset: usize, next: usize, loops: Option<u16>) -> Self {
        let epoch = Instant::now() - Duration::from_millis(starts[offset]);
        Self { starts, epoch, next: next as u64, loops }
    }
    pub(in crate::look) fn next(&mut self) -> (Option<usize>, Duration) {
        let count = (self.starts.len()-1) as u64;
        let total = self.starts[count as usize];
        let elapsed = self.epoch.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        let now_frame = elapsed / total * count
            + (self.starts.partition_point(|&start| start <= elapsed % total) - 1) as u64;
        let pick = self.next.max(now_frame);
        if let Some(loops) = self.loops {
            let end = u64::from(loops);
            if pick / count >= end {
                return (None, Duration::from_millis((end*total).saturating_sub(elapsed)));
            }
        }
        let index = (pick % count) as usize;
        let start = pick / count * total + self.starts[index];
        self.next = pick + 1;
        (Some(index), Duration::from_millis(start.saturating_sub(elapsed)))
    }
}

struct StreamState {
    decoder: Box<dyn Decoder>,
    frames: std::collections::BTreeMap<usize,(Arc<RenderImage>,u32,usize)>,
    bytes:usize, budget:usize,
    // Keep helper-converted APNGs alive across seeks and in-flight jobs.
    keepalive: Option<formats::Converted>,
}

pub(in crate::look) struct Playback {
    decoder: Arc<Mutex<StreamState>>,
    pub(super) codec: &'static str,
    pub(super) count: usize,
    current_delay: u32,
    clock: Option<Arc<[u64]>>,
    loop_plays: Option<u16>,
    completed: u16,
    pub(super) finished: bool,
}

impl Playback {
    pub(in crate::look) fn preview_timing(&self) -> (usize, u32, Option<u16>) {
        (self.count, self.current_delay, self.loop_plays)
    }

    pub(in crate::look) fn preview_clock(&self) -> Option<AnimationClock> {
        self.clock.clone().map(|starts| AnimationClock::new(starts, 0, 1, self.loop_plays))
    }

    pub(in crate::look) fn preview_frame(
        &self, index: usize, flag: Arc<AtomicBool>,
    ) -> impl std::future::Future<Output=anyhow::Result<Option<(Arc<RenderImage>, u32)>>> + Send + 'static {
        let (decoder, codec) = (self.decoder.clone(), self.codec);
        async move { decode(decoder, codec, index, &flag) }
    }
    pub(super) fn retain_conversion(&mut self, converted: formats::Converted, codec: &'static str) {
        if let Some(state) = Arc::get_mut(&mut self.decoder).and_then(|m| m.get_mut().ok()) {
            state.keepalive = Some(converted);
        }
        self.codec = codec;
    }

    fn enable_cache(&mut self,on:bool){if on && let Ok(mut state)=self.decoder.lock(){state.budget=rf_player::available_memory().saturating_sub(2<<30)/6;}}
    fn new(
        decoder: impl Decoder + 'static,
        current_delay: u32,
        count: usize,
        loop_plays: Option<u16>,
        codec: &'static str,
    ) -> Self {
        Self {
            count,
            loop_plays,
            current_delay,
            clock: None,
            codec,
            decoder: Arc::new(Mutex::new(StreamState {
                decoder: Box::new(decoder),
                frames:Default::default(),bytes:0,budget:0,
                keepalive: None,
            })),
            completed: 0,
            finished: false,
        }
    }
}

pub(in crate::look) struct Cancel(pub(in crate::look) Arc<AtomicBool>);
impl Cancel {
    pub(in crate::look) fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }
}
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn decode(
    decoder: Arc<Mutex<StreamState>>,
    codec: &str,
    index: usize,
    cancel: &AtomicBool,
) -> anyhow::Result<Option<(Arc<RenderImage>, u32)>> {
    let _span = rf_core::diagnostics::Span::new(if codec == "WebP" {
        "image.webp_stream_frame_cpu"
    } else {
        "image.animation_stream_frame_cpu"
    });
    let mut state=decoder.lock().map_err(|_|anyhow::anyhow!("Animation decoder unavailable"))?;
    if cancel.load(Ordering::Relaxed){return Ok(None);}
    if let Some((image,delay,_))=state.frames.get(&index){return Ok(Some((image.clone(),*delay)));}
    let Some((p,delay))=state.decoder.frame(index,&||cancel.load(Ordering::Relaxed))? else {
        return Ok(None);
    };
    let cost=p.data.len().saturating_add(128);
    let pixels = ::image::RgbaImage::from_raw(p.width, p.height, p.data)
        .ok_or_else(|| anyhow::anyhow!("Invalid animation frame buffer"))?;
    let image=Arc::new(RenderImage::new(vec![::image::Frame::new(pixels)]));
    if state.budget>0 && rf_player::available_memory()<(2<<30){state.frames.clear();state.bytes=0;state.budget=0;}
    if state.budget>0 && !cancel.load(Ordering::Relaxed) && state.bytes.saturating_add(cost)<=state.budget{state.bytes+=cost;state.frames.insert(index,(image.clone(),delay,cost));}
    Ok(Some((image,delay)))
}

impl MediaApp {
    pub(super) fn seek_animation(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(stream) = &self.photo_view.animation_stream else {
            return;
        };
        let decoder = stream.decoder.clone();
        let codec = stream.codec;
        let cancel = Cancel::new();
        let flag = cancel.0.clone();
        let job = cx.background_spawn(async move { decode(decoder, codec, index, &flag) });
        self.photo_animation = Some(cx.spawn(async move |this, cx| {
            let _cancel = cancel;
            let frame = job.await;
            let _ = this.update(cx, |this, cx| {
                this.accept_stream_frame(index, frame, cx);
            });
        }));
    }

    fn accept_stream_frame(
        &mut self,
        index: usize,
        result: anyhow::Result<Option<(Arc<RenderImage>, u32)>>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(stream) = &mut self.photo_view.animation_stream else {
            return false;
        };
        match result {
            Ok(Some((image, delay))) => {
                stream.current_delay = delay;
                self.present_photo_frame(index, image, cx);
                true
            }
            Ok(None) => false,
            Err(error) => {
                self.photo_view.frames_paused = true;
                self.message = Some(
                    format!(
                        "Animated {} could not read frame {}: {error}",
                        stream.codec,
                        index + 1
                    )
                    .into(),
                );
                cx.notify();
                false
            }
        }
    }

    pub(super) fn play_animation_stream(&mut self, restart: bool, cx: &mut Context<Self>) {
        let Some(stream) = &mut self.photo_view.animation_stream else {
            return;
        };
        if restart {
            stream.completed = 0;
            stream.finished = false;
        }
        if let Some(starts) = stream.clock.clone() {
            let index = if restart { 0 } else { self.photo_view.frame_index };
            let next = if restart { 0 } else { index + 1 };
            let loops = stream.loop_plays.map(|n| n.saturating_sub(stream.completed));
            let mut clock = AnimationClock::new(starts, index, next, loops);
            let decoder = stream.decoder.clone();
            let codec = stream.codec;
            let cancel = Cancel::new();
            self.photo_animation = Some(cx.spawn(async move |this,cx| {
                let mut previous = index;
                loop {
                    let (index, wait) = clock.next();
                    let job = index.map(|index| {
                        let decoder=decoder.clone();
                        let flag=cancel.0.clone();
                        cx.background_executor().spawn(async move { decode(decoder,codec,index,&flag) })
                    });
                    if !wait.is_zero() { cx.background_executor().timer(wait).await; }
                    let result = if let Some(job) = job { Some(job.await) } else { None };
                    if !this.update(cx, |this,cx| {
                        if this.page != Page::Images || this.expanded || this.photo_view.frames_paused { return false; }
                        let Some(stream)=this.photo_view.animation_stream.as_mut() else { return false; };
                        if let (Some(index),Some(frame))=(index,result) {
                            if index < previous { stream.completed = stream.completed.saturating_add(1); }
                            previous = index;
                            this.accept_stream_frame(index,frame,cx)
                        } else {
                            stream.finished = true;
                            this.photo_view.frames_paused = true;
                            cx.notify();
                            false
                        }
                    }).unwrap_or(false) { break; }
                }
            }));
            return;
        }
        let decoder = stream.decoder.clone();
        let codec = stream.codec;
        let cancel = Cancel::new();
        let mut restart = restart;
        self.photo_animation = Some(cx.spawn(async move |this, cx| {
            let cancel = cancel;
            let mut deadline = Instant::now();
            loop {
                let state = this
                    .update(cx, |this, cx| {
                        if this.page != Page::Images
                            || this.expanded
                            || this.photo_view.frames_paused
                        {
                            return None;
                        }
                        let stream = this.photo_view.animation_stream.as_mut()?;
                        if restart {
                            return Some((0, 0, false));
                        }
                        let index = this.photo_view.frame_index + 1;
                        let end = index == stream.count;
                        if end && stream.loop_plays.is_some_and(|n| stream.completed + 1 >= n) {
                            return Some((index, stream.current_delay, true));
                        }
                        let _ = cx;
                        Some((if end { 0 } else { index }, stream.current_delay, false))
                    })
                    .ok()
                    .flatten();
                let Some((index, delay, finished)) = state else {
                    break;
                };
                let job = if finished {
                    None
                } else {
                    let decoder = decoder.clone();
                    let flag = cancel.0.clone();
                    Some(
                        cx.background_executor()
                            .spawn(async move { decode(decoder, codec, index, &flag) }),
                    )
                };
                deadline += Duration::from_millis(u64::from(delay));
                // Predecode during the display interval. Ignore minor timer jitter but
                // rebase on stalls so the animation never races to catch up.
                let wait = deadline.saturating_duration_since(Instant::now());
                if !wait.is_zero() {
                    cx.background_executor().timer(wait).await;
                }
                let frame = if let Some(job) = job {
                    Some(job.await)
                } else {
                    None
                };
                let now = Instant::now();
                if now.saturating_duration_since(deadline) > Duration::from_millis(20) {
                    deadline = now;
                }

                if !this
                    .update(cx, |this, cx| {
                        if this.page != Page::Images
                            || this.expanded
                            || this.photo_view.frames_paused
                        {
                            return false;
                        }
                        let Some(stream) = &mut this.photo_view.animation_stream else {
                            return false;
                        };
                        if let Some(frame) = frame {
                            if index == 0 && !restart {
                                stream.completed = stream.completed.saturating_add(1);
                            }
                            this.accept_stream_frame(index, frame, cx)
                        } else {
                            stream.finished = true;
                            this.photo_view.frames_paused = true;
                            cx.notify();
                            false
                        }
                    })
                    .unwrap_or(false)
                {
                    break;
                }
                restart = false;
            }
        }));
    }
}
