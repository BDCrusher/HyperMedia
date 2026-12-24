#![cfg(target_os = "windows")]
//! Unpackaged WinRT engine for *validated*, unencrypted HLS or DASH projected onto a
//! private session path on our own loopback server. This module does not parse
//! manifests; the projection must validate and rewrite each advancing snapshot.

use std::{
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Foundation::{IClosable_Impl, IReference, PropertyValue, TimeSpan, TypedEventHandler, Uri},
    Graphics::DirectX::Direct3D11::IDirect3DSurface,
    Media::{
        Core::MediaSource,
        Playback::{
            MediaPlaybackSession, MediaPlaybackState, MediaPlayer, MediaPlayerFailedEventArgs,
        },
        Streaming::Adaptive::{
            AdaptiveMediaSource, AdaptiveMediaSourceCreationStatus,
            AdaptiveMediaSourceDownloadRequestedEventArgs, AdaptiveMediaSourceResourceType,
        },
    },
    Security::Credentials::PasswordCredential,
    Web::Http::{
        Filters::{
            HttpBaseProtocolFilter, HttpCacheReadBehavior, HttpCacheWriteBehavior,
            HttpCookieUsageBehavior, IHttpFilter, IHttpFilter_Impl,
        },
        HttpClient, HttpProgress, HttpRequestMessage, HttpResponseMessage,
    },
    Win32::{
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP},
            Direct3D11::*,
            Dxgi::{Common::*, IDXGIAdapter, IDXGISurface},
        },
        System::WinRT::{
            Direct3D11::CreateDirect3D11SurfaceFromDXGISurface, RO_INIT_MULTITHREADED,
            RoInitialize, RoUninitialize,
        },
    },
    core::{AgileReference, Error, HRESULT, HSTRING, IInspectable, Interface, Ref, implement},
};
use windows_future::{AsyncStatus, IAsyncOperationWithProgress};

