//! DirectLook-only player preferences. No library or codec state is rewritten.
use super::{FileKind, MediaApp, file_kind};
use crate::theme::Palette;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Disableable, Sizable, h_flex, v_flex};
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const STEP: [u8; 5] = [5, 10, 15, 20, 30];
const HIDE: [u8; 6] = [0, 1, 2, 3, 5, 10];
const MAX_RESUMES: usize = 256;

#[derive(Deserialize, Serialize)]
#[serde(default)]
struct Preferences {
    back: u8,
    forward: u8,
    hide: u8,
    seek_drag: bool,
    volume_drag: bool,
    resume: bool,
    restore_position: bool,
    show_chapters: bool,
    seek_preview: bool,
    large_seek_preview_cache: bool,
    high_resources: bool,
    auto_subtitles: bool,
    lyrics_show_default: bool,
    lyrics_reduce_motion: bool,
    lyrics_delay_ms: i32,
    lyrics_stage_mode: bool,
    lyrics_auto_scroll_plain: bool,
    lyrics_translations: bool,
    lyrics_romanization: bool,
    lyrics_generate_missing_language: bool,
    lyrics_font_scale: u8,
    lyrics_spacing: u8,
    lyrics_intensity: u8,
    lyrics_word_lift: bool,
    lyrics_glow: bool,
    lyrics_click_seek: bool,
    lyrics_manual_scroll: bool,
    caption_size: u8,
    caption_language: Option<String>,
    enqueue_neighbors: bool,
    capture_folder: Option<PathBuf>,
    positions: BTreeMap<PathBuf, Bookmark>,
}

#[derive(Deserialize, Serialize)]
struct Bookmark { seconds: f64, updated: u64 }

impl Default for Preferences {
    fn default() -> Self {
        Self { back: 5, forward: 5, hide: 3, seek_drag: true, volume_drag: true, resume: false, restore_position: true,
            show_chapters: true, seek_preview: true, large_seek_preview_cache: false, high_resources: false, auto_subtitles: false, lyrics_show_default: false, lyrics_reduce_motion: false, lyrics_delay_ms: 0, lyrics_stage_mode: false, lyrics_auto_scroll_plain: false, lyrics_translations: false, lyrics_romanization: false, lyrics_generate_missing_language: false, lyrics_font_scale: 100, lyrics_spacing: 100, lyrics_intensity: 100, lyrics_word_lift: false, lyrics_glow: false, lyrics_click_seek: true, lyrics_manual_scroll: true, caption_size: 100, caption_language: None, enqueue_neighbors: false, capture_folder: None, positions: BTreeMap::new() }
    }
}

pub(super) struct PlayerSettings {
    config: Preferences,
    pub(super) activity: Instant,
    pub(super) hovered: bool,
    pub(super) drag: Option<VideoDrag>,
    last_saved: Option<Instant>,
    pending_resume: Option<f64>,
    language_install_task: Option<Task<()>>,
    language_install_feedback: Option<String>,
}

pub(super) struct VideoDrag {
    pub origin: Point<Pixels>,
    pub position: f64,
    pub volume: f32,
    pub double_click: bool,
}

impl PlayerSettings {
    pub(super) fn load() -> Self {
        Self {
            config: Self::path().and_then(|p| std::fs::read(p).ok()).and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default(),
            activity: Instant::now(), hovered: false, drag: None, last_saved: None, pending_resume: None, language_install_task:None, language_install_feedback:None,
        }
    }

    fn path() -> Option<PathBuf> { crate::settings::app_dir().map(|dir| dir.join("directlook-player.json")) }

    fn save(&self) -> anyhow::Result<()> {
        if let Some(path) = Self::path() {
            if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
            let temp = path.with_extension("json.tmp");
            std::fs::write(&temp, serde_json::to_vec(&self.config)?)?;
            std::fs::rename(temp, path)?;
        }
        Ok(())
    }

