use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as L;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Disableable, Icon, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::look::viewers::{file_name, video::clock};
use crate::theme::Palette;

use super::menus::{Menu, QueueSource, Target};
use super::icons;
use super::view::{heading, icon_button, press_button, pressable};
use super::{FileKind, MediaApp, Page, Photo, file_kind};

mod music_folders;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum MusicTab {
    #[default]
    Songs,
    Albums,
    Artists,
    Folders,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum SongSort {
    #[default]
    Title,
    Track,
    Album,
    Artist,
    Year,
    Recent,
}

pub(super) fn lazy_music_rows_enabled() -> bool {
    static DISABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*DISABLED.get_or_init(|| std::env::var_os("HYPERMEDIA_TEST_UI_LAZY_MUSIC_ROWS_OFF").as_deref() == Some(std::ffi::OsStr::new("1")))
}
impl SongSort {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Title => "Title",
            Self::Track => "Disc / track number",
            Self::Album => "Album",
            Self::Artist => "Artist",
            Self::Year => "Release year",
            Self::Recent => "Recently opened",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SettingsSection {
    #[default]
    Overview,
    Playback, Music, Library, Controls, Windows, Conversion, Advanced, Performance, Diagnostics, About, LyricsPack, Lyrics, Theme, Comparison,
}

impl SettingsSection {
    fn visible(self, installed: bool) -> Self {
        if (self==Self::Lyrics&&!installed)||(!crate::look::media_mode::standalone()&&matches!(self,Self::Theme|Self::Windows)){Self::Overview}else{self}
    }
    fn parent(self) -> Self {
        match self {
            Self::Performance | Self::Diagnostics | Self::LyricsPack | Self::Comparison => Self::Advanced,
            _ => Self::Overview,
        }
    }
}

const SETTINGS_CATEGORIES: &[(SettingsSection, L, &str, &str)] = &[
    (SettingsSection::Theme, L::SunMoon, "Theme", "Colors, window material, fonts and visual settings"),
    (SettingsSection::Playback, L::Video, "Playback", "Seeking, seek previews, subtitles and fullscreen controls"),
    (SettingsSection::Music, L::Music, "Music", "Visuals and the music tunnel"),
    (SettingsSection::Lyrics, L::Captions, "Lyrics", "Automatic display, motion and timing of embedded lyrics"),
    (SettingsSection::Library, L::Folder, "Library", "Music, photo and video folders"),
    (SettingsSection::Controls, L::Keyboard, "Keyboard shortcuts", "View, change or reset shortcuts"),
    (SettingsSection::Windows, L::Monitor, "Windows integration", "File associations and optional preview integration"),
    (SettingsSection::Conversion, L::Image, "Conversion", "Defaults for saved and converted media"),
    (SettingsSection::Advanced, L::Settings, "Advanced", "Optional resource use and testing tools"),
    (SettingsSection::About, L::Info, "About", "Appearance and version information"),
];

const ADVANCED_CATEGORIES: &[(SettingsSection, L, &str, &str)] = &[
    (SettingsSection::LyricsPack, L::Music, "Embedded lyrics", "Optional offline lyrics reader"),
    (SettingsSection::Performance, L::Settings, "Performance", "Optional features that use more memory"),
    (SettingsSection::Diagnostics, L::Activity, "Testing and diagnostics", "Collect playback and resource measurements"),
    (SettingsSection::Comparison, L::Activity, "Speed test", "Compare installed media players and photo viewers"),
];

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Location {
    page: Page,
    detail: LocationDetail,
}
#[derive(Clone, PartialEq, Eq)]
enum LocationDetail {
    None,
    Music(MusicTab, Option<super::catalog::GroupKey>, Vec<PathBuf>),
    Videos(bool, Option<PathBuf>),
    Images(bool, Option<PathBuf>),
    Settings(SettingsSection),
}
// Only the current docked track is probed. No full lyric text, timestamps,
// or layout plans are retained until opening the full player.
struct CurrentLyricsProbe {
    path: PathBuf,
    revision: u64,
    has_lyrics: bool,
    task: Option<Task<()>>,
}

#[derive(Default)]
pub(super) struct LayoutState {
    current_lyrics_probe: Option<Box<CurrentLyricsProbe>>,
    lyrics_pack_verified: bool,
    lyrics_pack_task: Option<Task<()>>,
    lyrics_pack_feedback: Option<String>,
    lyrics_column: Option<super::lyrics_column::Cache>,
    lyrics_column_task: Option<Task<()>>,
    settings_section: SettingsSection,
    music: MusicTab,
    music_group: Option<super::catalog::GroupKey>,
    music_rows: Vec<PathBuf>,
    music_folders: music_folders::Browser,
    pub(super) sort: SongSort,
    album_sort: Option<SongSort>,
    pub(super) genre_filter: Option<String>,
    video_all: bool,
    video_folder: Option<PathBuf>,
    catalog_scroll: UniformListScrollHandle,
    search_results: Vec<PathBuf>,
    pub(super) playlist: Option<usize>,
    pub(super) playlist_rename: Option<super::playlists::Rename>,
    pub(super) playlist_delete: Option<usize>,
    pub(super) selection: Option<Page>,
    pub(super) selected: HashSet<usize>,
    pub(super) search: Option<Entity<InputState>>,
    search_query: SharedString,
    search_subscription: Option<Subscription>,
    pub(super) narrow_nav_open: bool, settings_sidebar: Option<(bool,bool)>,
    pub(super) volume_open: bool,
    pub(super) fullscreen: bool,
    pub(super) seek_hover: Option<(f64, f32)>,
    thumbnail_viewport: Option<(CatalogGrid, usize, usize, usize, u32)>,
}

impl LayoutState {
    pub(super) fn select_item(&mut self, scope: Page, index: usize) {
        if self.selection != Some(scope) {
            self.toggle_selection(scope);
        }
        self.selected.insert(index);
    }

    pub(super) fn toggle_selection(&mut self, page: Page) {
        self.selection = (self.selection != Some(page)).then_some(page);
        self.selected.clear();
    }

    fn toggle_item(&mut self, index: usize) {
        if !self.selected.remove(&index) {
            self.selected.insert(index);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CatalogGrid { Pictures, VideoFiles, VideoFolders, Search, MusicGroups }

impl CatalogGrid {
    fn wide(self) -> bool { matches!(self, Self::VideoFiles | Self::VideoFolders) }
    fn geometry(self, width: f32) -> (usize, f32) {
        let (card_width, picture_height) = self.card_size();
        (((width + 12.) / (card_width + 12.)).floor().max(1.) as usize, picture_height + 76.)
    }

    fn card_size(self) -> (f32, f32) {
        if self.wide() { (224., 126.) } else { (160., 160.) }
    }
}

// The list uses the visible range after layout, including after compositor-only wheel scrolling.
struct CatalogThumbnails {
    app: WeakEntity<MediaApp>,
    grid: CatalogGrid,
    columns: usize,
}

impl UniformListDecoration for CatalogThumbnails {
    fn compute(
        &self, visible: std::ops::Range<usize>, _bounds: Bounds<Pixels>, _offset: Point<Pixels>,
        _row_height: Pixels, _count: usize, window: &mut Window, cx: &mut App,
    ) -> AnyElement {
        let app = self.app.clone();
        let grid = self.grid;
        let columns = self.columns;
        let side = thumbnail_side(grid.card_size().0, window.scale_factor());
        let request = (grid, columns, visible.start, visible.end, side);
        window.defer(cx, move |_, cx| {
            let _ = app.update(cx, |this, cx| {
                if this.active_thumbnail_grid() != Some(grid) {
                    return;
                }
                let old = this.layout.thumbnail_viewport.replace(request);
                if old == Some(request) {
                    return;
                }
                let scrolling_up = old.is_some_and(|(g, n, start, _, _)| g == grid && n == columns && start > visible.start);
                let files = this.grid_paths(grid);
                let first = (visible.start * columns).min(files.len());
                let last = (visible.end * columns).min(files.len()).max(first);
                let lead = (4 * columns).min(24);
                let tail = (2 * columns).min(12);
                let before = first.saturating_sub(if scrolling_up { lead } else { tail });
                let after = (last + if scrolling_up { tail } else { lead }).min(files.len());
                let mut desired = files[first..last].to_vec();
                if scrolling_up {
                    desired.extend(files[before..first].iter().rev().cloned());
                    desired.extend(files[last..after].iter().cloned());
                } else {
                    desired.extend(files[last..after].iter().cloned());
                    desired.extend(files[before..first].iter().rev().cloned());
                }
                this.load_thumbnail(desired, last - first, side, cx);
            });
        });
        div().into_any_element()
    }
}

/// Unlike the uniform-list renderer, decoration receives the actual visible
/// range, not the synthetic item used for measurement. No off-screen probing.
struct LyricsRows { app: WeakEntity<MediaApp>, folders: bool }
impl UniformListDecoration for LyricsRows {
    fn compute(&self, visible: std::ops::Range<usize>, _bounds: Bounds<Pixels>, _offset: Point<Pixels>,
        _row_height: Pixels, _count: usize, window: &mut Window, cx: &mut App) -> AnyElement {
        let app = self.app.clone();
        let folders = self.folders;
        window.defer(cx, move |_, cx| {
            let _ = app.update(cx, |this, cx| {
                if this.page != Page::Music || this.expanded || !this.lyrics_pack_available()
                    || (this.layout.music == MusicTab::Folders) != folders
                    || (!folders && this.layout.music != MusicTab::Songs && this.layout.music_group.is_none()) { return; }
                if this.layout.lyrics_column_task.is_some() { return; }
                let paths = if folders {
                    let browser = &this.layout.music_folders;
                    visible.take(super::lyrics_column::MAX_VISIBLE).filter_map(|i| browser.audio_file_for_row(i).cloned()).collect()
                } else {
                    visible.take(super::lyrics_column::MAX_VISIBLE).filter_map(|i| this.layout.music_rows.get(i).cloned()).collect()
                };
                this.probe_visible_lyrics(paths, cx);
            });
        });
        div().into_any_element()
    }
}

pub(super) fn thumbnail_side(logical_side: f32, scale: f32) -> u32 {
    super::thumb_cache::side(logical_side, scale)
}

const NAV: [(Page, &str, L); 8] = [
    (Page::Home, "Home", L::House),
    (Page::Music, "Music", L::Music),
    (Page::Images, "Images", L::Images),
    (Page::Videos, "Videos", L::Clapperboard),
    (Page::Network, "Network", L::Network),
    (Page::Queue, "Play queue", L::ListMusic),
    (Page::Playlists, "Playlists", L::Layers),
    (Page::Settings, "Settings", L::Settings),
];


fn media_icon(path: &Path) -> L {
    match file_kind(path) {
        FileKind::Music => L::Music,
        FileKind::Image => L::Image,
        FileKind::Video => L::Clapperboard,
    }
}

fn secondary(text: impl Into<SharedString>, p: Palette) -> Div {
    div().text_sm().text_color(p.text_secondary).child(text.into())
}

fn subheading(text: impl Into<SharedString>) -> Div {
    div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).child(text.into())
}

fn empty(glyph: L, title: &'static str, description: &'static str, p: Palette) -> Div {
    div().flex_1().min_h(px(180.)).w_full().flex().items_center().justify_center().child(
        v_flex()
            .items_center()
            .gap_3()
            .text_center()
            .max_w(px(410.))
            .px_4()
            .child(
                div()
                    .size(px(62.))
                    .rounded(px(14.))
                    .bg(p.tile_bg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(glyph).size(px(34.)).text_color(p.accent)),
            )
            .child(subheading(title))
            .child(secondary(description, p)),
    )
}

fn tab(id: &'static str, title: &'static str, selected: bool, progress: f32, p: Palette) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .h(px(32.))
        .px_3()
        .flex()
        .items_center()
        .cursor_pointer()
        .rounded(crate::theme::RADIUS)
        .text_sm()
        .when(!selected, |d| d.text_color(p.text_secondary).hover(move |d| d.bg(p.hover).text_color(p.text)))
        .active(move |d| d.bg(p.pressed))
        .role(Role::Tab)
        .aria_label(title)
        .when(selected, |d| {
            let inset = px(10. + 8. * (1. - progress));
            d.bg(p.tab_active).font_weight(FontWeight::SEMIBOLD)
                .child(div().absolute().bottom(px(2.)).left(inset).right(inset).h(px(2.))
                    .opacity(0.45 + 0.55 * progress).rounded_full().bg(p.accent))
        })
        .child(title)
}

fn track_search_rank(filename: &str, tag: &super::catalog::TrackTags, query: &str) -> Option<usize> {
    if query.is_empty() { return None; }
    let fields = [
        (filename, 0), (tag.title.as_str(), 0), (tag.artist.as_str(), 12),
        (tag.album_artist.as_str(), 12), (tag.album.as_str(), 14),
        (tag.genre.as_str(), 20), (tag.year.as_str(), 20),
    ];
    if let Some(best) = fields.iter().filter_map(|(field, weight)|
        search_offset(field, query).map(|pos| weight + pos.min(80))).min()
    { return Some(best); }
    // Music can be found by mixed terms, such as "artist song" or "album 1999".
    query.split_whitespace().try_fold(64usize, |sum, word| fields.iter()
        .filter_map(|(field, weight)| search_offset(field, word).map(|pos| weight + pos.min(80)))
        .min().map(|best| (sum + best).min(512)))
}

fn search_offset(text: &str, lowercase_query: &str) -> Option<usize> {
    if lowercase_query.is_empty() { return None; }
    if text.is_ascii() {
        return text.as_bytes().windows(lowercase_query.len())
            .position(|part| part.eq_ignore_ascii_case(lowercase_query.as_bytes()));
    }
    text.to_lowercase().find(lowercase_query)
}

#[cfg(test)]
#[test]
fn music_search_matches_mixed_metadata_but_not_missing_terms() {
    let tag = super::catalog::TrackTags { title:"Voyage".into(), artist:"Björk".into(),
        album:"Late sessions".into(), genre:"Electronic; Ambient".into(), year:"1997".into(), ..Default::default() };
    assert_eq!(track_search_rank("04.mp3",&tag,"voyage"),Some(0));
    assert!(track_search_rank("04.mp3",&tag,"björk voyage ambient 1997").is_some());
    assert_eq!(track_search_rank("04.mp3",&tag,"björk never exists"),None);
}

#[cfg(test)]
#[test]
fn search_offsets_handle_case_prefix_and_unicode() {
    assert_eq!(search_offset("ABBA Live", "abba"), Some(0));
    assert_eq!(search_offset("Live at Home", "home"), Some(8));
    assert_eq!(search_offset("Björk", "björk"), Some(0));
    assert_eq!(search_offset("Song", "artist"), None);
    assert_eq!(search_offset("Song", ""), None);
}

impl MediaApp {
    pub(super) fn init_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        self.layout.search_subscription = Some(cx.subscribe_in(&search, window, |this, search, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                this.layout.search_query = search.read(cx).value();
                if !this.layout.search_query.trim().is_empty() {
                    this.load_music_tags(cx);
                }
                this.rebuild_search();
                this.reset_catalog_page();
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                this.go(Page::Search, window, cx);
                window.focus(&this.focus, cx);
            }
            _ => (),
        }));
        self.layout.search = Some(search);
    }