const OPEN_BUDGET: Duration = Duration::from_secs(12);
const MAX_FRAME_INTERVAL: Duration = Duration::from_micros(33_333);
const STATE_INTERVAL: Duration = Duration::from_millis(200);
const E_INVALIDARG: HRESULT = HRESULT(0x80070057u32 as i32);
const E_ACCESSDENIED: HRESULT = HRESULT(0x80070005u32 as i32);
const TICKS_PER_SECOND: f64 = 10_000_000.0;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn werr(c: HRESULT, what: &str) -> Error {
    Error::new(c, what)
}
fn seconds(t: TimeSpan) -> f64 {
    t.Duration as f64 / TICKS_PER_SECOND
}
fn ticks(s: f64) -> TimeSpan {
    TimeSpan {
        Duration: (s * TICKS_PER_SECOND).round() as i64,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AdaptivePhase {
    #[default]
    Opening,
    Buffering,
    Playing,
    Paused,
    Ended,
    Closed,
    Failed,
}

#[derive(Clone, Debug, Default)]
pub struct AdaptiveState {
    pub phase: AdaptivePhase,
    pub is_live: bool,
    pub position: f64,
    /// Finite duration only for compatible on-demand manifests.
    pub duration: Option<f64>,
    /// A live seek window, not media duration. Ranges use WinRT's playback clock.
    pub seekable_ranges: Vec<(f64, f64)>,
    pub advertised_bitrates: Vec<u32>,
    pub download_bitrate: Option<u32>,
    pub playback_bitrate: Option<u32>,
    pub error: Option<String>,
    pub control_error: Option<String>,
}

/// One latest opaque sRGB RGBA snapshot. The consumer should drop it after
/// presentation; the backend never queues old frames or mutates an Arc it published.
#[derive(Debug)]
pub struct AdaptiveFrame {
    pub serial: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
}

#[derive(Clone, Copy, Debug)]
pub struct AdaptiveOptions {
    pub autoplay: bool,
    pub muted: bool,
    pub volume: f64,
}
impl Default for AdaptiveOptions {
    fn default() -> Self {
        Self {
            autoplay: false,
            muted: false,
            volume: 1.0,
        }
    }
}

enum Command {
    Play,
    Pause,
    Seek(f64),
    GoLive,
    Volume(f64),
    Mute(bool),
    MaxBitrate(Option<u32>),
    Rate(f64),
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    state: Mutex<AdaptiveState>,
    latest: Mutex<Option<Arc<AdaptiveFrame>>>,
}

pub struct AdaptivePlayer {
    shared: Arc<Shared>,
    tx: SyncSender<Command>,
}

impl AdaptivePlayer {
    pub fn open_live(port: u16, prefix: &str) -> std::io::Result<Self> {
        Self::open_live_with_options(port, prefix, AdaptiveOptions::default())
    }

    /// Launch using an opaque session prefix, e.g. "/live/059d22.../".
    /// The caller must retain its projection server for the player's lifetime.
    pub fn open_live_with_options(
        port: u16,
        prefix: &str,
        options: AdaptiveOptions,
    ) -> std::io::Result<Self> {
        Self::open(port, prefix, options, true, ManifestKind::Hls)
    }
    /// Explicit adaptive HLS action. Also accepts a validated finite VOD master.
    pub fn open_adaptive_hls(
        port: u16,
        prefix: &str,
        options: AdaptiveOptions,
    ) -> std::io::Result<Self> {
        Self::open(port, prefix, options, false, ManifestKind::Hls)
    }
    /// Open a restricted, app-validated MPEG-DASH manifest. Supports both dynamic and static MPDs accepted by Windows MediaPlayer.
    pub fn open_adaptive_dash(
        port: u16,
        prefix: &str,
        options: AdaptiveOptions,
    ) -> std::io::Result<Self> {
        Self::open(port, prefix, options, false, ManifestKind::Dash)
    }
    fn open(
        port: u16,
        prefix: &str,
        options: AdaptiveOptions,
        require_live: bool,
        manifest: ManifestKind,
    ) -> std::io::Result<Self> {
        if port == 0 || !acceptable_prefix(prefix) || !options.volume.is_finite() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Invalid adaptive loopback session",
            ));
        }
        let prefix = prefix.to_owned();
        let shared = Arc::new(Shared::default());
        let worker = shared.clone();
        let (tx, rx) = mpsc::sync_channel(32);
        thread::Builder::new()
            .name("rf-adaptive".into())
            .spawn(move || {
                if let Err(e) = run(port, prefix, options, require_live, manifest, &worker, rx) {
                    if !worker.stop.load(Ordering::Acquire) {
                        let mut state = lock(&worker.state);
                        state.phase = AdaptivePhase::Failed;
                        if state.error.is_none() {
                            state.error = Some(format!("Windows adaptive media: {}", e.message()));
                        }
                    }
                }
                if worker.stop.load(Ordering::Acquire) {
                    lock(&worker.state).phase = AdaptivePhase::Closed;
                }
            })?;
        Ok(Self { shared, tx })
    }

    pub fn snapshot(&self) -> AdaptiveState {
        lock(&self.shared.state).clone()
    }
    pub fn frame(&self) -> Option<Arc<AdaptiveFrame>> {
        lock(&self.shared.latest).clone()
    }

    /// Returns false when the worker is closed or its bounded queue is busy.
    fn send(&self, c: Command) -> bool {
        !self.shared.stop.load(Ordering::Acquire) && self.tx.try_send(c).is_ok()
    }
    pub fn play(&self) -> bool {
        self.send(Command::Play)
    }
    pub fn pause(&self) -> bool {
        self.send(Command::Pause)
    }
    pub fn seek(&self, s: f64) -> bool {
        s.is_finite() && s >= 0.0 && self.send(Command::Seek(s))
    }
    pub fn go_live(&self) -> bool {
        self.send(Command::GoLive)
    }
    pub fn set_volume(&self, v: f64) -> bool {
        v.is_finite() && self.send(Command::Volume(v.clamp(0.0, 1.0)))
    }
    pub fn set_muted(&self, m: bool) -> bool {
        self.send(Command::Mute(m))
    }
    pub fn set_max_bitrate(&self, bps: Option<u32>) -> bool {
        bps != Some(0) && self.send(Command::MaxBitrate(bps))
    }
    pub fn set_playback_rate(&self, rate: f64) -> bool {
        (0.25..=4.0).contains(&rate) && self.send(Command::Rate(rate))
    }

    pub fn close(&self) {
        self.shared.stop.store(true, Ordering::Release);
    }
}
impl Drop for AdaptivePlayer {
    fn drop(&mut self) {
        self.close();
    }
}

