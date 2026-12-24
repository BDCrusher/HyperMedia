use std::path::PathBuf;
use gpui_kit::*;
use super::{FileKind, MediaApp, ass_reference, file_kind, subtitles};
use crate::look::viewers::{file_name, video::VideoScale};

#[derive(Clone, Copy)]
pub(super) enum LoopPoint { Start, End, Clear }

#[derive(Default)]
pub(super) struct Playback {
    remote_hls: bool,
    pub(super) a: Option<f64>,
    pub(super) b: Option<f64>,
    pub(super) speed: Option<f64>,
    pub(super) scale: VideoScale,
    pub(super) tracks: Vec<PathBuf>,
    pub(super) selected: Option<PathBuf>,
    pub(super) embedded_tracks: Vec<subtitles::EmbeddedTrack>,
    pub(super) embedded_selected: Option<usize>,
    pub(super) streams: super::advanced::StreamMetadata,
    pub(super) audio_selected: usize,
    pub(super) audio_delay: i32,
    pub(super) subtitle_delay: i32,
    cues: Vec<subtitles::Cue>,
    subtitle_fonts: super::ass_fonts::Registry,
    has_styled_cues: bool,
    reference: Option<ass_reference::Shared>,
    reference_frame: Option<ass_reference::Overlay>,
    reference_requested: Option<(i64, ass_reference::Raster)>,
    reference_completed: Option<(i64, ass_reference::Raster)>,
    reference_task: Option<Task<()>>,
    captions_chosen: bool,
    last_caption: Option<CaptionSelection>,
    bitmap_source: Option<std::sync::Arc<BitmapSource>>,
    bitmap_index: Option<(usize, bool)>,
    bitmap: Option<std::sync::Arc<RenderImage>>,
    bitmap_task: Option<Task<()>>,
    jobs: Option<Task<()>>,
    discover: Option<Task<()>>,
    pending_jump: Option<std::time::Instant>,
    pub(super) compact_size: Option<Size<Pixels>>,
}

fn prepare_caption_renderer(
    captions: subtitles::Captions, fonts: Vec<super::ass_fonts::Face>,
) -> (subtitles::Captions, Vec<super::ass_fonts::Face>, Option<ass_reference::Shared>) {
    let (mut captions, reference) = match captions {
        subtitles::Captions::Ass(cues, script) => (subtitles::Captions::Text(cues),ass_reference::Session::prepare(script)),
        other => (other,None),
    };
    if reference.is_none() { super::ass_text::prepare(&mut captions,&fonts); }
    (captions,fonts,reference)
}

#[derive(Clone)]
enum CaptionSelection { File(PathBuf), Embedded(usize) }

enum BitmapSource {
    Pgs(super::pgs::Track),
    Dvd(super::vobsub::Track),
}

impl BitmapSource {
    fn index(&self, seconds: f64) -> Option<usize> {
        match self { Self::Pgs(t) => t.index(seconds), Self::Dvd(t) => t.index(seconds) }
    }
    fn render(&self, index: usize, crop: bool) -> Option<std::sync::Arc<RenderImage>> {
        match self { Self::Pgs(t) => t.render(index, crop), Self::Dvd(t) => t.render(index, crop) }
    }
}

impl Playback {
    pub(super) fn clear_range(&mut self) {
        self.a = None;
        self.b = None;
        self.pending_jump = None;
    }

    pub(super) fn scale_reset(&mut self) {
        self.scale = VideoScale::Fit;
    }

    pub(super) fn captions_on(&self) -> bool { self.selected.is_some() || self.embedded_selected.is_some() }

    pub(super) fn bitmap_captions(&self) -> bool { self.bitmap_source.is_some() }

