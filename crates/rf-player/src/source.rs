//! Dosyayı FilmCraft ile açma, kare ve ses okuma.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, anyhow};
use filmcraft_codecs::{MkvSource, Mp4Source};
use filmcraft_media::reader::{ByteReader, FileReader, SharedReader, open_reader_within, read_range};
use filmcraft_media::{FrameRequest, MediaInfo, SharedSource};
use filmcraft_time::Tick;

/// Kare pikselleri (FilmCraft'ın biçimi: 8/16 bit YUV düzlemleri ya da RGBA).
pub type Planes = filmcraft_frame::PixelData;

/// Akışla okunmayan biçimler en çok bu kadar bayta kadar belleğe alınır.
pub(crate) const WHOLE_FILE_MAX: u64 = 64 << 20;

#[derive(Clone, Debug)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub planes: Planes,
    pub color: filmcraft_color::ColorInfo,
    /// Saniye.
    pub pts: f64,
    pub(crate) indexed_pts: Option<Tick>,
}

impl Frame {
    /// Source presentation timestamp, when the decoder has an exact frame index.
    pub fn presentation_time(&self) -> f64 {
        self.indexed_pts.map_or(self.pts, Tick::seconds)
    }
}

impl Frame {
    /// Tek renkli 8 bit 4:2:0 kare (BT.709, sınırlı aralık); testler ve yer tutucular için.
    pub fn yuv420_solid(width: u32, height: u32, y: u8, u: u8, v: u8) -> Frame {
        let (cw, ch) = (width.div_ceil(2) as usize, height.div_ceil(2) as usize);
        let planes = [Arc::new(vec![y; (width * height) as usize]), Arc::new(vec![u; cw * ch]), Arc::new(vec![v; cw * ch])];
        Frame {
            width,
            height,
            planes: Planes::Yuv8 { planes, chroma: filmcraft_frame::Chroma::C420, alpha: None },
            color: filmcraft_color::ColorInfo::REC709,
            pts: 0.0,
            indexed_pts: None,
        }
    }
}

impl Frame {
    /// Tek renkli 16 bit kaplı (`bits` anlamlı) 4:2:0 kare (BT.709, sınırlı aralık); testler için.
    pub fn yuv420_solid_16(width: u32, height: u32, bits: u32, y: u16, u: u16, v: u16) -> Frame {
        let (cw, ch) = (width.div_ceil(2) as usize, height.div_ceil(2) as usize);
        let planes = [Arc::new(vec![y; (width * height) as usize]), Arc::new(vec![u; cw * ch]), Arc::new(vec![v; cw * ch])];
        Frame {
            width,
            height,
            planes: Planes::Yuv16 { planes, chroma: filmcraft_frame::Chroma::C420, bits, alpha: None },
            color: filmcraft_color::ColorInfo::REC709,
            pts: 0.0,
            indexed_pts: None,
        }
    }
}

/// Açılmış bir video ya da ses dosyası.
#[derive(Clone)]
pub struct Media {
    src: SharedSource,
    indexed: Option<IndexedSource>,
}

#[derive(Clone)]
enum IndexedSource { Mp4(Arc<Mp4Source>), Matroska(Arc<MkvSource>) }

/// Dosyayı açar: yalnız dizini okunur, kareler gerektikçe gelir.
/// The preview window owns the stop flag; a loaded media reader retains it.
thread_local! {
    static PREVIEW_STOP: std::cell::RefCell<Option<Arc<std::sync::atomic::AtomicBool>>> = const { std::cell::RefCell::new(None) };
}

pub fn with_preview_stop<T>(flag: Arc<std::sync::atomic::AtomicBool>, run: impl FnOnce() -> T) -> T {
    struct Reset(Option<Arc<std::sync::atomic::AtomicBool>>);
    impl Drop for Reset {
        fn drop(&mut self) { PREVIEW_STOP.with(|slot| { slot.replace(self.0.take()); }); }
    }
    let _reset = Reset(PREVIEW_STOP.with(|slot| slot.replace(Some(flag))));
    run()
}