fn acceptable_component(c: &str) -> bool {
    !c.is_empty()
        && c != "."
        && c != ".."
        && c.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
fn acceptable_prefix(prefix: &str) -> bool {
    (8..=160).contains(&prefix.len())
        && prefix
            .strip_prefix('/')
            .and_then(|s| s.strip_suffix('/'))
            .is_some_and(|s| s.split('/').all(acceptable_component))
}
fn allowed_path(prefix: &str, path: &str) -> bool {
    path.len() <= 512
        && path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.split('/').all(acceptable_component))
}

#[implement(IHttpFilter)]
struct LoopbackFilter {
    base: HttpBaseProtocolFilter,
    port: i32,
    prefix: String,
}
impl IClosable_Impl for LoopbackFilter_Impl {
    fn Close(&self) -> windows::core::Result<()> {
        self.base.Close()
    }
}
impl IHttpFilter_Impl for LoopbackFilter_Impl {
    fn SendRequestAsync(
        &self,
        req: Ref<HttpRequestMessage>,
    ) -> windows::core::Result<IAsyncOperationWithProgress<HttpResponseMessage, HttpProgress>> {
        let req = req
            .as_ref()
            .ok_or_else(|| werr(E_INVALIDARG, "Missing HTTP request"))?;
        let u = req.RequestUri()?;
        let method = req.Method()?.Method()?.to_string();
        if u.SchemeName()?.to_string() != "http"
            || u.Host()?.to_string() != "127.0.0.1"
            || u.Port()? != self.port
            || !u.UserName()?.is_empty()
            || !u.Password()?.is_empty()
            || !u.Query()?.is_empty()
            || !u.Fragment()?.is_empty()
            || !matches!(method.as_str(), "GET" | "HEAD")
            || !allowed_path(&self.prefix, &u.Path()?.to_string())
        {
            return Err(werr(
                E_ACCESSDENIED,
                "Adaptive media request escaped the approved loopback session",
            ));
        }
        let h = req.Headers()?;
        for n in ["Cookie", "Authorization", "Proxy-Authorization"] {
            let name = HSTRING::from(n);
            if h.HasKey(&name)? {
                h.Remove(&name)?;
            }
        }
        self.base.SendRequestAsync(req)
    }
}

fn make_client(port: u16, prefix: String) -> windows::core::Result<HttpClient> {
    let base = HttpBaseProtocolFilter::new()?;
    base.SetAllowAutoRedirect(false)?;
    base.SetAllowUI(false)?;
    base.SetUseProxy(false)?;
    base.SetServerCredential(None::<&PasswordCredential>)?;
    base.SetProxyCredential(None::<&PasswordCredential>)?;
    base.SetCookieUsageBehavior(HttpCookieUsageBehavior::NoCookies)?;
    base.CacheControl()?
        .SetReadBehavior(HttpCacheReadBehavior::NoCache)?;
    base.CacheControl()?
        .SetWriteBehavior(HttpCacheWriteBehavior::NoCache)?;
    let filter: IHttpFilter = LoopbackFilter {
        base,
        port: i32::from(port),
        prefix,
    }
    .into();
    HttpClient::Create(&filter)
}

struct Mta;
impl Mta {
    fn enter() -> windows::core::Result<Self> {
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
        }
        Ok(Self)
    }
}
impl Drop for Mta {
    fn drop(&mut self) {
        unsafe {
            RoUninitialize();
        }
    }
}