    pub(super) fn navigation_location(&self) -> Location {
        let detail = match self.page {
            Page::Music => LocationDetail::Music(self.layout.music, self.layout.music_group.clone(),
                self.layout.music_folders.stack.clone()),
            Page::Videos => LocationDetail::Videos(self.layout.video_all, self.layout.video_folder.clone()),
            Page::Images => LocationDetail::Images(self.photo_view.folders_tab, self.photo_view.browsed_dir.clone()),
            Page::Settings => LocationDetail::Settings(self.layout.settings_section.visible(self.lyrics_pack_available())),
            _ => LocationDetail::None,
        };
        Location { page: self.page, detail }
    }

    pub(super) fn record_location_change(&mut self, before: Location) {
        let next = self.navigation_location();
        self.navigation.visit(before, next);
    }

    pub(super) fn go(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.navigation_location();
        self.show_page(page, window, cx);
        self.record_location_change(before);
    }

    fn restore_location(&mut self, next: Location, window: &mut Window, cx: &mut Context<Self>) {
        let page = next.page;
        match next.detail {
            LocationDetail::Music(tab, group, stack) => {
                self.layout.music = tab;
                self.layout.music_group = group;
                self.layout.music_folders.stack = stack;
            }
            LocationDetail::Videos(all, folder) => {
                self.layout.video_all = all;
                self.layout.video_folder = folder;
            }
            LocationDetail::Images(folders, dir) => {
                self.photo_view.folders_tab = folders;
                self.photo_view.clear_browsed();
                if let Some(dir) = dir {
                    self.restore_picture_folder(dir, cx);
                }
            }
            LocationDetail::Settings(section) => {
                self.layout.settings_section = section.visible(self.lyrics_pack_available());
                if section != SettingsSection::Controls { self.shortcuts.cancel_recording(); }
            }
            LocationDetail::None => {}
        }
        self.reset_catalog_page();
        self.show_page(page, window, cx);
    }

    pub(super) fn navigate_history(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !forward && self.expanded {
            self.collapse(window, cx);
        } else if !forward && self.page == Page::Images && self.photo.is_some() {
            if self.photo_view.focused { self.toggle_photo_focus(window, cx); }
            else { self.close_photo(cx); }
        } else {
            let current = self.navigation_location();
            let Some(next) = self.navigation.step(current, forward) else { return; };
            self.restore_location(next, window, cx);
        }
        window.focus(&self.focus, cx);
    }

    pub(super) fn prepare_page_sidebar(&mut self, page: Page) {
        if self.page != Page::Settings && page == Page::Settings {
            self.layout.settings_sidebar = Some((self.sidebar, self.layout.narrow_nav_open));
            self.sidebar = false;
            self.layout.narrow_nav_open = false;
        } else if self.page == Page::Settings && page != Page::Settings {
            if let Some((wide, narrow)) = self.layout.settings_sidebar.take() {
                self.sidebar = wide;
                self.layout.narrow_nav_open = narrow;
            }
        } else if page != Page::Settings {
            self.layout.narrow_nav_open = false;
        }
    }