struct PreviewReader { file: FileReader, stop: Arc<std::sync::atomic::AtomicBool> }
impl ByteReader for PreviewReader {
    fn len(&self) -> u64 { self.file.len() }
    fn read_at(&self, offset: u64, output: &mut [u8]) -> std::io::Result<()> {
        for (i, chunk) in output.chunks_mut(256 * 1024).enumerate() {
            if self.stop.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(std::io::Error::other("DirectLook preview closed"));
            }
            let position = offset.checked_add(i as u64 * (256 * 1024)).ok_or_else(|| std::io::Error::other("Invalid preview read position"))?;
            self.file.read_at(position, chunk)?;
        }
        Ok(())
    }
}

#[cfg(target_os="windows")]
fn fixed_local_audio_path(path:&Path)->bool {
    use std::path::{Component,Prefix};
    let Ok(canonical)=path.canonicalize() else{return false};
    let Some(Component::Prefix(prefix))=canonical.components().next() else{return false};
    let drive=match prefix.kind(){Prefix::Disk(n)|Prefix::VerbatimDisk(n)=>n,_=>return false};
    let root=[drive as u16,b':' as u16,b'\\' as u16,0];
    // DRIVE_FIXED=3; exclude network drives, removable media, and cancellable preview readers.
    unsafe{windows::Win32::Storage::FileSystem::GetDriveTypeW(windows::core::PCWSTR(root.as_ptr()))==3}
}
#[cfg(not(target_os="windows"))]
fn fixed_local_audio_path(_: &Path)->bool {false}

pub fn open(path: &Path) -> anyhow::Result<Media> {
    let reader = FileReader::open(path).with_context(|| path.display().to_string())?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let stop = PREVIEW_STOP.with(|slot| slot.borrow().clone());
    let local_audio_reference=stop.is_none() && fixed_local_audio_path(path);
    let reader: SharedReader = match stop {
        Some(stop) => Arc::new(PreviewReader { file: reader, stop }),
        None => Arc::new(reader),
    };
    // This local player uses the built-in native decoder. Network readers still go
    // through the reader registry and do not claim an exact local frame index.
    if let Ok(head) = read_range(&*reader, 0, 12) {
        if filmcraft_codecs::mp4::sniff(&head)
            && let Ok(mut mp4) = Mp4Source::open_reader_with_exact_pts(&name, reader.clone())
        {
            mp4.enable_local_audio_reference(local_audio_reference);
            let mp4 = Arc::new(mp4);
            return Ok(Media { src: mp4.clone(), indexed: Some(IndexedSource::Mp4(mp4)) });
        }
        if filmcraft_codecs::mkv::sniff(&head)
            && let Ok(mut mkv) = MkvSource::open_reader(&name, reader.clone())
        {
            mkv.enable_local_audio_reference(local_audio_reference);
            let mkv = Arc::new(mkv);
            return Ok(Media { src: mkv.clone(), indexed: Some(IndexedSource::Matroska(mkv)) });
        }
    }
    let src = open_reader_within(&name, reader, &filmcraft_codecs::reader_openers(), &filmcraft_codecs::openers(), WHOLE_FILE_MAX)
        .map_err(|e| anyhow!("{name}: {e}"))?;
    Ok(Media::from_source(src))
}

/// Uzantısına göre bu oynatıcının deneyeceği bir dosya mı.
pub fn can_open(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    filmcraft_media::VIDEO_EXTENSIONS.contains(&ext.as_str()) || filmcraft_media::AUDIO_EXTENSIONS.contains(&ext.as_str())
}

struct SplitAv {
    info: MediaInfo,
    video: SharedSource,
    audio: SharedSource,
}
impl filmcraft_media::MediaSource for SplitAv {
    fn info(&self)->&MediaInfo { &self.info }
    fn video_frame(&self, request:FrameRequest)->filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        self.video.video_frame(request)
    }
    fn audio(&self,start:i64,frames:usize,rate:u32)->filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.audio.audio(start,frames,rate)
    }
    fn audio_stream(&self,index:usize,start:i64,frames:usize,rate:u32)->filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.audio.audio_stream(index,start,frames,rate)
    }
}