struct FrameTarget {
    dims: (u32, u32),
    tex: ID3D11Texture2D,
    readback: ID3D11Texture2D,
    surface: AgileReference<IDirect3DSurface>,
}
struct Capture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    target: Option<FrameTarget>,
    last: Option<Instant>,
    serial: u64,
}
impl Capture {
    fn new() -> windows::core::Result<Self> {
        for kind in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
            let (mut d, mut c) = (None, None);
            let result = unsafe {
                D3D11CreateDevice(
                    None::<&IDXGIAdapter>,
                    kind,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut d),
                    None,
                    Some(&mut c),
                )
            };
            if result.is_err() {
                continue;
            }
            if let (Some(device), Some(context)) = (d, c) {
                if let Ok(mt) = context.cast::<ID3D11Multithread>() {
                    unsafe {
                        let _ = mt.SetMultithreadProtected(true);
                    }
                }
                return Ok(Self {
                    device,
                    context,
                    target: None,
                    last: None,
                    serial: 0,
                });
            }
        }
        Err(werr(
            HRESULT(0x80004005u32 as i32),
            "No D3D11 device for native adaptive playback",
        ))
    }
    fn target(&mut self, dims: (u32, u32)) -> windows::core::Result<&FrameTarget> {
        if self.target.as_ref().is_none_or(|t| t.dims != dims) {
            let mut d = D3D11_TEXTURE2D_DESC {
                Width: dims.0,
                Height: dims.1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..Default::default()
            };
            let (mut tex, mut readback) = (None, None);
            unsafe {
                self.device.CreateTexture2D(&d, None, Some(&mut tex))?;
            }
            d.Usage = D3D11_USAGE_STAGING;
            d.BindFlags = 0;
            d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            unsafe {
                self.device.CreateTexture2D(&d, None, Some(&mut readback))?;
            }
            let tex = tex.ok_or_else(|| {
                werr(
                    E_INVALIDARG,
                    "Native adaptive texture creation returned no texture",
                )
            })?;
            let readback = readback.ok_or_else(|| {
                werr(
                    E_INVALIDARG,
                    "Native adaptive readback creation returned no texture",
                )
            })?;
            let dx: IDXGISurface = tex.cast()?;
            let wrapped: IDirect3DSurface =
                unsafe { CreateDirect3D11SurfaceFromDXGISurface(&dx)?.cast()? };
            self.target = Some(FrameTarget {
                dims,
                tex,
                readback,
                surface: AgileReference::new(&wrapped)?,
            });
        }
        Ok(self.target.as_ref().unwrap())
    }
    fn read(&mut self, player: &MediaPlayer) -> windows::core::Result<Option<AdaptiveFrame>> {
        let now = Instant::now();
        if self
            .last
            .is_some_and(|last| now.duration_since(last) < MAX_FRAME_INTERVAL)
        {
            return Ok(None);
        }
        self.last = Some(now);
        let session = player.PlaybackSession()?;
        let Some((w, h)) = dimensions(session.NaturalVideoWidth()?, session.NaturalVideoHeight()?)
        else {
            return Ok(None);
        };
        let context = self.context.clone();
        let target = self.target((w, h))?;
        player.CopyFrameToVideoSurface(&target.surface.resolve()?)?;
        let mut pixels = Vec::with_capacity(w as usize * h as usize * 4);
        unsafe {
            context.CopyResource(&target.readback, &target.tex);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&target.readback, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            if map.pData.is_null() || (map.RowPitch as usize) < w as usize * 4 {
                context.Unmap(&target.readback, 0);
                return Err(werr(
                    E_INVALIDARG,
                    "Native adaptive readback returned an incomplete frame",
                ));
            }
            let mapped = std::slice::from_raw_parts(
                map.pData.cast::<u8>(),
                map.RowPitch as usize * h as usize,
            );
            for row in mapped.chunks_exact(map.RowPitch as usize) {
                for p in row[..w as usize * 4].chunks_exact(4) {
                    pixels.extend_from_slice(&[p[2], p[1], p[0], 255]);
                }
            }
            context.Unmap(&target.readback, 0);
        }
        self.serial = self.serial.wrapping_add(1);
        Ok(Some(AdaptiveFrame {
            serial: self.serial,
            width: w,
            height: h,
            rgba: pixels.into(),
        }))
    }
}