    pub(super) fn step(&self, backwards: bool) -> f64 {
        if backwards { -(f64::from(self.config.back)) } else { f64::from(self.config.forward) }
    }
    pub(super) fn hide_after(&self) -> Option<Duration> {
        (self.config.hide != 0).then(|| Duration::from_secs(u64::from(self.config.hide)))
    }
    pub(super) fn capture_folder(&self) -> Option<&Path> { self.config.capture_folder.as_deref() }
    pub(super) fn auto_subtitles(&self) -> bool { self.config.auto_subtitles }
    pub(super) fn lyrics_show_default(&self) -> bool { self.config.lyrics_show_default }
    pub(super) fn lyrics_reduce_motion(&self) -> bool { self.config.lyrics_reduce_motion }
    pub(super) fn lyrics_delay_ms(&self) -> i32 { self.config.lyrics_delay_ms.clamp(-3000, 3000) }
    pub(super) fn lyrics_stage_mode(&self) -> bool { self.config.lyrics_stage_mode }
    pub(super) fn lyrics_auto_scroll_plain(&self) -> bool { self.config.lyrics_auto_scroll_plain }
    pub(super) fn lyrics_translations(&self) -> bool { self.config.lyrics_translations }
    pub(super) fn lyrics_romanization(&self) -> bool { self.config.lyrics_romanization }
    pub(super) fn lyrics_generate_missing_language(&self)->bool{self.config.lyrics_generate_missing_language}
    pub(super) fn lyrics_font_scale(&self) -> f32 { f32::from(self.config.lyrics_font_scale.clamp(75, 150)) / 100. }
    pub(super) fn lyrics_spacing(&self) -> f32 { f32::from(self.config.lyrics_spacing.clamp(75, 150)) / 100. }
    pub(super) fn lyrics_intensity(&self) -> f32 { f32::from(self.config.lyrics_intensity.clamp(50, 150)) / 100. }
    pub(super) fn lyrics_word_lift(&self) -> bool { self.config.lyrics_word_lift }
    pub(super) fn lyrics_glow(&self) -> bool { self.config.lyrics_glow }
    pub(super) fn lyrics_click_seek(&self) -> bool { self.config.lyrics_click_seek }
    pub(super) fn lyrics_manual_scroll(&self) -> bool { self.config.lyrics_manual_scroll }
    pub(super) fn caption_size(&self) -> f32 { f32::from(self.config.caption_size.clamp(75, 150)) / 100. }
    pub(super) fn caption_language(&self) -> Option<&str> { self.config.caption_language.as_deref() }
    pub(super) fn high_resources(&self)->bool{self.config.high_resources}
    pub(super) fn seek_preview(&self) -> bool { self.config.seek_preview }
    pub(super) fn seek_preview_limit(&self) -> usize { if self.config.high_resources { 240 } else if self.config.large_seek_preview_cache { 36 } else { 12 } }
    pub(super) fn show_chapters(&self) -> bool { self.config.show_chapters }
    pub(super) fn enqueue_neighbors(&self) -> bool { self.config.enqueue_neighbors }

    pub(super) fn gestures(&self) -> (bool, bool) { (self.config.seek_drag, self.config.volume_drag) }

    pub(super) fn opening(&mut self, path: &Path, reopen: bool) {
        self.activity = Instant::now();
        self.hovered = false;
        self.drag = None;
        self.last_saved = None;
        if !reopen {
            self.pending_resume = (self.config.resume && self.config.restore_position && file_kind(path) == FileKind::Video && !crate::look::stream::is_network(path))
                .then(|| self.config.positions.get(path).map(|mark| mark.seconds)).flatten();
        }
    }

    pub(super) fn restore(&mut self, status: rf_player::PlayerState) -> Option<f64> {
        if !status.duration.is_finite() || status.duration <= 0. || !status.playing { return None; }
        self.pending_resume.take().filter(|at| usable_position(*at, status.duration)).map(|at| at / status.duration)
    }

    pub(super) fn record(&mut self, path: &Path, status: rf_player::PlayerState, force: bool) {
        if !self.config.resume || file_kind(path) != FileKind::Video || crate::look::stream::is_network(path) || self.pending_resume.is_some()
            || !status.duration.is_finite() || status.duration <= 0. || !status.position.is_finite() { return; }
        if !force && !status.ended && self.last_saved.is_some_and(|at| at.elapsed() < Duration::from_secs(5)) { return; }
        self.last_saved = Some(Instant::now());
        let changed = if !status.ended && usable_position(status.position, status.duration) {
            let updated = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
            self.config.positions.insert(path.to_path_buf(), Bookmark { seconds: status.position, updated });
            if self.config.positions.len() > MAX_RESUMES
                && let Some(key) = self.config.positions.iter().min_by_key(|(_, mark)| mark.updated).map(|(key, _)| key.clone())
            {
                self.config.positions.remove(&key);
            }
            true
        } else {
            self.config.positions.remove(path).is_some()
        };
        if changed && let Err(e) = self.save() { log::warn!("DirectLook player position: {e:#}"); }
    }
}

fn usable_position(at: f64, duration: f64) -> bool { at >= 5. && at < duration - 5. }

#[derive(Clone, Copy)]
enum Setting { Back, Forward, Hide, Seek, Volume, Resume, Restore, Chapters, AutoSubtitles, CaptionSize, Enqueue, SeekPreview }

impl Setting {
    fn change(self, config: &mut Preferences) {
        fn cycle(current: u8, choices: &[u8]) -> u8 {
            let next = choices.iter().position(|value| *value == current).map_or(0, |i| (i + 1) % choices.len());
            choices[next]
        }
        match self {
            Self::Back => config.back = cycle(config.back, &STEP),
            Self::Forward => config.forward = cycle(config.forward, &STEP),
            Self::Hide => config.hide = cycle(config.hide, &HIDE),
            Self::Seek => config.seek_drag = !config.seek_drag,
            Self::Volume => config.volume_drag = !config.volume_drag,
            Self::Resume => config.resume = !config.resume,
            Self::Restore => config.restore_position = !config.restore_position,
            Self::CaptionSize => config.caption_size = cycle(config.caption_size, &[75, 100, 125, 150]),
            Self::AutoSubtitles => config.auto_subtitles = !config.auto_subtitles,
            Self::SeekPreview => config.seek_preview = !config.seek_preview,
            Self::Chapters => config.show_chapters = !config.show_chapters,
            Self::Enqueue => config.enqueue_neighbors = !config.enqueue_neighbors,
        }
    }
}