    pub(super) fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut current = self.navigation_location();
        while let Some(previous) = self.navigation.step(current, false) {
            if previous.page != Page::Settings {
                self.restore_location(previous, window, cx);
                window.focus(&self.focus, cx);
                return;
            }
            current = previous;
        }
        self.go(Page::Home, window, cx);
    }

    fn show_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.prepare_page_sidebar(page);
        if page != Page::Settings { self.shortcuts.cancel_recording(); }
        if page != Page::Playlists {
            self.layout.playlist_rename = None;
            self.layout.playlist_delete = None;
        }
        if self.layout.selection.is_some_and(|active| active != page) {
            self.layout.selection = None;
            self.layout.selected.clear();
        }

        self.layout.volume_open = false;
        self.clear_seek_hover();
        self.navigate(page, window, cx);
        if page == Page::Queue { self.refresh_queue_times(cx); }
        if page == Page::Music && self.layout.music == MusicTab::Folders { self.refresh_music_folders(cx); }
    }

    pub(super) fn sidebar(
        &self, wide: bool, overlay: bool, inert: bool, label_opacity: f32, indicator: f32, p: Palette, cx: &mut Context<Self>,
    ) -> AnyElement {
        let expanded = wide || overlay;
        let label = |id: &'static str, glyph: L, title: &'static str, page: Page, cx: &mut Context<Self>| {
            let active = self.page == page;
            if inert {
                return h_flex().w_full().h(px(36.)).px(px(16.)).gap(px(12.)).items_center()
                    .child(icons::symbol(glyph, px(16.))).child(div().text_sm().child(title));
            }
            let button = press_button(id, self, cx)
                .ghost()
                .accessibility_label(title)
                .tooltip(title)
                .selected(active)
                .w_full()
                .h(px(36.))
                .px_2()
                .when_else(
                    expanded,
                    |b| {
                        b.child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap(px(12.))
                                .pl(px(8. * label_opacity))
                                .child(div().text_color(if active { p.accent } else { p.text }).child(icons::symbol(glyph, px(16.))))
                                .child(div().opacity(label_opacity).text_sm().child(title)),
                        )
                    },
                    |b| b.child(div().text_color(if active { p.accent } else { p.text }).child(icons::symbol(glyph, px(16.)))),
                )
                .on_click(cx.listener(move |this, _, window, cx| this.go(page, window, cx)));
            div()
                .relative()
                .w_full()
                .child(button)
                .when(active, |d| {
                    let height = 6. + 10. * indicator;
                    d.child(div().absolute().top(px((36. - height) / 2.)).left_0().h(px(height)).w(px(3.))
                        .opacity(0.55 + 0.45 * indicator).bg(p.accent).rounded_full())
                })
        };
        let matches = if expanded && !inert && self.page != Page::Search {
            self.layout.search_results.iter().take(4).cloned().collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let mut side = v_flex()
            .id(if overlay { "media-navigation-overlay-pane" } else { "media-navigation" })
            .w(px(if expanded { 320. } else { 48. }))
            .h_full()
            .flex_shrink_0()
            .bg(if overlay { p.card_bg } else { p.sidebar_bg })
            .p_2()
            .gap_1()
            .border_r_1()
            .border_color(p.border);
        if expanded {
            let seasonal = super::appearance::seasonal_search_enabled(cx);
            if inert {
                side = side.child(div().px_2().pt_2().pb_2().child(
                    div().w_full().px_2().h(px(24.)).rounded(px(4.)).bg(p.tile_bg).text_sm().text_color(p.text_secondary).child("Search")
                        .when(seasonal, |d| d.relative().child(super::appearance::search_frost(4.0,p.dark)))
                ));
            } else if let Some(search) = &self.layout.search {
                let input = Input::new(search).small().cleanable(true).suffix(icons::symbol(L::Search, px(14.))).w_full();
                // Keep the original input tree unchanged outside the season.
                let field = if seasonal {
                    div().relative().w_full().child(input)
                        .child(super::appearance::search_frost(f32::from(cx.theme().radius),p.dark)).into_any_element()
                } else { input.into_any_element() };
                side = side.child(div().px_2().pt_2().pb_2().child(field));
            }
            if !inert && !matches.is_empty() {
                side = side.child(v_flex().mx_2().mb_1().p_1().bg(p.card_bg).border_1().border_color(p.border).rounded(px(6.)).children(
                    matches.into_iter().enumerate().map(|(i, path)| {
                        let name = if file_kind(&path) == FileKind::Music {
                            self.track_title(&path)
                        } else { file_name(&path) };
                        press_button(("search-suggestion", i), self, cx)
                            .small()
                            .ghost()
                            .icon(Icon::new(media_icon(&path)))
                            .label(name)
                            .justify_start()
                            .on_click(cx.listener(move |this, _, _, cx| this.open_paths(vec![path.clone()], cx)))
                    }),
                ));
            }
        } else {
            side = side.child(
                icon_button("nav-search", L::Search, self.shortcuts.hint("Search", super::shortcuts::Command::Search), self, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.focus_search(window, cx))),
            );
        }
        let mut links = v_flex().id("media-nav-links").flex_1().min_h_0().w_full().gap_1().overflow_y_scroll();
        for (page, title, glyph) in NAV {
            if page == Page::Settings {
                return side.child(links).child(label(title, glyph, title, page, cx)).into_any_element();
            }
            if page == Page::Queue {
                links = links.child(div().h(px(1.)).flex_shrink_0().bg(p.divider).my_1());
            }
            links = links.child(label(title, glyph, title, page, cx).flex_shrink_0());
        }
        side.child(links).into_any_element()
    }

    pub(super) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.expanded {
            self.collapse(window, cx);
        }
        self.layout.narrow_nav_open = window.viewport_size().width < px(super::view::DOCKED_SIDEBAR_WIDTH);
        self.sidebar = true;
        if let Some(search) = &self.layout.search {
            window.focus(&search.read(cx).focus_handle(cx), cx);
        }
        cx.notify();
    }

    pub(super) fn refresh_music_folders_if_visible(&mut self, cx: &mut Context<Self>) {
        if self.page == Page::Music && self.layout.music == MusicTab::Folders {
            self.refresh_music_folders(cx);
        }
    }

    fn select_music_tab(&mut self, tab: MusicTab, cx: &mut Context<Self>) { let before = self.navigation_location();
        self.layout.music = tab;
        self.layout.music_group = None;
        self.reset_catalog_page();
        if tab == MusicTab::Folders { self.refresh_music_folders(cx); }
        self.record_location_change(before);
        cx.notify();
    }

    fn select_video_tab(&mut self, all: bool, cx: &mut Context<Self>) { let before = self.navigation_location();
        self.layout.video_all = all;
        self.layout.video_folder = None;
        self.record_location_change(before);
        self.reset_catalog_page();
        cx.notify();
    }

    pub(super) fn switch_library_tab(&mut self, right: bool, cx: &mut Context<Self>) -> bool {
        match self.page {
            Page::Music => {
                let tabs = [MusicTab::Songs, MusicTab::Albums, MusicTab::Artists, MusicTab::Folders];
                let current = self.layout.music as usize;
                let next = if right { (current + 1).min(tabs.len() - 1) } else { current.saturating_sub(1) };
                if current != next { self.select_music_tab(tabs[next], cx); }
            }
            Page::Videos => {
                if self.layout.video_all != right { self.select_video_tab(right, cx); }
            }
            _ => return false,
        }
        true
    }

    pub(super) fn close_photo(&mut self, cx: &mut Context<Self>) {
        self.close_photo_projector(cx);
        self.reset_photo_tools();
        self.photo_view.reset_picture(cx);
        self.photo_view.clear_siblings();
        self.photo_open = None;
        self.jpeg_browsing.clear();
        self.photo_animation = None;
        if let Some((_, Photo::Ready(image) | Photo::Loading(Some(image)))) = self.photo.take() { cx.drop_image(image, None); }
        cx.notify();
    }

    fn displayed_duration(&self, path: &Path, cx: &App) -> String {
        let status = self.status(cx);
        if self.current.as_deref() == Some(path) && status.duration > 0.0 { return clock(status.duration); }
        self.queue_durations.values.get(path).copied().flatten().or_else(|| {
            self.music_tags.as_ref()?.tracks.get(path)?.duration_ms.map(|ms| ms as f64 / 1000.)
        }).map(clock).unwrap_or_else(|| "—".into())
    }

    pub(super) fn thumbnail(&self, path: &Path, size: f32, p: Palette) -> AnyElement {
        match self.thumbnails.get(path).cloned() {
            Some(picture) => img(picture).size_full().object_fit(ObjectFit::Cover).into_any_element(),
            None => div().text_color(p.text_secondary).child(icons::symbol(media_icon(path), px(size))).into_any_element(),
        }
    }

    fn tile(
        &self,
        id: (&'static str, usize),
        title: String,
        caption: String,
        target: Target,
        wide: bool,
        p: Palette,
        cx: &mut Context<Self>,
        click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let (width, height) = if wide { (224., 126.) } else { (160., 160.) };
        let visual = if id.0 == "music-group" {
            self.grid_paths(CatalogGrid::MusicGroups).get(id.1)
                .map_or_else(|| icons::symbol(L::Music, px(38.)), |path| self.thumbnail(path, 38., p))
        } else { match &target {
            Target::Recent(path) => self.thumbnail(path, 38., p),
            Target::Playlist(index) => self
                .library
                .playlists
                .get(*index)
                .and_then(|playlist| playlist.tracks.first())
                .map_or_else(|| icons::symbol(L::ListMusic, px(38.)), |path| self.thumbnail(path, 38., p)),
            _ => div().text_color(p.accent).child(icons::symbol(L::Folder, px(38.))).into_any_element(),
        }};
        let aria_title = if id.0 == "music-group" { format!("{title} · {caption}") } else { title.clone() };
        let selected = self.layout.selection == Some(self.page) && self.layout.selected.contains(&id.1);
        let app = cx.entity();
        let amount = self.motion.press_amount(&id.into());
        pressable(v_flex().id(id), id.into(), cx)
            .group("media-card")
            .w(px(width))
            .pb_1()
            .gap_1()
            .min_w_0()
            .rounded(px(6.))
            .cursor_pointer()
            .role(Role::Button)
            .aria_label(aria_title)
            .hover(move |d| d.bg(p.hover))
            .active(move |d| d.bg(p.pressed))
            .when(selected, |d| d.bg(p.selection))
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(height))
                    .flex()
                    .justify_center()
                    .items_center()
                    .overflow_hidden()
                    .rounded(px(5.))
                    .bg(p.tile_bg)
                    .border_1()
                    .border_color(if selected { p.accent } else { p.border })
                    .child(div().absolute().top(px(3.5 * amount)).bottom(px(3.5 * amount)).left(px(3.5 * amount)).right(px(3.5 * amount)).flex().items_center().justify_center()
                        .overflow_hidden().rounded(px(5.)).opacity(1. - 0.24 * amount).child(visual))
                    .when(!matches!(target, Target::Unavailable), |d| {
                        d.child(
                            div()
                                .absolute()
                                .bottom(px(8.))
                                .right(px(8.))
                                .size(px(32.))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .bg(p.card_bg)
                                .opacity(0.)
                                .group_hover("media-card", |d| d.opacity(1.))
                                .child(Icon::new(L::Play).size(px(14.)).text_color(p.text)),
                        )
                    })
                    .when(self.layout.selection == Some(self.page), |d| {
                        d.child(
                            div()
                                .absolute()
                                .top_2()
                                .left_2()
                                .size(px(19.))
                                .rounded(px(4.))
                                .border_1()
                                .border_color(p.text_secondary)
                                .bg(if selected { p.accent } else { p.card_bg })
                                .when(selected, |d| d.child(Icon::new(L::Check).size(px(16.)).text_color(p.accent_text))),
                        )
                    }),
            )
            .child(div().w_full().h(px(36.)).flex_shrink_0().overflow_hidden().px_1().child(
                div().line_height(px(18.)).line_clamp(2).text_sm().font_weight(FontWeight::MEDIUM).child(title)))
            .child(secondary(caption, p).w_full().h(px(16.)).line_height(px(16.)).flex_shrink_0().px_1().truncate())
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.layout.selection == Some(this.page) {
                    this.layout.toggle_item(id.1);
                    cx.notify();
                } else {
                    click(this, window, cx);
                }
            }))
            .on_mouse_up(MouseButton::Right, move |ev: &MouseUpEvent, window, cx| {
                Menu::Item { target: target.clone(), index: id.1, scope: app.read(cx).page }.open(ev.position, None, window, cx, &app);
            })
            .into_any_element()
    }

    fn media_card(&self, i: usize, path: PathBuf, wide: bool, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let caption = if self.current.as_deref() == Some(path.as_path()) && self.status(cx).duration > 0. {
            self.displayed_duration(&path, cx)
        } else {
            path.extension().map(|ext| ext.to_string_lossy().to_uppercase()).unwrap_or_default()
        };
        let title = if self.page == Page::Search && file_kind(&path) == FileKind::Music {
            self.track_title(&path)
        } else { file_name(&path) };
        self.tile(("media-item", i), title, caption, Target::Recent(path.clone()), wide, p, cx, move |this, _, cx| {
            this.open_paths(vec![path.clone()], cx)
        })
    }

    fn cards(&self, paths: Vec<PathBuf>, wide: bool, p: Palette, cx: &mut Context<Self>) -> Div {
        div().flex().flex_wrap().gap(px(12.)).children(paths.into_iter().enumerate().map(|(i, path)| self.media_card(i, path, wide, p, cx)))
    }

    fn visible_library_rows(&self, scope: Page) -> &[PathBuf] {
        match scope {
            Page::Home => &self.library.home_rows,
            Page::Music => &self.layout.music_rows,
            _ => &[],
        }
    }

    pub(super) fn selected_library_paths(&self, scope: Page) -> Vec<PathBuf> {
        if self.page != scope || self.layout.selection != Some(scope) { return Vec::new(); }
        let visible = self.visible_library_rows(scope);
        let mut rows: Vec<_> = self.layout.selected.iter().copied().collect();
        rows.sort_unstable();
        rows.into_iter().filter_map(|row| visible.get(row))
            .filter(|path| super::playlists::media_entry(path)).cloned().collect()
    }

    fn selection_toolbar(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let scope = self.page;
        let rows = self.visible_library_rows(scope);
        let count = self.layout.selected.len();
        let all = count == rows.len();
        let can_add = self.library_loaded && self.layout.selected.iter().any(|&i|
            rows.get(i).is_some_and(|path| super::playlists::media_entry(path)));
        let add = press_button("library-add-selected", self, cx).small()
            .accessibility_label("Add selected to playlist")
            .child(icons::labelled(L::ListPlus, "Add to playlist")).disabled(!can_add);
        h_flex().gap_2().items_center().flex_wrap()
            .child(secondary(format!("{count} selected"), p))
            .child(press_button("library-select-all", self, cx).small().ghost()
                .label(if all { "Deselect all" } else { "Select all" })
                .disabled(rows.is_empty())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.page != scope || this.layout.selection != Some(scope) { return; }
                    let len = this.visible_library_rows(scope).len();
                    if this.layout.selected.len() == len { this.layout.selected.clear(); }
                    else { this.layout.selected = (0..len).collect(); }
                    cx.notify();
                })))
            .child(self.popup("library-selected-target", add, Menu::SelectedLibraryTracks(scope), false, cx))
            .when(scope == Page::Home, |d| d.child(
                press_button("remove-selected", self, cx).small()
                    .accessibility_label("Remove from Recent")
                    .tooltip("Remove from Recent only; keep files on disk")
                    .child(icons::labelled(L::Trash, "Remove from Recent"))
                    .disabled(count == 0 || !self.library_loaded)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.page != Page::Home || this.layout.selection != Some(Page::Home) { return; }
                        let selected: std::collections::HashSet<_> = this.layout.selected.iter()
                            .filter_map(|&row|this.library.home_rows.get(row).cloned()).collect();
                        this.library.recent.retain(|path|!selected.contains(path));
                        this.sync_home_rows();
                        this.layout.toggle_selection(Page::Home);
                        if this.music_sort() == SongSort::Recent { this.rebuild_music_rows(); }
                        this.save_library();
                        cx.notify();
                    }))))
            .when(scope == Page::Home, |d| d.child(
                press_button("hide-selected-home", self, cx).small().ghost()
                    .label("Hide from Home").tooltip("Hide selected recent items from Home only")
                    .disabled(count==0 || !self.library_loaded)
                    .on_click(cx.listener(|this,_,_,cx| {
                        if this.page!=Page::Home || this.layout.selection!=Some(Page::Home){return;}
                        let paths=this.layout.selected.iter().filter_map(|&row|this.library.home_rows.get(row).cloned()).collect();
                        this.hide_home_paths(paths,cx);
                    }))))
            .child(press_button("cancel-selection", self, cx).small().ghost().label("Done")
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.layout.selection == Some(scope) { this.layout.toggle_selection(scope); }
                    cx.notify();
                })))
            .into_any_element()
    }

    pub(super) fn invalidate_catalog_thumbnails(&mut self) {
        self.layout.thumbnail_viewport = None;
    }

    pub(super) fn reset_catalog_page(&mut self) { self.reset_catalog_page_inner(true); }
    pub(super) fn reset_catalog_layout_without_rows(&mut self) { self.reset_catalog_page_inner(false); }
    fn reset_catalog_page_inner(&mut self, rows: bool) {
        self.clear_lyrics_column();
        self.invalidate_catalog_thumbnails();
        if rows { self.rebuild_music_rows(); }
        self.layout.catalog_scroll.0.borrow().base_handle.set_offset(point(px(0.), px(0.)));
        self.layout.selection = None;
        self.layout.selected.clear();
    }

    pub(super) fn has_search_query(&self) -> bool { !self.layout.search_query.trim().is_empty() }

    pub(super) fn sync_music_group_cache(&mut self, page: Page) {
        static LAZY_GROUPS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*LAZY_GROUPS.get_or_init(|| std::env::var_os("HYPERMEDIA_TEST_UI_LAZY_MUSIC_GROUPS").as_deref() == Some(std::ffi::OsStr::new("1"))) { return; }
        let required = matches!(page, Page::Music | Page::Search) || self.has_search_query();
        if let Some(tags) = self.music_tags.as_mut() { tags.sync_groups(&self.index.music, required); }
    }

    pub(super) fn rebuild_search(&mut self) {
        self.sync_music_group_cache(self.page);
        self.invalidate_catalog_thumbnails();
        let query = self.layout.search_query.trim().to_lowercase();
        if query.is_empty() {
            self.layout.search_results.clear();
            return;
        }
        let tracks = self.music_tags.as_ref().map(|tags| &tags.tracks);
        let mut matches: Vec<_> = self.index.music.iter().chain(&self.index.videos).chain(&self.index.pictures)
            .filter_map(|path| {
                let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
                let filename = search_offset(&name, &query);
                tracks.and_then(|tracks| tracks.get(path))
                    .and_then(|tags| track_search_rank(&name, tags, &query))
                    .or(filename).map(|offset| (offset, path))
            }).collect();
        // Prefix results before substring results, keeping library order for ties.
        matches.sort_by_key(|(offset, _)| *offset);
        self.layout.search_results = matches.into_iter().map(|(_, path)| path.clone()).collect();
    }

    fn search_collections(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let query = self.layout.search_query.trim().to_lowercase();
        if query.is_empty() { return None; }
        let mut row = h_flex().gap_2().flex_wrap().items_center();
        const GROUP_LIMIT: usize = 24;
        let mut count = 0;
        let mut more = false;
        if let Some(tags) = &self.music_tags {
            for (label, mode, groups) in [
                ("Album", MusicTab::Albums, &tags.albums),
                ("Artist", MusicTab::Artists, &tags.artists),
            ] {
                for (index, (key, group)) in groups.iter().filter(|(_, group)|
                    search_offset(&group.label(), &query).is_some()).enumerate()
                {
                    if index == GROUP_LIMIT { more = true; break; }
                    let key = key.clone();
                    row = row.child(press_button((label, index), self, cx).small()
                        .label(format!("{label}: {}", group.label()))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.go(Page::Music, window, cx);
                            this.layout.music = mode;
                            this.layout.music_group = Some(key.clone());
                            this.reset_catalog_page();
                            cx.notify();
                        })));
                    count += 1;
                }
            }
        }
        for (rank, (index, list)) in self.library.playlists.iter().enumerate()
            .filter(|(_, list)| search_offset(&list.name, &query).is_some()).enumerate()
        {
            if rank == GROUP_LIMIT { more = true; break; }
            row = row.child(press_button(("search-playlist", index), self, cx).small()
                .label(format!("Playlist: {}", list.name))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.go(Page::Playlists, window, cx);
                    this.layout.playlist = Some(index);
                    cx.notify();
                })));
            count += 1;
        }
        (count > 0).then(|| v_flex().gap_1().max_h(px(144.)).child(secondary("Albums, artists, and playlists", p))
            .child(div().id("search-collections").overflow_y_scroll().min_h_0().child(row))
            .when(more, |section| section.child(secondary("Narrow your search to see other matches.", p)))
            .into_any_element())
    }

    fn video_paths(&self) -> &[PathBuf] {
        if self.layout.video_all {
            &self.index.videos
        } else if let Some(folder) = &self.layout.video_folder {
            self.index.video_folders.get(folder).map(Vec::as_slice).unwrap_or(&[])
        } else {
            &[]
        }
    }

    fn music_groups(&self) -> Option<&std::collections::BTreeMap<super::catalog::GroupKey, super::catalog::MusicGroup>> {
        self.music_tags.as_ref().map(|tags| if self.layout.music == MusicTab::Albums { &tags.albums } else { &tags.artists })
    }

    fn grid_paths(&self, grid: CatalogGrid) -> &[PathBuf] {
        match grid {
            CatalogGrid::MusicGroups => self.music_tags.as_ref().map_or(&[], |tags| {
                if self.layout.music == MusicTab::Albums { &tags.album_covers } else { &tags.artist_covers }
            }),
            CatalogGrid::Pictures if self.photo_view.browsed_dir.is_some() => &self.photo_view.browsed_files,
            CatalogGrid::Pictures => &self.index.pictures,
            CatalogGrid::VideoFiles => self.video_paths(),
            CatalogGrid::Search => &self.layout.search_results,
            _ => &[],
        }
    }

    fn active_thumbnail_grid(&self) -> Option<CatalogGrid> {
        if self.expanded { return None; }
        match self.page {
            Page::Music if matches!(self.layout.music, MusicTab::Albums | MusicTab::Artists) && self.layout.music_group.is_none() => Some(CatalogGrid::MusicGroups),
            Page::Images if self.photo.is_none() && (!self.photo_view.folders_tab || self.photo_view.browsed_dir.is_some()) => Some(CatalogGrid::Pictures),
            Page::Videos if self.layout.video_all || self.layout.video_folder.is_some() => Some(CatalogGrid::VideoFiles),
            Page::Search => Some(CatalogGrid::Search),
            _ => None,
        }
    }

    pub(super) fn non_catalog_thumbnails(&self, width: f32, height: f32) -> Option<Vec<PathBuf>> {
        if self.expanded { return Some(Vec::new()); }
        match self.page {
            Page::Home => Some(self.library.home_rows.clone()),
            Page::Network | Page::Settings => Some(self.library.recent.clone()),
            Page::Images if !self.photo_chrome().1 && self.photo_view.strip_visible() && (!self.photo_view.focused || self.photo_preferences().fullscreen_gallery) => self.photo.as_ref().map(|(path, photo)| {
                let mut neighbors = self.photo_neighbors(path, self.photo_gallery_geometry(width, height).2).2;
                if rf_win::look::heif_native::supports(path) {
                    // The selected tile reuses the same render image as the canvas.
                    // Other HEIF jobs must not hold the decoder ahead of first paint.
                    if matches!(photo, Photo::Loading(_)) {
                        neighbors.retain(|p| !rf_win::look::heif_native::supports(p));
                    } else if matches!(photo, Photo::Ready(_)) {
                        neighbors.retain(|p| p != path);
                    }
                }
                neighbors
            }),
            Page::Playlists => Some(self.library.playlists.iter().filter_map(|playlist| playlist.tracks.first()).take(48).cloned().collect()),
            _ if self.active_thumbnail_grid().is_none() => Some(Vec::new()),
            _ => None,
        }
    }

    pub(super) fn format_labels(&self, page: Page) -> Vec<String> {
        let mut labels = std::collections::BTreeSet::new();
        let kind = match page { Page::Music => Some(FileKind::Music), Page::Images => Some(FileKind::Image), Page::Videos => Some(FileKind::Video), _ => None };
        if kind.is_some() {
            for &label in self.index.optional.get(&page).into_iter().flatten() {

                if !self.installed_format_pack(super::formats::Pack::for_label(label)) {
                    labels.insert(label.to_string());
                }
            }
        }
        if page == Page::Settings {
            labels.insert(super::formats::JXL_LABEL.to_string());
            labels.insert(super::formats::Pack::Extra.name().to_string());
        }
        if let Some(path) = &self.missing_format && (kind.is_none() || kind == Some(file_kind(path))) {
            labels.insert(super::formats::label(path));
        }
        labels.into_iter().collect()
    }

    pub(super) fn format_toggle(&self, cx: &mut Context<Self>) -> AnyElement {
        let app = cx.entity().downgrade();
        let measured = Rc::new(Cell::new(Bounds::default()));
        let bounds = measured.clone();
        div().relative().flex_shrink_0()
            .child(press_button("format-support-toggle", self, cx).label("Format support")
                .child(icons::symbol(L::ChevronDown, px(12.)))
                .selected(crate::flyout::is_open_key("format-support", cx))
                .on_click(move |_, window, cx| {
                    if let Some(app) = app.upgrade() { Self::open_format_support(&app, bounds.get(), false, window, cx); }
                }))
            .child(canvas(move |b, _, _| measured.set(b), |_, _, _, _| {}).absolute().inset_0())
            .into_any_element()
    }

    pub(super) fn open_format_support(
        app: &Entity<Self>, anchor: Bounds<Pixels>, export: bool, window: &mut Window, cx: &mut App,
    ) {
        let view = app.read(cx);
        let page = if view.expanded { Page::Settings } else { view.page };
        let mut labels = if export { vec![super::formats::Pack::Extra.name().to_string()] }
            else { view.format_labels(page) };
        let ffmpeg = super::formats::Pack::Extra.name();
        if labels.is_empty() || (view.format_pack.is_none()
            && labels.iter().any(|label| super::formats::Pack::for_label(label) == super::formats::Pack::Extra)
            && !labels.iter().any(|label| label == ffmpeg)) {
            labels.insert(0, ffmpeg.into());
        }
        let rows = labels.len().min(6);
        let total = size(px(332.), px(78. + 32. * rows as f32));
        let app_weak = app.downgrade();
        let body: crate::flyout::Body = Rc::new(move |palette, _, cx| {
            app_weak.update(cx, |this, cx| this.format_popup(&labels, rows, export, *palette, cx))
                .unwrap_or_else(|_| div().into_any_element())
        });
        crate::flyout::toggle_media("format-support", anchor, false, total, body, app, window, cx);
    }

    fn format_popup(&self, labels: &[String], rows: usize, export: bool, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let list = v_flex().id("format-support-rows").h(px(32. * rows as f32)).overflow_y_scroll()
            .children(labels.iter().enumerate().map(|(i, label)| {
                use super::formats::Pack;
                let pack = Pack::for_label(label);
                let installed = self.installed_format_pack(pack);
                let failed = self.missing_format.as_ref().is_some_and(|file| super::formats::label(file) == *label);
                let ffmpeg = pack == Pack::Extra;
                let download_row = ffmpeg && !installed && label == Pack::Extra.name();
                let state = if ffmpeg && self.ffmpeg_download.is_some() { "Downloading" }
                    else if failed && installed { "Cannot open" }
                    else if download_row { "Download FFmpeg" }
                    else if ffmpeg && !installed { "Needs FFmpeg" }
                    else if ffmpeg { "Installed" }
                    else if installed { "Included" }
                    else { "Native decoder" };
                h_flex().h(px(32.)).flex_shrink_0().rounded(px(5.)).px_2().gap_2().items_center()
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(label.clone()))
                    .when(download_row, |r| r.child(secondary("72 MiB", p))
                        .child(Button::new(("download-ffmpeg", i)).small().label(state)
                            .accessibility_label(state)
                            .disabled(self.ffmpeg_download.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.download_ffmpeg(cx)))))
                    .when(!download_row, |r| r.child(secondary(state, p)))
            }));
        v_flex().id("format-support-popup").w_full().px_2().py_1()
            .child(h_flex().h(px(36.)).px_2().items_center().justify_between()
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(if export { "Export support" } else { "Format support" }))
                .child(Button::new("dismiss-formats").small().ghost().accessibility_label("Close")
                    .child(icons::symbol(L::X, px(16.)))
                    .on_click(|_, _, cx| crate::flyout::close_explicitly(cx))))
            .child(div().mx_1().h(px(1.)).bg(p.divider))
            .child(list)
            .child(div().mx_1().h(px(1.)).bg(p.divider))
            .child(div().px_2().flex().items_center().h(px(32.)).text_xs().text_color(p.text_secondary)
                .child(self.ffmpeg_feedback.clone().unwrap_or_else(|| {
                    if export { "This export uses optional FFmpeg".into() }
                    else { "FFmpeg is the only optional codec download".into() }
                })))
            .into_any_element()
    }

    fn catalog_tools(&self, page: Page, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut row = h_flex().flex_wrap().gap_2().items_center();
        if self.index_scan.is_some() || !self.library_loaded {
            row = row.child(secondary("Scanning media folders…", p));
        }
        if matches!(page, Page::Music | Page::Images | Page::Videos) {
            row = row.child(press_button("add-media-folder", self, cx)
                .accessibility_label("Add folder")
                .child(icons::labelled(L::FolderPlus, "Add folder"))
                .disabled(!self.library_loaded)
                .on_click(cx.listener(move |this, _, _, cx| this.pick_library_folders(page, cx))));
        }
        if page == Page::Settings || !self.format_labels(page).is_empty() {
            row = row.child(self.format_toggle(cx));
        }
        row.child(press_button("refresh-media-folders", self, cx)
            .label("Refresh")
            .disabled(self.index_scan.is_some() || !self.library_loaded)
            .on_click(cx.listener(|this, _, _, cx| {
                this.refresh_music_folders_if_visible(cx);
                this.refresh_index(cx);
            })))
    }

    fn catalog_grid(&self, grid: CatalogGrid, width: f32, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let (columns, row_height) = grid.geometry(width);
        let count = match grid {
            CatalogGrid::MusicGroups => self.music_groups().map_or(0, |groups| groups.len()),
            CatalogGrid::VideoFolders => self.index.video_folders.len(),
            _ => self.grid_paths(grid).len(),
        };
        let rows = count.div_ceil(columns);
        v_flex().flex_1().min_h_0().gap_2()
            .child(secondary(format!("{count} {}", if count == 1 { "item" } else { "items" }), p))
            .child(uniform_list(("media-grid", grid as usize), rows,
                cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                    range.map(|row| {
                        let start = row * columns;
                        let mut line = h_flex().w_full().h(px(row_height)).gap(px(12.)).items_start();
                        for i in start..(start + columns).min(count) {
                            let card = match grid {
                                CatalogGrid::VideoFolders => {
                                    let Some((path, files)) = this.index.video_folders.iter().nth(i) else { break; };
                                    let folder = path.clone();
                                    let n = files.len();
                                    this.tile(("video-folder", i), file_name(path), format!("{n} {}", if n == 1 { "video" } else { "videos" }),
                                        Target::Unavailable, true, p, cx, move |this, _, cx| {
                                            let before = this.navigation_location(); this.layout.video_folder = Some(folder.clone()); this.record_location_change(before);
                                            this.reset_catalog_page();
                                            cx.notify();
                                        })
                                }
                                CatalogGrid::MusicGroups => {
                                    let Some(tags) = this.music_tags.as_ref() else { break; };
                                    let keys = if this.layout.music == MusicTab::Albums { &tags.album_keys } else { &tags.artist_keys };
                                    let Some(key) = keys.get(i) else { break; };
                                    let Some(group) = this.music_groups().and_then(|groups| groups.get(key)) else { break; };
                                    let key = key.clone();
                                    let n = group.paths.len();
                                    let count = format!("{n} {}", if n == 1 { "song" } else { "songs" });
                                    let caption = if group.owner.is_empty() {count} else {format!("{} · {count}", group.owner)};
                                    this.tile(("music-group", i), group.name.clone(), caption,
                                        Target::Unavailable, false, p, cx, move |this, _, cx| {
                                            let before = this.navigation_location(); this.layout.music_group = Some(key.clone()); this.record_location_change(before);
                                            this.reset_catalog_page();
                                            cx.notify();
                                        })
                                }
                                _ => {
                                    let Some(path) = this.grid_paths(grid).get(i).cloned() else { break; };
                                    this.media_card(i, path, grid.wide(), p, cx)
                                }
                            };
                            line = line.child(card);
                        }
                        line.into_any_element()
                    }).collect::<Vec<_>>()
                })
            ).with_decoration(CatalogThumbnails { app: cx.entity().downgrade(), grid, columns })
                .track_scroll(&self.layout.catalog_scroll).w_full().flex_1().min_h_0())
            .into_any_element()
    }

    fn picture_folders(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut seen = HashSet::new();
        let opened = &self.library.opened_picture_folders;
        let folders = self.index.roots.get(Page::Images).iter()
            .chain(self.library.folders.get(Page::Images))
            .chain(opened.iter())
            .filter(|dir| seen.insert(dir.as_path()))
            .collect::<Vec<_>>();
        let heading = secondary("Local picture folders you open are remembered here. Forget removes the shortcut, not any files.", p);
        v_flex().id("picture-folders").gap_2().flex_1().min_h_0().overflow_y_scroll()
            .child(heading)
            .children(folders.into_iter().enumerate().map(|(i, dir)| {
                let target = dir.clone();
                let forget = opened.iter().find(|p| *p == dir).cloned();
                let title = file_name(dir);
                h_flex().rounded(px(8.)).p_2().gap_2().items_center().bg(p.tile_bg)
                    .child(icons::symbol(L::Folder, px(18.)))
                    .child(v_flex().flex_1().min_w_0()
                        .child(div().truncate().child(title))
                        .child(div().truncate().child(secondary(dir.to_string_lossy().into_owned(), p))))
                    .child(press_button(("browse-picture-folder", i), self, cx)
                        .label("Browse").accessibility_label(format!("Browse {}", file_name(dir)))
                        .on_click(cx.listener(move |this, _, _, cx| this.browse_picture_folder(target.clone(), cx))))
                    .when_some(forget, |row, folder| row.child(
                        press_button(("forget-picture-folder", i), self, cx)
                            .label("Forget").accessibility_label(format!("Forget {}", file_name(&folder)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.library.opened_picture_folders.retain(|p| p != &folder);
                                this.save_library();
                                cx.notify();
                            }))))
            })).into_any_element()
    }

    fn open_settings_section(&mut self, section: SettingsSection, cx: &mut Context<Self>) { let before = self.navigation_location();
        if section != SettingsSection::Controls {
            self.shortcuts.cancel_recording();
        }
        self.layout.settings_section = section.visible(self.lyrics_pack_available()); self.record_location_change(before);
        if section == SettingsSection::Comparison { self.comparison_prepare(cx); }
        cx.notify();
    }

    pub(super) fn settings_up(&mut self, cx: &mut Context<Self>) -> bool {
        let page = self.layout.settings_section.visible(self.lyrics_pack_available());
        if page == SettingsSection::Overview { return false; }
        self.open_settings_section(page.parent(), cx);
        true
    }

    pub(super) fn preference_switch(
        &self, id: &'static str, title: &'static str, on: bool, enabled: bool,
        p: &Palette, cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Context<Self>) + Clone + 'static,
    ) -> AnyElement {
        let weak = cx.weak_entity();
        let track_app = weak.clone();
        let track_action = action.clone();
        let track = crate::settings_view::switch((id, 0usize), p, on, move |_, cx| {
            if enabled { let _ = track_app.update(cx, |app, cx| track_action(app, cx)); }
            cx.stop_propagation();
        });
        let mouse = weak.clone();
        let click_action = action.clone();
        let accent = p.accent;
        h_flex().id(id).role(Role::Button)
            .aria_label(format!("{title}: {}", if on { "On" } else { "Off" }))
            .tab_index(0).tab_stop(enabled).items_center().rounded(crate::theme::RADIUS_SM)
            .when(enabled, |control| control.cursor_pointer().focus_visible(move |d| d.border_1().border_color(accent)))
            .when(!enabled, |control| control.opacity(0.45))
            .on_click(move |_, _, cx| {
                if enabled { let _ = mouse.update(cx, |app, cx| click_action(app, cx)); }
                cx.stop_propagation();
            })
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                if enabled && matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    let _ = weak.update(cx, |app, cx| action(app, cx));
                    cx.stop_propagation();
                }
            })
            .child(track).into_any_element()
    }

    /// No parser or probe is loaded or scheduled merely by opening HyperMedia.
    /// The optional DLL is checked once on a worker if a candidate file exists.
    pub(super) fn initialize_lyrics_pack(&mut self, cx: &mut Context<Self>) {
        if !super::lyrics_pack::candidate_exists() { return; }
        let job = cx.background_spawn(async { super::lyrics_pack::verified_path().is_some() });
        self.layout.lyrics_pack_task = Some(cx.spawn(async move |this, cx| {
            let checked = job.await;
            let _ = this.update(cx, |this, cx| {
                this.layout.lyrics_pack_task = None;
                this.layout.lyrics_pack_verified = checked;
                if !checked { this.layout.lyrics_pack_feedback = Some("Lyrics pack verification failed. Install the verified pack again.".into()); }
                cx.notify();
            });
        }));
    }

    pub(super) fn lyrics_pack_available(&self) -> bool {
        self.layout.lyrics_pack_verified && super::lyrics_pack::available_cached()
    }

    pub(super) fn docked_lyrics_available(&self) -> bool {
        self.layout.current_lyrics_probe.as_ref().is_some_and(|probe| {
            probe.revision == self.media_revision && self.current.as_ref() == Some(&probe.path) && probe.has_lyrics
        })
    }

    pub(super) fn sync_docked_lyrics(&mut self, cx: &mut Context<Self>) {
        if !self.music_mode() || !self.lyrics_pack_available() {
            self.layout.current_lyrics_probe = None;
            return;
        }
        let Some(path) = self.current.as_ref() else { return };
        if self.layout.current_lyrics_probe.as_ref().is_some_and(|probe| {
            probe.revision == self.media_revision && &probe.path == path
        }) { return; }
        self.layout.current_lyrics_probe = None;
        if self.expanded || super::super::stream::is_network(path) { return; }
        let path = path.clone();
        let revision = self.media_revision;
        let source = path.clone();
        let job = cx.background_spawn(async move {
            use super::lyrics_data::LyricsStatus::*;
            matches!(super::lyrics_data::probe(&source), Plain | Line | Word | Syllable | Synced)
        });
        let result_path = path.clone();
        let task = cx.spawn(async move |this, cx| {
            let has_lyrics = job.await;
            let _ = this.update(cx, |app, cx| {
                if !app.lyrics_pack_available() || app.media_revision != revision || app.current.as_ref() != Some(&result_path) { return; }
                if let Some(probe) = &mut app.layout.current_lyrics_probe {
                    if probe.revision != revision || probe.path != result_path { return; }
                    probe.has_lyrics = has_lyrics;
                    probe.task = None;
                    cx.notify();
                }
            });
        });
        self.layout.current_lyrics_probe = Some(Box::new(CurrentLyricsProbe { path, revision, has_lyrics: false, task: Some(task) }));
    }

    fn install_lyrics_pack(&mut self, from_file: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.layout.lyrics_pack_task.is_some() { return; }
        self.layout.lyrics_pack_feedback = None;
        let job = cx.background_spawn(async move {
            match from_file {
                Some(path) => super::lyrics_pack::install_file(&path),
                None => super::lyrics_pack::download(),
            }
        });
        self.layout.lyrics_pack_task = Some(cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.layout.lyrics_pack_task = None;
                this.layout.lyrics_pack_verified = super::lyrics_pack::available_cached();
                this.clear_lyrics_column();
                this.layout.lyrics_pack_feedback = Some(match result {
                    Ok(()) => "Embedded lyrics pack installed.".into(),
                    Err(e) => {
                        log::warn!("HyperMedia lyrics pack: {e:#}");
                        format!("Could not install lyrics pack: {e}")
                    }
                });
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn pick_lyrics_pack(&mut self, cx: &mut Context<Self>) {
        if self.opening_picker || self.layout.lyrics_pack_task.is_some() { return; }
        self.opening_picker = true;
        let picked = super::dialogs::open(cx, "Install verified embedded lyrics pack", false, false, Some(("Lyrics pack", "hypermedia_lyrics.dll")));
        cx.spawn(async move |this, cx| {
            let result = picked.await;
            let _ = this.update(cx, |this, cx| {
                this.opening_picker = false;
                match result {
                    Ok(Ok(Some(mut paths))) => {
                        if let Some(path) = paths.pop() { this.install_lyrics_pack(Some(path), cx); }
                    }
                    Ok(Ok(None)) => {},
                    _ => { this.layout.lyrics_pack_feedback = Some("The file picker could not open.".into()); cx.notify(); }
                }
            });
        }).detach();
    }

    fn lyrics_pack_settings(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let installed = self.lyrics_pack_available();
        let busy = self.layout.lyrics_pack_task.is_some();
        let pinned = super::lyrics_pack::local_install_configured();
        let downloadable = super::lyrics_pack::download_configured();
        let adjacent = (!installed).then(super::lyrics_pack::adjacent_pack).flatten();
        v_flex().gap_3().p_3().rounded(crate::theme::RADIUS_SM).border_1().border_color(p.border).bg(p.tile_bg)
            .child(h_flex().items_center().gap_3()
                .child(Icon::new(L::Music).size(px(18.)).text_color(p.text_secondary))
                .child(v_flex().flex_1().min_w_0().gap_1()
                    .child(subheading("Embedded lyrics pack"))
                    .child(secondary(if busy { "Checking or installing…" } else if installed { "Installed · Offline lyrics" } else { "Not installed" }, p))))
            .child(secondary("Reads lyrics already embedded in supported audio files. It adds synchronized lyrics and a Lyrics status column to Music. It does not look up lyrics online.", p))
            .when(!pinned, |d| d.child(secondary("This build does not contain a verified pack fingerprint.", p)))
            .when(pinned && !downloadable && !installed, |d| d.child(secondary("Download is not configured for this build. Install the verified separate DLL from the local release or choose its file.", p)))
            .when(!installed, |d| d.child(h_flex().gap_2().flex_wrap()
                .when_some(adjacent, |r, path| r.child(press_button("install-local-lyrics-pack", self, cx)
                    .label("Install local pack").disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| this.install_lyrics_pack(Some(path.clone()), cx)))))
                .child(press_button("download-lyrics-pack", self, cx).label("Download").disabled(busy || !downloadable)
                    .on_click(cx.listener(|this, _, _, cx| this.install_lyrics_pack(None, cx))))
                .child(press_button("install-lyrics-pack-file", self, cx).label("Install from file").disabled(busy || !pinned || self.opening_picker)
                    .on_click(cx.listener(|this, _, _, cx| this.pick_lyrics_pack(cx))))))
            .when_some(self.layout.lyrics_pack_feedback.clone(), |d, text| d.child(secondary(text, p)))
    }

    pub(super) fn clear_lyrics_column(&mut self) {
        self.layout.lyrics_column = None; // Drop sets the pending worker's cancellation token.
        self.layout.lyrics_column_task = None;
    }

    fn probe_visible_lyrics(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.page != Page::Music || self.expanded || !self.lyrics_pack_available() || self.layout.lyrics_column_task.is_some() { return; }
        let cache = self.layout.lyrics_column.get_or_insert_with(Default::default);
        let requests = cache.requests(paths);
        if requests.is_empty() { return; }
        let token = cache.cancel.clone();
        let token_for_job = token.clone();
        let job = cx.background_spawn(async move { super::lyrics_column::probe_batch(requests, &token_for_job) });
        self.layout.lyrics_column_task = Some(cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                let matches = this.layout.lyrics_column.as_ref().is_some_and(|c| std::sync::Arc::ptr_eq(&c.cancel, &token));
                if !matches { return; }
                this.layout.lyrics_column_task = None;
                if this.lyrics_pack_available() {
                    if let Some(cache) = &mut this.layout.lyrics_column { cache.complete(result); }
                } else { this.clear_lyrics_column(); }
                cx.notify();
            });
        }));
    }

    fn lyrics_status_header(&self, p: Palette) -> Div {
        h_flex().w_full().gap_3().px_2().items_center()
            .child(div().flex_1())
            .child(secondary("Lyrics", p).w(px(72.)).flex_shrink_0())
            .child(div().w(px(48.)).flex_shrink_0())
    }
    fn settings_sections(&self, width: f32, p: Palette, cx: &mut Context<Self>) -> Div {
        use SettingsSection::*;
        let installed = self.lyrics_pack_available();
        let section = self.layout.settings_section.visible(installed);
        let section_label = SETTINGS_CATEGORIES.iter().chain(ADVANCED_CATEGORIES)
            .find(|(page, _, _, _)| *page == section).map_or("Settings", |(_, _, label, _)| *label);
        let strip = crate::settings_view::nav_is_strip(width);
        let mut sidebar = v_flex().w(px(if strip { 60. } else { 232. })).flex_shrink_0().gap_1().pr_3().h_full().id("settings-nav-scroll").overflow_y_scroll()
            .child(h_flex().id("hypermedia-settings-overview").role(Role::Button).aria_label("Settings overview").tab_index(0).tab_stop(true)
                .w_full().h(px(36.)).items_center().gap_2().px_2().rounded(crate::theme::RADIUS_SM).cursor_pointer()
                .when(section == Overview, |d| d.bg(p.selection))
                .child(Icon::new(L::Settings).size(px(16.)).text_color(p.text_secondary))
                .when(!strip, |d| d.child(div().text_sm().child("Overview")))
                .on_click(cx.listener(|this, _, _, cx| this.open_settings_section(Overview, cx))));
        for &(page, icon, name, _) in SETTINGS_CATEGORIES {
            if page.visible(installed) != page { continue; }
            let active = page == section || (page == Advanced && section.parent() == Advanced);
            sidebar = sidebar.child(h_flex().id(("hypermedia-settings-nav", page as usize)).role(Role::Button).aria_label(name).tab_index(0).tab_stop(true)
                .w_full().h(px(36.)).items_center().gap_2().px_2().rounded(crate::theme::RADIUS_SM)
                .cursor_pointer().text_sm()
                .when(active, |d| d.bg(p.selection))
                .when(!active, |d| d.hover(|s| s.bg(p.hover)))
                .child(Icon::new(icon).size(px(16.)).flex_shrink_0()
                    .text_color(if active { p.accent } else { p.text_secondary }))
                .when(!strip, |d| d.child(div().truncate().child(name)))
                .focus_visible(move |d| d.border_1().border_color(p.accent))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        this.open_settings_section(page, cx);
                        cx.stop_propagation();
                    }
                }))
                .on_click(cx.listener(move |this, _, _, cx| this.open_settings_section(page, cx))));
        }
        let links = |list: &[(SettingsSection, L, &'static str, &'static str)], cx: &mut Context<Self>| {
            v_flex().gap_2().children(list.iter().filter(|(page, _, _, _)| page.visible(installed) == *page).map(|&(page, icon, name, help)| {
                h_flex().id(("hypermedia-settings-category", page as usize)).role(Role::Button).aria_label(name).tab_index(0).tab_stop(true)
                    .w_full().rounded(crate::theme::RADIUS).border_1().border_color(p.border)
                    .bg(p.hover).hover(|d| d.bg(p.pressed)).cursor_pointer()
                    .child(crate::settings_view::card_body(&p, icon, name.into(), Some(help.into()),
                        Some(Icon::new(L::ChevronRight).size(px(16.)).text_color(p.text_secondary).into_any_element())).w_full())
                    .focus_visible(move |d| d.border_1().border_color(p.accent))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            this.open_settings_section(page, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_settings_section(page, cx)))
            }))
        };
        let panel = match section {
            Overview => links(SETTINGS_CATEGORIES, cx),
            Advanced => links(ADVANCED_CATEGORIES, cx),
            LyricsPack => self.lyrics_pack_settings(p, cx),
            Lyrics => self.lyrics_preferences(p, cx),
            Playback => self.playback_settings(p, cx),
            Music => v_flex().child(self.music_visual_settings(p, cx)),
            Library => self.media_folder_settings(p, cx),
            Controls => self.shortcut_card(if width >= 750. { width - 170. } else { width }, p, cx),
            Windows => self.windows_integration_settings(p, cx),
            Theme => self.theme_settings(p,cx),
            Conversion => self.conversion_settings(p, cx),
            Performance => self.preview_performance_settings(p, cx),
            Diagnostics => self.diagnostics_settings(p, cx),
            Comparison => self.comparison_settings(p, cx),
            About => v_flex().gap_2().p_3().rounded(crate::theme::RADIUS_SM).border_1().border_color(p.border)
                .bg(p.tile_bg).child("HyperMedia").child(secondary(
                    format!("Version {}", env!("CARGO_PKG_VERSION")), p)),
        };
        let back_label = if section.parent() == Advanced { "Back to Advanced" } else { "Back to Settings" };
        let detail = v_flex().flex_1().min_w_0().min_h_0().h_full().gap_3().id("settings-detail-scroll").overflow_y_scroll()
            .when(section != Overview, |d| d.child(
                h_flex().items_center().gap_3()
                    .child(Button::new("hypermedia-settings-back").small().ghost().label(back_label)
                        .on_click(cx.listener(|this, _, _, cx| { this.settings_up(cx); })))
                    .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(section_label))))
            .child(panel);
        h_flex().items_start().w_full().h_full().min_h_0().gap_4().child(sidebar).child(detail)
    }

    fn media_folder_settings(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut section = v_flex().gap_2().child(subheading("Media folders")).child(self.catalog_tools(Page::Settings, p, cx));
        if self.index.unreadable > 0 {
            section = section.child(secondary(format!("{} folders or entries could not be read.", self.index.unreadable), p));
        }
        for (page, name) in [(Page::Music, "Music"), (Page::Images, "Images"), (Page::Videos, "Videos")] {
            let extra = self.library.folders.get(page);
            let mut group = v_flex().gap_2().p_3().rounded(px(5.)).border_1().border_color(p.border).bg(p.tile_bg)
                .child(h_flex().justify_between().items_center().child(subheading(name)).child(
                    press_button(("settings-add-media-folder", page as usize), self, cx).label("Add folder").disabled(!self.library_loaded)
                        .on_click(cx.listener(move |this, _, _, cx| this.pick_library_folders(page, cx)))
                ));
            for path in self.index.roots.get(page) {
                let mut row = h_flex().gap_2().items_center().child(div().min_w_0().flex_1().truncate().child(secondary(path.to_string_lossy().into_owned(), p)));
                if let Some(i) = extra.iter().position(|p| p == path) {
                    row = row.child(press_button(("remove-media-folder", i), self, cx).label("Remove from library")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.library.folders.remove(page, i);
                            this.save_library();
                            this.refresh_index(cx);
                        })));
                }
                group = group.child(row);
            }
            section = section.child(group.id(("media-folder-group", page as usize)));
        }
        section
    }

    pub(super) fn content_key(&self) -> super::motion::ContentKey {
        let (tab, detail) = match self.page {
            Page::Music => (self.layout.music as u8,
                self.layout.music_group.is_some() || !self.layout.music_folders.stack.is_empty() && self.layout.music == MusicTab::Folders),
            Page::Videos => (u8::from(self.layout.video_all), self.layout.video_folder.is_some()),
            Page::Images => (u8::from(self.photo_view.folders_tab), self.photo.is_some() || self.photo_view.browsed_dir.is_some()),
            Page::Playlists => (0, self.layout.playlist.is_some()),
            _ => (0, false),
        };
        super::motion::ContentKey { page: self.page, tab, detail }
    }

    pub(super) fn library_page(&mut self, inset: f32, width: f32, motion: &super::motion::Frame, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        if self.page == Page::Queue {
            return self.queue(false, (width - 2. * inset).max(280.), inset, p, cx);
        }
        let title = NAV.iter().find(|(page, _, _)| *page == self.page).map_or("Search", |(_, name, _)| *name);
        let mut top = h_flex().w_full().gap(px(16.)).flex_wrap().items_center().child(heading(title));
        let mut content = v_flex().gap(px(18.)).min_h_0().flex_1();
        match self.page {
            Page::Home => {
                let paths = self.library.home_rows.clone();
                top = top.child(div().flex_1());
                if !self.library.hidden_home.is_empty() {
                    let button=press_button("home-hidden",self,cx).small().ghost()
                        .label(format!("Hidden items ({})",self.library.hidden_home.len())).tooltip("Manage items hidden from Home");
                    top=top.child(self.popup("home-hidden-anchor",button,Menu::HiddenHome,false,cx));
                }
                top=top.child(self.file_split("open-home",false,cx));
                content = if paths.is_empty() {
                    content.child(empty(L::CirclePlay, "No recent media", "Open a file or choose one from your library.", p))
                } else {
                    content.child(h_flex().gap_3().items_center().child(subheading("Recent")).child(div().flex_1())
                        .child(self.select_button(self.page, "select-recent", true, cx)))
                        .when(self.layout.selection == Some(self.page), |d| d.child(self.selection_toolbar(p, cx)))
                        .child(self.cards(paths, false, p, cx))
                };
            }
            Page::Search => {
                top = top.child(div().flex_1()).child(self.catalog_tools(Page::Search, p, cx));
                let groups = self.search_collections(p, cx);
                let has_groups = groups.is_some();
                content = content.children(groups);
                if !self.layout.search_results.is_empty() {
                    content = content.child(self.catalog_grid(CatalogGrid::Search, width, p, cx));
                } else if !has_groups {
                    content = content.child(empty(L::Search, "No matching media", "Search for files, song titles, albums, artists, or playlists.", p));
                }
            }
            Page::Music => {
                for (tab_id, text) in [(MusicTab::Songs, "Songs"), (MusicTab::Albums, "Albums"), (MusicTab::Artists, "Artists"), (MusicTab::Folders, "Folders")] {
                    top = top.child(tab(text, text, self.layout.music == tab_id, motion.indicator_progress, p).on_click(cx.listener(move |this, _, _, cx| {
                        this.select_music_tab(tab_id, cx);
                    })));
                }
                top = top.child(div().flex_1()).child(self.catalog_tools(Page::Music, p, cx));
                content = content.child(if self.layout.music == MusicTab::Folders {
                    self.music_folder_page(width, p, cx)
                } else { self.music(width, p, cx) });
            }
            Page::Videos => {
                for (all, label) in [(false, "Video folders"), (true, "All videos")] {
                    top = top.child(tab(label, label, self.layout.video_all == all, motion.indicator_progress, p).on_click(cx.listener(move |this, _, _, cx| {
                        this.select_video_tab(all, cx);
                    })));
                }
                top = top.child(div().flex_1()).child(self.catalog_tools(Page::Videos, p, cx));
                content = content.child(self.videos(width, p, cx));
            }
            Page::Network => {
                content = content.child(self.network_page(p, cx));
            }
            Page::Playlists => {
                if !self.library.playlists.is_empty() {
                    top = top.child(div().flex_1()).child(self.playlist_split("create-playlist", false, cx));
                }
                content = content.child(self.playlists(p, cx));
            }
            Page::Images => {
                if self.photo.is_none() {
                    for (folders, label) in [(false, "All images"), (true, "Folders")] {
                        top = top.child(tab(label, label, self.photo_view.folders_tab == folders, motion.indicator_progress, p)
                            .on_click(cx.listener(move |this, _, _, cx| this.show_picture_folders(folders, cx))));
                    }
                }
                top = top.child(div().flex_1()).child(self.catalog_tools(Page::Images, p, cx)).child(self.file_split("open-images", false, cx));
                if self.photo_view.folders_tab {
                    content = if let Some(dir) = &self.photo_view.browsed_dir {
                        let header = h_flex().gap_2().items_center()
                            .child(press_button("pictures-folders-back", self, cx).label("Back to folders")
                                .on_click(cx.listener(|this, _, _, cx| this.show_picture_folders(true, cx))))
                            .child(div().min_w_0().truncate().child(secondary(dir.to_string_lossy().into_owned(), p)));
                        let grid = if self.photo_view.browsed_scan.is_some() {
                            empty(L::Folder, "Reading folder", "Looking for images in this folder.", p).into_any_element()
                        } else if self.photo_view.browsed_files.is_empty() {
                            empty(L::Folder, "No images in this folder", "It may be empty or unavailable. Subfolders are not searched here.", p).into_any_element()
                        } else {
                            self.catalog_grid(CatalogGrid::Pictures, width, p, cx)
                        };
                        content.child(header).child(grid)
                    } else {
                        content.child(self.picture_folders(p, cx))
                    };
                } else {
                    content = if self.index.pictures.is_empty() {
                        content.child(empty(L::Image, "No images", "Images from Pictures and your added folders appear here.", p))
                    } else {
                        content.child(self.catalog_grid(CatalogGrid::Pictures, width, p, cx))
                    };
                }
            }
            Page::Settings => {
                top = top.child(div().flex_1()).child(icon_button("close-settings-page", L::X, "Close Settings", self, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.close_settings(window, cx))));
                content = content.child(self.settings_sections(width, p, cx));
            }
            Page::Queue => unreachable!(),
        }
        v_flex()
            .min_h_0()
            .size_full()
            .px(px(inset))
            .pt(px(18.))
            .pb_2()
            .gap(px(20.))
            .child(top)
            .child(content.id(SharedString::from(format!("media-page-{title}")))
                .when(matches!(self.page, Page::Home | Page::Network)
                    || (self.page == Page::Playlists && self.layout.playlist.is_none()), |body| body.overflow_y_scroll())
                .when(matches!(self.page, Page::Music | Page::Images | Page::Videos | Page::Search), |body| body.overflow_hidden()))
            .into_any_element()
    }

    fn music(&self, width: f32, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let tags = self.music_tags.as_ref();
        if self.layout.music != MusicTab::Songs && self.layout.music_group.is_none() {
            if self.index.music.is_empty() {
                return empty(L::Music, "No songs", "Add a folder containing tagged music to see its groups.", p).into_any_element();
            }
            let Some(tags) = tags else {
                return empty(L::Music, "Reading music tags", "Songs can be played while albums and artists are being grouped.", p).into_any_element();
            };
            let groups = if self.layout.music == MusicTab::Albums { &tags.albums } else { &tags.artists };
            if groups.is_empty() {
                return empty(L::Music, "No tagged music groups", "Tracks with album or artist tags appear here.", p).into_any_element();
            }
            return self.catalog_grid(CatalogGrid::MusicGroups, width, p, cx);
        }
        let files = &self.layout.music_rows;
        let controls = h_flex()
            .gap_2()
            .flex_wrap()
            .items_center()
            .when_some(self.layout.music_group.as_ref().and_then(|key| self.music_groups()?.get(key)).map(|g| g.label()), |row, group| {
                row.child(press_button("music-group-back", self, cx).label(group).icon(Icon::new(L::ArrowLeft))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let before = this.navigation_location(); this.layout.music_group = None; this.record_location_change(before);
                        this.reset_catalog_page();
                        cx.notify();
                    })))
            })
            .when(self.layout.music_group.is_some(), |row| row.child(
                press_button("play-music-group", self, cx).label("Play all")
                    .disabled(files.is_empty()).on_click(cx.listener(|this, _, _, cx| {
                        this.shuffle = false;
                        this.play_music_library_at(0, cx);
                    }))))
            .child(press_button("shuffle-play", self, cx).accessibility_label("Shuffle and play")
                .child(icons::labelled(L::Shuffle, "Shuffle and play")).disabled(files.is_empty()).on_click({
                cx.listener(|this, _, _, cx| {
                    this.shuffle = true;
                    let mut files = this.layout.music_rows.clone();
                    let random = std::collections::hash_map::RandomState::new();
                    use std::hash::BuildHasher as _;
                    files.sort_by_cached_key(|path| random.hash_one(path));
                    this.open_paths(files, cx);
                })
            }))
            .child(div().flex_1())
            .child(self.select_button(Page::Music, "select-music", !files.is_empty(), cx))
            .map(|d| {
                d.child(self.popup(
                    "sort-songs-anchor",
                    press_button("sort-songs", self, cx).label(format!("Sort by: {}", self.music_sort().label())).child(icons::symbol(L::ChevronDown, px(12.))),
                    Menu::Sort { albums: self.layout.music == MusicTab::Albums },
                    false,
                    cx,
                ))
                .child(
                    self.popup(
                        "genre-filter-anchor",
                        press_button("genre-filter", self, cx)
                            .label(format!("Genre: {}", self.genre_filter_label()))
                            .child(icons::symbol(L::ChevronDown, px(12.))),
                        Menu::Genre,
                        false,
                        cx,
                    ),
                )
            });
        let body = if files.is_empty() {
            empty(L::Music, "No songs", "Songs from Music and your added folders appear here.", p).into_any_element()
        } else {
            v_flex().flex_1().min_h_0().gap_1()
                .child(secondary(format!("{} songs", files.len()), p))
                .when(self.lyrics_pack_available(), |d| d.child(self.lyrics_status_header(p)))
                .child(uniform_list("catalog-songs", files.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                        range.filter_map(|i| {
                            let path = this.layout.music_rows.get(i)?.clone();
                            Some(v_flex().w(px(width)).h(px(47.)).child(this.media_row(("song", i), path.clone(), Target::Recent(path), i, width < 520., p, cx)).into_any_element())
                        }).collect::<Vec<_>>()
                    })
                ).when(self.lyrics_pack_available(), |list| list.with_decoration(LyricsRows { app: cx.entity().downgrade(), folders: false }))
                    .track_scroll(&self.layout.catalog_scroll).w_full().flex_1().min_h_0())
                .into_any_element()
        };
        v_flex().flex_1().min_h_0().gap(px(16.)).child(controls)
            .when(self.layout.selection == Some(Page::Music), |view| view.child(self.selection_toolbar(p, cx)))
            .child(body).into_any_element()
    }

    pub(super) fn rebuild_music_rows_preserving_scroll(&mut self) {
        // Preserve the song under the top of the viewport when tag-based sorting settles.
        let anchor = if self.page == Page::Music && (self.layout.music == MusicTab::Songs || self.layout.music_group.is_some()) {
            let scroll = self.layout.catalog_scroll.0.borrow();
            scroll.last_item_size.and_then(|size| {
                let height = f32::from(size.item.height);
                let offset = -f32::from(scroll.base_handle.offset().y);
                if height <= 0. || offset < height { return None; }
                let row = (offset / height).floor() as usize;
                Some((row, self.layout.music_rows.get(row)?.clone()))
            })
        } else { None };
        self.rebuild_music_rows();
        if let Some((old, path)) = anchor
            && let Some(new) = self.layout.music_rows.iter().position(|p| p == &path)
            && new != old
        {
            self.layout.catalog_scroll.scroll_to_item_strict(new, ScrollStrategy::Top);
        }
    }

    pub(super) fn music_sort(&self) -> SongSort {
        if self.layout.music == MusicTab::Albums {
            self.layout.album_sort.unwrap_or(SongSort::Track)
        } else {
            self.layout.sort
        }
    }

    pub(super) fn set_music_sort(&mut self, sort: SongSort) {
        if self.layout.music == MusicTab::Albums { self.layout.album_sort = Some(sort); }
        else { self.layout.sort = sort; }
        self.reset_catalog_page();
    }

    fn genre_filter_label(&self) -> &str {
        match self.layout.genre_filter.as_deref() {
            Some("") => "Unknown",
            Some(key) => self.music_tags.as_ref().and_then(|tags| tags.genres.get(key)).map_or(key, String::as_str),
            None => "All",
        }
    }

    pub(super) fn play_music_library_path(&mut self, path: &Path, cx: &mut Context<Self>) -> bool {
        if self.page != Page::Music { return false; }
        let Some(i) = self.layout.music_rows.iter().position(|candidate| candidate == path) else { return false; };
        self.play_music_library_at(i, cx);
        true
    }

    fn play_music_library_at(&mut self, start: usize, cx: &mut Context<Self>) {
        self.open_paths_at(self.layout.music_rows.clone(), start, None, None, cx);
    }

    /// Cheap derived view only; index, tags, and playback queue remain intact.
    pub(super) fn lazy_music_rows_eligible(&self) -> bool {
        lazy_music_rows_enabled() && self.index.music.len() <= 4096
    }

    pub(super) fn release_inactive_music_rows(&mut self) -> bool {
        if !self.lazy_music_rows_eligible() || self.page == Page::Music || self.layout.selection == Some(Page::Music) {
            return false;
        }
        self.layout.music_rows = Vec::new();
        rf_core::diagnostics::gauge("ui.music_rows_count", 0);
        rf_core::diagnostics::gauge("ui.music_rows_bytes", 0);
        true
    }

    pub(super) fn rebuild_music_rows(&mut self) {
        if self.release_inactive_music_rows() { return; }
        let _span = rf_core::diagnostics::Span::new("ui.music_rows_sort");
        rf_core::diagnostics::count("ui.music_rows_rebuild", 1);
        if self.layout.music == MusicTab::Folders {
            self.replace_music_rows(self.layout.music_folders.files.clone());
            return;
        }
        let tags = self.music_tags.as_ref();
        let files = self.music_group_paths();
        let sort = self.music_sort();
        let mut files: Vec<_> = files.iter().filter(|path| {
            let track = tags.and_then(|tags| tags.tracks.get(*path));
            match self.layout.genre_filter.as_deref() {
                None => true,
                Some("") => track.is_none_or(|t| t.genres().next().is_none()),
                Some(genre) => track.is_some_and(|t| t.genres().any(|v| v.to_lowercase() == genre)),
            }
        }).collect();
        if sort != SongSort::Title || tags.is_some() {
            files.sort_by_cached_key(|path| {
                let t = tags.and_then(|v| v.tracks.get(*path));
                let title = self.track_title(path).to_lowercase();
                let mut disc_track = (0, 0);
                let order = match sort {
                    SongSort::Title => String::new(),
                    SongSort::Track => {
                        disc_track = t.map_or((1, u16::MAX), super::catalog::TrackTags::disc_track);
                        String::new()
                    }
                    SongSort::Album => {
                        disc_track = t.map_or((1, u16::MAX), super::catalog::TrackTags::disc_track);
                        t.map_or_else(String::new, |t| format!("{}\0{}", t.album.to_lowercase(), t.album_owner().to_lowercase()))
                    },
                    SongSort::Artist => t.map_or("", |t| t.artist.as_str()).to_lowercase(),
                    SongSort::Year => t.map_or("", |t| t.year.as_str()).to_string(),
                    SongSort::Recent => format!("{:04}", self.library.recent.iter().position(|recent| recent == *path).unwrap_or(super::RECENT_LIMIT)),
                };
                (order, disc_track, title)
            });
        }
        let files = files.into_iter().cloned().collect();
        self.replace_music_rows(files);
    }

    fn replace_music_rows(&mut self, rows: Vec<PathBuf>) {
        if self.layout.selection == Some(Page::Music) && self.layout.music_rows != rows {
            // Indexing or metadata can change row numbers; retain track identity.
            let previous: std::collections::HashSet<_> = self.layout.selected.iter()
                .filter_map(|&i| self.layout.music_rows.get(i)).collect();
            self.layout.selected = rows.iter().enumerate()
                .filter(|(_, path)| previous.contains(path)).map(|(i, _)| i).collect();
        }
        self.layout.music_rows = rows;
        if rf_core::diagnostics::enabled() {
            let bytes=self.layout.music_rows.capacity()*std::mem::size_of::<PathBuf>()
                +self.layout.music_rows.iter().map(|path|path.capacity()).sum::<usize>();
            rf_core::diagnostics::gauge("ui.music_rows_count",self.layout.music_rows.len() as u64);
            rf_core::diagnostics::gauge("ui.music_rows_bytes",bytes as u64);
        }
    }

    fn music_group_paths(&self) -> &[PathBuf] {
        if let Some(group) = &self.layout.music_group {
            return self.music_groups().and_then(|groups| groups.get(group)).map(|g| g.paths.as_slice()).unwrap_or(&[]);
        }
        &self.index.music
    }

    pub(super) fn track_title(&self, path: &Path) -> String {
        self.music_tags.as_ref().and_then(|v| v.tracks.get(path)).filter(|t| !t.title.is_empty())
            .map_or_else(|| file_name(path), |t| t.title.clone())
    }

    fn videos(&self, width: f32, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        if self.index.videos.is_empty() {
            return empty(L::Clapperboard, "No videos", "Videos from Videos and your added folders appear here.", p).into_any_element();
        }
        if self.layout.video_all {
            return self.catalog_grid(CatalogGrid::VideoFiles, width, p, cx);
        }
        if let Some(folder) = &self.layout.video_folder {
            return v_flex().flex_1().min_h_0().gap_3()
                .child(press_button("video-folders-back", self, cx).ghost()
                    .label(format!("Video folders / {}", file_name(folder))).icon(Icon::new(L::ArrowLeft))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let before = this.navigation_location(); this.layout.video_folder = None; this.record_location_change(before);
                        this.reset_catalog_page();
                        cx.notify();
                    })))
                .child(self.catalog_grid(CatalogGrid::VideoFiles, width, p, cx))
                .into_any_element();
        }
        self.catalog_grid(CatalogGrid::VideoFolders, width, p, cx)
    }

    fn playlist_selection_toolbar(&self, index: usize, rows: usize, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let count = self.layout.selected.iter().filter(|&&row| row < rows).count();
        let copy = press_button("playlist-add-selected", self, cx).small()
            .accessibility_label("Add selected to playlist")
            .child(icons::labelled(L::ListPlus, "Add to playlist")).disabled(count == 0);
        h_flex().gap_2().items_center().flex_wrap()
            .child(secondary(format!("{count} selected"), p))
            .child(press_button("playlist-select-all", self, cx).small().ghost()
                .label(if count == rows { "Deselect all" } else { "Select all" })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.layout.playlist != Some(index) || this.layout.selection != Some(Page::Playlists) { return; }
                    let Some(playlist) = this.library.playlists.get(index) else { return; };
                    if this.layout.selected.len() == playlist.tracks.len() { this.layout.selected.clear(); }
                    else { this.layout.selected = (0..playlist.tracks.len()).collect(); }
                    cx.notify();
                })))
            .child(self.popup("playlist-selected-target", copy, Menu::SelectedPlaylistTracks(index), false, cx))
            .child(press_button("playlist-remove-selected", self, cx).small()
                .accessibility_label("Remove selected from playlist").tooltip("Remove from this playlist only; keep files on disk")
                .child(icons::labelled(L::Trash, "Remove")).disabled(count == 0)
                .on_click(cx.listener(move |this, _, _, cx| this.remove_selected_playlist_tracks(index, cx))))
            .child(press_button("playlist-cancel-selection", self, cx).small().ghost().label("Done")
                .on_click(cx.listener(|this, _, _, cx| { this.layout.toggle_selection(Page::Playlists); cx.notify(); })))
            .into_any_element()
    }

    fn playlists(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        if self.library.playlists.is_empty() {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .child(empty(L::ListMusic, "No playlists yet", "Create a playlist, import one, or save the play queue.", p).flex_none())
                .child(self.playlist_split("empty-create-playlist", false, cx))
                .into_any_element();
        }
        if let Some(index) = self.layout.playlist
            && let Some(playlist) = self.library.playlists.get(index)
        {
            let count = playlist.tracks.len();
            let edit = self.layout.playlist_rename.as_ref().filter(|edit| edit.index == index);
            let deleting = self.layout.playlist_delete == Some(index);
            let selecting = !deleting && edit.is_none() && self.layout.selection == Some(Page::Playlists);
            let detail = v_flex()
                .size_full()
                .min_h_0()
                .gap_3()
                .child(h_flex().gap_2().items_center()
                    .child(icon_button("playlist-back", L::ArrowLeft, "Back to playlists", self, cx).on_click(cx.listener(|this, _, w, cx| {
                        this.layout.playlist = None;
                        this.layout.playlist_delete = None;
                        this.layout.selection = None;
                        this.layout.selected.clear();
                        this.cancel_playlist_rename(w, cx);
                    })))
                    .when_else(edit.is_some(), |row| {
                        let input = edit.expect("active rename").input.clone();
                        let blank = input.read(cx).value().trim().is_empty();
                        row.child(div().flex_1().max_w(px(360.)).child(Input::new(&input).w_full()))
                            .child(press_button("save-playlist-name", self, cx).label("Save").disabled(blank)
                                .on_click(cx.listener(|this, _, w, cx| this.finish_playlist_rename(w, cx))))
                            .child(press_button("cancel-playlist-rename", self, cx).ghost().label("Cancel")
                                .on_click(cx.listener(|this, _, w, cx| this.cancel_playlist_rename(w, cx))))
                    }, |row| row.child(subheading(playlist.name.clone())).child(secondary(format!("{count} items"), p))));
            let detail = if deleting {
                detail.child(h_flex().gap_2().items_center().flex_wrap()
                    .child(secondary("Delete this playlist? The media files will stay on disk.", p))
                    .child(press_button("confirm-playlist-delete", self, cx).label("Delete playlist")
                        .on_click(cx.listener(move |this, _, _, cx| this.confirm_playlist_delete(index, cx))))
                    .child(press_button("cancel-playlist-delete", self, cx).ghost().label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| { this.layout.playlist_delete = None; cx.notify(); }))))
            } else if selecting {
                detail.child(self.playlist_selection_toolbar(index, count, p, cx))
            } else {
                detail.child(h_flex().gap_2().flex_wrap()
                    .child(press_button("play-playlist", self, cx).accessibility_label(if playlist.saved_position().is_some() { "Continue" } else { "Play" })
                        .child(icons::labelled(L::Play, if playlist.saved_position().is_some() { "Continue" } else { "Play" })).disabled(count == 0)
                        .on_click(cx.listener(move |this, _, _, cx| this.play_playlist_start(index, false, cx))))
                    .children(playlist.saved_position().is_some().then(|| press_button("restart-playlist", self, cx).ghost().label("Start over")
                        .on_click(cx.listener(move |this, _, _, cx| this.play_playlist_start(index, true, cx)))))
                    .child(press_button("save-playlist-progress", self, cx).label(if playlist.save_progress { "Save progress: On" } else { "Save progress: Off" })
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_playlist_progress(index, cx))))
                    .child(press_button("add-playlist-files", self, cx).child(icons::labelled(L::FolderOpen, "Add files"))
                        .on_click(cx.listener(move |this, _, _, cx| this.add_playlist_files(index, cx))))
                    .child(press_button("rename-playlist", self, cx).child(icons::labelled(L::Pencil, "Rename")).disabled(edit.is_some())
                        .on_click(cx.listener(move |this, _, w, cx| this.rename_playlist(index, w, cx))))
                    .child(press_button("export-playlist", self, cx).child(icons::labelled(L::Download, "Export"))
                        .on_click(cx.listener(move |this, _, _, cx| this.export_playlist(index, cx))))
                    .child(press_button("duplicate-playlist", self, cx).accessibility_label("Duplicate playlist")
                        .child(icons::labelled(L::Copy, "Duplicate"))
                        .on_click(cx.listener(move |this, _, _, cx| this.duplicate_playlist(index, cx))))
                    .child(press_button("select-playlist-tracks", self, cx).accessibility_label("Select playlist tracks")
                        .child(icons::labelled(L::ListChecks, "Select")).disabled(count == 0 || edit.is_some())
                        .on_click(cx.listener(|this, _, _, cx| { this.layout.toggle_selection(Page::Playlists); cx.notify(); })))
                    .child(press_button("delete-playlist", self, cx).child(icons::labelled(L::Trash, "Delete"))
                        .on_click(cx.listener(move |this, _, _, cx| this.request_playlist_delete(index, cx)))))
            };
            let detail = detail.children(playlist.saved_position().and_then(|(row, millis)| playlist.tracks.get(row).map(|path| {
                secondary(format!("Saved: {} · {}", file_name(path), clock(millis as f64 / 1000.)), p)
            })));
            if count == 0 {
                return detail.child(empty(L::ListMusic, "This playlist is empty", "Add audio or video files to get started.", p)).into_any_element();
            }
            return detail.child(uniform_list(("playlist-tracks", index), count, cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range.filter_map(|row| {
                    let path = this.library.playlists.get(index)?.tracks.get(row)?.clone();
                    Some(this.media_row(("playlist-row", row), path, Target::PlaylistTrack(index, row), row, false, p, cx))
                }).collect::<Vec<_>>()
            })).w_full().flex_1().min_h_0()).into_any_element();
        }
        v_flex()
            .gap_3()
            .child(div().flex().flex_wrap().gap(px(12.)).children(self.library.playlists.iter().enumerate().map(|(i, playlist)| {
                self.tile(
                    ("playlist-item", i),
                    playlist.name.clone(),
                    format!("{} items", playlist.tracks.len()),
                    Target::Playlist(i),
                    false,
                    p,
                    cx,
                    move |this, _, cx| {
                        this.layout.playlist = Some(i);
                        cx.notify();
                    },
                )
            })))
            .into_any_element()
    }

    fn media_row(
        &self,
        id: (&'static str, usize),
        path: PathBuf,
        target: Target,
        index: usize,
        slim: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_queue = matches!(target, Target::Queue(_));
        let playlist_row = if let Target::PlaylistTrack(list, row) = target { Some((list, row)) } else { None };
        let scope = if is_queue { Page::Queue } else { self.page };
        let current = if is_queue { index == self.cursor } else { self.current.as_ref() == Some(&path) };
        let selected = self.layout.selection == Some(scope) && self.layout.selected.contains(&index);
        let duration = self.displayed_duration(&path, cx);
        let music_row = !is_queue && self.page == Page::Music;
        let name = if file_kind(&path) == FileKind::Music { self.track_title(&path) } else { file_name(&path) };
        let tags = self.music_tags.as_ref().and_then(|all| all.tracks.get(&path));
        let tag_text = |text: Option<&String>| text.filter(|s| !s.is_empty()).map_or("-", String::as_str).to_string();
        let artist = tag_text(tags.map(|t| &t.artist));
        let album = tag_text(tags.map(|t| &t.album));
        let year = tag_text(tags.map(|t| &t.year));
        let app = cx.entity();
        let reorderable = (is_queue || playlist_row.is_some()) && self.layout.selection != Some(scope);
        let list = playlist_row.map(|(id, _)| id);
        let drag = super::playlists::RowDrag { list, row: index, path: path.clone(), title: name.clone() };
        h_flex()
            .id(id)
            .w_full()
            .min_w_0()
            .h(px(44.))
            .px_2()
            .gap_3()
            .items_center()
            .rounded(px(5.))
            .cursor_pointer()
            .role(Role::Button)
            .aria_label(name.clone())
            .when(index % 2 == 0, |d| d.bg(p.tile_bg))
            .when(current || selected, |d| d.bg(p.selection))
            .hover(move |d| d.bg(p.hover))
            .active(move |d| d.bg(p.pressed))
            .when(self.layout.selection == Some(scope), |d| {
                d.child(
                    div()
                        .size(px(18.))
                        .rounded(px(3.))
                        .border_1()
                        .border_color(p.border)
                        .when(selected, |d| d.bg(p.accent).child(Icon::new(L::Check).size(px(15.)).text_color(p.accent_text))),
                )
            })
            .child(div().w(px(26.)).flex_shrink_0().text_color(if current { p.accent } else { p.text_secondary })
                .child(icons::symbol(if current { L::Play } else { media_icon(&path) }, px(16.))))
            .child(div().flex_1().min_w_0().truncate().text_sm().child(name))
            .when(!slim && music_row, |d| {
                d.child(secondary(artist, p).truncate().w(relative(0.19)))
                    .child(secondary(album, p).truncate().w(relative(0.19)))
                    .child(secondary(year, p).truncate().w(relative(0.14)))
            })
            .when(music_row && self.lyrics_pack_available(), |d| {
                let status = self.layout.lyrics_column.as_ref().and_then(|c| c.status(&path));
                d.child(secondary(super::lyrics_column::label(status), p).w(px(72.)).truncate().flex_shrink_0())
            })
            .child(secondary(duration, p).w(px(48.)).text_right().flex_shrink_0())
            .when(reorderable, |row| {
                row.on_drag(drag, |drag: &super::playlists::RowDrag, _, _, cx| cx.new(|_| drag.clone()))
                    .drag_over::<super::playlists::RowDrag>(move |row, drag, _, _| {
                        if drag.list != list || drag.row == index { row }
                        else if drag.row < index { row.border_b_2().border_color(p.accent) }
                        else { row.border_t_2().border_color(p.accent) }
                    })
                    .on_drop(cx.listener(move |this, drag: &super::playlists::RowDrag, _, cx| {
                        if drag.list != list || drag.row == index { return; }
                        if let Some(list) = list {
                            let source = this.library.playlists.get(list).and_then(|playlist| playlist.tracks.get(drag.row));
                            if source == Some(&drag.path) { this.reorder_playlist_track(list, drag.row, index, cx); }
                        } else {
                            let source = this.order.get(drag.row).and_then(|&i| this.paths.get(i));
                            if source == Some(&drag.path) { this.reorder_queue(drag.row, index, cx); }
                        }
                    }))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.layout.selection == Some(scope) {
                    this.layout.toggle_item(index);
                    cx.notify();
                } else if is_queue {
                    this.play_queue_row(index, cx);
                } else if let Some((list, row)) = playlist_row {
                    this.play_playlist(list, row, cx);
                } else if !music_row || !this.play_music_library_path(&path, cx) {
                    this.open_paths(vec![path.clone()], cx);
                }
            }))
            .on_mouse_up(MouseButton::Right, move |ev: &MouseUpEvent, window, cx| {
                Menu::Item { target: target.clone(), index, scope }.open(ev.position, None, window, cx, &app);
            })
            .into_any_element()
    }

    pub(super) fn queue(&self, flyout: bool, width: f32, inset: f32, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let count = self.order.len();
        let selection = self.layout.selection == Some(Page::Queue);
        let num_selected = self.layout.selected.len();
        let info = self.queue_caption();
        let playlist_button = |selected: bool, cx: &mut Context<Self>| {
            let button = press_button(if selected { "queue-add-selected-to-playlist" } else { "queue-add-to-playlist" }, self, cx).small().ghost()
                .accessibility_label("Add to playlist").tooltip("Add to playlist")
                .disabled(!self.library_loaded || if selected { num_selected == 0 } else { count == 0 })
                .child(h_flex().items_center().gap_1().child(icons::symbol(L::ListPlus, px(16.))).child(icons::symbol(L::ChevronDown, px(12.))));
            let source = if selected { QueueSource::Selected } else { QueueSource::All };
            self.popup("queue-add-to-playlist-anchor", button, Menu::QueuePlaylists(source), false, cx)
        };
        v_flex()
            .id(if flyout { "queue-panel" } else { "queue-page" })
            .size_full()
            .min_h_0()
            .gap(px(10.))
            .px(px(inset))
            .pt(px(if flyout { 10. } else { 16. }))
            .pb_2()
            .when(!flyout, |d| d.child(heading("Play queue")))
            .child(if selection {
                h_flex().items_center().gap_1().flex_wrap()
                    .child(press_button("queue-select-all", self, cx).small().ghost()
                        .accessibility_label(if num_selected == count { "Deselect all" } else { "Select all" })
                        .child(icons::symbol(if num_selected == count { L::SquareCheck } else { L::Square }, px(16.)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.layout.selected.len() == this.order.len() { this.layout.selected.clear(); }
                            else { this.layout.selected = (0..this.order.len()).collect(); }
                            cx.notify();
                        })))
                    .child(secondary(format!("{num_selected} selected"), p).whitespace_nowrap())
                    .child(div().flex_1())
                    .child(playlist_button(true, cx))
                    .child(icon_button("queue-play-selected-next", L::SkipForward, "Play selected next", self, cx)
                        .disabled(!self.layout.selected.iter().any(|&row| row < count && row != self.cursor))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.play_queue_positions_next(this.layout.selected.clone(), cx);
                        })))
                    .child(icon_button("queue-remove-selected", L::Trash, "Remove selected", self, cx)
                        .disabled(num_selected == 0).on_click(cx.listener(|this, _, w, cx| {
                            this.remove_queue_positions(this.layout.selected.clone(), w, cx);
                        })))
                    .child(icon_button("queue-cancel-selection", L::X, "Cancel selection", self, cx)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.clear_queue_selection();
                            cx.notify();
                        })))
                    .into_any_element()
            } else {
                h_flex().gap_1().items_center().flex_wrap()
                    .child(press_button("queue-add-files", self, cx).small().ghost().accessibility_label("Add files")
                        .tooltip("Add files to the queue")
                        .child(icons::labelled(L::FolderOpen, "Add files"))
                        .on_click(cx.listener(|this, _, w, cx| this.pick_files(true, w, cx))))
                    .child(icon_button("clear-queue", L::Trash, "Clear queue and stop playback", self, cx)
                        .disabled(count == 0)
                        .on_click(cx.listener(|this, _, w, cx| this.clear_queue(w, cx))))
                    .child(playlist_button(false, cx))
                    .when(self.current.is_none() && count > 0, |row| row.child(
                        press_button("queue-resume", self, cx).small().ghost()
                            .accessibility_label("Resume queue").tooltip("Resume the recovered queue")
                            .child(icons::labelled(L::Play, "Resume queue"))
                            .on_click(cx.listener(|this, _, _, cx| this.resume_recovered_queue(cx)))))
                    .child(icon_button("queue-jump-current", L::Music, "Jump to now playing", self, cx)
                        .disabled(self.current.is_none() || self.cursor >= count)
                        .on_click(cx.listener(|this, _, _, cx| this.show_current_queue_row(cx))))
                    .child(icon_button("queue-selection", L::ListChecks, "Select multiple", self, cx)
                        .disabled(count == 0)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.layout.toggle_selection(Page::Queue);
                            cx.notify();
                        })))
                    .child(div().id("queue-total").role(Role::Label).aria_label(info.clone())
                        .text_xs().text_color(p.text_secondary).ml_1().whitespace_nowrap().child(info))
                    .into_any_element()
            })
            .when_else(count == 0,
                |d| d.child(empty(L::ListMusic, "Your play queue is empty", "Add files to start a queue.", p)),
                |d| d.child(uniform_list(if flyout { "queue-flyout-rows" } else { "queue-page-rows" }, count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range.filter_map(|position| {
                            let path = this.paths.get(*this.order.get(position)?)?.clone();
                            Some(v_flex().w(px(width)).h(px(48.)).child(
                                this.media_row(("queue-entry", position), path, Target::Queue(position), position, flyout, p, cx)
                            ).into_any_element())
                        }).collect::<Vec<_>>()
                    })
                ).track_scroll(&self.queue_scroll).w_full().flex_1().min_h_0()))
            .into_any_element()
    }
}

