//! Full DirectLook window. The preview process retains its existing IPC and lifecycle.

mod player_settings;
mod windows_integration;
mod system_transport;
mod taskbar_transport;
mod appearance;
mod theme_settings;
mod dialogs;
mod catalog;
mod mp4_kind;
mod diagnostics;
mod comparison;
mod thumb_cache;
mod seek_preview;
mod dlna;
mod cast;
mod formats;
mod lyrics_pack;
mod lyrics_local_language;
mod lyrics_column;
mod icons;
mod menus;
mod motion;
mod music;
mod music_stage;
mod lyrics_data;
mod lyrics_stage;
mod lyrics_engine;
mod tunnel;
mod navigation;
mod aac_m4a_copy;
mod native_export;
mod opus_export;
mod opus_ogg_copy;
mod opus_webm_export;
mod webm_export;
mod conversion_ui;
mod video_animation_export;
mod video_still_export;
mod conversion_preferences;
mod network;
mod pages;
mod photo_view;
mod photo_metadata;
pub(in crate::look) mod photo_animation;
mod avif_lossless;
mod jpeg_browsing;
mod photo_glyphs;
mod playlists;
mod queue_recovery;
mod view;
mod playback;
mod advanced;
mod ass;
mod ass_fonts;
mod ass_text;
mod ass_overlay;
mod ass_reference;
mod pgs;
mod vobsub;
mod subtitles;
mod mkv_subtitles;
mod mp4_subtitles;
mod hls_captions;
mod shortcuts;

use std::collections::{HashMap, hash_map::RandomState};
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::component::TitleBar;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use super::viewer::Probe;
use super::viewers::{image, video};

const TITLE: &str = "HyperMedia";
const RECENT_LIMIT: usize = 36;

fn reference_style() -> bool {
    std::env::var_os("DIRECTLOOK_MEDIA_REFERENCE_STYLE").is_some()
}