    fn clear_captions(&mut self, cx: &mut App) {
        let mut images = std::collections::HashSet::new();
        for image in self.cues.iter().filter_map(|cue|cue.look.as_ref()?.ttml_image.as_ref()) {
            if images.insert(std::sync::Arc::as_ptr(&image.render)) {
                cx.drop_image(image.render.clone(),None);
            }
        }
        self.reference = None;
        self.reference_task = None;
        self.reference_requested = None;
        self.reference_completed = None;
        if let Some(frame)=self.reference_frame.take() {cx.drop_image(frame.image,None);}
        self.cues.clear();
        self.has_styled_cues = false;
        self.bitmap_source = None;
        self.bitmap_index = None;
        self.bitmap_task = None;
        if let Some(image) = self.bitmap.take() { cx.drop_image(image, None); }
    }

    fn apply_captions(&mut self, captions: subtitles::Captions) {
        match captions {
            subtitles::Captions::Text(cues) | subtitles::Captions::Ass(cues, _) => {
                self.has_styled_cues = cues.iter().any(|cue|cue.look.is_some());
                self.cues = cues;
            }
            subtitles::Captions::Bitmap(pgs) => self.bitmap_source = Some(std::sync::Arc::new(BitmapSource::Pgs(pgs))),
            subtitles::Captions::Dvd(dvd) => self.bitmap_source = Some(std::sync::Arc::new(BitmapSource::Dvd(dvd))),
        }
    }

    pub(super) fn reference_captions(&self) -> bool { self.reference.is_some() }

    pub(super) fn styled_captions(&self) -> bool {
        self.has_styled_cues
    }

    pub(super) fn ass_frame(&self, position: f64, viewport: Size<Pixels>) -> Vec<AnyElement> {
        let at = position - f64::from(self.subtitle_delay) / 1000.0;
        let mut slots = [0u8; 9];
        subtitles::active(&self.cues, at).into_iter().filter_map(|cue| {
            let style = cue.look.as_ref()?;
            let slot = &mut slots[usize::from(style.alignment.clamp(1, 9) - 1)];
            let overlay = super::ass_overlay::present(cue, at, viewport, *slot);
            if style.placement.is_none() && !cue.text.is_empty() { *slot = slot.saturating_add(1); }
            overlay
        }).collect()
    }

    pub(super) fn ass_strip(&self, position: f64) -> Vec<AnyElement> {
        let at = position - f64::from(self.subtitle_delay) / 1000.;
        subtitles::active(&self.cues, at).into_iter().filter_map(|cue| super::ass_overlay::strip_text(cue, at)).take(2).collect()
    }

    pub(super) fn plain_caption(&self, position: f64) -> String {
        let at = position - f64::from(self.subtitle_delay) / 1000.0;
        subtitles::active(&self.cues, at).iter().filter(|cue| cue.look.is_none())
            .take(3).map(|cue| cue.text.as_str()).collect::<Vec<_>>().join("\n")
    }

    pub(super) fn selected_language(&self, source: &std::path::Path) -> Option<String> {
        self.embedded_selected.and_then(|index| self.embedded_tracks.iter().find(|t| t.index == index))
            .and_then(|t| t.language.as_deref()).and_then(subtitles::language_tag)
            .or_else(|| self.selected.as_deref().and_then(|path| subtitles::sidecar_language(source, path)))
    }

    pub(super) fn range_fractions(&self, duration: f64) -> Option<(f32, Option<f32>)> {
        if !duration.is_finite() || duration <= 0.0 { return None; }
        Some(((self.a? / duration).clamp(0.0, 1.0) as f32,
            self.b.map(|b| (b / duration).clamp(0.0, 1.0) as f32)))
    }

    pub(super) fn range_due(&self, status: rf_player::PlayerState) -> bool {
        status.duration.is_finite() && status.duration > 0.0 && self.a.is_some()
            && self.b.is_some_and(|end| status.position >= end || status.ended)
            && (status.playing || status.ended)
    }