impl Media {
    /// Compose manifest-aligned streams after the caller validates their timeline.
    pub fn with_external_audio(self,audio:Media)->anyhow::Result<Self> {
        anyhow::ensure!(self.info().has_video() && !audio.info().has_video() && audio.info().has_audio(),
            "The stream did not provide a video rendition and an audio-only rendition.");
        let mut info=self.info().clone();
        info.audio_streams=audio.info().audio_streams.clone();
        Ok(Self::from_source(Arc::new(SplitAv {info,video:self.src,audio:audio.src})))
    }

    pub(crate) fn from_source(src: SharedSource) -> Media {
        Media { src, indexed: None }
    }

    pub(crate) fn indexed_mp4(&self)->Option<Arc<Mp4Source>>{match &self.indexed{Some(IndexedSource::Mp4(m))=>Some(m.clone()),_=>None}}
    pub(crate) fn indexed_mkv(&self)->Option<Arc<MkvSource>>{match &self.indexed{Some(IndexedSource::Matroska(m))=>Some(m.clone()),_=>None}}
    pub(crate) fn indexed_picture_at(&self,at:Tick)->Option<Tick>{match &self.indexed{Some(IndexedSource::Mp4(m))=>m.picture_pts(at),Some(IndexedSource::Matroska(m))=>m.picture_pts(at),None=>None}}
    pub(crate) fn diagnostic_index_bytes(&self)->(usize,usize){
        match &self.indexed{Some(IndexedSource::Mp4(m))=>m.diagnostic_index_bytes(),
            Some(IndexedSource::Matroska(m))=>m.diagnostic_index_bytes(),None=>(0,0)}
    }
    pub(crate) fn presentation_index(&self) -> Vec<Tick> {
        match &self.indexed {
            Some(IndexedSource::Mp4(m)) => m.presentation_index(),
            Some(IndexedSource::Matroska(m)) => m.presentation_index(),
            None => Vec::new(),
        }
    }

    pub fn info(&self) -> &MediaInfo {
        self.src.info()
    }

    /// Süre (saniye).
    pub fn duration(&self) -> f64 {
        self.info().duration.seconds()
    }

    /// `t` saniyesinde gösterilen kare.
    pub fn frame_at(&self, t: f64) -> anyhow::Result<Frame> {
        self.frame_at_tick(Tick::from_seconds_f64(t), t)
    }

    /// Independent thumbnail sources may use draft decoding and cooperate with the
    /// seek-hover deadline. These hints are thread-local; playback is unchanged.
    pub fn frame_for_seek_preview(&self, seconds: f64, stop: &Arc<std::sync::atomic::AtomicBool>) -> anyhow::Result<Frame> {
        use filmcraft_media::cancel::{with_background, with_cancel, with_draft};
        with_cancel(stop, || with_background(true, || with_draft(true, || self.frame_at(seconds))))
    }

    pub(crate) fn exact_frame_at(&self, at: Tick) -> anyhow::Result<Frame> {
        let mut frame = self.frame_at_tick(at, at.seconds())?;
        frame.pts = at.seconds();
        Ok(frame)
    }

    pub(crate) fn exact_export_frame_at(&self,at:Tick)->anyhow::Result<Frame>{
        Self::configure_video_decode();
        let frame=match &self.indexed {
            Some(IndexedSource::Mp4(source))=>source.capture_exact_once(at),
            Some(IndexedSource::Matroska(source)) if std::env::var("HYPERMEDIA_TEST_MKV_CAPTURE_ONCE").as_deref()==Ok("1") && source.native_avc_entry().is_some()=>source.native_avc_capture_once(at),
            _=>return self.exact_frame_at(at),
        }.map_err(|e|anyhow!("{e}"))?;
        Ok(Frame{width:frame.width,height:frame.height,planes:frame.data.clone(),color:frame.color,
            pts:at.seconds(),indexed_pts:Some(at)})
    }