fn dimensions(w: u32, h: u32) -> Option<(u32, u32)> {
    if w == 0 || h == 0 {
        return None;
    }
    let s = (1280.0 / w as f64).min(720.0 / h as f64).min(1.0);
    Some((
        (w as f64 * s).round().clamp(1.0, 1280.0) as u32,
        (h as f64 * s).round().clamp(1.0, 720.0) as u32,
    ))
}

fn ranges(s: &MediaPlaybackSession) -> Vec<(f64, f64)> {
    if !s.CanSeek().unwrap_or(false) {
        return Vec::new();
    }
    let Ok(v) = s.GetSeekableRanges() else {
        return Vec::new();
    };
    (0..v.Size().unwrap_or(0).min(64))
        .filter_map(|i| v.GetAt(i).ok())
        .map(|r| (seconds(r.Start), seconds(r.End)))
        .filter(|(a, b)| a.is_finite() && b.is_finite() && a <= b)
        .collect()
}

fn control(
    c: Command,
    p: &MediaPlayer,
    s: &MediaPlaybackSession,
    hls: &AdaptiveMediaSource,
) -> windows::core::Result<()> {
    match c {
        Command::Play => p.Play(),
        Command::Pause => p.Pause(),
        Command::Seek(t) => {
            if ranges(s).iter().any(|r| t >= r.0 && t <= r.1) {
                s.SetPosition(ticks(t))
            } else {
                Err(werr(E_INVALIDARG, "Outside the current live seek window"))
            }
        }
        Command::GoLive => {
            if !hls.IsLive()? {
                return Err(werr(E_INVALIDARG, "This stream is not live"));
            }
            let (begin, end) = ranges(s)
                .last()
                .copied()
                .ok_or_else(|| werr(E_INVALIDARG, "No live seek window is available"))?;
            let behind = hls
                .DesiredLiveOffset()
                .map(seconds)
                .unwrap_or(1.0)
                .clamp(0.5, 30.0);
            s.SetPosition(ticks(begin.max(end - behind)))?;
            p.Play()
        }
        Command::Volume(v) => p.SetVolume(v),
        Command::Mute(v) => p.SetIsMuted(v),
        Command::Rate(v) => s.SetPlaybackRate(v),
        Command::MaxBitrate(Some(n)) => {
            let value: IReference<u32> = PropertyValue::CreateUInt32(n)?.cast()?;
            hls.SetDesiredMaxBitrate(&value)
        }
        Command::MaxBitrate(None) => hls.SetDesiredMaxBitrate(None::<&IReference<u32>>),
    }
}

#[derive(Clone, Copy)]
enum ManifestKind {
    Hls,
    Dash,
}
impl ManifestKind {
    fn filename(self) -> &'static str {
        match self {
            Self::Hls => "master.m3u8",
            Self::Dash => "master.mpd",
        }
    }
}

