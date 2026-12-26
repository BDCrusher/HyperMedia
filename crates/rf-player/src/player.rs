//! Oynatıcı: saat iş parçacığı (ses besleme + konum) ve çözme iş parçacığı (önde 8 karelik kuyruk).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::audio_out::AudioSink;
use crate::clock::Clock;
#[path="lyric_clock_sample.rs"] mod lyric_clock_sample;
use lyric_clock_sample::ClockSample;
use crate::diagnostics as diag;
use crate::source::{Frame, Media};
use crate::presentation::{Presentation, PresentationFrame};
#[cfg(windows)]
use crate::presentation::{VideoSurfaceSource, try_surface};
use filmcraft_time::Tick;

/// Çözücünün önde tuttuğu kare sayısı.
const AHEAD: usize = 8;
// Keep the playback queue small for 4K/high-bit-depth frames; the codec's own DPB is separate.
// Two frames are required so the consumer can advance without dropping the displayed frame.
const AHEAD_BYTES: usize = 40 * 1024 * 1024;

fn ahead_frames(frame_bytes: usize) -> usize {
    (AHEAD_BYTES / frame_bytes.max(1)).clamp(2, AHEAD)
}

pub(super) fn frame_bytes(frame: &Frame) -> usize {
    use crate::source::Planes;
    let planar = |lengths: [usize; 3], alpha: usize, sample_bytes: usize| {
        lengths.into_iter().sum::<usize>().saturating_add(alpha).saturating_mul(sample_bytes)
    };
    match &frame.planes {
        Planes::Yuv8 { planes, alpha, .. } => planar(planes.each_ref().map(|p| p.len()), alpha.as_ref().map_or(0, |p| p.len()), 1),
        Planes::Yuv16 { planes, alpha, .. } => planar(planes.each_ref().map(|p| p.len()), alpha.as_ref().map_or(0, |p| p.len()), 2),
        Planes::Rgba8(data) => data.len(),
        Planes::RgbaF32(data) => data.len().saturating_mul(4),
    }
}
/// Bir seferde çözülen ses karesi.
const AUDIO_CHUNK: usize = 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlayerState {
    pub playing: bool,
    /// Saniye.
    pub position: f64,
    pub duration: f64,
    pub ended: bool,
}

#[derive(Default)]
struct Ctl {
    // Requested playback and actual device/clock playback are separate. A pause
    // is not advertised until the clock worker has stopped and published its final position.
    playing: bool,
    clock_playing: bool,
    looping: bool,
    volume: f32,
    speed: f64,
    audio_track: usize,
    audio_delay_ms: i32,
    muted: bool,
    position: f64,
    lyric_sample: Option<ClockSample>,
    ended: bool,
    /// Saat iş parçacığının uygulayacağı atlama.
    seek: Option<f64>,
    frame_cursor: Option<Tick>,
    #[cfg(windows)]
    surface_fallback: Option<Tick>,
    #[cfg(windows)]
    surface_disabled: bool,
    /// Her atlamada artar: çözücü kuyruğunu atıp yeni konumdan başlar.
    generation: u64,
}

struct QueuedFrame {
    frame: PresentationFrame,
    generation: u64,
    // Filled only during diagnostics; this is queue insertion, not raw decoder completion.
    enqueued: Option<Instant>,
}

/// Keep every actual PTS. If and only if the checked sequence is an exact
/// arithmetic progression, store its first/step/length instead of a heap Vec.
/// Variable timing and the opt-in full decoded cache retain the original list.
enum FrameIndex {
    Explicit(Vec<Tick>),
    Uniform { first: Tick, step: i64, len: usize, last: Tick },
}
impl FrameIndex {
    fn new(times: Vec<Tick>, keep_explicit: bool) -> Self {
        if !keep_explicit && times.len() >= 2 {
            let first = times[0];
            if let Some(step) = times[1].0.checked_sub(first.0).filter(|&s| s > 0)
                && let Ok(count) = i64::try_from(times.len() - 1)
                && let Some(span) = step.checked_mul(count)
                && let Some(last) = first.0.checked_add(span)
                && times.last().is_some_and(|&p| p == Tick(last))
                && times.windows(2).all(|p| p[1].0.checked_sub(p[0].0) == Some(step))
            {
                return Self::Uniform { first, step, len: times.len(), last: Tick(last) };
            }
        }
        Self::Explicit(times)
    }
    fn heap_bytes(&self)->usize {match self{Self::Explicit(v)=>v.capacity().saturating_mul(std::mem::size_of::<Tick>()),Self::Uniform{..}=>0}}
    fn is_empty(&self) -> bool { matches!(self,Self::Explicit(v) if v.is_empty()) }
    fn explicit(&self) -> &[Tick] {
        match self { Self::Explicit(v) => v, Self::Uniform { .. } => &[] }
    }
    fn get(&self, ordinal: usize) -> Option<Tick> {
        match self {
            Self::Explicit(v) => v.get(ordinal).copied(),
            Self::Uniform { first, step, len, .. } if ordinal < *len =>
                Some(Tick(first.0 + *step * ordinal as i64)),
            Self::Uniform { .. } => None,
        }
    }
    fn current(&self, at: Tick) -> usize {
        match self {
            Self::Explicit(v) => v.partition_point(|&pts| pts <= at).saturating_sub(1),
            Self::Uniform { first, step, len, last } => {
                if at <= *first { 0 }
                else if at >= *last { len-1 }
                else { ((at.0-first.0) / *step) as usize }
            }
        }
    }
    fn at_or_before(&self, at: Tick) -> Option<Tick> { self.get(self.current(at)) }
    fn adjacent(&self, anchor: Tick, forward: bool) -> Option<Tick> {
        let current = self.current(anchor);
        let ordinal = if forward { current.checked_add(1)? } else { current.checked_sub(1)? };
        self.get(ordinal)
    }
}

struct Shared {
    ctl: Mutex<Ctl>,
    queue: Mutex<VecDeque<QueuedFrame>>,
    current: Mutex<Option<Presentation>>,
    indexed_frames: OnceLock<FrameIndex>,
    index_bytes: (usize,usize),
    native_index_bytes: AtomicUsize,
    stop: AtomicBool,
    video_wake: Wake,
    clock_wake: Wake,
    duration: f64,
    frame_dur: f64,
    audio_labels: Vec<String>,
    high_resources:bool,
}

// An epoch closes the gap between reading a command/queue and sleeping. Unlike thread::park,
// no library code running in the worker can accidentally consume our notification.
struct Wake {
    epoch: Mutex<u64>,
    ready: Condvar,
    #[cfg(windows)] command_event:Option<std::os::windows::io::OwnedHandle>,
}

#[cfg(windows)]
#[link(name="kernel32")]
unsafe extern "system"{
    fn CreateEventW(attrs:*const std::ffi::c_void,manual:i32,initial:i32,name:*const u16)->isize;
    fn SetEvent(event:isize)->i32;
    fn WaitForMultipleObjects(count:u32,handles:*const isize,all:i32,timeout:u32)->u32;
}
impl Default for Wake { fn default()->Self{Self::new(false)} }
impl Wake {
    fn new(audio_event:bool)->Self{
        #[cfg(windows)]
        let command_event=if audio_event && std::env::var("HYPERMEDIA_TEST_AUDIO_EVENT_WAIT").as_deref()!=Ok("0"){
            use std::os::windows::io::{OwnedHandle,FromRawHandle};
            // SAFETY: private unnamed auto-reset event, no user settings.
            let h=unsafe{CreateEventW(std::ptr::null(),0,0,std::ptr::null())};
            (h!=0).then(||unsafe{OwnedHandle::from_raw_handle(h as *mut std::ffi::c_void)})
        }else{None};
        Self{epoch:Mutex::new(0),ready:Condvar::new(),#[cfg(windows)] command_event}
    }
}
impl Wake {
    #[cfg(windows)]
    fn wait_audio_event(&self,ticket:u64,ready:usize)->bool{
        use std::os::windows::io::AsRawHandle;
        let Some(command)=self.command_event.as_ref() else{return false};
        if self.ticket()!=ticket{return true}
        let handles=[command.as_raw_handle() as isize,ready as isize];
        // SAFETY: both handles remain owned during the bounded wait;
        // command event closes the gap between epoch check and waiting.
        let result=unsafe{WaitForMultipleObjects(2,handles.as_ptr(),0,20)};
        match result{
            0=>{diag::count("audio.event_command_wake",1);true}
            1=>{diag::count("audio.device_ready_wake",1);true}
            258=>{diag::count("audio.device_ready_timeout",1);true}
            _=>false,
        }
    }
    fn ticket(&self) -> u64 {
        *lock(&self.epoch)
    }

    fn notify(&self) {
        let mut epoch = lock(&self.epoch);
        *epoch = epoch.wrapping_add(1);
        self.ready.notify_one();
        #[cfg(windows)]
        if let Some(h)=&self.command_event{
            use std::os::windows::io::AsRawHandle;
            // SAFETY: this event stays alive through the wake object.
            unsafe{SetEvent(h.as_raw_handle() as isize);}
        }
    }