    fn configure_video_decode() {
        static STREAMING_CACHE: std::sync::Once = std::sync::Once::new();
        STREAMING_CACHE.call_once(|| {
            filmcraft_codecs::gop::set_streaming_frame_budget(|name, bytes, fps| {
                // Lower the byte target for ordinary 1080p 8-bit H.264 frames only.
                // Keep 64 frames available for reordering and the existing decode-ahead path.
                // Keep the full cache at higher rates: fewer seconds of history made two-second
                // backward seeks re-decode long 60 fps GOPs in the playback regression test.
                const FHD_YUV420: usize = 1920 * 1080 * 3 / 2;
                // Validated 720p software H.264 cache budgets at 30/60 fps,
                // preserving the decoder, reordering minimum and exact frames.
                const HD_YUV420: usize = 1280 * 720 * 3 / 2;
                // Validated 720p60 software VP9 cache budget, preserving exact
                // frames and the existing recent-frame reserve. 30 fps retains
                // the prior cache because longer-GOP seek latency regressed.
                if name == "FilmCraft VP9"
                    && (HD_YUV420 * 9 / 10..=HD_YUV420 * 11 / 10).contains(&bytes)
                    && (59.93..=60.0).contains(&fps)
                {
                    return Some(256 * 1024 * 1024);
                }
                if name == "FilmCraft H.264"
                    && (HD_YUV420 * 9 / 10..=HD_YUV420 * 11 / 10).contains(&bytes)
                {
                    if (29.96..=30.01).contains(&fps) {
                        return Some(128 * 1024 * 1024);
                    }
                    if (59.93..=60.0).contains(&fps) {
                        return Some(224 * 1024 * 1024);
                    }
                }
                if name == "FilmCraft H.264"
                    && fps <= 30.1
                    && (FHD_YUV420 * 9 / 10..=FHD_YUV420 * 11 / 10).contains(&bytes)
                {
                    Some(if fps <= 25.1 { 224 } else { 256 } * 1024 * 1024)
                } else {
                    None
                }
            });
        });
        #[cfg(target_os = "windows")]
        {
            // The integrated decoder retains the existing GPUI overlays and playback controls.
            // Register only decoding, lazily: not the editor's hardware encoder warm-up.
            static INIT: std::sync::Once = std::sync::Once::new();
            INIT.call_once(|| {
                if std::env::var_os("DIRECTLOOK_SOFTWARE_VIDEO").is_none() {
                    // Media Foundation returns pictures in display order. For large
                    // hardware frames, keep the decoded-picture cache near its usual
                    // 384 MiB byte budget, with room for at least 16 near the playhead.
                    // Leave software reordering, decoder surfaces and the playback queue alone.
                    filmcraft_codecs::gop::set_streaming_frame_reserve(|name, bytes| {
                        if bytes > 8 * 1024 * 1024
                            && matches!(name, "Media Foundation HEVC" | "Media Foundation AV1")
                        {
                            Some(((384 * 1024 * 1024) / bytes).clamp(16, 32))
                        } else {
                            None
                        }
                    });
                    filmcraft_codecs::register_video_decoder(|entry| {
                        // HEVC and AV1 beat CPU decode even with the surface readback. In the
                        // 1080p H.264 comparison the existing software decoder was faster.
                        if matches!(entry.codec.name(), "hevc" | "av1") {
                            filmcraft_platform::media_foundation_factory(entry)
                        } else {
                            None
                        }
                    });
                    filmcraft_codecs::hw::set_hw_backend("Media Foundation / DXVA");
                }
            });
        }
    }

    fn frame_at_tick(&self, at: Tick, t: f64) -> anyhow::Result<Frame> {
        Self::configure_video_decode();
        let f = self.src.video_frame(FrameRequest::full(at)).map_err(|e| anyhow!("{e}"))?;
        // FilmCraft'ın kare zamanı yalnız bilgi amaçlı (çoğu kaynakta 0): `t`'yi kapsayan karenin başı hesaplanır.
        let pts = match self.info().video.as_ref().map(|v| v.frame_rate.as_f64()).filter(|r| *r > 0.0) {
            Some(fps) => (t * fps + 1e-6).floor() / fps,
            None => f.pts.seconds(),
        };
        let indexed_pts = match &self.indexed {
            Some(IndexedSource::Mp4(m)) => m.picture_pts(at),
            Some(IndexedSource::Matroska(m)) => m.picture_pts(at),
            None => None,
        };
        Ok(Frame { width: f.width, height: f.height, planes: f.data.clone(), color: f.color, pts, indexed_pts })
    }

    /// `start_sample`'dan başlayan `frames` ses karesi, `rate` örnekleme hızında, kanallar araya karışık.
    pub fn audio(&self, start_sample: i64, frames: usize, rate: u32) -> anyhow::Result<Vec<f32>> {
        self.audio_stream(0, start_sample, frames, rate)
    }