impl MediaApp {
    pub(super) fn set_caption_language(&mut self, language: Option<String>, cx: &mut Context<Self>) {
        self.player_settings.config.caption_language = language;
        if self.player_settings.config.caption_language.is_some() {
            self.player_settings.config.auto_subtitles = true;
        }
        if let Err(e) = self.player_settings.save() {
            log::warn!("Could not save subtitle language: {e:#}");
            self.message = Some("Could not save subtitle language.".into());
        }
        cx.notify();
    }

    fn save_playback_settings(&mut self, cx: &mut Context<Self>) {
        if let Err(e) = self.player_settings.save() {
            log::warn!("DirectLook player settings: {e:#}");
            self.message = Some("Could not save playback settings.".into());
        }
        cx.notify();
    }


    fn install_local_language_pack(&mut self,path:PathBuf,cx:&mut Context<Self>){
        if self.player_settings.language_install_task.is_some(){return;}
        self.player_settings.language_install_feedback=None;
        let job=cx.background_spawn(async move{super::lyrics_local_language::install(&path)});
        self.player_settings.language_install_task=Some(cx.spawn(async move|this,cx|{
            let result=job.await;let _=this.update(cx,|this,cx|{
                this.player_settings.language_install_task=None;
                this.player_settings.language_install_feedback=Some(match result{
                    Ok(())=>"Local language pack installed.".into(),
                    Err(e)=>format!("Local language installation failed: {e}"),
                });
                cx.notify();
            });
        }));
        cx.notify();
    }
    fn pick_local_language_pack(&mut self,cx:&mut Context<Self>){
        if self.opening_picker||self.player_settings.language_install_task.is_some(){return;}
        self.opening_picker=true;
        let picked=super::dialogs::open(cx,"Install verified local language ZIP",false,false,Some(("Language pack","*.zip")));
        cx.spawn(async move|this,cx|{
            let result=picked.await;
            let _=this.update(cx,|this,cx|{
                this.opening_picker=false;
                match result{
                    Ok(Ok(Some(mut paths)))=>if let Some(path)=paths.pop(){this.install_local_language_pack(path,cx);},
                    Ok(Ok(None))=>{},
                    _=>{this.player_settings.language_install_feedback=Some("The file picker could not open.".into());cx.notify();}
                }
            });
        }).detach();
    }
    pub(super) fn lyrics_preferences(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        use gpui_kit::assets::IconName as L;
        use crate::settings_view::{card, section};
        use crate::select_box::{Choice, select_box};

        #[derive(Clone, Copy)]
        enum Toggle { Auto, Stage, Seek, Scroll, Plain, Translation, Romanization, Reduced, Lift, Glow }
        #[derive(Clone, Copy)]
        enum Number { Font, Spacing, Intensity }

        let available = self.lyrics_pack_available();
        let c = &self.player_settings.config;
        let groups = [
            ("Display and controls", &[
                ("lyrics-show-default", L::Captions, "Show lyrics automatically", "Open lyrics for each new song with embedded lyrics. They can still be hidden in the player.", c.lyrics_show_default, Toggle::Auto),
                ("lyrics-stage-mode", L::Music, "Karaoke stage mode", "Show the current lyric lines instead of the full scrolling view.", c.lyrics_stage_mode, Toggle::Stage),
                ("lyrics-click-seek", L::Clock, "Click a timed lyric to seek", "Jump playback to the selected line's time.", c.lyrics_click_seek, Toggle::Seek),
                ("lyrics-manual-scroll", L::ListMusic, "Manual scroll and resume", "Browse timed lyrics without moving playback. Resume follows the song again.", c.lyrics_manual_scroll, Toggle::Scroll),
                ("lyrics-plain-auto-scroll", L::ListMusic, "Auto-scroll unsynced lyrics", "Scroll plain embedded lyrics at an estimated pace. This is not synchronized timing.", c.lyrics_auto_scroll_plain, Toggle::Plain),
            ][..]),
            ("Language tracks", &[
                ("lyrics-translations", L::Captions, "Show translations", "Display embedded translations or generated offline lines when available.", c.lyrics_translations, Toggle::Translation),
                ("lyrics-romanization", L::Captions, "Show romanization", "Display embedded romanization or approximate local transliteration when available.", c.lyrics_romanization, Toggle::Romanization),
            ][..]),
            ("Motion and highlighting", &[
                ("lyrics-reduce-motion", L::Activity, "Reduce lyric motion", "Keep timed highlighting while reducing scroll and decorative animations.", c.lyrics_reduce_motion, Toggle::Reduced),
                ("lyrics-word-lift", L::Activity, "Timed word lift", "Raise individual letters and syllables with the highlight. Off keeps the clean, normal motion.", c.lyrics_word_lift, Toggle::Lift),
                ("lyrics-glow", L::Activity, "Active lyric glow", "A soft text halo while singing.", c.lyrics_glow, Toggle::Glow),
            ][..]),
        ];
        let mut list = v_flex().gap_2();
        for (heading, toggles) in groups {
            list = list.child(section(&p, heading));
            for &(id, icon, name, description, on, action) in toggles {
                let control = self.preference_switch(id, name, on, available, &p, cx, move |this, cx| {
                    if !this.lyrics_pack_available() { return; }
                    let c = &mut this.player_settings.config;
                    let value = match action {
                        Toggle::Auto => &mut c.lyrics_show_default,
                        Toggle::Stage => &mut c.lyrics_stage_mode,
                        Toggle::Seek => &mut c.lyrics_click_seek,
                        Toggle::Scroll => &mut c.lyrics_manual_scroll,
                        Toggle::Plain => &mut c.lyrics_auto_scroll_plain,
                        Toggle::Translation => &mut c.lyrics_translations,
                        Toggle::Romanization => &mut c.lyrics_romanization,
                        Toggle::Reduced => &mut c.lyrics_reduce_motion,
                        Toggle::Lift => &mut c.lyrics_word_lift,
                        Toggle::Glow => &mut c.lyrics_glow,
                    };
                    *value = !*value;
                    this.lyrics_stage.reset_motion();
                    this.save_playback_settings(cx);
                });
                list = list.child(card(&p, icon, name, Some(description), control));
            }
        }

        let configured=super::lyrics_local_language::configured();
        let installed=super::lyrics_local_language::available();
        let busy=self.player_settings.language_install_task.is_some();
        let mut language_buttons=h_flex().gap_1().items_center();
        if !installed&&configured {
            if let Some(path)=super::lyrics_local_language::adjacent(){
                language_buttons=language_buttons.child(Button::new("install-local-language-adjacent").small().label("Install local pack").disabled(busy)
                    .on_click(cx.listener(move|this,_,_,cx|this.install_local_language_pack(path.clone(),cx))));
            }
            language_buttons=language_buttons.child(Button::new("install-local-language-import").small().label("Import local ZIP").disabled(busy)
                .on_click(cx.listener(|this,_,_,cx|this.pick_local_language_pack(cx))));
        }
        if installed {language_buttons=language_buttons.child(div().text_sm().child("Installed"));}
        if busy {language_buttons=language_buttons.child(div().text_sm().child("Verifying and installing..."));}
        if !configured {language_buttons=language_buttons.child(div().text_sm().child("Unavailable in this build"));}
        list=list.child(section(&p,"Optional offline language generation"))
            .child(card(&p,L::Captions,"Local language pack",Some("Japanese to English machine translation and offline approximate romanization. Separate optional runtime; no lyric text is sent online."),language_buttons.into_any_element()));
        if let Some(feedback)=&self.player_settings.language_install_feedback{list=list.child(div().text_xs().text_color(p.text_secondary).child(feedback.clone()));}
        let generate=self.preference_switch("lyrics-generate-local-language","Generate missing language tracks locally",c.lyrics_generate_missing_language,available&&installed&&!busy,&p,cx,move|this,cx|{
            if !super::lyrics_local_language::available(){return;}
            this.player_settings.config.lyrics_generate_missing_language=!this.player_settings.config.lyrics_generate_missing_language;
            this.save_playback_settings(cx);
        });
        list=list.child(card(&p,L::Captions,"Generate missing language tracks locally",Some("Only while lyrics are visible. Existing embedded words and timings are preferred. Generated text is line-level and never written into music files."),generate));
        list = list.child(section(&p, "Appearance"));
        let appearance = [
            ("lyrics-size", "Lyric text size", "Scale the lyric text, while preserving the singer's alignment.", c.lyrics_font_scale.clamp(75, 150), &[75, 90, 100, 115, 130, 150][..], Number::Font),
            ("lyrics-spacing", "Lyric line spacing", "Adjust the vertical gap between lyric lines.", c.lyrics_spacing.clamp(75, 150), &[75, 90, 100, 115, 130, 150][..], Number::Spacing),
            ("lyrics-intensity", "Highlight intensity", "Adjust the contrast between active and upcoming lyrics.", c.lyrics_intensity.clamp(50, 150), &[50, 75, 100, 125, 150][..], Number::Intensity),
        ];
        for (id, name, description, value, options, action) in appearance {
            let weak = cx.weak_entity();
            let choices = options.to_vec();
            let control = select_box(id, &p, format!("{value}%"), move |_| {
                choices.iter().map(|&n| {
                    let app = weak.clone();
                    Choice::new(format!("{n}%"), n == value, move |_, cx| {
                        let _ = app.update(cx, |this, cx| {
                            if !this.lyrics_pack_available() { return; }
                            let c = &mut this.player_settings.config;
                            match action {
                                Number::Font => c.lyrics_font_scale = n,
                                Number::Spacing => c.lyrics_spacing = n,
                                Number::Intensity => c.lyrics_intensity = n,
                            }
                            this.lyrics_stage.reset_motion();
                            this.save_playback_settings(cx);
                        });
                    })
                }).collect()
            });
            list = list.child(card(&p, L::Captions, name, Some(description), control));
        }
        let delay = self.player_settings.lyrics_delay_ms();
        let control = h_flex().items_center().gap_1()
            .child(Button::new("lyrics-timing-earlier").small().label("−100 ms")
                .accessibility_label("Show lyrics 100 milliseconds earlier").disabled(!available || delay <= -3000)
                .on_click(cx.listener(|this, _, _, cx| this.adjust_lyrics_delay(Some(-100), cx))))
            .child(Button::new("lyrics-timing-reset").small().label(format!("{delay:+} ms"))
                .accessibility_label("Reset lyric timing to zero").disabled(!available || delay == 0)
                .on_click(cx.listener(|this, _, _, cx| this.adjust_lyrics_delay(None, cx))))
            .child(Button::new("lyrics-timing-later").small().label("+100 ms")
                .accessibility_label("Show lyrics 100 milliseconds later").disabled(!available || delay >= 3000)
                .on_click(cx.listener(|this, _, _, cx| this.adjust_lyrics_delay(Some(100), cx))))
            .into_any_element();
        list.child(section(&p, "Synchronization"))
            .child(card(&p, L::Clock, "Lyric timing", Some("Negative is earlier; positive is later. Select the current value to reset. This does not change your audio file."), control))
    }
    fn adjust_lyrics_delay(&mut self, delta: Option<i32>, cx: &mut Context<Self>) {
        if !self.lyrics_pack_available() { return; }
        self.player_settings.config.lyrics_delay_ms = delta.map_or(0, |delta|
            (self.player_settings.lyrics_delay_ms() + delta).clamp(-3000, 3000));
        self.lyrics_stage.reset_motion();
        self.save_playback_settings(cx);
    }