    // Ignore the old position while the asynchronous decoder acknowledges the seek.
    pub(super) fn loop_target(&mut self, status: rf_player::PlayerState) -> Option<f64> {
        let (a, b) = (self.a?, self.b?);
        if status.position < b && !status.ended {
            self.pending_jump = None;
            return None;
        }
        if !self.range_due(status) || self.pending_jump.is_some_and(|t| t.elapsed().as_millis() < 850) {
            return None;
        }
        self.pending_jump = Some(std::time::Instant::now());
        Some(a)
    }
}

impl MediaApp {
    /// One raster at a time. Unchanged frames reuse the GPU texture.
    pub(super) fn reference_subtitle_overlay(&mut self, position:f64, dpi:f32, cx:&mut Context<Self>)->Option<AnyElement> {
        let track=self.playback.reference.as_ref()?.clone();
        let viewer=self.media.as_ref()?.read(cx);
        let size=viewer.video_area()?;
        let (vw,vh)=viewer.video_pixel_size()?;
        let (aw,ah)=(f32::from(size.width),f32::from(size.height));
        if aw<2. || ah<2. {return None;}
        let aspect=match self.playback.scale {
            VideoScale::Wide=>16./9., VideoScale::Classic=>4./3., VideoScale::Square=>1.,
            VideoScale::Custom(w,h)=>f32::from(w)/f32::from(h.max(1)),
            VideoScale::Fit|VideoScale::Fill=>vw/vh,
        };
        let width=if matches!(self.playback.scale,VideoScale::Fill) {aw.max(ah*aspect)} else {aw.min(ah*aspect)};
        let height=width/aspect;
        let raster=ass_reference::Raster::for_video([width,height],dpi,[vw,vh]);
        let at=(position*1000.).round() as i64-i64::from(self.playback.subtitle_delay);
        let request=(at,raster);
        if self.playback.reference_requested!=Some(request) && self.playback.reference_task.is_none() {
            self.playback.reference_requested=Some(request);
            let job=cx.background_spawn(async move {
                track.lock().map_or(ass_reference::Update::Unavailable, |mut r|r.render(at,raster))
            });
            self.playback.reference_task=Some(cx.spawn(async move |this,cx| {
                let update=job.await;
                let _=this.update(cx, |this,cx| {
                    let state=&mut this.playback;
                    if state.reference_requested!=Some(request){return;}
                    state.reference_task=None;
                    state.reference_completed=Some(request);
                    let next=match update {
                        ass_reference::Update::Unchanged=>{cx.notify();return;},
                        ass_reference::Update::Empty=>None,
                        ass_reference::Update::Ready(frame)=>Some(frame),
                        ass_reference::Update::Unavailable=>{state.reference=None;None},
                    };
                    if let Some(old)=std::mem::replace(&mut state.reference_frame,next){cx.drop_image(old.image,None);}
                    cx.notify();
                });
            }));
        }
        let (stamp,done)=self.playback.reference_completed?;
        if done!=raster || stamp.abs_diff(at)>180 {return None;}
        let frame=self.playback.reference_frame.as_ref()?;
        let [x,y,w,h]=frame.rect;
        Some(img(frame.image.clone()).absolute()
            .left(px((aw-width)/2.+x*width)).top(px((ah-height)/2.+y*height))
            .w(px(w*width)).h(px(h*height)).object_fit(ObjectFit::Fill).into_any_element())
    }

    pub(super) fn bitmap_overlay(&mut self, position: f64, crop: bool, cx: &mut Context<Self>) -> Option<std::sync::Arc<RenderImage>> {
        let track = self.playback.bitmap_source.as_ref()?.clone();
        let index = track.index(position - f64::from(self.playback.subtitle_delay) / 1000.0).map(|index| (index, crop));
        if index != self.playback.bitmap_index {
            self.playback.bitmap_index = index;
            self.playback.bitmap_task = None;
            if let Some(image) = self.playback.bitmap.take() { cx.drop_image(image, None); }
            if let Some((frame, crop)) = index {
                let task = cx.background_spawn(async move { track.render(frame, crop) });
                self.playback.bitmap_task = Some(cx.spawn(async move |this, cx| {
                    let image = task.await;
                    let _ = this.update(cx, |this, cx| {
                        if this.playback.bitmap_index == Some((frame, crop)) {
                            this.playback.bitmap = image;
                            cx.notify();
                        }
                    });
                }));
            }
        }
        self.playback.bitmap.clone()
    }