pub(super) fn run(paths: Vec<PathBuf>) {
    let paths: Vec<_> = paths.into_iter().map(|path| std::path::absolute(&path).unwrap_or(path)).collect();
    rf_win::ownfolder::leave();
    // File arguments use the same built-in viewer as in-app opens, including
    // when another DirectLook instance receives them by IPC.
    let name = format!("directlook-player-{}-{}", super::ipc::app_name(), super::media_mode::instance_suffix());
    let packet = serde_json::to_string(&paths).expect("media paths");
    let _instance = match rf_win::single_instance::acquire_app(&name, &packet) {
        rf_win::single_instance::Role::Forwarded => return,
        rf_win::single_instance::Role::Primary(guard) => guard,
    };
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<Vec<PathBuf>>();
    rf_win::single_instance::serve_app(&name, move |packet| {
        if let Ok(paths) = serde_json::from_str(&packet) {
            let _ = tx.unbounded_send(paths);
        }
    });

    crate::install_panic_log();
    rf_win::shell::suppress_critical_error_dialogs();
    // Media's shell-thumbnail entry points acquire and keep GDI+ themselves.
    // Do not start its helper thread on the Home window's critical path.
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).format_timestamp_millis().init();
    crate::fast_start::before_app(false);
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        rf_win::shell::mark_ui_thread();
        gpui_kit::init(cx);
        crate::glass_watch::enable_directlook_popups(cx);
        let appearance = appearance::Appearance::load(cx);
        cx.set_quit_mode(QuitMode::LastWindowClosed);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1280.), px(810.)), cx))),
            window_min_size: Some(size(px(360.), px(250.))),
            ..TitleBar::window_options()
        };
        let window = cx.open_window(options, move |window, cx| {
            window.set_window_title(TITLE);
            let owner = super::window::hwnd_of(window);
            cx.set_global(dialogs::Owner(owner));
            cx.new(|cx| {
                let weak_media = cx.entity().downgrade();
                window.on_window_should_close(cx, move |_, cx| {
                    let _ = weak_media.update(cx, |media: &mut MediaApp, cx| {
                        media.close_photo_projector(cx);
                        media.checkpoint_playlist(cx);
                        media.checkpoint_recovery(cx);
                    });
                    rf_win::preview_host::detach_from(owner);
                    true
                });
                let mut media = MediaApp::new(cx);
                media.appearance = appearance;
                media.appearance.observe(window, cx);
                media.init_layout(window, cx);
                window.focus(&media.focus, cx);
                media.diagnostics_autostart(cx);
                media.open_local_selection(paths, cx);
                media.load_library(cx);
                media.load_queue_recovery(cx);
                media
            })
        });
        match window {
            Ok(window) => {
                cx.spawn(async move |cx| {
                    use futures::StreamExt;
                    while let Some(paths) = rx.next().await {
                        if window
                            .update(cx, |media, window, cx| {
                                window.activate_window();
                                window.focus(&media.focus, cx);
                                media.open_local_selection(paths, cx);
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(error) => {
                log::error!("HyperMedia window: {error:#}");
                cx.quit();
            }
        }
    });
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Page {
    #[default]
    Home,
    Music,
    Images,
    Videos,
    Network,
    Queue,
    Playlists,
    Search,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Music,
    Image,
    Video,
}

fn file_kind(path: &Path) -> FileKind {
    let ext = Probe::ext_of(path);
    if let Some((kind, _)) = formats::additional(&ext) {
        return kind;
    }
    if matches!(ext.as_str(), "mp4" | "m4v" | "webm") && mp4_kind::cached_music(path) {
        FileKind::Music
    } else if image::EXTENSIONS.contains(&ext.as_str()) {
        FileKind::Image
    } else if matches!(
        ext.as_str(),
        "aac"
            | "ac3"
            | "aif"
            | "aifc"
            | "aiff"
            | "alac"
            | "ape"
            | "caf"
            | "dts"
            | "flac"
            | "m4a"
            | "m4b"
            | "mka"
            | "mp2"
            | "mp3"
            | "oga"
            | "ogg"
            | "opus"
            | "wav"
            | "wave"
            | "bwf"
            | "weba"
            | "wma"
            | "wv"
    ) {
        FileKind::Music
    } else {
        FileKind::Video
    }
}

/// Preview only offers the dedicated player for supported media extensions.
pub(super) fn supports_preview_handoff(path: &Path) -> bool {
    let ext = Probe::ext_of(path);
    image::EXTENSIONS.contains(&ext.as_str()) || formats::additional(&ext).is_some() || is_video(path)
}

fn is_video(path: &Path) -> bool {
    rf_player::can_open(path) || rf_win::preview_host::is_playable(path)
        || formats::additional(&Probe::ext_of(path)).is_some_and(|(kind, _)| kind == FileKind::Video)
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Library {
    recent: Vec<PathBuf>,
    hidden_home: Vec<PathBuf>,
    #[serde(skip)]
    home_rows: Vec<PathBuf>,
    playlists: Vec<playlists::Playlist>,
    music_visual: music::Visual,
    stretch_music_cover: bool,
    tunnel_settings: music_stage::TunnelSettings,
    folders: catalog::Folders,
    opened_picture_folders: Vec<PathBuf>,
}

fn same_home_path(a: &Path,b: &Path) -> bool {
    // Windows path casing can differ between the library and Open File.
    a == b || home_path_key(a)==home_path_key(b)
}
fn home_path_key(path:&Path)->String { path.to_string_lossy().replace('/', r"\").to_lowercase() }
impl Library {
    fn rebuild_home(&mut self) {
        let hidden:std::collections::HashSet<_>=self.hidden_home.iter().map(|path|home_path_key(path)).collect();
        self.home_rows=self.recent.iter().filter(|path| !hidden.contains(&home_path_key(path))).cloned().collect();
    }
    fn hide_home(&mut self,path: &Path) -> bool {
        if !self.home_rows.iter().any(|item|same_home_path(item,path)) || self.hidden_home.iter().any(|item|same_home_path(item,path)) {return false;}
        self.hidden_home.push(path.to_path_buf());
        true
    }
}
fn library_path() -> Option<PathBuf> {
    crate::settings::app_dir().map(|folder| folder.join("directlook-media.json"))
}

enum Photo {
    Loading(Option<Arc<RenderImage>>),
    Ready(Arc<RenderImage>),
    Failed,
}

#[derive(PartialEq, Eq)]
struct TransportUpdate {
    tenth_second: u64,
    playing: bool,
    duration: u64,
    ended: bool,
    failed: bool,
}

struct MediaApp {
    appearance: appearance::Appearance,
    opening_picker: bool,
    motion: motion::Motion,
    music_stage: music_stage::MusicStage,
    lyrics_stage: lyrics_stage::LyricsStage,
    tunnel_focus: [FocusHandle; 5],
    tunnel_save: Option<Task<()>>,
    media_revision: u64,
    playback: playback::Playback,
    layout: pages::LayoutState,
    seek_previews: seek_preview::SeekPreviews,
    shortcuts: shortcuts::Shortcuts,
    focus: FocusHandle,
    page: Page,
    navigation: navigation::Navigation<pages::Location>,
    network: network::Network,
    dlna: dlna::Browser,
    sidebar: bool,
    expanded: bool,
    more_open: bool,
    queue_open: bool,
    queue_durations: music::Durations,
    queue_scroll: UniformListScrollHandle,
    queue_recovery: queue_recovery::Recovery,
    library: Library,
    library_loaded: bool,
    index: catalog::MediaIndex,
    index_scan: Option<Task<()>>,
    index_scan_restart: bool,
    index_updated: Option<std::time::Instant>,
    music_tags: Option<catalog::MusicTags>,
    music_tags_scan: Option<Task<()>>,
    music_tags_dirty: bool,
    music_tags_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    wanted_thumbnails: Vec<PathBuf>,
    visible_thumbnail_count: usize,
    thumbnail_side: u32,
    thumbnails: thumb_cache::Cache<Arc<RenderImage>, Option<catalog::FileStamp>>,
    thumbnail_loads: HashMap<PathBuf, (Arc<std::sync::atomic::AtomicBool>, Task<()>)>,

    paths: Vec<PathBuf>,
    order: Vec<usize>,
    cursor: usize,
    shuffle: bool,
    repeat: Repeat,
    current: Option<PathBuf>,
    media: Option<Entity<video::MediaView>>,
    media_observer: Option<Subscription>,
    last_transport: Option<TransportUpdate>,
    cached_home_view: Option<Entity<view::CachedHomePane>>,
    home_clock_tick: Option<Entity<view::HomeClockTick>>,
    playlist_queue: Option<usize>,
    playlist_transport: Option<playlists::ProgressSession>,
    remembered_current: bool,
    player_settings: player_settings::PlayerSettings,
    diagnostics: diagnostics::Diagnostics,
    comparison: comparison::Comparison,
    system_transport: Option<system_transport::Session>,
    thumbnail_transport: Option<taskbar_transport::Session>,
    thumbnail_attempt: Option<std::time::Instant>,
    transport_attempt: Option<std::time::Instant>,
    media_open: Option<Task<()>>,
    photo: Option<(PathBuf, Photo)>,
    photo_view: photo_view::PhotoView,
    photo_open: Option<Task<()>>,
    jpeg_browsing: jpeg_browsing::JpegBrowsing,
    photo_animation: Option<Task<()>>,
    format_export: Option<Task<()>>,
    windows_setup_busy: bool,
    video_image_progress: Option<formats::VideoImageProgress>,
    video_image_progress_watch: Option<Task<()>>,
    allow_conversion_once: bool,
    conversion_large_default: bool,
    export_prompt: Option<conversion_ui::ExportPrompt>,
    export_recovery: Option<conversion_ui::ExportRecovery>,
    ffmpeg_download: Option<Task<()>>,
    ffmpeg_feedback: Option<String>,
    jxl_pack: Option<PathBuf>,
    missing_format: Option<PathBuf>,
    format_pack: Option<PathBuf>,
    converted: Option<formats::Converted>,
    volume: f32,
    muted: bool,
    message: Option<String>,
    scrub: Option<f64>,
}

impl MediaApp {
    fn new(cx: &mut Context<Self>) -> Self {
        let mut app = Self {
            appearance: appearance::Appearance::default(),
            opening_picker:false,
            motion: motion::Motion::default(),
            music_stage: music_stage::MusicStage::default(),
            lyrics_stage: lyrics_stage::LyricsStage::default(),
            tunnel_focus: std::array::from_fn(|_| cx.focus_handle()),
            tunnel_save: None,
            media_revision: 0,
            playback: playback::Playback::default(),
            layout: pages::LayoutState::default(),
            seek_previews: Default::default(),
            shortcuts: shortcuts::Shortcuts::load(),
            focus: cx.focus_handle(),
            page: Page::Home,
            navigation: navigation::Navigation::default(),
            network: network::Network::default(),
            dlna: dlna::Browser::default(),
            sidebar: true,
            expanded: false,
            more_open: false,
            queue_open: false,
            queue_durations: music::Durations::default(),
            queue_scroll: UniformListScrollHandle::default(),
            queue_recovery: queue_recovery::Recovery::default(),
            library: Library::default(),
            library_loaded: false,
            index: catalog::MediaIndex::default(),
            index_scan: None,
            index_scan_restart: false,
            index_updated: None,
            music_tags: None,
            music_tags_scan: None,
            music_tags_dirty: true,
            music_tags_cancel: None,
            wanted_thumbnails: Vec::new(),
            visible_thumbnail_count: 0,
            thumbnail_side: thumb_cache::THUMB_MAX,
            thumbnails: thumb_cache::Cache::new(),
            thumbnail_loads: HashMap::new(),

            paths: Vec::new(),
            order: Vec::new(),
            cursor: 0,
            shuffle: false,
            repeat: Repeat::Off,
            current: None,
            media: None,
            media_observer: None,
            last_transport: None,
            cached_home_view: None,
            home_clock_tick: None,
            playlist_queue: None,
            playlist_transport: None,
            remembered_current: false,
            player_settings: player_settings::PlayerSettings::load(),
            diagnostics: diagnostics::Diagnostics::default(),
            comparison: comparison::Comparison::default(),
            system_transport: None,
            thumbnail_transport: None,
            thumbnail_attempt: None,
            transport_attempt: None,
            media_open: None,
            photo: None,
            photo_view: photo_view::PhotoView::with_preferences(),
            photo_open: None,
            jpeg_browsing: jpeg_browsing::JpegBrowsing::default(),
            photo_animation: None,
            format_export: None,
            windows_setup_busy: false,
            video_image_progress: None,
            video_image_progress_watch: None,
            allow_conversion_once: false,
            conversion_large_default: conversion_preferences::large_default(),
            export_prompt: None,
            export_recovery: None,
            ffmpeg_download: None,
            ffmpeg_feedback: None,
            jxl_pack: formats::installed_jxl(),
            missing_format: None,
            format_pack: formats::installed(),
            converted: None,
            volume: super::config::LookSettings::load().look_volume.clamp(0.0, 1.0),
            muted: false,
            message: None,
            scrub: None,
        };
        app.initialize_lyrics_pack(cx);
        app
    }

    fn load_library(&mut self, cx: &mut Context<Self>) {
        let job = cx.background_spawn(async {
            library_path()
                .and_then(|file| std::fs::read(file).ok())
                .and_then(|bytes| serde_json::from_slice::<Library>(&bytes).ok())
                .unwrap_or_default()
        });
        cx.spawn(async move |this, cx| {
            let saved = job.await;
            let _ = this.update(cx, |this, cx| {
                let mut dirty = !this.library.recent.is_empty() || !this.library.opened_picture_folders.is_empty();
                for folder in saved.opened_picture_folders {
                    let before = this.library.opened_picture_folders.len();
                    if before == photo_view::REMEMBERED_PICTURE_FOLDERS { break; }
                    if !this.library.opened_picture_folders.contains(&folder)
                        && catalog::ordinarily_rememberable_image_dir(&folder)
                    { this.library.opened_picture_folders.push(folder); }
                }
                dirty |= this.library.opened_picture_folders.len() > photo_view::REMEMBERED_PICTURE_FOLDERS;
                for path in saved.recent {
                    if !this.library.recent.contains(&path) {
                        this.library.recent.push(path);
                    }
                }
                this.library.recent.truncate(RECENT_LIMIT);
                this.library.hidden_home=saved.hidden_home;
                this.sync_home_rows();
                this.library.playlists = saved.playlists;
                this.library.folders = saved.folders;
                this.library.music_visual = saved.music_visual;
                this.library.stretch_music_cover = saved.stretch_music_cover;
                this.library.tunnel_settings = saved.tunnel_settings;
                this.library_loaded = true;
                this.refresh_music_folders_if_visible(cx);
                this.refresh_index(cx);
                if dirty {
                    this.save_library();
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_index(&mut self, cx: &mut Context<Self>) {
        if !self.library_loaded {
            return;
        }
        if self.index_scan.is_some() {
            self.index_scan_restart = true;
            return;
        }
        use futures::{StreamExt, stream::FuturesUnordered};
        let started = std::time::Instant::now();
        let path = library_path().map(|file| file.with_file_name("directlook-music-library-v1.json"));
        let (warm_tx, warm) = futures::channel::oneshot::channel();
        let mut warm_tx = Some(warm_tx);
        let allow_warm = self.index_updated.is_none();
        let mut jobs = [Page::Music, Page::Images, Page::Videos].into_iter().map(|page| {
            let extra = self.library.folders.clone();
            let path = path.clone();
            let warm_tx = if page == Page::Music { warm_tx.take() } else { None };
            cx.background_spawn(async move {
                if let Some(tx) = warm_tx {
                    let snapshot = if allow_warm {
                        path.as_ref().and_then(|file| {
                            let tags = file.with_file_name("directlook-music-tags-v2.json");
                            catalog::load_music_snapshot(&extra, file, &tags)
                        })
                    } else { None };
                    let _ = tx.send(snapshot);
                }
                let section = catalog::scan_section(extra, page);
                if page == Page::Music && let Some(file) = path {
                    catalog::save_music_snapshot(&file, &section);
                }
                (page, section)
            })
        }).collect::<FuturesUnordered<_>>();
        self.index_scan = Some(cx.spawn(async move |this, cx| {
            if let Ok(Some((section, tags))) = warm.await {
                if this.update(cx, |this, cx| {
                    if this.index_scan_restart { return; }
                    log::info!("DirectLook warm music: files={}, elapsed_ms={}", section.files.len(), started.elapsed().as_millis());
                    this.index.set_section(Page::Music, section);
                    this.music_tags = Some(tags);
                    this.music_tags_dirty = false;
                    this.rebuild_search();
                    this.rebuild_music_rows_preserving_scroll();
                    cx.notify();
                }).is_err() { return; }
            }
            while let Some((page, section)) = jobs.next().await {
                if this.update(cx, |this, cx| {
                    let music_changed = page == Page::Music && this.index.music != section.files;
                    log::info!("DirectLook section: {page:?}, files={}, elapsed_ms={}", section.files.len(), started.elapsed().as_millis());
                    this.index.set_section(page, section);
                    this.rebuild_search();
                    if page == Page::Music {
                        this.music_tags_dirty = true;
                    }
                    if music_changed {
                        if let Some(cancel) = this.music_tags_cancel.take() {
                            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        this.music_tags_scan = None;
                        // Keep already known tags while new tracks get indexed, but remove stale group membership.
                        if let Some(tags) = this.music_tags.as_mut() {
                            tags.retain_paths(&this.index.music);
                        }
                        this.sync_music_group_cache(this.page);
                        this.rebuild_music_rows_preserving_scroll();
                    }
                    if page == Page::Music && (this.page == Page::Music || this.has_search_query()) {
                        this.load_music_tags(cx);
                    }
                    cx.notify();
                }).is_err() { return; }
            }
            let _ = this.update(cx, |this, cx| {
                this.index_scan = None;
                if this.index_updated.is_some() { this.reconcile_thumbnails(cx); }
                this.index_updated = Some(std::time::Instant::now());
                if std::mem::take(&mut this.index_scan_restart) { this.refresh_index(cx); }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn load_music_tags(&mut self, cx: &mut Context<Self>) {
        if !self.music_tags_dirty || self.music_tags_scan.is_some() || self.index.music.is_empty() {
            return;
        }
        self.music_tags_dirty = false;
        let paths = self.index.music.clone();
        let cache = library_path().map(|file| file.with_file_name("directlook-music-tags-v2.json"));
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.music_tags_cancel = Some(cancel.clone());
        let job = cx.background_spawn(async move { catalog::music_tags(paths, &cancel, cache) });
        self.music_tags_scan = Some(cx.spawn(async move |this, cx| {
            let tags = job.await;
            let _ = this.update(cx, |this, cx| {
                log::info!("DirectLook tags: albums={}, artists={}", tags.albums.len(), tags.artists.len());
                this.music_tags_scan = None;
                this.music_tags_cancel = None;
                if this.music_tags.as_ref().is_none_or(|current| current.tracks != tags.tracks) {
                    this.music_tags = Some(tags);
                    this.rebuild_search();
                    this.rebuild_music_rows_preserving_scroll();
                    cx.notify();
                }
                if this.page == Page::Music { this.load_music_tags(cx); }
            });
        }));
    }

    fn pick_library_folders(&mut self, page: Page, cx: &mut Context<Self>) {
        let result = dialogs::open(cx, "Add media folders", true, true, None);
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = result.await {
                let _ = this.update(cx, |this, cx| {
                    for path in paths {
                        this.library.folders.add(page, path);
                    }
                    this.save_library();
                    if page == Page::Music { this.refresh_music_folders_if_visible(cx); }
                    this.refresh_index(cx);
                });
            }
        }).detach();
    }

    fn save_library(&mut self) {
        if !self.library_loaded {
            return;
        }
        if let Some(file) = library_path() {
            let result = (|| -> anyhow::Result<()> {
                if let Some(folder) = file.parent() {
                    std::fs::create_dir_all(folder)?;
                }
                let pending = file.with_extension("json.tmp");
                std::fs::write(&pending, serde_json::to_vec(&self.library)?)?;
                std::fs::rename(pending, file)?;
                Ok(())
            })();
            if let Err(error) = result {
                log::warn!("HyperMedia history: {error:#}");
                self.message = Some("Could not save the media library.".into());
            }
        }
    }

    fn sync_home_rows(&mut self) {
        let selected = (self.layout.selection == Some(Page::Home)).then(|| {
            self.layout.selected.iter().filter_map(|&row| self.library.home_rows.get(row))
                .cloned().collect::<std::collections::HashSet<_>>()
        });
        self.library.rebuild_home();
        if let Some(selected)=selected {
            self.layout.selected=self.library.home_rows.iter().enumerate()
                .filter(|(_,path)|selected.contains(path.as_path())).map(|(row,_)|row).collect();
        }
        self.invalidate_catalog_thumbnails();
    }

    fn hide_home_paths(&mut self,paths: Vec<PathBuf>,cx:&mut Context<Self>) {
        if !self.library_loaded || self.page!=Page::Home {return;}
        let mut changed=false;
        for path in paths {changed|=self.library.hide_home(&path);}
        if changed {
            self.sync_home_rows();
            self.save_library();
            cx.notify();
        }
    }

    fn restore_home_path(&mut self,path: Option<PathBuf>,cx:&mut Context<Self>) {
        if !self.library_loaded || self.page!=Page::Home {return;}
        if let Some(path)=path {
            self.library.hidden_home.retain(|entry|!same_home_path(entry,&path));
        } else {self.library.hidden_home.clear();}
        self.sync_home_rows();
        self.save_library();
        cx.notify();
    }
    fn remember(&mut self, path: &Path) {
        // URLs may have temporary or private query parameters. Never write them to recents.
        if super::stream::is_network(path) { return; }
        if self.library.recent.first().is_some_and(|first| first == path) {
            return;
        }

        self.library.recent.retain(|item| item != path);
        self.library.recent.insert(0, path.to_path_buf());
        self.library.recent.truncate(RECENT_LIMIT);
        self.sync_home_rows();
        if self.music_sort() == pages::SongSort::Recent {
            self.rebuild_music_rows();
        }
        self.save_library();
    }

    fn load_thumbnail(&mut self, desired: Vec<PathBuf>, visible: usize, side: u32, cx: &mut Context<Self>) {
        use rf_core::diagnostics as diag;
        use std::sync::atomic::Ordering::Relaxed;
        if self.wanted_thumbnails == desired && self.visible_thumbnail_count == visible && self.thumbnail_side == side { return; }
        let (desired, visible) = thumb_cache::demand(desired, visible);
        if self.wanted_thumbnails == desired && self.visible_thumbnail_count == visible && self.thumbnail_side == side { return; }
        if thumb_cache::cold_enabled() && self.thumbnails.restore_wanted(&desired)>0 { cx.notify(); }
        self.thumbnails.mark_visible(&desired[..visible]);
        if diag::enabled() {
            let hits = desired.iter().filter(|path| self.thumbnails.ready(path, side) && self.thumbnails.get(path).is_some()).count();
            let negative_hits = desired.iter().filter(|path| self.thumbnails.ready(path, side) && self.thumbnails.get(path).is_none()).count();
            diag::count("thumb.viewport_changes", 1);
            diag::count("thumb.viewport_cached_hits", hits as u64);
            diag::count("thumb.viewport_negative_cache_hits", negative_hits as u64);
            diag::count("thumb.viewport_misses", (desired.len() - hits - negative_hits) as u64);
            self.report_thumbnail_cache();
        }
        self.wanted_thumbnails = desired;
        self.visible_thumbnail_count = visible;
        self.thumbnail_side = side;
        for (path, (cancel, _)) in &self.thumbnail_loads {
            if !self.wanted_thumbnails.contains(path) { cancel.store(true, Relaxed); }
        }
        self.trim_thumbnails(cx);
        self.queue_thumbnails(cx);
    }

    fn report_thumbnail_cache(&self) {
        use rf_core::diagnostics as diag;
        let (entries, bytes) = self.thumbnails.footprint();
        diag::gauge("thumb.cache_entries", entries as u64);
        diag::gauge("thumb.cache_cpu_pixel_bytes", bytes as u64);
        if diag::enabled() && thumb_cache::cold_enabled() {
            let (cold,stored,raw)=self.thumbnails.cold_metrics();
            diag::gauge("thumb.cold_count",cold as u64);
            diag::gauge("thumb.cold_bytes",stored as u64);
            diag::gauge("thumb.cold_raw_bytes",raw as u64);
        }
        diag::gauge("thumb.inflight_tasks", self.thumbnail_loads.len() as u64);
    }

    fn trim_thumbnails(&mut self, cx: &mut Context<Self>) {
        use rf_core::diagnostics as diag;
        let before = self.thumbnails.footprint().0;
        if thumb_cache::cold_enabled() {
            for image in self.thumbnails.compress_offscreen(&self.wanted_thumbnails) { cx.drop_image(image,None); }
        }
        for image in self.thumbnails.trim(&self.wanted_thumbnails) {
            cx.drop_image(image, None);
        }
        if diag::enabled() {
            let evicted = before.saturating_sub(self.thumbnails.footprint().0);
            if evicted > 0 { diag::count("thumb.cache_evictions", evicted as u64); }
            self.report_thumbnail_cache();
        }
    }

    fn queue_thumbnails(&mut self, cx: &mut Context<Self>) {
        use rf_core::diagnostics as diag;
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        const WORKERS: usize = 4;
        let slots = WORKERS.saturating_sub(self.thumbnail_loads.len());
        if slots == 0 { return; }
        let side = self.thumbnail_side;
        let mut pending = Vec::new();
        let visible = &self.wanted_thumbnails[..self.visible_thumbnail_count];
        // Keep speculative work to one slot; when the viewport changes a slow
        // prefetch should not occupy the whole decoder pool.
        let mut prefetch_slot = !self.thumbnail_loads.keys()
            .any(|path| !visible.contains(path));
        for (index, path) in self.wanted_thumbnails.iter().enumerate() {
            if !self.thumbnails.ready(path, side) && !self.thumbnail_loads.contains_key(path) {
                let is_visible = index < self.visible_thumbnail_count;
                if !is_visible && !prefetch_slot { break; }
                if !is_visible { prefetch_slot = false; }
                pending.push((path.clone(), is_visible));
                if pending.len() == slots { break; }
            }
        }
        for (path, is_visible) in pending {
            let cancel = Arc::new(AtomicBool::new(false));
            let worker_cancel = cancel.clone();
            let worker_path = path.clone();
            diag::count("thumb.jobs_queued", 1);
            diag::count(if is_visible { "thumb.visible_jobs_queued" } else { "thumb.prefetch_jobs_queued" }, 1);
            let work = cx.background_spawn(async move {
                if worker_cancel.load(Relaxed) {
                    diag::count("thumb.cancelled_before_decode", 1);
                    return None;
                }
                let stamp = {
                    let _span = diag::Span::new("thumb.file_stamp");
                    catalog::file_stamp(&worker_path)
                };
                if worker_cancel.load(Relaxed) {
                    diag::count("thumb.cancelled_before_decode", 1);
                    return None;
                }
                let image = if stamp.is_some() { catalog::thumbnail(&worker_path, side) } else { None };
                // Do not upload a texture for work made stale while the decoder was running.
                if worker_cancel.load(Relaxed) {
                    diag::count("thumb.cancelled_after_decode", 1);
                    return None;
                }
                Some((stamp, image.and_then(|frame| {
                    let _span = diag::Span::new("thumb.wrap_render_image_cpu");
                    let bytes = frame.data.len();
                    let rgba = ::image::RgbaImage::from_raw(frame.width, frame.height, frame.data)?;
                    diag::count("thumb.staged_cpu_pixel_bytes", bytes as u64);
                    Some((Arc::new(RenderImage::new(vec![::image::Frame::new(rgba)])), bytes))
                })))
            });
            let completed_path = path.clone();
            let task = cx.spawn(async move |this, cx| {
                let result = work.await;
                let _ = this.update(cx, |this, cx| {
                    this.thumbnail_loads.remove(&completed_path);
                    if this.wanted_thumbnails.contains(&completed_path) && let Some((stamp, image)) = result {
                        let displayed = image.is_some();
                        diag::count(if displayed { "thumb.cache_results_ready" } else { "thumb.unavailable" }, 1);
                        let retired = this.thumbnails.insert(completed_path, side, stamp, image);
                        let changed = displayed || retired.is_some();
                        if let Some(image) = retired { cx.drop_image(image, None); }
                        this.trim_thumbnails(cx);
                        if changed { cx.notify(); }
                    } else if result.is_some() {
                        diag::count("thumb.results_discarded_offscreen", 1);
                    }
                    if diag::enabled() { this.report_thumbnail_cache(); }
                    // One completion frees one slot, so freshly visible work doesn't have to wait
                    // for the slowest file in a four-thumbnail batch.
                    this.queue_thumbnails(cx);
                });
            });
            self.thumbnail_loads.insert(path, (cancel, task));
        }
        if diag::enabled() { self.report_thumbnail_cache(); }
    }

    fn reconcile_thumbnails(&mut self, cx: &mut Context<Self>) {
        use rf_core::diagnostics as diag;
        let cached: Vec<_> = self.thumbnails.stamps().map(|(path, stamp)| (path.to_owned(), stamp)).collect();
        if cached.is_empty() { return; }
        let check = cx.background_spawn(async move {
            let _span = diag::Span::new("thumb.revalidate_file_stamps");
            cached.into_iter().filter(|(path, stamp)| catalog::file_stamp(path) != *stamp).collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let outdated = check.await;
            let _ = this.update(cx, |this, cx| {
                for (path, stamp) in outdated {
                    // Do not evict a newer result if the viewport requested a new size in the meantime.
                    if this.thumbnails.stamp(&path) == Some(stamp)
                        && let Some(retired) = this.thumbnails.remove(&path)
                    {
                        diag::count("thumb.stale_cache_invalidations", 1);
                        cx.drop_image(retired, None);
                        cx.notify();
                    }
                }
                if diag::enabled() { this.report_thumbnail_cache(); }
                this.queue_thumbnails(cx);
            });
        }).detach();
    }

    fn pick_files(&mut self, append: bool, _window: &mut Window, cx: &mut Context<Self>) {
        if self.opening_picker { return; }
        let reply = dialogs::open(cx, if append { "Add to play queue" } else { "Open media" }, false, true, None);
        self.opening_picker = true;
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            let _ = this.update(cx, |this, cx| {
                this.opening_picker = false;
                match result {
                    Ok(Ok(Some(paths))) if append => this.append(paths, cx),
                    Ok(Ok(Some(paths))) => this.open_local_selection(paths, cx),
                    Ok(Ok(None)) => {},
                    _ => { this.message = Some("The file picker could not open.".into()); cx.notify(); }
                }
            });
        }).detach();
    }

    fn open_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.open_paths_at(paths, 0, None, None, cx);
    }

    fn open_playlist_paths(&mut self, paths: Vec<PathBuf>, start: usize, playlist: usize, at: Option<u64>, cx: &mut Context<Self>) {
        self.open_paths_at(paths, start, Some(playlist), at, cx);
    }

    fn open_paths_at(&mut self, paths: Vec<PathBuf>, start: usize, playlist: Option<usize>, resume: Option<u64>, cx: &mut Context<Self>) {
        let Some(first) = paths.get(start) else { return };
        if file_kind(first) == FileKind::Image {
            self.open_photo(first.clone(), cx);
            return;
        }
        let expand = file_kind(first) == FileKind::Video;
        let index = paths[..start].iter().filter(|p| file_kind(p) != FileKind::Image).count();
        self.queue_recovery.resume = None;
        self.reset_queue_details();
        self.paths = paths.into_iter().filter(|path| file_kind(path) != FileKind::Image).collect();
        self.refresh_queue_times(cx);
        self.build_order(Some(index));
        self.expanded = expand;
        self.queue_open = false;
        self.more_open = false;
        self.playlist_queue = playlist;
        self.open_current_at(false, resume, cx);
    }

    fn installed_format_pack(&self, pack: formats::Pack) -> bool {
        match pack {
            formats::Pack::Jxl => self.jxl_pack.is_some(),
            formats::Pack::Extra => self.format_pack.is_some(),
        }
    }

    fn download_ffmpeg(&mut self, cx: &mut Context<Self>) {
        if self.ffmpeg_download.is_some() || self.format_pack.is_some() { return; }
        self.ffmpeg_feedback = None;
        let job = cx.background_spawn(async { formats::download_ffmpeg() });
        self.ffmpeg_download = Some(cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.ffmpeg_download = None;
                this.format_pack = formats::installed();
                match result {
                    Ok(()) => {
                        this.ffmpeg_feedback = Some("FFmpeg installed".into());
                        if !this.playback.captions_on() && let Some(path) = this.current.clone() {
                            this.load_sidecars(path, cx);
                        }
                        if let Some(path) = this.missing_format.take() {
                            if file_kind(&path) == FileKind::Image {
                                this.open_photo(path, cx);
                            } else if this.current.as_ref() == Some(&path) {
                                this.open_current_impl(true, cx);
                            }
                        }
                    }
                    Err(error) => {
                        log::warn!("DirectLook FFmpeg: {error:#}");
                        this.ffmpeg_feedback = Some("FFmpeg download failed. Try again.".into());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn export_format(&mut self, path: PathBuf, ext: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        if self.format_export.is_some() {
            self.message = Some("An export is already in progress.".into());
            cx.notify();
            return;
        }
        let kind = file_kind(&path);
        let native = native_export::Format::select(kind == FileKind::Video, kind == FileKind::Music, ext);
        if native.is_some() || matches!(ext,"aac-copy"|"opus-copy") || (kind==FileKind::Music && matches!(ext,"opus"|"webm-opus")) || (kind==FileKind::Video && ext=="webm-copy") {
            self.show_export_prompt(path,ext,window,cx);
        } else if self.format_pack.is_some() {
            if matches!(ext,"mkv-copy"|"mkv-text"|"mp4-av1-software") { self.show_export_prompt(path,ext,window,cx); }
            else { self.browse_export_path(path,ext,window,cx); }
        } else {
            let app = cx.entity().downgrade();
            let trigger = Bounds::new(point(window.viewport_size().width - px(22.), px(54.)), size(px(0.), px(0.)));
            window.defer(cx, move |window, cx| {
                if let Some(app) = app.upgrade() { Self::open_format_support(&app, trigger, true, window, cx); }
            });
        }
    }

    fn set_missing_format(&mut self, path: PathBuf) {
        if super::stream::is_network(&path) {
            self.missing_format = None;
            self.message = Some(if super::stream::is_media_device(&path) {
                "The media device did not provide a supported readable stream."
            } else { "Could not play this URL. Use a direct media link with byte-range support." }.into());
            return;
        }
        self.missing_format = Some(path);
    }

    fn open_photo(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        use rf_core::diagnostics as diag;
        let open_started = diag::Span::new("image.open_to_result_or_cancel");
        diag::count("image.open_requests", 1);
        let before = self.navigation_location();
        self.prepare_page_sidebar(Page::Images); self.page = Page::Images; self.release_inactive_music_rows(); self.sync_music_group_cache(Page::Images); self.record_location_change(before);
        self.expanded = false;
        self.more_open = false;
        self.photo_animation = None;
        self.photo_open = None;
        self.jpeg_browsing.begin();
        if let Some((_, Photo::Ready(old) | Photo::Loading(Some(old)))) = self.photo.take() { cx.drop_image(old, None); }
        let source = path.clone();
        let pack = self.format_pack.clone();
        let jxl_pack = self.jxl_pack.clone();
        self.photo_view.reset_picture(cx);
        self.load_photo_siblings(&path, cx);
        self.photo = Some((path, Photo::Loading(None)));
        if let Some(preview)=self.jpeg_browsing.take(&source) {
            diag::count("image.jpeg_preview_cache_hits",1);
            self.accept_jpeg_preview(preview,cx);
            return;
        }
        let high_resources=self.player_settings.high_resources();
        let cached_still=if high_resources{self.jpeg_browsing.take_still(&source)}else{None};
        let expected_source=source.clone();
        let expected_generation=self.jpeg_browsing.generation();
        let (partial_tx, partial_rx) = futures::channel::oneshot::channel();
        let job = cx.background_spawn(async move {
            if let Some((still,meta))=cached_still{diag::count("image.performance_cache_hit",1);return (Some((Ok((still.decoded,still.sizes)),Some(meta),Some(still.color),still.motion)),None,None);}
            let metadata = std::fs::metadata(&source).ok();
            if let Some(preview)=metadata.as_ref().and_then(|m|jpeg_browsing::Preview::decode(&source,m)){
                return (None,Some(preview),None);
            }
            let mut partial_tx = Some(partial_tx);
            if Probe::ext_of(&source) == "jxl"
                && let Ok(Some(decoded)) = rf_win::look::decode::decode_progressive_jxl(&source, 4096, |partial| {
                    if let Some(sender) = partial_tx.take() { let _ = sender.send(partial); }
                })
            {
                let color = photo_metadata::PhotoColor::read(&source);
                return (Some((Ok((decoded, Vec::new())), metadata, Some(color), false)), None, None);
            }
            drop(partial_tx);
            let (mut stream, first) = photo_animation::open_resource_mode(&source,1920,high_resources)
                .map_or((None, None), |(stream, first)| (Some(stream), Some(first)));
            let decode = || {
            if let Some(first) = first { return Ok((first, Vec::new())); }
            use rf_win::look::decode::{decode_picture, decode_picture_with_page_sizes};
            let mut converted = |output: formats::Converted| {
                if let Some((mut playback, first)) = photo_animation::open_resource_mode(&output.path,1920,high_resources) {
                    playback.retain_conversion(output, "JPEG XL (compatibility)");
                    stream = Some(playback);
                    return Ok((first, Vec::new()));
                }
                decode_picture(&output.path, 4096).map(|decoded| (decoded, Vec::new()))
            };
            // Never force a rejected CMYK file through a helper that emits an
            // RGB PNG tagged with CMYK ICC. That changes ink values into colors.
            if Probe::ext_of(&source) == "jxl" && rf_win::look::jxl_cmyk::has_cmyk_profile(&source) {
                let bin = jxl_pack.as_deref().and_then(|exe| {
                    formats::prepare(exe, formats::Pack::Jxl).ok()?;
                    exe.parent()
                });
                return rf_win::look::decode::decode_native_jxl_with_cms(&source,4096,bin)
                    .map(|d|(d,Vec::new()));
            }
            if Probe::ext_of(&source) == "jxl" && rf_win::look::decode::native_jxl_enabled()
                && let Ok(decoded) = rf_win::look::decode::decode_native_jxl(&source, 4096)
            {
                return Ok((decoded, Vec::new()));
            }
            if Probe::ext_of(&source) == "jxl" && let Some(jxl) = jxl_pack {
                let _span = diag::Span::new("image.jpeg_xl_pack_convert_and_decode");
                if let Ok(output) = formats::convert_jxl(&jxl, &source)
                    && let Ok(decoded) = converted(output)
                {
                    diag::label("image.input_pack", "JPEG XL pack");
                    return Ok(decoded);
                }
            }
            let decoded = decode_picture_with_page_sizes(&source, 4096);
            if decoded.is_ok() && Probe::ext_of(&source) != "jxl" { return decoded; }
            if let Some(exe) = pack {
                let _span = diag::Span::new("image.extra_formats_pack_convert_and_decode");
                if let Ok(output) = formats::convert(&exe, &source, FileKind::Image) {
                    diag::label("image.input_pack", "Extra Formats pack");
                    return converted(output);
                }
            }
            decoded
            };
            let decoded = decode();
            let color = decoded.as_ref().ok().map(|_| photo_metadata::PhotoColor::read(&source));
            let motion=decoded.is_ok() && photo_view::motion_photo_candidate(&source);
            (Some((decoded, metadata, color, motion)),None,stream)
        });
        self.photo_open = Some(cx.spawn(async move |this, cx| {
            let (pending,preview,stream) = match futures::future::select(partial_rx, job).await {
                futures::future::Either::Right((complete, _)) => complete,
                futures::future::Either::Left((partial, job)) => {
                    if let Ok(pixels) = partial {
                        let _ = this.update(cx, |this, cx| {
                            if this.jpeg_browsing.generation() != expected_generation { return; }
                            if let Some((path, Photo::Loading(stage))) = &mut this.photo
                                && path == &expected_source
                                && let Some(image) = crate::image_cache::into_render_image(pixels)
                            {
                                *stage = Some(image);
                                diag::count("image.jxl_progressive_previews", 1);
                                cx.notify();
                            }
                        });
                    }
                    job.await
                }
            };
            let _ = this.update(cx, |this, cx| {
                if this.jpeg_browsing.generation()!=expected_generation || !this.photo.as_ref().is_some_and(|(path,_)|path==&expected_source){return;}
                if let Some(preview)=preview {
                    this.accept_jpeg_preview(preview,cx);
                    return;
                }
                let Some((result,metadata,color,motion))=pending else{return;};
                let result=result.ok();
                if let Some((path, photo)) = &mut this.photo {
                    let path = path.clone();
                    if let Photo::Loading(Some(partial)) = std::mem::replace(photo, Photo::Loading(None)) {
                        cx.drop_image(partial, None);
                    }
                    let mut buffered_frames = None;
                    if let Some((mut decoded, page_sizes)) = result.filter(|(decoded, _)| !decoded.frames.is_empty())
                        && let Some(image) = {
                            let _span = diag::Span::new("image.wrap_render_image_cpu");
                            if diag::enabled() {
                                let bytes = decoded.frames.iter().map(|frame| frame.0.data.len() as u64).sum();
                                diag::gauge("image.decoded_cpu_pixel_bytes_at_open", bytes);
                            }
                            if decoded.frames.len() == 1 {
                                let first = &mut decoded.frames[0].0;
                                crate::image_cache::into_render_image(rf_win::thumbs::Bgra {
                                    width: first.width, height: first.height,
                                    data: std::mem::take(&mut first.data),
                                })
                            } else {
                                // All decoded pages already own their pixels. Wrap once and
                                // share the displayed frame rather than keep a second raster.
                                // Keep failed-frame slots and delays to preserve page indexing.
                                let frames: Vec<_> = std::mem::take(&mut decoded.frames)
                                    .into_iter()
                                    .map(|(pixels, delay)| (crate::image_cache::into_render_image(pixels), delay))
                                    .collect();
                                let first = frames.first().and_then(|(img, _)| img.clone());
                                buffered_frames = Some(frames);
                                first
                            }
                        }
                    {
                        let decoded_count = buffered_frames.as_ref().map_or(decoded.frames.len(), Vec::len);
                        if diag::enabled() {
                            diag::label("image.backend", decoded.source.diagnostics_label());
                            diag::gauge("image.original_width", u64::from(decoded.width));
                            diag::gauge("image.original_height", u64::from(decoded.height));
                            diag::gauge("image.render_width", image.size(0).width.0 as u64);
                            diag::gauge("image.render_height", image.size(0).height.0 as u64);
                            diag::gauge("image.decoded_frame_count", decoded_count as u64);
                            if let Some(stream) = &stream {
                                diag::label("image.animation_stream_codec", stream.codec);
                                diag::gauge("image.animation_stream_frames", stream.count as u64);
                                if stream.codec == "WebP" { diag::gauge("image.webp_stream_frames", stream.count as u64); }
                            }
                        }
                        this.photo_view.metadata = Some((decoded.width, decoded.height, metadata.as_ref().map(|m| m.len())));
                        this.photo_view.set_modified(metadata.and_then(|m| m.modified().ok()));
                        this.photo_view.color = color;
                        this.photo_view.motion_candidate=motion;
                        if motion {diag::count("image.motion_photo_available",1);}
                        this.photo_view.exif = decoded.exif;
                        this.photo_view.frames = stream.as_ref().map_or(decoded_count, |s| s.count);
                        this.photo_view.animation_stream = stream;
                        this.photo_view.frame_pages = path.extension().and_then(|x| x.to_str())
                            .is_some_and(|x| x.eq_ignore_ascii_case("tif") || x.eq_ignore_ascii_case("tiff") || x.eq_ignore_ascii_case("ico"));
                        this.photo_view.frames_paused = this.photo_view.frame_pages;
                        this.photo_view.original_page_sizes = page_sizes;
                        if let Some(frames) = buffered_frames {
                            this.photo_view.frame_previews = frames;
                        }
                        diag::count("image.opens_ready", 1);
                        *photo = Photo::Ready(image);
                        this.remember_photo_folder(&path);
                        this.remember(&path);
                        if this.missing_format.as_ref() == Some(&path) { this.missing_format = None; }
                        if this.photo_view.frames > 1 && !this.photo_view.frames_paused { this.animate_photo(cx); }
                    } else {
                        diag::count("image.opens_failed", 1);
                        *photo = Photo::Failed;
                        this.set_missing_format(path);
                    }
                }
                this.prefetch_jpeg_neighbors(cx);
                drop(open_started);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn show_photo_frame(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.photo_view.animation_stream.is_some() {
            self.seek_animation(index, cx);
            return;
        }
        let Some((Some(next), _)) = self.photo_view.frame_previews.get(index) else { return; };
        let span = rf_core::diagnostics::Span::new("image.animation_wrap_cpu");
        let next = next.clone();
        drop(span);
        self.present_photo_frame(index, next, cx);
    }

    fn present_photo_frame(&mut self, index: usize, next: Arc<RenderImage>, cx: &mut Context<Self>) {
        if index != self.photo_view.frame_index { self.photo_view.clear_jxl_plane(cx); }
        if let Some((_, Photo::Ready(old))) = &mut self.photo {
            rf_core::diagnostics::count("image.animation_frames_staged", 1);
            cx.drop_image(std::mem::replace(old, next), None);
            self.photo_view.frame_index = index;
            if let Some(&(width, height)) = self.photo_view.original_page_sizes.get(index) {
                let bytes = self.photo_view.metadata.and_then(|(_, _, len)| len);
                self.photo_view.metadata = Some((width, height, bytes));
            }
            cx.notify();
        }
    }

    fn set_frame_playback(&mut self, play: bool, cx: &mut Context<Self>) {
        if self.photo_view.frames < 2 || self.photo_view.frame_pages { return; }
        if play { self.photo_view.clear_jxl_plane(cx); }
        self.photo_view.frames_paused = !play;
        self.photo_animation = None;
        if play && self.photo_view.animation_stream.as_ref().is_some_and(|s| s.finished) {
            self.play_animation_stream(true, cx);
        } else if play {
            self.animate_photo(cx);
        }
        cx.notify();
    }

    fn step_photo_frame(&mut self, next: bool, cx: &mut Context<Self>) {
        let len = self.photo_view.frames;
        if len < 2 { return; }
        self.set_frame_playback(false, cx);
        let current = self.photo_view.frame_index;
        let next = if next { (current + 1) % len } else { (current + len - 1) % len };
        self.show_photo_frame(next, cx);
    }

    fn animate_photo(&mut self, cx: &mut Context<Self>) {
        if self.photo_view.animation_stream.is_some() {
            self.play_animation_stream(false, cx);
            return;
        }
        self.photo_animation = Some(cx.spawn(async move |this, cx| {
            loop {
                let delay = this.update(cx, |this, _| {
                    if this.page != Page::Images || this.expanded || this.photo_view.frames_paused { return None; }
                    this.photo_view.frame_previews.get(this.photo_view.frame_index).map(|f| f.1.max(20))
                }).ok().flatten();
                let Some(delay) = delay else { break; };
                cx.background_executor().timer(std::time::Duration::from_millis(u64::from(delay))).await;
                if !this.update(cx, |this, cx| {
                    if this.page != Page::Images || this.expanded || this.photo_view.frames_paused || this.photo_view.frames < 2 { return false; }
                    let next = (this.photo_view.frame_index + 1) % this.photo_view.frames;
                    this.show_photo_frame(next, cx);
                    true
                }).unwrap_or(false) { break; }
            }
        }));
    }

    fn open_current(&mut self, cx: &mut Context<Self>) { self.open_current_impl(false, cx); }

    fn open_current_impl(&mut self, force_pack: bool, cx: &mut Context<Self>) {
        self.open_current_at(force_pack, None, cx);
    }

    fn open_current_at(&mut self, force_pack: bool, resume: Option<u64>, cx: &mut Context<Self>) {
        let Some(&index) = self.order.get(self.cursor) else { return; };
        let path = self.paths[index].clone();
        if !force_pack {
            if self.playlist_transport.is_some() {
                self.checkpoint_playlist(cx);
            } else if let Some(previous) = self.current.as_deref() {
                let status = self.status(cx);
                self.player_settings.record(previous, status, true);
            }
            self.playlist_transport = self.playlist_queue.map(|list| playlists::ProgressSession::new(list, index, resume));
        }
        // An explicit recovered queue timestamp outranks the optional standalone
        // video bookmark. Opening a fresh player with the latter would seek twice.
        self.player_settings.opening(&path, force_pack || self.queue_recovery.resume.is_some());
        self.message = None;
        self.scrub = None;
        if self.current.as_ref() != Some(&path) {
            self.media_revision = self.media_revision.wrapping_add(1);
            self.reset_seek_previews(cx);
            self.playback.clear_range();
            self.playback.scale_reset();
            self.playback.speed = None;
            self.load_sidecars(path.clone(), cx);
        }
        self.current = Some(path.clone());
        self.save_queue_soon(cx);
        self.last_transport = None;
        self.remembered_current = false;
        self.media_observer = None;
        self.media = None;
        self.converted = None;
        let source = path.clone();
        let dlna_file = self.dlna_file(&source);
        let pack = (!super::stream::is_network(&path)).then(|| self.format_pack.clone()).flatten();
        let kind = file_kind(&path);
        let job = cx.background_spawn(async move {
            let resolved_kind = if kind == FileKind::Video {
                mp4_kind::refresh_kind(&source).unwrap_or(kind)
            } else { kind };
            let native = if let Some(file) = dlna_file {
                video::open_virtual_media(dlna::open(&file, &source), super::viewers::file_name(&source))
            } else { video::open_media(&source) };
            let mut tried = force_pack;
            if (force_pack || native.failed_to_open()) && let Some(exe) = pack {
                tried = true;
                if let Ok(converted) = formats::convert(&exe, &source, resolved_kind) {
                    let opened = video::open_media(&converted.path);
                    if !opened.failed_to_open() { return (opened, Some(converted), tried, resolved_kind); }
                }
            }
            (native, None, tried, resolved_kind)
        });
        self.media_open = Some(cx.spawn(async move |this, cx| {
            let (opened, converted, pack_tried, resolved_kind) = job.await;
            let _ = this.update(cx, |this, cx| {
                if opened.is_hls() { this.detect_hls_sidecars(path.clone(),cx); }
                if kind == FileKind::Video && resolved_kind == FileKind::Music {
                    this.expanded = false;
                }
                if opened.failed_to_open() {
                    this.set_missing_format(path.clone());
                } else if this.missing_format.as_ref() == Some(&path) {
                    this.missing_format = None;
                }
                let playback = converted.as_ref().map_or_else(|| path.clone(), |asset| asset.path.clone());
                this.converted = converted;
                let media = cx.new(|cx| {
                    let mut view = video::MediaView::embedded(playback, opened, this.volume, this.muted, this.player_settings.high_resources(), cx);
                    if let Some(speed) = this.playback.speed { view.set_speed(speed); }
                    if view.can_scale() && this.playback.scale != video::VideoScale::Fit {
                        view.set_video_scale(this.playback.scale, cx);
                    }
                    view
                });
                this.media_observer = Some(cx.observe(&media, move |this, media, cx| {
                    let media = media.read(cx);
                    if media.take_embedded_picture_open() && !this.expanded {
                        this.open_compact_player(cx);
                        return;
                    }
                    let status = media.status();
                    rf_core::diagnostics::gauge("ui.home_audio_clock_ms", (status.position.max(0.0)*1000.0).round() as u64);
                    if status.duration.is_finite() && status.duration > 0.0 && !this.queue_durations.values.get(&path).is_some_and(|v| *v == Some(status.duration)) {
                        this.queue_durations.values.insert(path.clone(), Some(status.duration));
                    }
                    let transport = TransportUpdate {
                        tenth_second: (status.position * 10.0) as u64,
                        playing: status.playing,
                        duration: (status.duration * 10.0) as u64,
                        ended: status.ended,
                        failed: media.failed(),
                    };
                    // A-B boundaries must be checked even within the same 100 ms UI bucket.
                    let range_due = !transport.failed && this.scrub.is_none() && this.playback.range_due(status);
                    if this.last_transport.as_ref() == Some(&transport) && !range_due {
                        return;
                    }
                    if transport.failed {
                        if !pack_tried && this.format_pack.is_some() && !super::stream::is_network(&path) {
                            this.open_current_impl(true, cx);
                            return;
                        }
                        if let Some(path) = this.current.clone() { this.set_missing_format(path); }
                    }
                    let position_only = this.remembered_current && this.playlist_transport.is_none()
                        && !range_due && this.last_transport.as_ref().is_some_and(|old|
                            old.playing == transport.playing && old.duration == transport.duration &&
                            old.ended == transport.ended && old.failed == transport.failed)
                        && transport.playing && !transport.ended && !transport.failed;
                    let failed = transport.failed;
                    let paused_now = this.last_transport.as_ref().is_some_and(|previous| previous.playing && !status.playing);
                    this.last_transport = Some(transport);
                    this.refresh_thumbnail_transport(cx);
                    if !failed {
                        if let Some(fraction) = this.queue_progress(status, paused_now, cx) {
                            this.seek(fraction, cx);
                            return;
                        }
                        let fraction = if this.playlist_transport.is_some() {
                            this.restore_playlist(status)
                        } else {
                            this.player_settings.restore(status)
                        };
                        if let Some(fraction) = fraction {
                            this.seek(fraction, cx);
                            return;
                        }
                        if this.playlist_transport.is_some() {
                            this.record_playlist(&path, status, paused_now);
                        } else {
                            this.player_settings.record(&path, status, paused_now);
                        }
                    }
                    if let Some(at) = (!failed && this.scrub.is_none()).then(|| this.playback.loop_target(status)).flatten() {
                        this.replay_from(at / status.duration, cx);
                    } else if status.ended && !range_due && this.scrub.is_none() {
                        this.advance(1, true, cx);
                    } else if !this.remembered_current
                        && status.duration > 0.0
                        && let Some(path) = this.current.clone()
                    {
                        this.remembered_current = true;
                        this.remember(&path);
                    }
                    if position_only && this.cached_home_view.is_some()
                        && let Some(tick)=this.home_clock_tick.as_ref() {
                        tick.update(cx,|_,cx|cx.notify());
                    } else { cx.notify(); }
                }));
                this.media = Some(media);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn build_order(&mut self, current: Option<usize>) {
        self.order = (0..self.paths.len()).collect();
        if self.shuffle {
            let random = RandomState::new();
            self.order.sort_by_key(|index| (Some(*index) != current, random.hash_one(index)));
        }
        self.cursor = current.and_then(|index| self.order.iter().position(|&i| i == index)).unwrap_or(0);
    }

    fn toggle_shuffle(&mut self, cx: &mut Context<Self>) {
        self.shuffle = !self.shuffle;
        self.clear_queue_selection();
        if self.shuffle {
            // Keep the played history and current slot stable; only shuffle what is next.
            let random = RandomState::new();
            if let Some(upcoming) = self.order.get_mut(self.cursor.saturating_add(1)..) {
                upcoming.sort_by_key(|index| random.hash_one(index));
            }
        } else {
            self.build_order(self.order.get(self.cursor).copied());
        }
        self.save_queue_soon(cx);
        cx.notify();
    }

    fn cycle_repeat(&mut self, cx: &mut Context<Self>) {
        self.set_queue_repeat(match self.repeat {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        }, cx);
    }

    fn set_queue_repeat(&mut self, repeat: Repeat, cx: &mut Context<Self>) {
        if self.repeat != repeat {
            self.repeat = repeat;
            self.save_queue_soon(cx);
            cx.notify();
        }
    }

    fn append(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let start = self.paths.len();
        self.paths.extend(paths.into_iter().filter(|path| file_kind(path) != FileKind::Image));
        let mut added: Vec<_> = (start..self.paths.len()).collect();
        if self.shuffle {
            let random = RandomState::new();
            added.sort_by_key(|index| random.hash_one(index));
        }
        self.order.extend(added);
        if start != self.paths.len() { self.save_queue_soon(cx); }
        self.refresh_queue_times(cx);
        if self.current.is_none() && start == 0 {
            self.open_current(cx);
        }
        cx.notify();
    }

    fn advance(&mut self, step: isize, ended: bool, cx: &mut Context<Self>) {
        if self.order.is_empty() {
            return;
        }
        if ended && self.repeat == Repeat::One {
            self.replay(cx);
            return;
        }
        let next = self.cursor as isize + step;
        let next = if (0..self.order.len() as isize).contains(&next) {
            next as usize
        } else if self.repeat == Repeat::All {
            next.rem_euclid(self.order.len() as isize) as usize
        } else {
            return;
        };
        if next == self.cursor {
            self.replay(cx);
        } else {
            self.queue_recovery.resume = None;
            self.cursor = next;
            self.open_current(cx);
        }
    }

    fn replay(&mut self, cx: &mut Context<Self>) { self.replay_from(0., cx); }

    fn replay_from(&mut self, fraction: f64, cx: &mut Context<Self>) {
        self.lyrics_stage.reset_motion();
        if let Some(media) = &self.media {
            media.update(cx, |media, cx| {
                media.resume_from(fraction, cx);
            });
        }
    }

    fn status(&self, cx: &App) -> rf_player::PlayerState {
        self.media.as_ref().map(|media| media.read(cx).status()).unwrap_or_default()
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if let Some(media) = &self.media {
            let status = media.read(cx).status();
            if !status.playing && status.duration > 0.0
                && let (Some(a), Some(b)) = (self.playback.a, self.playback.b)
                && (status.position >= b || status.ended)
            {
                self.replay_from(a / status.duration, cx);
            } else if status.ended {
                self.replay(cx);
            } else {
                media.update(cx, |media, cx| media.toggle_play(cx));
            }
        } else if self.media_open.is_none() && self.current.is_none() {
            self.resume_recovered_queue(cx);
        }
    }

    fn seek(&mut self, fraction: f64, cx: &mut Context<Self>) {
        self.lyrics_stage.reset_motion();
        if let Some(media) = &self.media {
            media.update(cx, |media, cx| {
                media.seek_fraction(fraction);
                cx.notify();
            });
        }
        cx.notify();
    }

    fn set_audio(&mut self, volume: f32, muted: bool, cx: &mut Context<Self>) {
        self.volume = volume.clamp(0.0, 1.0);
        self.muted = muted;
        if let Some(media) = &self.media {
            media.update(cx, |media, cx| media.set_embedded_audio(self.volume, self.muted, cx));
        }
        cx.notify();
    }

    fn navigate(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.photo_view.focused {
            self.toggle_photo_focus(window, cx);
        } else if window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        if self.playback.compact_size.is_some() { self.compact_video(window, cx); }
        if matches!(page, Page::Music | Page::Search) { self.sync_music_group_cache(page); }
        let page_changed = self.page != page;
        let lazy_rows = self.lazy_music_rows_eligible();
        if page_changed {
            if lazy_rows { self.reset_catalog_layout_without_rows(); }
            else { self.reset_catalog_page(); }
        }
        if self.page == Page::Images && page != Page::Images {
            self.close_photo_from_view(window, cx);
        }
        self.page = page;
        self.sync_music_group_cache(page);
        if page_changed && lazy_rows {
            self.rebuild_music_rows();
        }
        if page == Page::Music {
            self.load_music_tags(cx);
        }
        if matches!(page, Page::Music | Page::Images | Page::Videos | Page::Search)
            && self.index_scan.is_none()
            && self.index_updated.is_some_and(|time| time.elapsed().as_secs() >= 60)
        {
            self.refresh_index(cx);
        }
        self.expanded = false;
        self.queue_open = false;
        self.more_open = false;
        self.scrub = None;
        cx.notify();
    }
}