    pub(super) fn playback_settings(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        use Setting::*;
        use gpui_kit::assets::IconName as L;
        use crate::settings_view::{card, section};
        use crate::select_box::{Choice, select_box};
        let c = &self.player_settings.config;
        let numbers = [
            ("seek-back", L::ArrowLeft, "Seek backward", "Amount to jump when rewinding.", c.back, &STEP[..], Back),
            ("seek-forward", L::ArrowRight, "Seek forward", "Amount to jump when fast-forwarding.", c.forward, &STEP[..], Forward),
            ("auto-hide", L::Video, "Auto-hide fullscreen controls", "Hide playback controls after inactivity.", c.hide, &HIDE[..], Hide),
            ("caption-size", L::Captions, "Plain subtitle text size", "Scale plain text subtitles.", c.caption_size, &[75,100,125,150][..], CaptionSize),
        ];
        let toggles = [
            ("seek-drag", L::ArrowLeftRight, "Drag video horizontally to seek", "Seek directly by dragging the video.", c.seek_drag, true, Seek),
            ("volume-drag", L::Volume2, "Drag video vertically to change volume", "Adjust volume directly on the video.", c.volume_drag, true, Volume),
            ("remember-video", L::Video, "Remember video positions", "Save unfinished video playback positions.", c.resume, true, Resume),
            ("restore-video", L::Video, "Resume from saved video positions", "Continue at the last saved point.", c.resume && c.restore_position, c.resume, Restore),
            ("auto-subtitles", L::Captions, "Turn on available subtitles when opening a video", "Enable an available subtitle track automatically.", c.auto_subtitles, true, AutoSubtitles),
            ("seek-preview-toggle", L::Image, "Seek bar thumbnails for local videos", "Preview a frame by hovering over the timeline.", c.seek_preview, true, SeekPreview),
            ("chapter-marks", L::ListMusic, "Show chapter marks on the seek bar", "Mark available chapters along the timeline.", c.show_chapters, true, Chapters),
            ("enqueue-siblings", L::ListMusic, "Queue other media when opening one local file", "Include nearby supported media in the play queue.", c.enqueue_neighbors, true, Enqueue),
        ];
        let folder = c.capture_folder.as_ref().map_or_else(|| "Ask each time; starts in the video folder".to_owned(), |path| format!("Save automatically to {}", path.to_string_lossy()));
        let mut list = v_flex().gap_2().child(section(&p, "Playback controls"));
        for (id, icon, name, description, value, options, action) in numbers {
            let label = move |n| if matches!(action, CaptionSize) { format!("{n}%") } else if matches!(action, Hide) && n == 0 { "Never".into() } else { format!("{n} s") };
            let choices = options.to_vec();
            let weak = cx.weak_entity();
            let control = select_box(id, &p, label(value), move |_| {
                choices.iter().map(|&n| {
                    let app = weak.clone();
                    Choice::new(label(n), n == value, move |_, cx| {
                        let _ = app.update(cx, |this, cx| {
                            let cfg = &mut this.player_settings.config;
                            match action { Back => cfg.back=n, Forward => cfg.forward=n, Hide => cfg.hide=n, CaptionSize => cfg.caption_size=n, _ => {} }
                            this.save_playback_settings(cx);
                        });
                    })
                }).collect()
            });
            list = list.child(card(&p, icon, name, Some(description), control));
        }
        list = list.child(section(&p, "Playback behavior"));
        for (id, icon, name, description, on, enabled, action) in toggles {
            let control = self.preference_switch(id,name,on,enabled,&p,cx,move |this,cx| {
                action.change(&mut this.player_settings.config);
                if matches!(action, SeekPreview) { this.reset_seek_previews(cx); }
                this.save_playback_settings(cx);
            });
            list = list.child(card(&p, icon, name, Some(description), control));
        }
        let clear = Button::new("clear-video-positions").small().ghost().label("Clear history").disabled(c.positions.is_empty())
            .on_click(cx.listener(|this, _, window, cx| this.confirm_clear_video_positions(window, cx))).into_any_element();
        let folder_actions = h_flex().gap_2().flex_wrap().child(Button::new("capture-folder-choose").small().ghost().label("Choose folder")
            .on_click(cx.listener(|this, _, _, cx| this.pick_capture_folder(cx))))
            .children(c.capture_folder.is_some().then(|| Button::new("capture-folder-open").small().ghost().label("Open folder")
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(path) = this.player_settings.capture_folder()
                        && let Err(err) = rf_win::shell::open(path) {
                        log::warn!("DirectLook open capture folder: {err:#}");
                        this.message = Some("Could not open the frame save folder.".into()); cx.notify();
                    }
                }))))
            .children(c.capture_folder.is_some().then(|| Button::new("capture-folder-reset").small().ghost().label("Reset")
                .on_click(cx.listener(|this, _, _, cx| this.set_capture_folder(None, cx))))).into_any_element();
        list.child(section(&p,"Saved data and capture"))
            .child(card(&p,L::Video,&format!("Saved video positions ({})",c.positions.len()),Some("Remove saved playback progress without deleting any media."),clear))
            .child(card(&p,L::Folder,"Video frame save folder",Some(&folder),folder_actions))
    }

    pub(super) fn preview_performance_settings(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        use gpui_kit::assets::IconName as L;
        use crate::settings_view::{card, section};
        let high = self.player_settings.high_resources();
        let expanded = self.player_settings.config.large_seek_preview_cache;
        let high_control = self.preference_switch("high-resource-media-cache","High-resource media caching",high,true,&p,cx,|this,cx| {
            let old=this.player_settings.config.high_resources;this.player_settings.config.high_resources=!old;
            if let Err(err)=this.player_settings.save() {this.player_settings.config.high_resources=old;log::warn!("HyperMedia resource preference: {err:#}");this.message=Some("Could not save performance setting.".into());}
            else {this.reset_seek_previews(cx);} cx.notify();
        });
        let cache_control = self.preference_switch("large-seek-preview-cache","Keep more seek previews",expanded,true,&p,cx,|this,cx| {
            let old=this.player_settings.config.large_seek_preview_cache;this.player_settings.config.large_seek_preview_cache=!old;
            if let Err(err)=this.player_settings.save() {this.player_settings.config.large_seek_preview_cache=old;log::warn!("HyperMedia preview cache setting: {err:#}");this.message=Some("Could not save the preview cache setting.".into());}
            else if old {this.reset_seek_previews(cx);} cx.notify();
        });
        v_flex().gap_2().child(section(&p,"Memory and responsiveness"))
            .child(card(&p,L::HardDrive,"High-resource media caching",Some("Pre-decode exact frames when they fit in spare RAM, cache audio blocks and animated images. Uses more RAM and decoding time; applies on the next media open."),high_control))
            .child(card(&p,L::Image,"Keep more seek previews",Some("Retains 36 instead of 12 recent video thumbnails, adding up to around 1.3 MiB of pixels. Playback itself is unchanged."),cache_control))
    }

    pub(super) fn open_local_selection(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let single = if let [path] = paths.as_slice() {
            (self.player_settings.enqueue_neighbors() && !crate::look::stream::is_network(path)
                && !path.as_os_str().to_string_lossy().starts_with(r"\\") && file_kind(path) != FileKind::Image).then(|| path.clone())
        } else { None };
        self.open_paths(paths, cx);
        if let Some(path) = single {
            let revision = self.media_revision;
            let probe = path.clone();
            let job = cx.background_spawn(async move { neighboring_media(&probe) });
            cx.spawn(async move |this, cx| {
                let nearby = job.await;
                if !nearby.is_empty() {
                    let _ = this.update(cx, |this, cx| {
                        // Don't replace user changes made while the directory was scanned.
                        if this.media_revision == revision && this.paths.as_slice() == std::slice::from_ref(&path) {
                            this.append(nearby, cx);
                        }
                    });
                }
            }).detach();
        }
    }

    fn confirm_clear_video_positions(&self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::prompt::{self, Button, Kind};
        let weak = cx.entity().downgrade();
        prompt::show("Clear saved video positions?", Some("Videos will open at the beginning until they have a new saved position.".into()), None,
            vec![Button::new("Cancel", Kind::Normal, |_, _, _| Ok(())), Button::new("Clear history", Kind::Danger, move |_, _, cx| {
                let result = weak.update(cx, |this, cx| {
                    let old = std::mem::take(&mut this.player_settings.config.positions);
                    if let Err(err) = this.player_settings.save() {
                        this.player_settings.config.positions = old;
                        log::warn!("DirectLook clear playback history: {err:#}");
                        return Err("Could not clear playback history.".into());
                    }
                    this.player_settings.pending_resume = None;
                    cx.notify();
                    Ok(())
                });
                result.unwrap_or(Ok(()))
            })], window, cx);
    }

    fn pick_capture_folder(&self, cx: &mut Context<Self>) {
        let result = super::dialogs::open(cx, "Choose the video frame save folder", true, false, None);
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = result.await && let Some(path) = paths.into_iter().next() {
                let _ = this.update(cx, |this, cx| this.set_capture_folder(Some(path), cx));
            }
        }).detach();
    }

    fn set_capture_folder(&mut self, folder: Option<PathBuf>, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.player_settings.config.capture_folder, folder);
        if let Err(err) = self.player_settings.save() {
            self.player_settings.config.capture_folder = old;
            log::warn!("DirectLook capture folder preference: {err:#}");
            self.message = Some("Could not save the frame folder setting.".into());
        }
        cx.notify();
    }

    pub(super) fn relative_seek(&mut self, offset: f64, cx: &mut Context<Self>) {
        let status = self.status(cx);
        if status.duration.is_finite() && status.duration > 0. {
            self.seek((status.position + offset) / status.duration, cx);
        }
    }

    pub(super) fn mark_playback_activity(&mut self, cx: &mut Context<Self>) {
        let was_idle = self.player_settings.hide_after().is_some_and(|delay| self.player_settings.activity.elapsed() >= delay);
        self.player_settings.activity = Instant::now();
        if was_idle { cx.notify(); }
    }
}