    pub(super) fn set_loop_point(&mut self, point: LoopPoint, cx: &mut Context<Self>) {
        let status = self.status(cx);
        let at = status.position;
        if !at.is_finite() || status.duration <= 0.0 { return; }
        self.playback.pending_jump = None;
        match point {
            LoopPoint::Start => {
                self.playback.a = Some(at);
                if self.playback.b.is_some_and(|b| b < at + 0.30) { self.playback.b = None; }
            }
            LoopPoint::End => {
                let a = self.playback.a.unwrap_or(0.);
                if at < a + 0.30 {
                    self.message = Some("Set the loop end at least 0.3 seconds after its start.".into());
                    cx.notify();
                    return;
                }
                self.playback.a = Some(a);
                self.playback.b = Some(at);
                self.seek(a / status.duration, cx);
            }
            LoopPoint::Clear => self.playback.clear_range(),
        }
        self.message = None;
        cx.notify();
    }

    pub(super) fn load_sidecars(&mut self, source: PathBuf, cx: &mut Context<Self>) {
        let detected=self.current.as_ref()==Some(&source) && self.playback.remote_hls;
        self.load_sidecars_for(source,detected,cx);
    }

    pub(super) fn detect_hls_sidecars(&mut self, source: PathBuf, cx: &mut Context<Self>) {
        if !self.playback.remote_hls { self.load_sidecars_for(source,true,cx); }
    }