    pub(crate) fn audio_stream_into(&self,track:usize,start:i64,frames:usize,rate:u32,out:&mut Vec<f32>)->anyhow::Result<()> {
        out.clear();
        let buf=self.src.audio_stream(track,start,frames,rate).map_err(|e|anyhow!("{e}"))?;
        let ch=buf.channel_count();let n=buf.frames();
        out.reserve(n*ch);
        if ch==2&&buf.channels.iter().all(|c|c.len()==n){
            for (&a,&b) in buf.channels[0].iter().zip(&buf.channels[1]){out.push(a);out.push(b)}
        }else{
            for i in 0..n{for c in &buf.channels{out.push(c[i]);}}
        }
        Ok(())
    }
    pub fn audio_stream(&self, track: usize, start_sample: i64, frames: usize, rate: u32) -> anyhow::Result<Vec<f32>> {
        let buf = self.src.audio_stream(track, start_sample, frames, rate).map_err(|e| anyhow!("{e}"))?;
        let ch = buf.channel_count();
        let n = buf.frames();
        if !self.info().has_video() && owned_buffer_enabled() {
            if ch == 1 {
                return Ok(buf.channels.into_iter().next().unwrap_or_default());
            }
            if ch == 2 && buf.channels.iter().all(|c|c.len()==n) {
                let mut out=Vec::with_capacity(n*2);
                for (&left,&right) in buf.channels[0].iter().zip(&buf.channels[1]) {
                    out.push(left);out.push(right);
                }
                return Ok(out);
            }
        }
        let mut out = Vec::with_capacity(n * ch);
        for i in 0..n {
            for c in &buf.channels {
                out.push(c[i]);
            }
        }
        Ok(out)
    }
}

pub(crate) fn owned_buffer_enabled() -> bool {
    static E:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
    *E.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_AUDIO_OWNED_BUFFER").as_deref()==Some(std::ffi::OsStr::new("1")))
}
#[cfg(test)]
mod audio_reuse_tests {
    use std::path::PathBuf;
    #[test]
    #[ignore = "requires generated synthetic audio fixtures"]
    fn interleaved_reuse_preserves_native_audio_bits_and_capacity() {
        let root=std::env::var_os("HYPERMEDIA_TEST_AUDIO_FIXTURES").map(PathBuf::from)
            .expect("set HYPERMEDIA_TEST_AUDIO_FIXTURES to the synthetic fixture directory");
        let names=["core.m4a","core-alac.m4a","core.mka","core.opus","core.weba","core.mp3","core.mp2","core.aac","he-v2-clean.aac","core.flac","core.ogg","core.wav","core.aiff","surround-48k-51.wav","surround-48k-51.flac","qa-noise-pns1.m4a","qa-long-vorbis.ogg","qa-long-mp2.mp2","qa-noise-pns1.aac"];
        let mut comparisons=0;
        for name in names {
            for rate in [32000,44100,48000,96000] {
                let reference=crate::open(&root.join(name)).unwrap_or_else(|e|panic!("{name}: {e}"));
                let reuse=crate::open(&root.join(name)).unwrap_or_else(|e|panic!("{name}: {e}"));
                let end=(reference.duration()*rate as f64).ceil() as i64;
                let mut buffer=Vec::new();
                for (at,frames) in [(-77,1024),(0,4096),(1,17),(979,2048),(1024,1024),(end/4,4096),(end/2-500,1024),(end-300,1024),(end+5,240),(0,4096)] {
                    let expected=reference.audio_stream(0,at,frames,rate).unwrap();
                    let cap=buffer.capacity();
                    reuse.audio_stream_into(0,at,frames,rate,&mut buffer).unwrap();
                    assert_eq!(expected.len(),buffer.len(),"{name} {rate} {at}");
                    assert!(expected.iter().zip(&buffer).all(|(a,b)|a.to_bits()==b.to_bits()),"{name} {rate} {at}");
                    assert!(buffer.capacity()>=cap,"capacity should not shrink");
                    comparisons+=1;
                }
            }
        }
        println!("exact reused-buffer comparisons: {comparisons}");
    }
}