fn neighboring_media(current: &Path) -> Vec<PathBuf> {
    const MAX_SIBLINGS: usize = 2_048;
    const MAX_DIRECTORY_ENTRIES: usize = 8_192;
    let Some(entries) = current.parent().and_then(|dir| std::fs::read_dir(dir).ok()) else { return Vec::new() };
    let mut paths: Vec<_> = entries.take(MAX_DIRECTORY_ENTRIES).filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|ft| ft.is_file()))
        .map(|entry| entry.path())
        .filter(|path| path != current && match file_kind(path) {
            FileKind::Music => true,
            FileKind::Video => super::is_video(path),
            FileKind::Image => false,
        })
        .take(MAX_SIBLINGS).collect();
    paths.sort_by_cached_key(|path| path.file_name().map(|name| name.to_string_lossy().to_lowercase()).unwrap_or_default());
    paths
}

impl MediaApp {
    pub(super) fn custom_playback_value(&mut self, ratio: bool, window: &mut Window, cx: &mut Context<Self>) {
        use crate::prompt::{self, Button, Kind};
        use crate::look::viewers::video::VideoScale;
        let limits = self.media.as_ref().and_then(|m| m.read(cx).speed_limits()).unwrap_or((0.5, 2.0));
        let initial = if ratio {
            match self.playback.scale {
                VideoScale::Custom(w, h) => format!("{w}:{h}"),
                _ => "16:9".into(),
            }
        } else {
            self.media.as_ref().and_then(|m| m.read(cx).reported_speed()).or(self.playback.speed).unwrap_or(1.).to_string()
        };
        let revision = self.media_revision;
        let weak = cx.entity().downgrade();
        let apply = Button::new("Apply", Kind::Primary, move |text, _, cx| {
            let text = text.unwrap_or_default();
            let scale = if ratio {
                let (w, h) = custom_ratio(&text).ok_or("Enter a width:height ratio, for example 21:9.")?;
                Some(VideoScale::Custom(w, h))
            } else { None };
            let speed = if !ratio {
                Some(text.trim().trim_end_matches('x').parse::<f64>().ok()
                    .filter(|speed| (limits.0..=limits.1).contains(speed))
                    .ok_or_else(|| format!("Enter a speed from {:.2} to {:.2}.", limits.0, limits.1))?)
            } else { None };
            let _ = weak.update(cx, |this, cx| {
                if this.media_revision != revision { return; }
                if let Some(scale) = scale { this.set_video_scale(scale, cx); }
                if let Some(speed) = speed { this.set_play_speed(speed, cx); }
                cx.notify();
            });
            Ok(())
        });
        prompt::show(
            if ratio { "Custom aspect ratio" } else { "Custom playback speed" }, None,
            Some((initial, if ratio { "Width:height".into() } else { format!("{:.2} to {:.2}", limits.0, limits.1) })),
            vec![Button::new("Cancel", Kind::Normal, |_, _, _| Ok(())), apply], window, cx,
        );
    }

