//! Ses çıkışı: WASAPI (paylaşımlı mod) ve testler için sessiz, gerçek zamanlı ilerleyen `NullSink`.

use std::time::Instant;

/// Oynatıcının sesi yazdığı yer. `write` alabildiği kadarını alır (kare sayısı döner); `played_frames`
/// hoparlörden çıkmış kare sayısıdır ve oynatma saati bundan hesaplanır.
pub trait AudioSink: Send {
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> u16;
    fn write(&mut self, interleaved: &[f32]) -> usize;
    fn played_frames(&self) -> u64;
    /// Device-clock sample and its monotonic timestamp, not UI observation time.
    fn played_sample(&self) -> (u64, Instant) {
        let frames = self.played_frames();
        (frames, Instant::now())
    }
    fn pause(&mut self, on: bool);
    fn set_volume(&mut self, v: f32);
    /// Kuyruktaki çalınmamış sesi atar (atlamada); `played_frames` sayacı korunur.
    fn flush(&mut self) {}
    #[cfg(windows)] fn ready_event(&self)->Option<usize>{None}
    // Native sink reports current queued audio, not an estimate. Unsupported
    // sinks keep the previous scheduling behavior.
    #[cfg(windows)] fn queued_frames(&self)->Option<u32>{None}
}

/// Sessiz çıkış: yazılanı gerçek zamanda "çalar" (yazılandan ileri gitmez). Arabellek 200 ms.
pub struct NullSink {
    rate: u32,
    channels: u16,
    written: u64,
    /// Duraklatıldığında ya da kuyruk bittiğinde donmuş çalınan sayı.
    base: u64,
    since: Option<Instant>,
    manual: u64,
}

impl NullSink {
    pub fn new(rate: u32, channels: u16) -> NullSink {
        NullSink { rate, channels, written: 0, base: 0, since: None, manual: 0 }
    }

    /// Testler için: saati elle ilerletir.
    pub fn advance_frames(&mut self, n: u64) {
        self.manual += n;
    }

    fn realtime(&self) -> u64 {
        let run = self.since.map_or(0, |t| (t.elapsed().as_secs_f64() * self.rate as f64) as u64);
        (self.base + run).min(self.written)
    }
}

impl AudioSink for NullSink {
    fn sample_rate(&self) -> u32 {
        self.rate
    }
    fn channels(&self) -> u16 {
        self.channels
    }
    fn write(&mut self, interleaved: &[f32]) -> usize {
        let frames = (interleaved.len() / self.channels.max(1) as usize) as u64;
        let queued = self.written - self.realtime();
        let room = (self.rate as u64 / 5).saturating_sub(queued);
        let n = frames.min(room);
        if self.since.is_some() && self.realtime() == self.written {
            // Kuyruk boşalmıştı: saat yeni veriden başlar.
            self.base = self.written;
            self.since = Some(Instant::now());
        }
        self.written += n;
        n as usize
    }
    fn played_frames(&self) -> u64 {
        self.manual + self.realtime()
    }
    fn pause(&mut self, on: bool) {
        if on {
            self.base = self.realtime();
            self.since = None;
        } else if self.since.is_none() {
            self.since = Some(Instant::now());
        }
    }
    fn set_volume(&mut self, _v: f32) {}
    fn flush(&mut self) {
        self.base = self.realtime();
        self.written = self.base;
        if self.since.is_some() {
            self.since = Some(Instant::now());
        }
    }
}

pub use wasapi::{wasapi_sink,wasapi_sink_event};