fn run(
    port: u16,
    prefix: String,
    options: AdaptiveOptions,
    require_live: bool,
    manifest: ManifestKind,
    shared: &Arc<Shared>,
    rx: Receiver<Command>,
) -> windows::core::Result<()> {
    let _apt = Mta::enter()?;
    let u = Uri::CreateUri(&HSTRING::from(format!(
        "http://127.0.0.1:{port}{prefix}{}",
        manifest.filename()
    )))?;
    let client = make_client(port, prefix)?;
    let op = AdaptiveMediaSource::CreateFromUriWithDownloaderAsync(&u, &client)?;
    let start = Instant::now();
    while op.Status()? == AsyncStatus::Started {
        if shared.stop.load(Ordering::Acquire) || start.elapsed() >= OPEN_BUDGET {
            let _ = op.Cancel();
            return Err(werr(
                HRESULT(0x800705b4u32 as i32),
                "Opening adaptive media timed out or was cancelled",
            ));
        }
        thread::sleep(Duration::from_millis(20));
    }
    if shared.stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let result = op.GetResults()?;
    if result.Status()? != AdaptiveMediaSourceCreationStatus::Success {
        let code = result.ExtendedError()?;
        return Err(werr(
            if code.is_err() {
                code
            } else {
                HRESULT(0x80004005u32 as i32)
            },
            "Windows refused the projected adaptive manifest",
        ));
    }
    let hls = result.MediaSource()?;
    let is_live = hls.IsLive()?;
    if require_live && !is_live {
        return Err(werr(
            E_INVALIDARG,
            "This backend is reserved for true live HLS",
        ));
    }
    let levels = hls.AvailableBitrates()?;
    let mut bitrates = (0..levels.Size()?.min(128))
        .filter_map(|i| levels.GetAt(i).ok())
        .filter(|n| *n > 0)
        .collect::<Vec<_>>();
    bitrates.sort_unstable();
    bitrates.dedup();
    if let Some(&initial) = bitrates.first() {
        hls.SetInitialBitrate(initial)?;
    }
    {
        let mut s = lock(&shared.state);
        s.is_live = is_live;
        s.advertised_bitrates = bitrates;
    }

    // Failsafe; the projection must independently reject encrypted manifests
    // and not publish key/license resources at all, including initial open.
    let key_event = hls.DownloadRequested(&TypedEventHandler::<
        AdaptiveMediaSource,
        AdaptiveMediaSourceDownloadRequestedEventArgs,
    >::new(|_, arg| {
        if let Some(arg) = arg.as_ref() {
            if matches!(
                arg.ResourceType()?,
                AdaptiveMediaSourceResourceType::Key
                    | AdaptiveMediaSourceResourceType::InitializationVector
            ) {
                arg.Result()?.SetExtendedStatus(403)?;
            }
        }
        Ok(())
    }))?;
    let player = MediaPlayer::new()?;
    player.SetAutoPlay(false)?;
    player.SetVolume(options.volume.clamp(0.0, 1.0))?;
    player.SetIsMuted(options.muted)?;
    player.SetIsVideoFrameServerEnabled(true)?;
    if let Ok(manager) = player.CommandManager() {
        let _ = manager.SetIsEnabled(false);
    }
    let s = player.PlaybackSession()?;
    let capture = Mutex::new(Capture::new()?);
    let frames = shared.clone();
    let ev_frame = player.VideoFrameAvailable(
        &TypedEventHandler::<MediaPlayer, IInspectable>::new(move |sender, _| {
            if frames.stop.load(Ordering::Acquire) {
                return Ok(());
            }
            let Some(p) = sender.as_ref() else {
                return Ok(());
            };
            let outcome = lock(&capture).read(p);
            match outcome {
                Ok(Some(frame)) => {
                    let mut latest = lock(&frames.latest);
                    if !frames.stop.load(Ordering::Acquire) {
                        *latest = Some(Arc::new(frame));
                    }
                }
                Ok(None) => {}
                // A resize/variant transition can briefly invalidate a frame. Retry
                // the next frame instead of turning a transient into a fatal error.
                Err(_) => {}
            }
            Ok(())
        }),
    )?;
    let failure = shared.clone();
    let ev_fail = player.MediaFailed(&TypedEventHandler::<
        MediaPlayer,
        MediaPlayerFailedEventArgs,
    >::new(move |_, arg| {
        if !failure.stop.load(Ordering::Acquire) {
            let mut state = lock(&failure.state);
            state.phase = AdaptivePhase::Failed;
            let err = arg
                .as_ref()
                .and_then(|a| a.Error().ok())
                .map(|e| e.0)
                .unwrap_or_default();
            state.error = Some(format!(
                "Native adaptive playback failed (Windows error {err})."
            ));
        }
        Ok(())
    }))?;
    let end = shared.clone();
    let ev_end = player.MediaEnded(&TypedEventHandler::<MediaPlayer, IInspectable>::new(
        move |_, _| {
            if !end.stop.load(Ordering::Acquire) {
                let mut st = lock(&end.state);
                if st.phase != AdaptivePhase::Failed {
                    st.phase = AdaptivePhase::Ended;
                }
            }
            Ok(())
        },
    ))?;
    let body = (|| -> windows::core::Result<()> {
        player.SetSource(&MediaSource::CreateFromAdaptiveMediaSource(&hls)?)?;
        if options.autoplay {
            player.Play()?;
        }
        let mut refreshed = Instant::now() - STATE_INTERVAL;
        let mut transition_until=Instant::now();
        while !shared.stop.load(Ordering::Acquire)
            && lock(&shared.state).phase != AdaptivePhase::Failed
        {
            match rx.recv_timeout(Duration::from_millis(25)) {
                Ok(c) => {
                    if matches!(c, Command::Play)
                        && lock(&shared.state).phase == AdaptivePhase::Ended
                    {
                        if let Some(first) = ranges(&s).first() {
                            let _ = s.SetPosition(ticks(first.0));
                        }
                        lock(&shared.state).phase = AdaptivePhase::Opening;
                    } else if matches!(c, Command::Seek(_))
                        && lock(&shared.state).phase == AdaptivePhase::Ended
                    {
                        lock(&shared.state).phase = AdaptivePhase::Paused;
                    }
                    let transport=matches!(&c,Command::Play|Command::Pause|Command::Seek(_));
                    let status = control(c, &player, &s, &hls);
                    if transport && status.is_ok() {
                        refreshed=Instant::now()-STATE_INTERVAL;
                        transition_until=Instant::now()+Duration::from_millis(500);
                    }
                    lock(&shared.state).control_error = status.err().map(|e| e.message());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            let interval=if Instant::now()<transition_until{Duration::from_millis(25)}else{STATE_INTERVAL};
            if refreshed.elapsed() >= interval {
                refreshed = Instant::now();
                let phase = match s.PlaybackState()? {
                    MediaPlaybackState::Playing => AdaptivePhase::Playing,
                    MediaPlaybackState::Buffering => AdaptivePhase::Buffering,
                    MediaPlaybackState::Paused => AdaptivePhase::Paused,
                    _ => AdaptivePhase::Opening,
                };
                let position = s.Position().map(seconds).ok();
                let window = ranges(&s);
                let playback = hls.CurrentPlaybackBitrate().ok().filter(|n| *n > 0);
                let download = hls.CurrentDownloadBitrate().ok().filter(|n| *n > 0);
                let mut st = lock(&shared.state);
                // A transient missing position must not acknowledge pause with
                // an unrelated/stale timestamp, or reset the slider to zero.
                if let Some(position)=position {
                    if !matches!(st.phase, AdaptivePhase::Failed | AdaptivePhase::Ended) {
                        st.phase = phase;
                    }
                    st.position = position;
                }
                st.seekable_ranges = window;
                st.duration = if is_live {
                    None
                } else {
                    s.NaturalDuration()
                        .ok()
                        .map(seconds)
                        .filter(|d| d.is_finite() && *d > 0.0)
                };
                st.playback_bitrate = playback;
                st.download_bitrate = download;
            }
        }
        Ok(())
    })();
    let _ = player.RemoveVideoFrameAvailable(ev_frame);
    let _ = player.RemoveMediaFailed(ev_fail);
    let _ = player.RemoveMediaEnded(ev_end);
    let _ = hls.RemoveDownloadRequested(key_event);
    let _ = player.Pause();
    let _ = player.Close();
    let _ = hls.Close();
    if shared.stop.load(Ordering::Acquire) {
        *lock(&shared.latest) = None;
    }
    body
}