    pub(super) fn video_gesture(&mut self, ev: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.player_settings.drag.take() else { return };
        let dx = f32::from(ev.position.x - drag.origin.x);
        let dy = f32::from(ev.position.y - drag.origin.y);
        let (seek, volume) = self.player_settings.gestures();
        if dx.abs().max(dy.abs()) < 7. {
            self.toggle_play(cx);
            if drag.double_click { self.fullscreen(window, cx); }
        } else if seek && dx.abs() >= dy.abs() {
            let duration = self.status(cx).duration;
            if duration.is_finite() && duration > 0. {
                let offset = f64::from(dx / f32::from(window.viewport_size().width).max(1.)) * duration.min(120.);
                self.seek((drag.position + offset) / duration, cx);
            }
        } else if volume && dy.abs() > dx.abs() {
            let delta = -dy / f32::from(window.viewport_size().height).max(1.);
            self.set_audio(drag.volume + delta, false, cx);
        }
        self.mark_playback_activity(cx);
        cx.notify();
    }
}

pub(super) fn custom_ratio(text: &str) -> Option<(u16, u16)> {
    let (lhs, rhs) = text.trim().split_once(':')?;
    let w = lhs.trim().parse::<u16>().ok()?;
    let h = rhs.trim().parse::<u16>().ok()?;
    if w == 0 || h == 0 || !(0.1..=10.).contains(&(f64::from(w) / f64::from(h))) { return None; }
    Some((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capture_folder_migrates_without_resetting_existing_preferences() {
        let mut prefs: Preferences = serde_json::from_str(r#"{"back":15,"resume":true}"#).unwrap();
        assert_eq!(prefs.back, 15);
        assert!(prefs.resume && prefs.capture_folder.is_none());
        assert!(prefs.restore_position && prefs.show_chapters);
        prefs.capture_folder = Some(PathBuf::from("C:/fixture/captures"));
        let round_trip: Preferences = serde_json::from_slice(&serde_json::to_vec(&prefs).unwrap()).unwrap();
        assert_eq!(round_trip.capture_folder, prefs.capture_folder);
    }

    #[test]
    fn lyrics_preferences_migrate_and_round_trip() {
        let mut prefs: Preferences = serde_json::from_str(r#"{"back":15,"resume":true}"#).unwrap();
        assert!(!prefs.lyrics_show_default && !prefs.lyrics_reduce_motion);
        assert_eq!(prefs.lyrics_delay_ms, 0);
        assert!(!prefs.lyrics_stage_mode && !prefs.lyrics_auto_scroll_plain);
        assert!(!prefs.lyrics_translations && !prefs.lyrics_romanization && !prefs.lyrics_word_lift && !prefs.lyrics_glow);
        assert!(prefs.lyrics_click_seek && prefs.lyrics_manual_scroll);
        assert_eq!((prefs.lyrics_font_scale, prefs.lyrics_spacing, prefs.lyrics_intensity), (100, 100, 100));
        prefs.lyrics_show_default = true;
        prefs.lyrics_reduce_motion = true;
        prefs.lyrics_delay_ms = -400;
        prefs.lyrics_stage_mode = true;
        prefs.lyrics_auto_scroll_plain = true;
        prefs.lyrics_translations = true;
        prefs.lyrics_romanization = true;
        prefs.lyrics_word_lift = true;
        prefs.lyrics_glow = true;
        prefs.lyrics_click_seek = false;
        prefs.lyrics_manual_scroll = false;
        prefs.lyrics_font_scale = 130;
        prefs.lyrics_spacing = 75;
        prefs.lyrics_intensity = 150;
        let round_trip: Preferences = serde_json::from_slice(&serde_json::to_vec(&prefs).unwrap()).unwrap();
        assert!(round_trip.lyrics_show_default && round_trip.lyrics_reduce_motion && round_trip.resume);
        assert_eq!(round_trip.lyrics_delay_ms, -400);
        assert!(round_trip.lyrics_stage_mode && round_trip.lyrics_auto_scroll_plain);
        assert!(round_trip.lyrics_translations && round_trip.lyrics_romanization && round_trip.lyrics_word_lift && round_trip.lyrics_glow);
        assert!(!round_trip.lyrics_click_seek && !round_trip.lyrics_manual_scroll);
        assert_eq!((round_trip.lyrics_font_scale, round_trip.lyrics_spacing, round_trip.lyrics_intensity), (130, 75, 150));
        assert_eq!(round_trip.back, 15);
    }

    #[test]
    fn validates_custom_ratios() {
        assert_eq!(custom_ratio("21 : 9"), Some((21, 9)));
        for bad in ["4", "16:0", "0:9", "1000:1", "3:2:1", "-1:9"] { assert_eq!(custom_ratio(bad), None); }
    }
    #[test]
    fn resume_ignores_intro_and_completed_video() {
        assert!(!usable_position(3., 100.));
        assert!(usable_position(30., 100.));
        assert!(!usable_position(96., 100.));
    }
}