mod wasapi {
    use super::AudioSink;
    use std::time::{Duration, Instant};
    use std::sync::OnceLock;
    use anyhow::Context;
    use std::os::windows::io::{OwnedHandle,FromRawHandle,AsRawHandle};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient,
        IAudioClock, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
    };
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};

    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    /// Arabellek süresi (100 ns birimi): 100 ms.
    const BUFFER_HNS: i64 = 1_000_000;

    struct Wasapi {
        client: IAudioClient,
        render: IAudioRenderClient,
        clock: IAudioClock,
        clock_freq: u64,
        buffer_frames: u32,
        rate: u32,
        channels: u16,
        volume: f32,
        started: bool,
        paused: bool,
        /// Atlamada temizlenen kuyruk saat konumunu geri götürmesin diye eklenen düzeltme.
        played_offset: u64,
        ready_event:Option<OwnedHandle>,
        wrote_audio:bool,
    }

    // WASAPI nesneleri serbest iş parçacıklıdır (MTA); çıkış tek bir iş parçacığından sürülür.
    unsafe impl Send for Wasapi {}

    /// Varsayılan hoparlöre paylaşımlı modda açılan çıkış (aygıtın örnekleme hızı ve kanal sayısıyla, 32 bit kayan nokta).
    #[link(name="kernel32")]
    unsafe extern "system" {
        fn CreateEventW(attrs:*const std::ffi::c_void,manual:i32,initial:i32,name:*const u16)->isize;
        fn QueryPerformanceCounter(value: *mut i64) -> i32;
        fn QueryPerformanceFrequency(value: *mut i64) -> i32;
    }
    pub fn wasapi_sink()->anyhow::Result<Box<dyn AudioSink>>{wasapi_sink_mode(false)}
    pub fn wasapi_sink_event()->anyhow::Result<Box<dyn AudioSink>>{wasapi_sink_mode(true)}
    fn wasapi_sink_mode(event_driven:bool) -> anyhow::Result<Box<dyn AudioSink>> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).context("MMDeviceEnumerator")?;
            let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).context("default audio endpoint")?;
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).context("IAudioClient")?;
            let mix = client.GetMixFormat()?;
            let (rate, channels) = ((*mix).nSamplesPerSec, (*mix).nChannels);
            CoTaskMemFree(Some(mix as *const _));
            let block = channels * 4;
            let fmt = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
                nChannels: channels,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * block as u32,
                nBlockAlign: block,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY | if event_driven{AUDCLNT_STREAMFLAGS_EVENTCALLBACK}else{0},
                BUFFER_HNS,
                0,
                &fmt,
                None,
            )?;
            let ready_event=if event_driven{
                // SAFETY: private auto-reset event, handle lifetime follows the client.
                let handle=CreateEventW(std::ptr::null(),0,0,std::ptr::null());
                if handle==0{anyhow::bail!("audio ready event creation failed")}
                let handle=OwnedHandle::from_raw_handle(handle as *mut std::ffi::c_void);
                client.SetEventHandle(HANDLE(handle.as_raw_handle()))?;
                Some(handle)
            }else{None};
            let buffer_frames = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            let clock: IAudioClock = client.GetService()?;
            let clock_freq = clock.GetFrequency()?;
            Ok(Box::new(Wasapi {
                client,
                render,
                clock,
                clock_freq,
                buffer_frames,
                rate,
                channels,
                volume: 1.0,
                started: false,
                paused: true,
                played_offset: 0,ready_event,wrote_audio:false,
            }))
        }
    }

    impl Wasapi {
        fn device_played(&self) -> u64 {
            let mut pos = 0u64;
            if unsafe { self.clock.GetPosition(&mut pos, None) }.is_err() || self.clock_freq == 0 {
                return 0;
            }
            (pos as u128 * self.rate as u128 / self.clock_freq as u128) as u64
        }
    }

    impl AudioSink for Wasapi {
        fn sample_rate(&self) -> u32 {
            self.rate
        }
        fn channels(&self) -> u16 {
            self.channels
        }
        fn write(&mut self, interleaved: &[f32]) -> usize {
            let ch = self.channels as usize;
            let padding = unsafe { self.client.GetCurrentPadding() }.unwrap_or(self.buffer_frames);
            if self.ready_event.is_some() && self.started && self.wrote_audio && padding==0{crate::diagnostics::count("audio.event_empty_padding_after_write",1);}
            let room = self.buffer_frames.saturating_sub(padding) as usize;
            let n = (interleaved.len() / ch).min(room);
            if n == 0 {
                return 0;
            }
            unsafe {
                let Ok(ptr) = self.render.GetBuffer(n as u32) else { return 0 };
                let out = std::slice::from_raw_parts_mut(ptr as *mut f32, n * ch);
                for (o, i) in out.iter_mut().zip(interleaved) {
                    *o = i * self.volume;
                }
                let _ = self.render.ReleaseBuffer(n as u32, 0);
                self.wrote_audio=true;
                if !self.started && !self.paused {
                    let _ = self.client.Start();
                    self.started = true;
                }
            }
            n
        }
        fn ready_event(&self)->Option<usize>{self.ready_event.as_ref().map(|h|h.as_raw_handle() as usize)}
        fn queued_frames(&self)->Option<u32>{unsafe{self.client.GetCurrentPadding()}.ok()}
        fn played_frames(&self) -> u64 {
            self.device_played() + self.played_offset
        }
        fn played_sample(&self) -> (u64, Instant) {
            // IAudioClock reports the QPC timestamp of the actual position
            // observation in 100ns units. Convert its age to the same monotonic
            // Instant domain as the render thread; never use a wall clock.
            let (mut frames, mut qpc_hns) = (0u64, 0u64);
            if unsafe { self.clock.GetPosition(&mut frames, Some(&mut qpc_hns)) }.is_err() || self.clock_freq == 0 {
                return (self.played_offset, Instant::now());
            }
            let now = Instant::now();
            static FREQUENCY: OnceLock<u64> = OnceLock::new();
            let frequency = *FREQUENCY.get_or_init(|| {
                let mut f = 0;
                if unsafe { QueryPerformanceFrequency(&mut f) } != 0 { f.max(0) as u64 } else { 0 }
            });
            let mut ticks = 0i64;
            let sampled_at = if qpc_hns != 0 && frequency != 0 && unsafe { QueryPerformanceCounter(&mut ticks) } != 0 && ticks >= 0 {
                let now_hns = (ticks as u128 * 10_000_000 / frequency as u128) as u64;
                // A faulty or stale device timestamp must not create unbounded
                // extrapolation; keep its age, up to one second, not "now".
                let age_hns = now_hns.saturating_sub(qpc_hns).min(10_000_000);
                now.checked_sub(Duration::from_nanos(age_hns * 100)).unwrap_or(now)
            } else { now };
            let played = (frames as u128 * self.rate as u128 / self.clock_freq as u128) as u64;
            (played + self.played_offset, sampled_at)
        }
        fn pause(&mut self, on: bool) {
            self.paused = on;
            unsafe {
                if on {
                    let _ = self.client.Stop();
                    self.started = false;
                } else if !self.started {
                    let _ = self.client.Start();
                    self.started = true;
                }
            }
        }
        fn set_volume(&mut self, v: f32) {
            self.volume = v.clamp(0.0, 1.0);
        }
        fn flush(&mut self) {
            let before = self.played_frames();
            unsafe {
                let _ = self.client.Stop();
                let _ = self.client.Reset();
            }
            // Reset aygıt saatini sıfırlar: sayaç geri gitmesin.
            self.played_offset = before.saturating_sub(self.device_played());
            self.wrote_audio=false;
            self.started = false;
            if !self.paused {
                unsafe {
                    let _ = self.client.Start();
                }
                self.started = true;
            }
        }
    }

    impl Drop for Wasapi {
        fn drop(&mut self) {
            unsafe {
                let _ = self.client.Stop();
            }
        }
    }
}