    fn wait(&self, ticket: u64, timeout: Option<Duration>) {
        let e = lock(&self.epoch);
        if let Some(timeout) = timeout {
            let _wait = self.ready.wait_timeout_while(e, timeout, |epoch| *epoch == ticket);
        } else {
            let _wait = self.ready.wait_while(e, |epoch| *epoch == ticket);
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Player {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Player {
    pub fn new(media: Media, sink: Box<dyn AudioSink>) -> Player {
        Self::with_audio_factory(media, false, move || sink, #[cfg(windows)] None)
    }

    /// Open the output device on the audio worker, without blocking the UI or
    /// the independent video decoder. Silent clips need no output device.
    pub fn new_lazy_audio(
        media: Media,
        open: impl FnOnce() -> Box<dyn AudioSink> + Send + 'static,
    ) -> Player {
        Self::with_lazy_audio_inner(media,false,open,#[cfg(windows)] None)
    }
    pub fn new_lazy_audio_resource_mode(media: Media, high_resources:bool, open:impl FnOnce()->Box<dyn AudioSink>+Send+'static)->Player{
        Self::with_lazy_audio_inner(media, high_resources, open, #[cfg(windows)] None)
    }

    #[cfg(windows)]
    pub fn new_lazy_audio_with_surfaces(
        media: Media,
        open: impl FnOnce() -> Box<dyn AudioSink> + Send + 'static,
        producer: Box<dyn FnOnce() -> Option<Box<dyn VideoSurfaceSource>> + Send>,
    ) -> Player {
        Self::with_lazy_audio_inner(media,false,open,Some(producer))
    }

    fn with_lazy_audio_inner(
        media: Media,
        high_resources:bool,
        open: impl FnOnce() -> Box<dyn AudioSink> + Send + 'static,
        #[cfg(windows)] producer: Option<Box<dyn FnOnce() -> Option<Box<dyn VideoSurfaceSource>> + Send>>,
    ) -> Player {
        let has_audio = media.info().has_audio();
        Self::with_audio_factory(media, high_resources, move || {
            if has_audio {
                let started = diag::timer();
                let sink = open();
                if let Some(at) = started { diag::since("video.audio_output_open_wall", at); }
                sink
            } else {
                diag::count("video.audio_output_unneeded", 1);
                Box::new(crate::NullSink::new(48_000, 2))
            }
        }, #[cfg(windows)] producer)
    }

    fn with_audio_factory(
        media: Media,
        high_resources:bool,
        sink: impl FnOnce() -> Box<dyn AudioSink> + Send + 'static,
        #[cfg(windows)] producer: Option<Box<dyn FnOnce() -> Option<Box<dyn VideoSurfaceSource>> + Send>>,
    ) -> Player {
        let info = media.info();
        let fps = info.video.as_ref().map(|v| v.frame_rate.as_f64()).filter(|f| *f > 0.0).unwrap_or(25.0);
        let shared = Arc::new(Shared {
            ctl: Mutex::new(Ctl { volume: 1.0, speed: 1.0, ..Default::default() }),
            queue: Mutex::new(VecDeque::new()),
            current: Mutex::new(None),
            indexed_frames: OnceLock::new(),
            index_bytes: media.diagnostic_index_bytes(),
            native_index_bytes: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            video_wake: Wake::default(),
            clock_wake: Wake::new(!info.has_video() && info.has_audio()),
            high_resources,
            duration: media.duration(),
            frame_dur: 1.0 / fps,
            audio_labels: info.audio_streams.iter().map(|stream| format!("{} · {} ch", stream.codec.to_uppercase(), stream.channels)).collect(),
        });
        let mut threads = Vec::new();
        if info.has_video() {
            let (s, m) = (shared.clone(), media.clone());
            threads.push(std::thread::Builder::new().name("player-video".into()).spawn(move || video_loop(&s, &m, #[cfg(windows)] producer.and_then(|create|create()))).expect("player video thread"));
        }
        let s = shared.clone();
        threads.push(std::thread::Builder::new().name("player-clock".into()).spawn(move || {
            if !s.stop.load(Ordering::Relaxed) {
                clock_loop(&s, &media, sink());
            }
        }).expect("player clock thread"));
        Player { shared, threads }
    }

    pub fn play(&mut self) {
        let mut c = lock(&self.shared.ctl);
        if c.ended || (self.shared.duration > 0.0 && c.position >= self.shared.duration) {
            c.seek = Some(0.0);
            c.position = 0.0;
            c.lyric_sample = None;
            c.generation += 1;
            c.ended = false;
        }
        c.frame_cursor = None;
        #[cfg(windows)]
        {c.surface_fallback=None;}
        c.playing = true;
        self.shared.video_wake.notify();
        self.shared.clock_wake.notify();
    }

    pub fn pause(&mut self) {
        lock(&self.shared.ctl).playing = false;
        self.shared.clock_wake.notify();
    }

    pub fn seek(&mut self, t: f64) {
        let t = t.clamp(0.0, self.shared.duration.max(0.0));
        let mut c = lock(&self.shared.ctl);
        c.seek = Some(t);
        c.frame_cursor = None;
        #[cfg(windows)]
        {c.surface_fallback=None;}
        c.position = t;
        c.lyric_sample = None;
        c.generation += 1;
        c.ended = false;
        self.shared.video_wake.notify();
        self.shared.clock_wake.notify();
    }

    pub fn can_step_frame(&self, forward: bool) -> bool {
        let c = lock(&self.shared.ctl);
        self.adjacent_frame_to_display(&c, forward).is_some()
    }

    fn adjacent_frame_to_display(&self, c: &Ctl, forward: bool) -> Option<Tick> {
        if c.playing { return None; }
        let index = self.shared.indexed_frames.get()?;
        let shown = lock(&self.shared.current).as_ref()
            .filter(|shown|shown.generation==c.generation)
            .and_then(|shown|shown.frame.exact());
        let anchor = c.frame_cursor.or(shown).unwrap_or_else(|| Tick::from_seconds_f64(c.position));
        index.adjacent(anchor, forward)
    }

    /// Seek to the adjacent real presentation timestamp, only while paused.
    /// Returns the new position, or None for unsupported players or a frame boundary.
    pub fn step_frame(&mut self, forward: bool) -> Option<f64> {
        let mut c = lock(&self.shared.ctl);
        let target = self.adjacent_frame_to_display(&c, forward)?;
        let position = target.seconds();
        c.seek = Some(position);
        c.position = position;
        c.lyric_sample = None;
        c.generation = c.generation.wrapping_add(1);
        c.ended = false;
        c.frame_cursor = Some(target);
        #[cfg(windows)]
        {c.surface_fallback=None;}
        self.shared.video_wake.notify();
        self.shared.clock_wake.notify();
        Some(position)
    }

    pub fn set_loop(&mut self, on: bool) {
        lock(&self.shared.ctl).looping = on;
    }

    pub fn set_volume(&mut self, v: f32) {
        lock(&self.shared.ctl).volume = v.clamp(0.0, 1.0);
        self.shared.clock_wake.notify();
    }

    pub fn set_speed(&mut self, speed: f64) {
        if !speed.is_finite() { return; }
        let mut c = lock(&self.shared.ctl);
        let speed = speed.clamp(0.5, 2.0);
        if c.speed != speed { c.lyric_sample = None; }
        c.speed = speed;
        self.shared.clock_wake.notify();
    }

    pub fn audio_tracks(&self) -> &[String] { &self.shared.audio_labels }

    pub fn set_audio_track(&mut self, track: usize) -> bool {
        if track >= self.shared.audio_labels.len() { return false; }
        lock(&self.shared.ctl).audio_track = track;
        self.shared.clock_wake.notify();
        true
    }

    // Positive values delay the sound relative to the picture.
    pub fn set_audio_delay(&mut self, millis: i32) {
        lock(&self.shared.ctl).audio_delay_ms = millis.clamp(-10_000, 10_000);
        self.shared.clock_wake.notify();
    }

    pub fn set_mute(&mut self, on: bool) {
        lock(&self.shared.ctl).muted = on;
        self.shared.clock_wake.notify();
    }

    /// The command state is used for toggles and scrub intent; a pause may still
    /// be reaching the device even after the request has been queued.
    pub fn requested_playing(&self) -> bool {
        lock(&self.shared.ctl).playing
    }

    /// Explicit dev sampling only. CPU frame payloads can share decoder cache allocations;
    /// GPU surface dimensions are not allocations and are not counted as Rust heap.
    pub fn report_memory_metrics(&self){
        if !diag::enabled(){return}
        diag::gauge("memory.container_sample_tables_heap_bytes",self.shared.index_bytes.0 as u64);
        diag::gauge("memory.audio_packet_index_heap_bytes",self.shared.index_bytes.1 as u64);
        diag::gauge("memory.native_decode_order_heap_bytes",self.shared.native_index_bytes.load(Ordering::Relaxed) as u64);
        diag::gauge("memory.video_presentation_index_heap_bytes",self.shared.indexed_frames.get().map_or(0,FrameIndex::heap_bytes) as u64);
        let (queue_bytes,queue_allocation)={let q=lock(&self.shared.queue);(
            q.iter().filter_map(|f|match &f.frame{PresentationFrame::Cpu(x)=>Some(frame_bytes(x)),#[cfg(windows)] _=>None}).fold(0usize,usize::saturating_add),
            q.capacity().saturating_mul(std::mem::size_of::<QueuedFrame>()))};
        let current={let c=lock(&self.shared.current);c.as_ref().map_or(0,|f|match &f.frame{PresentationFrame::Cpu(x)=>frame_bytes(x),#[cfg(windows)] _=>0})};
        diag::gauge("memory.video_queue_cpu_referenced_bytes",queue_bytes as u64);
        diag::gauge("memory.video_queue_metadata_heap_bytes",queue_allocation as u64);
        diag::gauge("memory.video_current_cpu_referenced_bytes",current as u64);
    }
    pub fn state(&self) -> PlayerState {
        let c = lock(&self.shared.ctl);
        PlayerState { playing: transport_playing(c.playing, c.clock_playing, c.ended), position: c.position, duration: self.shared.duration, ended: c.ended }
    }

    /// Render-time audio clock. Unlike the transport slider, timed lyrics
    /// interpolate from the worker/device sample timestamp. Do not project
    /// before playback is acknowledged, while pausing/seeking, or after EOF.
    pub fn lyric_position(&self) -> f64 {
        let c = lock(&self.shared.ctl);
        let running = c.playing && c.clock_playing && !c.ended && c.seek.is_none();
        c.lyric_sample.filter(|s| s.speed == c.speed && s.position == c.position)
            .map_or(c.position, |sample| sample.project(Instant::now(), running, self.shared.duration))
    }

    /// Saat konumunda gösterilmesi gereken kare (yoksa en son gösterilen).
    pub fn current_frame(&self) -> Option<Arc<Frame>> {
        match self.current_presentation()?.frame {
            PresentationFrame::Cpu(f)=>Some(f),
            #[cfg(windows)]
            PresentationFrame::Surface(_)=>None,
        }
    }

    /// Renderer feedback for the currently selected lease only. Never seek or flush the
    /// audio clock here. Preserve the rejected frame's exact source presentation time.
    #[cfg(windows)]
    pub fn reject_surface(&self, failed:&Presentation)->bool {
        let PresentationFrame::Surface(ref rejected)=failed.frame else{return false;};
        let mut c=lock(&self.shared.ctl);
        if c.surface_disabled || failed.generation!=c.generation{return false;}
        let mut q=lock(&self.shared.queue);
        let mut cur=lock(&self.shared.current);
        if !cur.as_ref().is_some_and(|shown|shown.generation==failed.generation&&shown.frame.same(&failed.frame)){
            return false;
        }
        c.surface_disabled=true;
        c.surface_fallback=Some(rejected.pts);
        c.generation=c.generation.wrapping_add(1);
        if !c.playing{c.frame_cursor=Some(rejected.pts);}
        q.clear();
        *cur=None;
        self.shared.video_wake.notify();
        true
    }

    /// On a paused viewport change, republish the same exact picture at the new
    /// size. This is not a timeline seek: the audio clock and native history
    /// stay alive. Only the selected generation may request a replacement.
    #[cfg(windows)]
    pub fn refresh_paused_surface(&self, old: &Presentation) -> bool {
        let PresentationFrame::Surface(ref surface) = old.frame else { return false; };
        let mut c=lock(&self.shared.ctl);
        if c.playing || c.surface_disabled || old.generation!=c.generation {return false;}
        let mut q=lock(&self.shared.queue);
        let cur=lock(&self.shared.current);
        if !cur.as_ref().is_some_and(|shown| shown.generation==old.generation && shown.frame.same(&old.frame)) {
            return false;
        }
        c.frame_cursor=Some(surface.pts);
        c.generation=c.generation.wrapping_add(1);
        q.clear();
        // Keep the previous picture until the exact replacement is ready.
        self.shared.video_wake.notify();
        true
    }
    pub fn presentation_generation(&self) -> u64 { lock(&self.shared.ctl).generation }

    pub fn current_presentation(&self) -> Option<Presentation> {
        let c = lock(&self.shared.ctl);
        let (pos, generation, cursor) = (c.position, c.generation, c.frame_cursor);
        let eps = self.shared.frame_dur * 0.5;
        let mut q = lock(&self.shared.queue);
        let mut popped = false;
        // Keep the old display until its replacement is ready, but discard queued
        // work tagged for any earlier seek before checking new timestamps.
        while q.front().is_some_and(|f|f.generation!=generation) {
            q.pop_front();
            popped=true;
        }
        let recording = diag::enabled();
        // A queued picture we already handed to the viewer is not a missed selection.
        let mut cur = lock(&self.shared.current);
        let mut unselected = 0u64;
        while q.len() >= 2 && q[1].frame.pts() <= pos + eps {
            if let Some(removed) = q.pop_front()
                && recording && cur.as_ref().is_none_or(|seen| !seen.frame.same(&removed.frame))
            {
                unselected += 1;
            }
            popped = true;
        }
        if popped {
            self.shared.video_wake.notify();
        }
        if unselected != 0 { diag::count("video.queue_not_selected", unselected); }
        if let Some(f) = q.front().filter(|f| cursor.map_or(f.frame.pts() <= pos + eps, |at| f.frame.exact() == Some(at))) {
            if recording && cur.as_ref().is_none_or(|seen| !seen.frame.same(&f.frame)) {
                if let Some(at) = f.enqueued { diag::since("video.queue_to_selection_wall", at); }
            }
            // Retain the old picture while a replacement seek is in flight, but never
            // relabel it as the new generation's anchor.
            if q.front().is_some_and(|queued| queued.generation == generation) {
                *cur = Some(Presentation{generation,frame:f.frame.clone()});
            }
        }
        if recording {
            if q.is_empty() { diag::count("video.frame_lookups_queue_empty", 1); }
            else if q.front().is_some_and(|f| f.frame.pts() > pos + eps) {
                diag::count("video.frame_lookups_queue_ahead", 1);
            }
        }
        cur.clone()
    }
}

/// The current picture is the last actual PTS at or before the anchor, not a
/// nominal frame interval. Before the first picture it displays the first one.
#[cfg(test)]
fn adjacent_frame(index: &[Tick], anchor: Tick, forward: bool) -> Option<Tick> {
    let current = index.partition_point(|&pts| pts <= anchor).saturating_sub(1);
    let target = if forward { current.checked_add(1)? } else { current.checked_sub(1)? };
    index.get(target).copied()
}

impl Drop for Player {
    /// İş parçacıkları beklenmez (biri büyük bir dosyada uzun bir atlamanın içinde olabilir;
    /// pencere kapanırken arayüz donmasın): durma işareti verilir, kendi paylaşımlarıyla biterler.
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.video_wake.notify();
        self.shared.clock_wake.notify();
        self.threads.clear();
    }
}

fn video_loop(s: &Shared, media: &Media, #[cfg(windows)] mut producer:Option<Box<dyn VideoSurfaceSource>>) {
    #[cfg(windows)]
    s.native_index_bytes.store(producer.as_ref().map_or(0,|p|p.diagnostic_index_heap_bytes()),Ordering::Relaxed);
    let fd = s.frame_dur;
    // Build the lightweight index on the decode worker, never on the GUI thread.
    let indexed = !s.indexed_frames.get_or_init(|| FrameIndex::new(media.presentation_index(),s.high_resources)).is_empty();
    // A timeline may legally seek to duration, but media samples occupy
    // [0, duration). Keep the clock at the chosen endpoint and request the
    // final picture just inside the file. Also cap nominal midpoint requests:
    // the last sample can be shorter than the nominal frame interval.
    let tail = filmcraft_time::Tick(media.info().duration.0.saturating_sub(1).max(0))
        .seconds().min(s.duration.next_down().max(0.0));
    let mut seen_gen = u64::MAX;
    let mut next = 0.0f64;
    let mut ahead = AHEAD;
    let mut cache=crate::resource_cache::VideoCache::new(s.high_resources && indexed,media);
    let mut backend = None;
    let source_codec = media.info().video.as_ref().map(|m| diag::normalized_codec(&m.codec));
    while !s.stop.load(Ordering::Relaxed) {
        let ticket = s.video_wake.ticket();
        if s.stop.load(Ordering::Relaxed) { break; }
        let (g, pos, playing, frame_cursor) = {
            let c = lock(&s.ctl);
            (c.generation, c.position, c.playing, c.frame_cursor)
        };
        #[cfg(windows)]
        let fallback={
            let c=lock(&s.ctl);
            if c.generation!=g {continue;}
            if c.surface_disabled && producer.is_some() {
                producer=None;
                s.native_index_bytes.store(0,Ordering::Relaxed);
            }
            c.surface_fallback
        };
        #[cfg(not(windows))]
        let fallback:Option<Tick>=None;
        let new_seek = g != seen_gen;
        let seeking_end = new_seek && pos >= s.duration && s.duration > 0.0;
        if new_seek {
            seen_gen = g;
            lock(&s.queue).clear();
            next = pos.min(tail);
        }
        // Geride kaldıysak geç kareleri hiç çözmeden atla.
        if next + fd < pos {
            if diag::enabled() {
                diag::count("video.late_request_slots_skipped", ((pos-next)/fd).floor() as u64);
            }
            next = pos;
        }
        let full = lock(&s.queue).len() >= if playing { ahead } else { 1 };
        if full || (next >= s.duration && !seeking_end) {
            cache.release_if_pressure();
            if cache.warm_one(media,s.indexed_frames.get().map(FrameIndex::explicit).unwrap_or(&[])){continue;}
            s.video_wake.wait(ticket,if cache.enabled(){Some(Duration::from_millis(500))}else{None});
            continue;
        }
        let idx = (next / fd + 1e-6).floor();
        let probe = diag::timer().map(|t| (t, filmcraft_codecs::hw::hw_stats()));
        if probe.is_none() { backend = None; }
        let target = if seeking_end { tail } else { ((idx + 0.5) * fd).min(tail) };
        let exact = fallback.or(frame_cursor).or_else(|| {
            (new_seek && indexed)
                .then(|| Tick::from_seconds_f64(pos.min(tail)))
        });
        #[cfg(windows)]
        let surface=if producer.is_some(){
            let at=exact.unwrap_or_else(||Tick::from_seconds_f64(target));
            let expected=s.indexed_frames.get().and_then(|index|
                index.at_or_before(at));
            let result=try_surface(&mut producer,expected,seen_gen);
            if producer.is_none(){s.native_index_bytes.store(0,Ordering::Relaxed);}
            result
        }else{None};
        #[cfg(not(windows))]
        let surface:Option<PresentationFrame>=None;
        let native=surface.is_some();
        let result=match surface {
            Some(f)=>Ok(f),
            None=>{
                // If the abandoned producer became obsolete during the attempt, do
                // not start a CPU decode for that obsolete generation.
                if lock(&s.ctl).generation!=seen_gen{continue;}
                let request=exact.unwrap_or_else(||Tick::from_seconds_f64(target));
                let cpu=if let Some(frame)=cache.get(media,request,exact.is_some()){diag::count("video.performance_cache_hit",1);Ok(frame)}else if let Some(at)=exact{media.exact_frame_at(at)}else{media.frame_at(target)};
                cpu.map(|mut f|{
                    if !f.pts.is_finite()||f.pts<0.0{f.pts=idx*fd;}
                    cache.remember(&f,request);
                    PresentationFrame::Cpu(Arc::new(f))
                })
            }
        };
        if let Some((started, before)) = probe {
            diag::since("video.frame_request_wall", started);
            let after = filmcraft_codecs::hw::hw_stats();
            // These stats are process-wide and can include a concurrent first-frame probe.
            if after.fallbacks > before.fallbacks {
                diag::label("video.fallback_reason", "Hardware decoder failed during playback");
                backend = None;
            } else if after.declined > before.declined {
                diag::label("video.fallback_reason", "Hardware decoder unavailable or declined this stream");
            }
            let candidate = if native { "Native GPU surface" }
                else if after.frames > before.frames { "Media Foundation hardware (FilmCraft)" }
                else if after.fallbacks > before.fallbacks || after.declined > before.declined
                    || result.is_ok() && (after.sessions == 0 || !matches!(source_codec, Some("HEVC" | "AV1"))) {
                        "Software or native frame reader (FilmCraft)"
                    } else { "" };
            if !candidate.is_empty() && backend != Some(candidate) {
                diag::label("video.backend", candidate);
                backend = Some(candidate);
            }
        }
        let Ok(f) = result else {
            if probe.is_some() { diag::count("video.frame_request_failed", 1); }
            next = if seeking_end { s.duration } else { (idx + 1.0) * fd };
            // A corrupt/unsupported frame must not turn decoder failure into a busy loop.
            s.video_wake.wait(ticket, if frame_cursor.is_some() { None }
                else { Some(Duration::from_millis(if playing { 4 } else { 33 })) });
            continue;
        };
        // The shared texture ring has three outputs; reserve a lease for the
        // compositor and keep at most two queued/selected pictures.
        ahead = if native {2}else{ahead_frames(f.bytes())};
        // Lock in the same order as selection. Generation check and enqueue
        // are atomic with respect to seek/step changes.
        let mut ctl=lock(&s.ctl);
        if ctl.generation == seen_gen {
            let mut q = lock(&s.queue);
            if q.back().is_none_or(|b| b.frame.pts() < f.pts()) {
                q.push_back(QueuedFrame { frame: f, generation: seen_gen, enqueued: probe.is_some().then(Instant::now) });
                #[cfg(windows)]
                {ctl.surface_fallback=None;}
                if probe.is_some() {
                    diag::count("video.player_frames_queued", 1);
                    diag::gauge("video.player_queue_bytes", q.iter().map(|f| f.frame.bytes() as u64).sum());
                    diag::gauge("video.player_queue_frames", q.len() as u64);
                }
            }
        } else if probe.is_some() {
            diag::count("video.request_discarded_on_seek", 1);
        }
        next = if seeking_end { s.duration } else { (idx + 1.0) * fd };
    }
}

/// `src` içindeki `from` kanallı araya karışık sesi `to` kanala çevirir.
fn map_channels(src: &[f32], from: usize, to: usize) -> Vec<f32> {
    if from == to || from == 0 {
        return src.to_vec();
    }
    let frames = src.len() / from;
    let mut out = Vec::with_capacity(frames * to);
    for f in src.chunks_exact(from) {
        if from == 1 {
            out.extend(std::iter::repeat_n(f[0], to));
        } else if to == 2 && from >= 6 {
            // 5.1 → stereo (FL FR C LFE BL BR)
            let k = std::f32::consts::FRAC_1_SQRT_2;
            let norm = 1.0 / (1.0 + 2.0 * k);
            out.push((f[0] + k * f[2] + k * f[4]) * norm);
            out.push((f[1] + k * f[2] + k * f[5]) * norm);
        } else {
            out.extend((0..to).map(|c| if c < from { f[c] } else { 0.0 }));
        }
    }
    out
}

fn map_owned_channels(src: Vec<f32>, from: usize, to: usize, owned:bool) -> Vec<f32> {
    if owned && (from==to || from==0) { src } else { map_channels(&src,from,to) }
}
#[cfg(windows)]
fn audio_coalesce_delay(queued:Option<u32>,rate:u32,requested_ms:u64)->Option<Duration> {
    // Only sleep intentionally when there is enough actual queued audio to
    // cover the sleep and at least 40 ms of cushion. Never coalesce beyond 25 ms.
    if rate==0 || !(10..=25).contains(&requested_ms){return None}
    let min_frames=(u64::from(rate)*(requested_ms+40)).div_ceil(1000);
    (u64::from(queued?)>=min_frames).then(||Duration::from_millis(requested_ms))
}
// A requested start is responsive, but a pause is acknowledged only once
// the device is stopped. The position and acknowledgement use the same lock.
fn transport_playing(requested: bool, actual: bool, ended: bool) -> bool {
    !ended && (requested || actual)
}

fn audio_position(anchor: f64, anchor_played: u64, played: u64, rate: u32, speed: f64) -> f64 {
    anchor + played.saturating_sub(anchor_played) as f64 / f64::from(rate.max(1)) * speed
}

fn clock_loop(s: &Shared, media: &Media, mut sink: Box<dyn AudioSink>) {
    let has_audio = media.info().has_audio();
    let owned = !media.info().has_video() && crate::source::owned_buffer_enabled();
    static REUSE:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
    let reuse=owned&&!s.high_resources&&*REUSE.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_AUDIO_REUSE_INTERLEAVED").as_deref()==Some(std::ffi::OsStr::new("1")));
    static AUDIO_ONLY_CHUNK:std::sync::OnceLock<usize>=std::sync::OnceLock::new();
    let chunk=if !media.info().has_video() && !s.high_resources {
        *AUDIO_ONLY_CHUNK.get_or_init(||std::env::var("HYPERMEDIA_TEST_AUDIO_CHUNK").ok().and_then(|n|n.parse::<usize>().ok()).filter(|n|matches!(n,1024|2048|4096|8192)).unwrap_or(AUDIO_CHUNK))
    }else{AUDIO_CHUNK};
    let rate = sink.sample_rate();
    #[cfg(windows)] let coalesce_ms=if has_audio&&!media.info().has_video()&&!s.high_resources{
        std::env::var("HYPERMEDIA_TEST_AUDIO_COALESCE_MS").ok().and_then(|v|v.parse::<u64>().ok()).filter(|n|(10..=25).contains(n)).unwrap_or(0)
    }else{0};
    let out_ch = sink.channels() as usize;
    // Saat çapası: medya zamanı `anchor` iken ses sayacı `anchor_played` ya da duvar saati `anchor_at`.
    let mut anchor = 0.0f64;
    let mut anchor_played = sink.played_frames();
    let mut anchor_at: Option<Instant> = None;
    let mut next_sample: i64 = 0;
    let mut pending: Vec<f32> = Vec::new();
    let mut pending_offset=0usize;
    let mut resource_audio=crate::resource_cache::AudioCache::new(s.high_resources,rate);
    let mut playing = false;
    let mut applied_volume = -1.0f32;
    let mut applied_speed = 1.0;
    let mut requested_speed = 1.0;
    let mut tempo: Option<crate::tempo::Tempo> = None;
    let mut applied_track = 0;
    let mut applied_delay = 0;
    sink.pause(true);
    while !s.stop.load(Ordering::Relaxed) {
        let ticket = s.clock_wake.ticket();
        if s.stop.load(Ordering::Relaxed) { break; }
        let (want_play, seek, looping, vol, speed, track, delay) = {
            let mut c = lock(&s.ctl);
            (c.playing, c.seek.take(), c.looping, if c.muted { 0.0 } else { c.volume }, c.speed, c.audio_track, c.audio_delay_ms)
        };
        if vol != applied_volume {
            sink.set_volume(vol);
            applied_volume = vol;
        }
        let pos_now = |sink: &dyn AudioSink, anchor_at: Option<Instant>, anchor: f64, anchor_played: u64, speed: f64| -> f64 {
            // No wall or device counter is allowed to move a paused timeline.
            // In particular a stopped device can still settle its last clock report.
            let Some(anchor_at) = anchor_at else { return anchor; };
            if has_audio {
                audio_position(anchor, anchor_played, sink.played_frames(), rate, speed)
            } else {
                anchor + Clock::wall(anchor_at).now() * speed
            }
        };
        let seek = if (speed - requested_speed).abs() > f64::EPSILON || track != applied_track || delay != applied_delay {
            let position = pos_now(&*sink, anchor_at, anchor, anchor_played, applied_speed);
            applied_speed = speed;
            requested_speed = speed;
            applied_track = track;
            applied_delay = delay;
            Some(seek.unwrap_or(position).clamp(0.0, s.duration))
        } else { seek };
        let transition = want_play != playing;
        // A pause+seek (notably a scrub) must land exactly at the requested
        // time. Stop before flushing; otherwise flush restarts WASAPI for a
        // scrap of time before the pending pause is applied.
        if seek.is_some() && !want_play && playing {
            sink.pause(true);
            playing = false;
        }
        if let Some(t) = seek {
            sink.flush();
            pending.clear();
            pending_offset=0;
            anchor = t;
            anchor_played = sink.played_frames();
            anchor_at = playing.then(Instant::now);
            next_sample = (t * f64::from(rate)).round() as i64;
            tempo = (has_audio && out_ch > 0 && (applied_speed - 1.0).abs() > f64::EPSILON)
                .then(|| crate::tempo::Tempo::new(rate, out_ch, applied_speed, t, s.duration, applied_delay));
        }
        if want_play != playing {
            if want_play {
                // Resume exactly at the published pause anchor: never accrue
                // counter changes from the stopped interval.
                anchor_played = sink.played_frames();
                anchor_at = Some(Instant::now());
                sink.pause(false);
            } else {
                // Stop first, then read the same final device sample count for
                // the frozen time and the next anchor.
                sink.pause(true);
                if has_audio {
                    let stopped = sink.played_frames();
                    anchor = audio_position(anchor, anchor_played, stopped, rate, applied_speed);
                    anchor_played = stopped;
                } else {
                    anchor = pos_now(&*sink, anchor_at, anchor, anchor_played, applied_speed);
                }
                anchor = anchor.clamp(0.0, s.duration.max(0.0));
                anchor_at = None;
            }
            playing = want_play;
        }
        if transition || seek.is_some() {
            let mut c = lock(&s.ctl);
            c.clock_playing = playing;
            c.lyric_sample = None;
            // Do not overwrite a newer explicit seek, but otherwise publish
            // the final pause time atomically with its acknowledgement.
            if !playing && c.seek.is_none() {
                c.position = anchor;
            }
        }
        if playing && let Some(info) = media.info().audio_streams.get(track) {
            let channels = info.channels.max(1) as usize;
            loop {
                if pending.is_empty() && let Some(stretcher) = &mut tempo {
                    if !stretcher.next(&mut pending, |source_sample, frames| {
                        resource_audio.read(media,track,source_sample,frames)
                            .map(|samples| map_owned_channels(samples, channels, out_ch, owned))
                            .unwrap_or_default()
                    }) { break; }
                } else if pending.is_empty() {
                    let end_sample = (s.duration * f64::from(rate)).ceil() as i64;
                    let exact_chunk = if info.sample_rate == rate {chunk} else {AUDIO_CHUNK};
                    let frames = (end_sample - next_sample).clamp(0, exact_chunk as i64) as usize;
                    if frames == 0 { break; }
                    let delay_samples = (i64::from(delay) * i64::from(rate)) / 1000;
                    let source_sample = next_sample - delay_samples;
                    // The audio sink drives the playback clock. Feed silence for the leading gap,
                    // a shorter secondary track, or an undecodable packet instead of freezing video.
                    if source_sample < 0 {
                        let silence = frames.min((-source_sample) as usize);
                        next_sample += silence as i64;
                        pending.resize(silence * out_ch, 0.0);
                    } else {
                        if reuse && channels==out_ch && channels>=2 {
                            // Normal-speed, same-channel audio: retain the already-drained buffer's
                            // capacity and interleave directly into it instead of allocating another Vec.
                            if media.audio_stream_into(track,source_sample,frames,rate,&mut pending).is_err(){pending.clear();}
                        }else{
                            pending = resource_audio.read(media,track,source_sample,frames)
                                .map(|samples| map_owned_channels(samples, channels, out_ch, owned))
                                .unwrap_or_default();
                        }
                        pending.resize(frames * out_ch, 0.0);
                        next_sample += frames as i64;
                    }
                }
                if owned {
                    let w=sink.write(&pending[pending_offset..]);
                    pending_offset += w*out_ch;
                    if pending_offset == pending.len(){pending.clear();pending_offset=0;}
                }else{
                    let w=sink.write(&pending);
                    pending.drain(..w*out_ch);
                }
                if !pending.is_empty() {
                    break;
                }
            }
        }
        // Capture the publication sample at the device observation, not after
        // UI polling or a mutex wait. Other transport operations keep the same
        // authoritative played-frames calculation.
        let (mut pos, sampled_at) = if playing && has_audio && !media.info().has_video() && anchor_at.is_some() {
            let (played, at) = sink.played_sample();
            (audio_position(anchor, anchor_played, played, rate, applied_speed).max(0.0), at)
        } else {
            (pos_now(&*sink, anchor_at, anchor, anchor_played, applied_speed).max(0.0), Instant::now())
        };
        let mut c = lock(&s.ctl);
        if c.seek.is_none() {
            if playing && c.playing && pos >= s.duration {
                if looping {
                    c.seek = Some(0.0);
                    c.generation += 1;
                    pos = 0.0;
                    s.video_wake.notify();
                } else {
                    pos = s.duration;
                    c.playing = false;
                    c.ended = true;
                }
            }
            if playing || seek.is_some() {
                let next = pos.clamp(0.0, s.duration.max(0.0));
                // A repeatedly reported device sample cannot renew its
                // extrapolation allowance. On starts/seek/pause the exact
                // transport position stays frozen until audio really advances.
                if playing && c.playing && c.clock_playing && !c.ended && c.seek.is_none() && next > c.position {
                    c.lyric_sample = Some(ClockSample { position: next, at: sampled_at, speed: applied_speed });
                } else if next < c.position || !playing || !c.playing || c.ended || c.seek.is_some() {
                    c.lyric_sample = None;
                }
                c.position = next;
            }
        }
        drop(c);
        if (!playing || !pending.is_empty()) && resource_audio.warm_one(media,track,s.duration) && !playing && seek.is_none(){continue;}
        if playing || seek.is_some() {
            #[cfg(windows)] if playing && !media.info().has_video() && let Some(event)=sink.ready_event(){
                // Commands wake the epoch condition immediately; the bounded
                // timer only coalesces device notifications while a real audio
                // reserve exists. At EOF, near underrun, or at non-unit speed,
                // keep the original event-driven wake path.
                if coalesce_ms!=0 && (applied_speed-1.0).abs()<=f64::EPSILON && !pending.is_empty()
                    && let Some(delay)=audio_coalesce_delay(sink.queued_frames(),rate,coalesce_ms){
                    diag::count("audio.coalesced_wait",1);
                    s.clock_wake.wait(ticket,Some(delay));
                    continue;
                }
                if s.clock_wake.wait_audio_event(ticket,event){continue;}
            }
            s.clock_wake.wait(ticket, Some(Duration::from_millis(4)));
        } else {
            // Playback commands update the control lock and immediately wake the clock.
            s.clock_wake.wait(ticket, None);
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn audio_coalescing_requires_real_buffer_cushion() {
        use super::*;
        assert!(audio_coalesce_delay(None,48000,20).is_none());
        assert!(audio_coalesce_delay(Some(2879),48000,20).is_none());
        assert_eq!(audio_coalesce_delay(Some(2880),48000,20),Some(Duration::from_millis(20)));
        assert!(audio_coalesce_delay(Some(4800),48000,26).is_none());
        assert!(audio_coalesce_delay(Some(4800),0,20).is_none());
        assert_eq!(audio_coalesce_delay(Some(3120),48000,25),Some(Duration::from_millis(25)));
    }
    use super::*;

    #[test]
    fn transport_pause_acknowledgement_and_exact_audio_anchor() {
        assert!(transport_playing(true, false, false));
        assert!(transport_playing(false, true, false));
        assert!(!transport_playing(false, false, false));
        assert!(!transport_playing(true, true, true));
        let frozen = audio_position(10.0, 48_000, 72_000, 48_000, 1.0);
        assert_eq!(frozen, 10.5);
        // The stopped device may change its reported counter before resume.
        // Rebasing the counter cannot change the frozen media timestamp.
        assert_eq!(audio_position(frozen, 74_400, 74_400, 48_000, 1.0), frozen);
        assert_eq!(audio_position(frozen, 74_400, 79_200, 48_000, 2.0), 10.7);
        assert_eq!(audio_position(frozen, 74_400, 70_000, 48_000, 1.0), frozen);
    }

    #[test]
    fn transport_anchors_after_audio_device_stops_and_ignores_paused_counter_changes() {
        use std::sync::atomic::AtomicU64;
        // A controlled sink reproduces a device that consumes its final 240
        // frames inside Stop and changes the reported count while stopped.
        struct StopSink{frames:Arc<AtomicU64>,running:Arc<AtomicBool>}
        impl AudioSink for StopSink{
            fn sample_rate(&self)->u32{48_000}
            fn channels(&self)->u16{1}
            fn write(&mut self,_:&[f32])->usize{0}
            fn played_frames(&self)->u64{self.frames.load(Ordering::SeqCst)}
            fn pause(&mut self,on:bool){
                if on {
                    if self.running.swap(false,Ordering::SeqCst){self.frames.fetch_add(240,Ordering::SeqCst);}
                }else{self.running.store(true,Ordering::SeqCst);}
            }
            fn set_volume(&mut self,_:f32){}
        }
        let mut wav=Vec::new();
        let samples=96_000u32*2;
        wav.extend(b"RIFF");wav.extend((36+samples).to_le_bytes());
        wav.extend(b"WAVEfmt ");wav.extend(16u32.to_le_bytes());wav.extend(1u16.to_le_bytes());wav.extend(1u16.to_le_bytes());
        wav.extend(48_000u32.to_le_bytes());wav.extend(96_000u32.to_le_bytes());wav.extend(2u16.to_le_bytes());wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");wav.extend(samples.to_le_bytes());wav.resize(wav.len()+samples as usize,0);
        let path=std::env::temp_dir().join(format!("hypermedia-transport-stop-sink-{}.wav",std::process::id()));
        std::fs::write(&path,wav).unwrap();
        let frames=Arc::new(AtomicU64::new(0));let running=Arc::new(AtomicBool::new(false));
        let mut player=Player::new(crate::open(&path).unwrap(),Box::new(StopSink{frames:frames.clone(),running:running.clone()}));
        let wait=|predicate:&dyn Fn()->bool|{
            let limit=Instant::now()+Duration::from_secs(2);
            while !predicate(){assert!(Instant::now()<limit);std::thread::sleep(Duration::from_millis(2));}
        };
        let exact=|a:f64,b:f64|(a-b).abs()<1e-9;
        player.play();wait(&||running.load(Ordering::SeqCst));
        frames.store(4_800,Ordering::SeqCst);wait(&||exact(player.state().position,0.1));
        player.pause();wait(&||!player.state().playing);
        let frozen=player.state().position;assert!(exact(frozen,0.105),"frozen: {frozen}");
        frames.store(5_520,Ordering::SeqCst);std::thread::sleep(Duration::from_millis(40));
        assert_eq!(player.state().position,frozen);
        player.play();wait(&||running.load(Ordering::SeqCst));
        assert_eq!(player.state().position,frozen);
        frames.store(10_320,Ordering::SeqCst);wait(&||exact(player.state().position,0.205));
        player.pause();wait(&||!player.state().playing);assert!(exact(player.state().position,0.210));
        drop(player);let _=std::fs::remove_file(&path);
    }

    #[test]
    fn local_video_transport_freezes_after_pause_and_resumes_from_that_position() {
        use std::io::Write;
        // The checked-in VFR fixture is only 280 ms long, too short for
        // pause/resume plus an exact seek at 600 ms. Generate an ordinary
        // four-second, no-audio video using the already-tested Y4M path.
        let path=std::env::temp_dir().join(format!("hypermedia-video-pause-{}-{}.y4m",
            std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture{fn drop(&mut self){let _=std::fs::remove_file(&self.0);}}
        let temp=Fixture(path);
        let mut file=std::fs::OpenOptions::new().write(true).create_new(true).open(&temp.0).unwrap();
        file.write_all(b"YUV4MPEG2 W8 H8 F30:1 Ip A1:1 C420jpeg\n").unwrap();
        for index in 0..120u8 {
            file.write_all(b"FRAME\n").unwrap();
            file.write_all(&[16+index;64]).unwrap();
            file.write_all(&[128;32]).unwrap();
        }
        drop(file);
        let media=crate::open(&temp.0).unwrap();
        assert_eq!(media.duration(),4.0);
        let mut player=Player::new(media,Box::new(crate::NullSink::new(48_000,2)));
        let await_state=|p:&Player, predicate:&dyn Fn(PlayerState)->bool| {
            let limit=Instant::now()+Duration::from_secs(2);
            loop {
                let state=p.state();
                if predicate(state){return state;}
                assert!(Instant::now()<limit,"transport did not settle: {state:?}");
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        player.play();
        let before=await_state(&player,&|s|s.playing&&s.position>=0.12).position;
        player.pause();
        let paused=await_state(&player,&|s|!s.playing);
        assert!(paused.position>=before);
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(10));
            assert_eq!(player.state(),paused);
        }
        player.play();
        let resumed=player.state();
        assert!(resumed.playing&&resumed.position>=paused.position);
        await_state(&player,&|s|s.playing&&s.position>paused.position+0.05);
        player.pause();
        await_state(&player,&|s|!s.playing);
        player.seek(0.6);
        let sought=await_state(&player,&|s|!s.playing&&(s.position-0.6).abs()<1e-6);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(player.state(),sought);
        drop(player);
    }

    #[cfg(windows)]
    #[test]
    fn out_of_order_native_frame_cannot_replace_new_seek_and_fallback_keeps_pts() {
        use std::os::windows::io::OwnedHandle;
        use std::sync::mpsc::{self, Receiver, Sender};
        use crate::VideoSurface;
        struct Stub {
            handle:Arc<OwnedHandle>,
            arrived:Sender<(u64,Tick)>,
            release:Receiver<()>,
            dropped:Arc<AtomicBool>,
        }
        impl Drop for Stub {
            fn drop(&mut self){self.dropped.store(true,Ordering::SeqCst);}
        }
        impl VideoSurfaceSource for Stub {
            fn surface(&mut self,pts:Tick,generation:u64)->Option<VideoSurface>{
                self.arrived.send((generation,pts)).unwrap();
                if generation==2 { self.release.recv_timeout(Duration::from_secs(2)).unwrap(); }
                Some(VideoSurface{resource:crate::VideoSurfaceResource::Shared(self.handle.clone()),adapter:(0,1),ready_key:generation,width:64,height:64,native_planes:None,
                    pts:if generation==3{Tick(pts.0+1)}else{pts}})
            }
        }
        let dir=std::env::temp_dir().join(format!("hypermedia-native-envelope-{}",std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path=dir.join("variable.mp4");
        std::fs::write(&path,include_bytes!("../fixtures/vfr-b-frames.mp4")).unwrap();
        let media=crate::open(&path).unwrap();
        let (start,gate)=mpsc::channel();
        let (arrived,input)=mpsc::channel();
        let (release,blocked)=mpsc::channel();
        let dropped=Arc::new(AtomicBool::new(false));
        let marker=dropped.clone();
        // This is only a lifetime test lease. No GPUI call tries to import a file handle.
        let handle=Arc::new(OwnedHandle::from(std::fs::File::open(std::env::current_exe().unwrap()).unwrap()));
        let mut player=Player::new_lazy_audio_with_surfaces(media,
            ||Box::new(crate::NullSink::new(48_000,2)),
            Box::new(move||{
                gate.recv_timeout(Duration::from_secs(2)).unwrap();
                Some(Box::new(Stub{handle,arrived,release:blocked,dropped:marker}))
            }));
        fn wait(p:&Player, g:u64, at:f64, cpu:bool)->Presentation{
            let limit=Instant::now()+Duration::from_secs(2);
            loop{
                if let Some(f)=p.current_presentation(){
                    if f.generation==g {
                        assert_eq!(f.frame.exact(),Some(Tick::from_seconds_f64(at)));
                        assert_eq!(matches!(&f.frame,PresentationFrame::Cpu(_)),cpu);
                        return f;
                    }
                    assert_ne!(f.generation,2,"obsolete generation displayed");
                }
                assert!(Instant::now()<limit,"generation {g} not completed");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        player.seek(0.0);
        start.send(()).unwrap();
        assert_eq!(input.recv_timeout(Duration::from_secs(2)).unwrap(),(1,Tick::from_seconds_f64(0.0)));
        wait(&player,1,0.0,false);
        player.seek(0.040);
        assert_eq!(input.recv_timeout(Duration::from_secs(2)).unwrap(),(2,Tick::from_seconds_f64(0.040)));
        player.seek(0.160);
        let old=player.current_presentation().unwrap();
        assert_eq!(old.generation,1);
        assert!(!player.reject_surface(&old),"old renderer error cannot cancel the newer seek");
        release.send(()).unwrap();
        assert_eq!(input.recv_timeout(Duration::from_secs(2)).unwrap(),(3,Tick::from_seconds_f64(0.160)));
        let shown=wait(&player,3,0.160,true);
        assert!(dropped.load(Ordering::SeqCst));
        let PresentationFrame::Cpu(frame)=shown.frame else{panic!("expected CPU fallback");};
        assert!((frame.presentation_time()-0.160).abs()<1e-6);
        drop(player);
        let _=std::fs::remove_file(path);
        let _=std::fs::remove_dir(dir);
    }

    #[cfg(windows)]
    #[test]
    fn renderer_failure_redecodes_exact_pts_without_reseeking_audio() {
        use std::os::windows::io::OwnedHandle;
        use crate::VideoSurface;
        struct Exact(Arc<OwnedHandle>);
        impl VideoSurfaceSource for Exact {
            fn surface(&mut self,pts:Tick,generation:u64)->Option<VideoSurface>{
                Some(VideoSurface{resource:crate::VideoSurfaceResource::Shared(self.0.clone()),adapter:(0,1),ready_key:generation,width:64,height:64,native_planes:None,pts})
            }
        }
        let dir=std::env::temp_dir().join(format!("hypermedia-render-reject-{}",std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path=dir.join("variable.mp4");
        std::fs::write(&path,include_bytes!("../fixtures/vfr-b-frames.mp4")).unwrap();
        let media=crate::open(&path).unwrap();
        let handle=Arc::new(OwnedHandle::from(std::fs::File::open(std::env::current_exe().unwrap()).unwrap()));
        let mut player=Player::new_lazy_audio_with_surfaces(media,
            ||Box::new(crate::NullSink::new(48_000,2)), Box::new(move||Some(Box::new(Exact(handle)))));
        player.seek(0.162);
        let settle=|p:&Player,g|{
            let until=Instant::now()+Duration::from_secs(2);
            loop{
                if let Some(x)=p.current_presentation().filter(|x|x.generation==g){return x;}
                assert!(Instant::now()<until,"missing generation {g}");
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let native=settle(&player,1);
        assert!(matches!(&native.frame,PresentationFrame::Surface(_)));
        assert_eq!(native.frame.exact(),Some(Tick::from_seconds_f64(0.160)));
        assert!(player.reject_surface(&native));
        assert!(!player.reject_surface(&native));
        let fallback=settle(&player,2);
        assert!(matches!(&fallback.frame,PresentationFrame::Cpu(_)));
        assert_eq!(fallback.frame.exact(),native.frame.exact());
        assert_eq!(player.state().position,0.162);
        assert_eq!(player.step_frame(true),Some(0.200));
        assert!(matches!(settle(&player,3).frame,PresentationFrame::Cpu(_)));
        drop(player);
        let _=std::fs::remove_file(path);
        let _=std::fs::remove_dir(dir);
    }

    #[test]
    fn wake_remembers_notification_sent_before_wait() {
        let wake = Wake::default();
        let ticket = wake.ticket();
        wake.notify();
        wake.wait(ticket, None);
        assert_ne!(ticket, wake.ticket());
    }

    #[test]
    fn paused_seek_to_end_shows_the_actual_last_frame_and_play_restarts() {
        use std::io::Write;

        let path = std::env::temp_dir().join(format!(
            "directlook-endpoint-{}-{}.y4m", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).unwrap();
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
        }
        let temp = Fixture(path);
        file.write_all(b"YUV4MPEG2 W8 H8 F2:1 Ip A1:1 C420jpeg\n").unwrap();
        for luma in [25, 94, 163, 224] {
            file.write_all(b"FRAME\n").unwrap();
            file.write_all(&[luma; 64]).unwrap();
            file.write_all(&[128; 32]).unwrap();
        }
        drop(file);
        let media = crate::open(&temp.0).unwrap();
        let mut variable_info = media.info().clone();
        let mut player = Player::new(media, Box::new(crate::NullSink::new(48_000, 2)));
        let wait_for = |player: &Player, luma: u8| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if let Some(frame) = player.current_frame()
                    && let crate::Planes::Yuv8 { planes, .. } = &frame.planes
                    && planes[0].first() == Some(&luma)
                {
                    return;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            panic!("did not display luma {luma}, player {:?}", player.state());
        };
        wait_for(&player, 25);
        let duration = player.state().duration;
        assert_eq!(duration, 2.0);
        player.seek(duration);
        wait_for(&player, 224);
        assert_eq!(player.state().position, duration);
        assert!(!player.state().playing);

        // A later scrub must supersede the endpoint instead of using its picture.
        player.seek(duration);
        player.seek(0.6);
        wait_for(&player, 94);
        player.seek(duration);
        wait_for(&player, 224);
        player.play();
        wait_for(&player, 25);
        assert!(player.state().playing && player.state().position < duration);

        // A short final display interval begins *after* the nominal midpoint.
        // The endpoint must request by time, not round back to that midpoint.
        use filmcraft_media::{FrameRequest, MediaError, MediaInfo, MediaSource};
        use filmcraft_time::Tick;
        struct Tail(MediaInfo);
        impl MediaSource for Tail {
            fn info(&self) -> &MediaInfo { &self.0 }
            fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
                assert!(req.time < self.0.duration);
                let last = req.time >= Tick::from_seconds_f64(1.82);
                let f = Frame::yuv420_solid(8, 8, if last { 224 } else { 25 }, 128, 128);
                Ok(Arc::new(filmcraft_frame::VideoFrame {
                    width: f.width, height: f.height, data: f.planes, color: f.color,
                    par: (1, 1), pts: req.time,
                }))
            }
            fn audio(&self, _: i64, _: usize, _: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
                Err(MediaError::NoStream("audio"))
            }
        }
        variable_info.duration = Tick::from_seconds_f64(1.9);
        let media = Media::from_source(Arc::new(Tail(variable_info)));
        let mut player = Player::new(media, Box::new(crate::NullSink::new(48_000, 2)));
        wait_for(&player, 25);
        let duration = player.state().duration;
        player.seek(duration);
        wait_for(&player, 224);
        assert_eq!(player.state().position, duration);
    }

    #[test]
    fn player_feeds_pitch_preserved_real_wav_to_audio_sink_at_requested_tempo() {
        const RATE: u32 = 48_000;
        const SOURCE_FRAMES: u32 = 57_600;
        const HZ: f64 = 437.0;
        struct TestFile(std::path::PathBuf);
        impl Drop for TestFile {
            fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
        }
        struct Capture(crate::NullSink, Arc<Mutex<Vec<f32>>>);
        impl AudioSink for Capture {
            fn sample_rate(&self) -> u32 { self.0.sample_rate() }
            fn channels(&self) -> u16 { self.0.channels() }
            fn write(&mut self, pcm: &[f32]) -> usize {
                let n = self.0.write(pcm);
                lock(&self.1).extend_from_slice(&pcm[..n]);
                n
            }
            fn played_frames(&self) -> u64 { self.0.played_frames() }
            fn pause(&mut self, on: bool) { self.0.pause(on); }
            fn set_volume(&mut self, volume: f32) { self.0.set_volume(volume); }
            fn flush(&mut self) { self.0.flush(); }
        }
        let path = TestFile(std::env::temp_dir().join(format!(
            "directlook-tempo-capture-{}-{}.wav", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        )));
        let mut wav = Vec::new();
        let samples = SOURCE_FRAMES * 2;
        wav.extend(b"RIFF");
        wav.extend((36 + samples).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes()); // PCM
        wav.extend(1u16.to_le_bytes()); // mono
        wav.extend(RATE.to_le_bytes());
        wav.extend((2 * RATE).to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend(samples.to_le_bytes());
        wav.extend((0..SOURCE_FRAMES).flat_map(|i| {
            (((std::f64::consts::TAU * HZ * f64::from(i) / f64::from(RATE)).sin() * 25000.0).round() as i16).to_le_bytes()
        }));
        std::fs::write(&path.0, wav).unwrap();

        std::thread::scope(|scope| {
            for speed in [0.5, 0.75, 1.0, 1.25, 2.0] {
                let media = crate::open(&path.0).unwrap();
                scope.spawn(move || {
                    let pcm = Arc::new(Mutex::new(Vec::new()));
                    let sink = Capture(crate::NullSink::new(RATE, 1), pcm.clone());
                    let mut p = Player::new(media, Box::new(sink));
                    p.set_speed(speed);
                    let started = Instant::now();
                    p.play();
                    let expected = p.state().duration / speed;
                    let timeout = Duration::from_secs_f64(expected + 1.0);
                    while !p.state().ended && started.elapsed() < timeout {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let report = p.state();
                    assert!(report.ended, "{speed}x playback did not reach end: {report:?}");
                    assert_eq!(report.position, report.duration);
                    let elapsed = started.elapsed().as_secs_f64();
                    assert!((elapsed - expected).abs() < 0.22, "{speed}x: {elapsed} != {expected}");
                    let pcm = lock(&pcm);
                    assert!(pcm.len().abs_diff((SOURCE_FRAMES as f64 / speed).round() as usize) <= 1);
                    let mid = &pcm[(RATE / 20) as usize..pcm.len() - (RATE / 20) as usize];
                    let rises = mid.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
                    let hz = rises as f64 * f64::from(RATE) / mid.len() as f64;
                    println!("{speed}x real WAV: {hz:.1} Hz, {} frames, {elapsed:.3}s (expected {expected:.3}s)", pcm.len());
                    assert!((hz - HZ).abs() < 3.5, "{speed}x pitch {hz}");
                });
            }
        });
    }

    #[test]
    fn ahead_queue_scales_with_the_actual_frame_bytes() {
        assert_eq!(ahead_frames(frame_bytes(&Frame::yuv420_solid(1920, 1080, 16, 128, 128))), 8);
        assert_eq!(ahead_frames(frame_bytes(&Frame::yuv420_solid(3840, 2160, 16, 128, 128))), 3);
        assert_eq!(ahead_frames(frame_bytes(&Frame::yuv420_solid_16(3840, 2160, 10, 64, 512, 512))), 2);
    }
}

#[cfg(test)]
mod exact_frame_step_tests {
    use super::*;
    use crate::{open, Planes};

    // Generated 64x64 H.264 MP4, with exact uneven presentation times and B-frames.
    const FIXTURE: &[u8] = include_bytes!("../fixtures/vfr-b-frames.mp4");

    #[test]
    fn adjacent_uses_irregular_picture_times_and_stays_inside_bounds() {
        let times = [0, 3, 7, 91, 400].map(Tick);
        assert_eq!(adjacent_frame(&times, Tick(3), true), Some(Tick(7)));
        assert_eq!(adjacent_frame(&times, Tick(90), false), Some(Tick(3)));
        assert_eq!(adjacent_frame(&times, Tick(400), true), None);
        assert_eq!(adjacent_frame(&times, Tick(0), false), None);
        assert_eq!(adjacent_frame(&[], Tick(0), true), None);
    }

    #[test]
    fn mp4_steps_real_b_frame_pts_even_within_one_nominal_frame() {
        check_real_steps("mp4", FIXTURE);
    }

    #[test]
    fn matroska_steps_real_b_frame_pts_even_within_one_nominal_frame() {
        check_real_steps("mkv", include_bytes!("../fixtures/vfr-b-frames.mkv"));
    }

    #[test]
    fn matroska_motion_jpeg_keeps_uneven_picture_times() {
        let dir = std::env::temp_dir().join(format!("directlook-rf-player-mjpeg-{}", std::process::id()));
        std::fs::create_dir(&dir).expect("create fixture directory");
        let path = dir.join("vfr-motion-jpeg.mkv");
        std::fs::write(&path, include_bytes!("../fixtures/vfr-motion-jpeg.mkv")).expect("write fixture");
        let media = open(&path).expect("open fixture");
        let times = [0.0, 0.010, 0.040, 0.080, 0.120, 0.160, 0.200, 0.240];
        assert_eq!(media.presentation_index(), times.map(Tick::from_seconds_f64));
        let mut first_pixels = Vec::new();
        for at in times {
            let frame = media.exact_frame_at(Tick::from_seconds_f64(at)).expect("decode");
            assert_eq!(frame.presentation_time(), at);
            let Planes::Rgba8(px) = frame.planes else { panic!("expected RGBA"); };
            first_pixels.push(px[0]);
        }
        assert!(first_pixels.windows(2).all(|w| w[0] < w[1]), "{first_pixels:?}");
        drop(media);
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_dir(dir);
    }

    fn check_real_steps(extension: &str, fixture: &[u8]) {
        let dir = std::env::temp_dir().join(format!("directlook-rf-player-vfr-{extension}-{}", std::process::id()));
        std::fs::create_dir(&dir).expect("create fixture directory");
        let path = dir.join(format!("vfr.{extension}"));
        std::fs::write(&path, fixture).expect("write fixture");
        let media = open(&path).expect("open fixture");
        let times = [0.0, 0.010, 0.040, 0.080, 0.120, 0.160, 0.200, 0.240];
        let lumas = [24u8, 54, 85, 115, 145, 182, 224, 244];
        let fps = media.info().video.as_ref().unwrap().frame_rate.as_f64();
        assert_eq!((times[0] * fps).floor(), (times[1] * fps).floor());
        assert_eq!(media.presentation_index(), times.map(Tick::from_seconds_f64));
        let mut player = Player::new(media, Box::new(crate::audio_out::NullSink::new(48_000, 2)));
        fn picture(p: &Player, at: f64, y: u8) {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(frame) = p.current_frame()
                    && (frame.presentation_time() - at).abs() < 1e-6
                {
                    let Planes::Yuv8 { planes, .. } = &frame.planes else { panic!("not YUV8") };
                    assert!(planes[0][0].abs_diff(y) <= 3, "expected Y={y}, got {}", planes[0][0]);
                    return;
                }
                assert!(Instant::now() < deadline, "frame {at} not displayed");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        picture(&player, times[0], lumas[0]);
        assert_eq!(player.step_frame(false), None);
        for i in 1..times.len() {
            assert_eq!(player.step_frame(true), Some(times[i]));
            assert!(!player.state().playing);
            picture(&player, times[i], lumas[i]);
        }
        assert_eq!(player.step_frame(true), None);
        // Press Back twice without waiting for the image between presses.
        assert_eq!(player.step_frame(false), Some(times[6]));
        assert_eq!(player.step_frame(false), Some(times[5]));
        picture(&player, times[5], lumas[5]);
        let duration = player.state().duration;
        player.seek(duration);
        picture(&player, times[7], lumas[7]);
        assert_eq!(player.state().position, duration);
        assert_eq!(player.step_frame(false), Some(times[6]));
        picture(&player, times[6], lumas[6]);
        player.seek(duration);
        picture(&player, times[7], lumas[7]);
        player.play();
        assert_eq!(player.step_frame(true), None);
        assert!(player.state().position < duration);
        drop(player);
        // Player intentionally doesn't block Drop joining decoder threads on Windows.
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_dir(dir);
    }
}





#[cfg(test)]
mod frame_index_tests {
    use super::*;
    #[test]
    fn exact_uniform_matches_explicit_across_boundaries() {
        let v:Vec<Tick>=(0..20000).map(|i|Tick(-17+i*100)).collect();
        let packed=FrameIndex::new(v.clone(),false);
        assert!(matches!(&packed,FrameIndex::Uniform { .. }));
        let explicit=FrameIndex::new(v.clone(),true);
        assert!(matches!(&explicit,FrameIndex::Explicit(_)));
        for at in [i64::MIN,-1000,-17,-16,82,83,100,100000,1999883,1999983,20000000,i64::MAX] {
            let at=Tick(at);
            assert_eq!(packed.at_or_before(at),explicit.at_or_before(at));
            for forward in [true,false] { assert_eq!(packed.adjacent(at,forward),adjacent_frame(&v,at,forward)); }
        }
        for (i,&pts) in v.iter().enumerate(){assert_eq!(packed.get(i),Some(pts));}
        assert_eq!(packed.get(v.len()),None);
    }
    #[test]
    fn variable_and_extreme_timestamps_never_approximate() {
        for v in [vec![],vec![Tick(0)],vec![Tick(0),Tick(2),Tick(3),Tick(6)],
            vec![Tick(i64::MIN),Tick(0),Tick(i64::MAX)],vec![Tick(1),Tick(1)]] {
            let packed=FrameIndex::new(v.clone(),false);
            assert!(matches!(&packed,FrameIndex::Explicit(_)));
            for n in 0..=v.len(){assert_eq!(packed.get(n),v.get(n).copied());}
            for n in [i64::MIN,0,2,4,6,i64::MAX] {
                let at=Tick(n);
                assert_eq!(packed.at_or_before(at),v.get(v.partition_point(|&p|p<=at).saturating_sub(1)).copied());
                for forward in [true,false]{assert_eq!(packed.adjacent(at,forward),adjacent_frame(&v,at,forward));}
            }
        }
    }
}