    fn load_sidecars_for(&mut self, source: PathBuf, detected_hls:bool, cx: &mut Context<Self>) {
        self.playback.streams = Default::default();
        self.playback.audio_selected = 0;
        self.playback.audio_delay = 0;
        self.playback.subtitle_delay = 0;
        self.playback.captions_chosen = false;
        self.playback.last_caption = None;
        self.playback.tracks.clear();
        self.playback.embedded_tracks.clear();
        self.playback.embedded_selected = None;
        self.playback.selected = None;
        self.playback.clear_captions(cx);
        self.playback.jobs = None;
        self.playback.discover = None;
        if crate::look::stream::is_adaptive(&source) {
            self.playback.remote_hls=false;
            return;
        }
        let remote=crate::look::stream::parse_network(&source);
        let hls=remote.as_ref().is_some_and(|(_,name)|detected_hls || crate::look::hls_vod::candidate(name));
        self.playback.remote_hls=hls;
        if file_kind(&source) != FileKind::Video && !hls { return; }
        if remote.is_none() && crate::look::stream::is_network(&source) { return; }
        let path = source.clone();
        let ffmpeg = self.format_pack.clone();
        let job = cx.background_spawn(async move {
            if let Some((url, name)) = remote {
                let captions = if hls {
                    super::hls_captions::discover(&url)
                } else {
                    super::mp4_subtitles::discover_network(&url, &name)
                };
                return (Vec::new(), captions, Default::default());
            }
            let tracks = subtitles::sidecars(&path);
            // Optional FFmpeg's input report includes captions, chapters and audio.
            // One probe is enough; the pack stays dormant until opening relevant media.
            let (streams, embedded) = super::advanced::inspect(&path, ffmpeg.as_deref());
            (tracks, embedded, streams)
        });
        self.playback.discover = Some(cx.spawn(async move |this, cx| {
            let (tracks, embedded, streams) = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.current.as_ref() == Some(&source) {
                    this.playback.embedded_tracks = embedded;
                    this.playback.streams = streams;
                    for track in tracks {
                        if !this.playback.tracks.contains(&track) {
                            this.playback.tracks.push(track);
                        }
                    }
                    if this.player_settings.auto_subtitles() && !this.playback.captions_chosen {
                        this.select_default_subtitle(cx);
                    }
                    cx.notify();
                }
            });
        }));
    }

    fn select_default_subtitle(&mut self, cx: &mut Context<Self>) {
        let tracks = &self.playback.embedded_tracks;
        let mut matching = None;
        let mut matching_sidecar = None;
        if let Some(pref) = self.player_settings.caption_language() {
            let matches = |t: &&subtitles::EmbeddedTrack| t.language.as_deref()
                .and_then(subtitles::language_tag).is_some_and(|v| v == pref);
            matching = tracks.iter().filter(matches).find(|t| t.forced)
                .or_else(|| tracks.iter().filter(matches).find(|t| t.default))
                .or_else(|| tracks.iter().find(matches)).map(|t| t.index);
            matching_sidecar = self.current.as_deref().and_then(|source| self.playback.tracks.iter()
                .find(|p| subtitles::sidecar_language(source, p).as_deref() == Some(pref))).cloned();
        }
        let forced = tracks.iter().find(|t| t.forced).map(|t| t.index);
        let preferred = tracks.iter().find(|t| t.default).or_else(|| tracks.first()).map(|t| t.index);
        let sidecar = self.playback.tracks.first().cloned();
        if let Some(path) = matching_sidecar {
            self.choose_subtitle(Some(path), cx);
        } else if let Some(index) = matching.or(forced) {
            self.choose_embedded(index, cx);
        } else if let Some(path) = sidecar {
            self.choose_subtitle(Some(path), cx);
        } else if let Some(index) = preferred {
            self.choose_embedded(index, cx);
        }
    }

    pub(super) fn toggle_captions(&mut self, cx: &mut Context<Self>) {
        if !self.current.as_deref().is_some_and(|p| file_kind(p) == FileKind::Video) { return; }
        if self.playback.captions_on() || self.playback.jobs.is_some() {
            self.choose_subtitle(None, cx);
        } else {
            match self.playback.last_caption.clone() {
                Some(CaptionSelection::File(path)) => self.choose_subtitle(Some(path), cx),
                Some(CaptionSelection::Embedded(index)) => self.choose_embedded(index, cx),
                None => self.select_default_subtitle(cx),
            }
        }
    }

    pub(super) fn choose_subtitle(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        self.playback.jobs = None;
        self.playback.captions_chosen = true;
        self.message = None;
        if path.is_none() {
            if self.playback.captions_on() {
                self.playback.last_caption = self.playback.selected.clone().map(CaptionSelection::File)
                    .or_else(|| self.playback.embedded_selected.map(CaptionSelection::Embedded));
            }
            self.playback.embedded_selected = None;
            self.playback.selected = None;
            self.playback.clear_captions(cx);
        }
        if let Some(path) = path {
            let file = path.clone();
            let format_pack = self.format_pack.clone();
            let preferred = self.player_settings.caption_language().map(str::to_owned);
            let result = cx.background_spawn(async move {
                let captions = subtitles::read(&file, format_pack.as_deref(), preferred.as_deref())?;
                let fonts = match &captions {
                    subtitles::Captions::Text(cues) | subtitles::Captions::Ass(cues, _) => super::ass_fonts::sidecar(&file,cues),
                    _ => Vec::new(),
                };
                Ok::<_,anyhow::Error>(prepare_caption_renderer(captions,fonts))
            });
            self.playback.jobs = Some(cx.spawn(async move |this, cx| {
                let result = result.await;
                let _ = this.update(cx, |this, cx| {
                    this.playback.jobs = None;
                    match result {
                        Ok((mut cues, faces, reference)) => {
                            if reference.is_none() && let subtitles::Captions::Text(cues)=&mut cues {
                                this.playback.subtitle_fonts.apply(faces,cues, |bytes|
                                    cx.text_system().add_fonts(vec![std::borrow::Cow::Owned(bytes)]).is_ok());
                            }
                            if !this.playback.tracks.contains(&path) { this.playback.tracks.push(path.clone()); }
                            this.playback.clear_captions(cx);
                            this.playback.embedded_selected = None;
                            this.playback.selected = Some(path);
                            this.playback.reference=reference;
                            this.playback.apply_captions(cues);
                        }
                        Err(error) => {
                            log::warn!("Could not read subtitle file: {error}");
                            this.message = Some(error.to_string().into());
                        }
                    }
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    pub(super) fn choose_embedded(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(source) = self.current.clone() else { return; };
        let Some(track) = self.playback.embedded_tracks.iter().find(|t| t.index == index).cloned() else { return; };
        self.playback.jobs = None;
        self.playback.captions_chosen = true;
        self.message = None;
        let exe = self.format_pack.clone();
        let video = source.clone();
        let hls=self.playback.remote_hls;
        let job = cx.background_spawn(async move {
            let (captions,faces) = if let Some((url, name)) = crate::look::stream::parse_network(&video) {
                if hls {
                    super::hls_captions::read(&url,index).map(|c|(c,Vec::new()))
                } else {
                    super::mp4_subtitles::read_network(&url,&name,index).map(|c| (c,Vec::new()))
                }
            } else if track.native {
                if super::mp4_subtitles::candidate(&video) {
                    super::mp4_subtitles::read(&video, index).map(|c| (c,Vec::new()))
                } else {
                    super::mkv_subtitles::read_with_fonts(&video, index)
                }
            } else if let Some(exe) = exe {
                subtitles::embedded(&exe, &video, index, &track.codec).map(|c| (c,Vec::new()))
            } else {
                anyhow::bail!("This subtitle track needs optional FFmpeg.");
            }?;
            Ok::<_,anyhow::Error>(prepare_caption_renderer(captions,faces))
        });
        self.playback.jobs = Some(cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.current.as_ref() != Some(&source) { return; }
                this.playback.jobs = None;
                match result {
                    Ok((mut cues, faces, reference)) => {
                        if reference.is_none() && let subtitles::Captions::Text(cues) = &mut cues {
                            this.playback.subtitle_fonts.apply(faces, cues, |bytes|
                                cx.text_system().add_fonts(vec![std::borrow::Cow::Owned(bytes)]).is_ok());
                        }
                        this.playback.clear_captions(cx);
                        this.playback.selected = None;
                        this.playback.embedded_selected = Some(index);
                        this.playback.reference=reference;
                        this.playback.apply_captions(cues);
                    }
                    Err(e) => {
                        log::warn!("Embedded subtitles: {e:#}");
                        this.message = Some("Couldn't load this embedded subtitle track.".into());
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn pick_subtitle(&mut self, cx: &mut Context<Self>) {
        let source = self.current.clone();
        let result = super::dialogs::open(cx, "Add subtitle file", false, false,
            Some(("Subtitle files", "*.srt;*.ass;*.ssa;*.vtt;*.ttml;*.dfxp;*.xml;*.smi;*.sami;*.sub;*.idx;*.sup;*.lrc")));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = result.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    if this.current == source { this.choose_subtitle(Some(path), cx); }
                });
            }
        }).detach();
    }

    pub(super) fn set_play_speed(&mut self, value: f64, cx: &mut Context<Self>) {
        if let Some(media) = &self.media
            && media.read(cx).speed_limits().is_some_and(|(lo, hi)| (lo..=hi).contains(&value))
        {
            media.update(cx, |media, _| media.set_speed(value));
            self.playback.speed = Some(value);
            cx.notify();
        }
    }

    pub(super) fn compact_video(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{HWND_TOPMOST, HWND_NOTOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos};
        if window.is_fullscreen() { return; }
        let entering = self.playback.compact_size.is_none();
        if entering && !self.current.as_deref().is_some_and(|p| file_kind(p) == FileKind::Video) { return; }
        let hwnd = HWND(crate::look::window::hwnd_of(window) as *mut _);
        let after = if entering { HWND_TOPMOST } else { HWND_NOTOPMOST };
        if unsafe { SetWindowPos(hwnd, Some(after), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE) }.is_err() {
            return;
        }
        if entering {
            self.playback.compact_size = Some(window.viewport_size());
            self.expanded = true;
            self.queue_open = false;
            window.resize(size(px(580.), px(395.)));
        } else if let Some(size) = self.playback.compact_size.take() {
            window.resize(size);
        }
        cx.notify();
    }

    pub(super) fn set_video_scale(&mut self, scale: VideoScale, cx: &mut Context<Self>) {
        if let Some(media) = &self.media && media.read(cx).can_scale() {
            self.playback.scale = scale;
            media.update(cx, |m, cx| m.set_video_scale(scale, cx));
            cx.notify();
        }
    }

    pub(super) fn step_video_frame(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        self.media.as_ref().is_some_and(|media| media.update(cx, |viewer, cx| {
            let stepped = viewer.step_video_frame(forward);
            if stepped { cx.notify(); }
            stepped
        }))
    }

    pub(super) fn save_video_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.player_settings.capture_folder().map(|p| p.to_owned()) else {
            self.export_current_video_still(super::video_still_export::VideoStillFormat::Png, window, cx);
            return;
        };
        let Some(frame) = self.media.as_ref().and_then(|media| media.read(cx).capture_frame()) else { return };
        let Some(source) = &self.current else { return };
        let stem = if crate::look::stream::is_network(source) { "Video".to_owned() } else {
            source.file_stem().unwrap_or_default().to_string_lossy().into_owned()
        };
        cx.spawn(async move |this, cx| {
            let saved = cx.background_executor().spawn(async move {
                let frame=frame.resolve()?;
                let encoded = super::video_still_export::encode_frame(
                    &frame, super::video_still_export::VideoStillFormat::Png)?;
                save_unique_frame(&folder, &stem, &encoded)
            }).await;
            let _ = this.update(cx, |this, cx| {
                this.message = Some(match saved {
                    Ok(path) => format!("Saved {}.", file_name(&path)),
                    Err(err) => format!("Could not save the video frame: {err}"),
                });
                cx.notify();
            });
        }).detach();
    }
}

fn save_unique_frame(folder: &std::path::Path, stem: &str, encoding: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::{Error, ErrorKind, Write as _};
    for n in 1..=999 {
        let suffix = if n == 1 { String::new() } else { format!(" ({n})") };
        let path = folder.join(format!("{stem} - frame{suffix}.png"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut output) => {
                if let Err(err) = output.write_all(encoding) {
                    drop(output);
                    let _ = std::fs::remove_file(&path);
                    return Err(err);
                }
                return Ok(path);
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    Err(Error::new(ErrorKind::AlreadyExists, "too many captures of this video in the save folder"))
}

#[cfg(test)]
mod followup_tests {
    use super::save_unique_frame;

    #[test]
    fn automatic_capture_never_overwrites_a_frame() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let folder = std::env::temp_dir().join(format!("directlook-capture-test-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let a = save_unique_frame(&folder, "Scene", b"first").unwrap();
        let b = save_unique_frame(&folder, "Scene", b"second").unwrap();
        assert_eq!(a.file_name().unwrap(), "Scene - frame.png");
        assert_eq!(b.file_name().unwrap(), "Scene - frame (2).png");
        assert_eq!(std::fs::read(&a).unwrap(), b"first");
        assert_eq!(std::fs::read(&b).unwrap(), b"second");
        std::fs::remove_file(a).unwrap();
        std::fs::remove_file(b).unwrap();
        std::fs::remove_dir(folder).unwrap();
    }
}
