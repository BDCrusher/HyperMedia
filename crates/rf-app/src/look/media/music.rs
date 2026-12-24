//! Expanded audio visuals and the native play-queue model.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, v_flex};
use gpui_kit::*;
use gpui_kit::prelude::FluentBuilder as _;
use serde::{Deserialize, Serialize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::look::viewers::video::clock;
use crate::theme::Palette;
use super::{FileKind, MediaApp, Page, file_kind};
use super::motion::Frame;
use super::view::pressable;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(super) enum Visual {
    #[default]
    Default,
    Tunnel,
}

#[derive(Default)]
pub(super) struct Durations {
    pub(super) values: HashMap<PathBuf, Option<f64>>,
    task: Option<Task<()>>,
    cancel: Option<Arc<AtomicBool>>,
}

impl Drop for Durations {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel { cancel.store(true, Relaxed); }
    }
}

fn read_duration(source: &rf_win::propcols::SystemSource, names: &[Arc<str>], path: &Path) -> Option<f64> {
    use rf_core::propcols::PropValue;
    use rf_win::propcols::PropSource;
    use std::os::windows::fs::MetadataExt;
    if crate::look::stream::is_network(path) { return None; }
    let info = std::fs::metadata(path).ok()?;
    if rf_win::propcols::is_online_only(info.file_attributes()) { return None; }
    if let Ok(cells) = source.read(path, names)
        && let Some(PropValue::Int(ticks)) = cells.first().map(|cell| &cell.value)
        && *ticks > 0
    {
        return Some(*ticks as f64 / 10_000_000.0);
    }
    rf_player::open(path).ok().map(|m| m.duration()).filter(|s| s.is_finite() && *s > 0.)
}

/// Preserve playback order while remapping physical indexes (shuffling can later be turned off).
fn remove_positions<T>(paths: &mut Vec<T>, order: &mut Vec<usize>, cursor: usize, positions: &HashSet<usize>) -> (usize, bool) {
    let mut keep = vec![true; paths.len()];
    for pos in positions {
        if let Some(index) = order.get(*pos) { keep[*index] = false; }
    }
    let mut map = vec![0; keep.len()];
    let mut next = 0;
    for (i, keep) in keep.iter().copied().enumerate() {
        if keep { map[i] = next; next += 1; }
    }
    let before = order.iter().take(cursor).filter(|&&i| keep[i]).count();
    let removed_current = order.get(cursor).is_some_and(|&i| !keep[i]);
    order.retain_mut(|i| {
        if !keep[*i] { return false; }
        *i = map[*i];
        true
    });
    let mut i = 0;
    paths.retain(|_| { let kept = keep[i]; i += 1; kept });
    (before.min(order.len().saturating_sub(1)), removed_current)
}

/// Move the selected visible slots after the active slot, preserving selection order.
fn move_next(order: &mut Vec<usize>, cursor: &mut usize, positions: &HashSet<usize>) -> bool {
    if *cursor >= order.len() || !positions.iter().any(|&i| i < order.len() && i != *cursor) {
        return false;
    }
    let (mut remaining, mut picked) = (Vec::with_capacity(order.len()), Vec::new());
    let mut active = *cursor;
    for (row, &entry) in order.iter().enumerate() {
        if row == *cursor || !positions.contains(&row) {
            remaining.push(entry);
        } else {
            if row < *cursor { active -= 1; }
            picked.push(entry);
        }
    }
    remaining.splice(active + 1..active + 1, picked);
    if *order == remaining { return false; }
    *order = remaining;
    *cursor = active;
    true
}

/// Store deliberate edits as the canonical non-shuffled order. Track identity is
/// a queue slot, not a path: the same media file may appear several times.
fn adopt_order<T>(paths: &mut Vec<T>, order: &mut [usize]) {
    let mut slots: Vec<_> = std::mem::take(paths).into_iter().map(Some).collect();
    *paths = order.iter().map(|&i| slots[i].take().expect("queue indexes are a permutation")).collect();
    for (row, index) in order.iter_mut().enumerate() { *index = row; }
}

pub(super) fn native_window(window: &Window) -> Option<isize> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::Win32(raw) = handle.as_raw() else { return None };
    Some(raw.hwnd.get())
}

pub(super) fn minimized(hwnd: Option<isize>) -> bool {
    hwnd.is_some_and(|value| {
        // SAFETY: IsIconic is a read-only query and tolerates an invalid HWND.
        unsafe { windows::Win32::UI::WindowsAndMessaging::IsIconic(
            windows::Win32::Foundation::HWND(value as *mut _)
        ).as_bool() }
    })
}

// Keep the source pixels intact; only change the foreground display geometry.
// The containing square reserves its 1 px border in both cover-fit modes.
fn cover_dimensions(w: f32, h: f32, edge: f32, stretch: bool) -> (f32, f32) {
    let inner = (edge - 2.).max(1.);
    if stretch {
        return (inner, inner);
    }
    let scale = inner / w.max(h);
    (w * scale, h * scale)
}

fn fitted_cover(image: Arc<RenderImage>, edge: f32, stretch: bool) -> impl IntoElement {
    let source = image.size(0);
    let (w, h) = cover_dimensions(source.width.0.max(1) as f32, source.height.0.max(1) as f32, edge, stretch);
    div().flex_shrink_0().w(px(w)).h(px(h))
        .child(img(image).w(px(w)).h(px(h)).aspect_ratio(w / h).flex_shrink_0().object_fit(ObjectFit::Fill))
}

impl MediaApp {
    pub(super) fn music_mode(&self) -> bool {
        self.current.as_deref().is_some_and(|path| file_kind(path) == FileKind::Music)
    }

    pub(super) fn audio_visual(&mut self, window: &mut Window, motion: &Frame, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        use super::music_stage::MusicStage;
        let status = self.status(cx);
        let visual = self.library.music_visual;
        let stretch_cover = self.library.stretch_music_cover;
        let tunnel = visual == Visual::Tunnel;
        let animated = super::motion::allowed();
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let height = (f32::from(viewport.height) - 51. - if window.is_fullscreen() { 0. } else { f32::from(crate::theme::titlebar_h()) }).max(1.);
        MusicStage::sync(self, (width, height), status.playing, window.is_window_active(), native_window(window), cx);
        let (name, subtitle) = self.now_playing_text(cx);
        let amount = self.motion.press_amount(&"audio-visual".into());
        let stage = pressable(div().id("audio-visual"), "audio-visual".into(), cx).size_full().relative().overflow_hidden().occlude()
            .bg(if tunnel { black() } else { p.content_bg })
            .role(Role::Button).aria_label(if status.playing { "Pause music" } else { "Resume music" })
            .on_click(cx.listener(|this, _, _, cx| {
                if this.queue_open {
                    this.queue_open = false;
                    this.clear_queue_selection();
                    cx.notify();
                } else {
                    this.toggle_play(cx);
                }
            }));

        let show_lyrics = self.lyrics_stage.visible() && !self.queue_open && width >= 320. && height >= 220.;
        let normal_cover_size = (height * 0.44).min(width * 0.65).clamp(64., 300.);
        let lyric_layout = show_lyrics.then(||self.lyrics_stage.layout(width,height,tunnel,normal_cover_size)).flatten().unwrap_or(super::lyrics_stage::Layout{x:0.,y:0.,w:width,h:height,cover:normal_cover_size});
        let reduce_lyrics_motion = self.player_settings.lyrics_reduce_motion();
        let cue_frames = status.playing && window.is_window_active()
            && !minimized(native_window(window)) && self.scrub.is_none();
        let animate_lyrics = animated && !reduce_lyrics_motion && cue_frames;
        let lyrics_color = if tunnel || p.dark { white() } else { p.text };
        let lyrics_pane = if show_lyrics {
            let presentation = super::lyrics_stage::Presentation::from_settings(&self.player_settings);
            let speed=self.media.as_ref().and_then(|m|m.read(cx).reported_speed()).or(self.playback.speed).unwrap_or(1.);
            let audio_clock=self.media.as_ref().and_then(|m|m.read(cx).lyric_position());
            let result = self.lyrics_stage.pane(status.position, audio_clock, status.duration, lyric_layout.w, lyric_layout.h, status.playing, animate_lyrics, cue_frames, speed, presentation, lyrics_color, cx);
            if result.as_ref().is_some_and(|(_, moving)| *moving) {
                window.request_animation_frame();
            }
            result.map(|(pane, _)| pane)
        } else {
            self.lyrics_stage.unload_motion();
            None
        };
        let lyrics_panel = |pane: AnyElement| div().absolute()
            .left(px(lyric_layout.x)).top(px(lyric_layout.y))
            .w(px(lyric_layout.w)).h(px(lyric_layout.h))
            .overflow_hidden().child(pane);
        if tunnel {
            let (texture, cover, warm, foreground) = self.music_stage.tunnel();
            let color = |[r, g, b]: [u8; 3]| -> Hsla { rgb((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)).into() };
            let font = MusicStage::tunnel_font(cx);
            let mouse = window.mouse_position();
            let parallax = self.library.tunnel_settings.parallax();
            let (parallax_x, parallax_y) = if animated && parallax > 0. {
                ((width - f32::from(mouse.x).clamp(0., width)) * parallax / 90.,
                 (height - f32::from(mouse.y).clamp(0., height)) * parallax / 90.)
            } else { (0., 0.) };
            let overscan_x = (width / 90. * parallax).max(18.).ceil();
            let overscan_y = (height / 90. * parallax).max(18.).ceil();
            let glow = BoxShadow::new(px(3.), px(3.), color(warm)).blur_radius(px(18.));
            let art_size = if show_lyrics { lyric_layout.cover } else { (width * 0.15).min(height * 0.52).max(48.) };
            let artist = self.current.as_ref().and_then(|path| self.music_tags.as_ref()?.tracks.get(path))
                .map(|tags| tags.artist.as_str().to_owned()).unwrap_or_else(|| subtitle.split(" • ").next().unwrap_or("").to_owned());
            let art_element = if show_lyrics {
                div().absolute().left(px(if width < 600. { 16. } else { 32. }))
                    .bottom(px(8.)).max_w(px((width - 48.).clamp(100.,460.))).flex().items_center().gap_3()
                    .opacity(1. - 0.28 * amount).font_family(font)
                    .child(div().size(px(art_size)).flex_shrink_0().rounded(px(6.)).bg(color(warm)).shadow(vec![glow])
                        .child(div().size_full().rounded(px(6.)).border_1().border_color(black().opacity(0.50))
                            .overflow_hidden().flex().items_center().justify_center()
                            .children(cover.map(|image| fitted_cover(image, art_size, stretch_cover)))))
                    .child(v_flex().min_w_0().gap_1()
                        .child(div().truncate().text_size(px(18.)).font_weight(FontWeight::BOLD).text_color(color(foreground)).child(name))
                        .when(!artist.is_empty(), |column| column.child(div().truncate().text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD).text_color(color(foreground).opacity(0.75)).child(artist)))).into_any_element()
            } else {
                div().absolute().inset_0().flex().items_center().justify_center().px_6()
                    .opacity(1. - 0.28 * amount)
                    .child(v_flex().w_full().max_w(px(700.)).items_center().min_w_0().gap_1().font_family(font)
                        .child(div().size(px(art_size)).rounded(px(art_size * 0.025)).bg(color(warm)).shadow(vec![glow])
                            .child(div().size_full().rounded(px(art_size * 0.025)).border_1().border_color(black().opacity(0.50))
                                .overflow_hidden().flex().items_center().justify_center()
                                .children(cover.map(|image| fitted_cover(image, art_size, stretch_cover)))))
                        .child(div().mt_1().max_w_full().truncate().text_center().text_size(px(if width < 650. { 24. } else { 32. }))
                            .font_weight(FontWeight::BOLD).text_color(color(foreground)).child(name))
                        .when(!artist.is_empty(), |column| column.child(div().max_w_full().truncate().text_center()
                            .text_size(px(if width < 650. { 17. } else { 24. })).font_weight(FontWeight::SEMIBOLD)
                            .text_color(color(foreground).opacity(0.75)).child(artist)))).into_any_element()
            };
            return stage
                .when(animated && parallax > 0., |stage| stage.on_mouse_move(cx.listener(|_, _, _, cx| cx.notify())))
                .children(texture.map(|img_data| img(img_data).absolute()
                    .left(px(parallax_x - overscan_x)).w(px(width + 2. * overscan_x))
                    .top(px(parallax_y - overscan_y)).h(px(height + 2. * overscan_y)).object_fit(ObjectFit::Fill)))
                .child(art_element)
                .children(lyrics_pane.map(lyrics_panel))
                .into_any_element();
        }

        let (previous, current) = self.music_stage.default_images();
        let has_backdrop = previous.is_some() || current.is_some();
        let current_exists = current.is_some();
        let mix = if animated { self.music_stage.blend(visual) } else { 1. };
        let (x, y) = if animated { self.music_stage.drift() } else { (0., 0.) };
        // Screenbox uses a centered, intentionally oversized square so pan never exposes the edges.
        let edge = width.max(height) + 200.;
        let backdrop_tint = if p.dark { rgb(0x202020).opacity(0.50) } else { rgb(0xfcfcfc).opacity(0.15) };
        let cover_size = if show_lyrics { lyric_layout.cover } else { normal_cover_size };
        let cover = self.music_stage.default_cover();
        stage
            .when(has_backdrop, |stage| stage.child(div().absolute().inset_0().flex().items_center().justify_center()
                .child(div().relative().size(px(edge)).flex_shrink_0().left(px(x)).top(px(y))
                    .children(previous.map(|old| img(old).absolute().inset_0().size_full().object_fit(ObjectFit::Fill)
                        .opacity(if current_exists { 1. } else { 1. - mix })))
                    .children(current.map(|new| img(new).absolute().inset_0().size_full().object_fit(ObjectFit::Fill).opacity(mix))))
                .child(div().absolute().inset_0().bg(backdrop_tint))))
            .child(div().id("music-cover").absolute().left(px(if width < 600. { 16. } else { 32. }))
                .bottom(px(16. - 8. * (1. - motion.artwork_progress))).size(px(cover_size))
                .opacity((0.64 + 0.36 * motion.artwork_progress) * (1. - 0.28 * amount))
                .rounded(px(8.)).shadow_lg().bg(p.tile_bg)
                .child(div().size_full().rounded(px(8.)).border_1().border_color(p.border).overflow_hidden()
                    .when_else(cover.is_some(),
                        |slot| slot.flex().items_center().justify_center()
                            .children(cover.map(|image| fitted_cover(image, cover_size, stretch_cover))),
                        |slot| slot.flex().justify_center().items_center().bg(p.card_bg)
                            .child(Icon::new(L::Music).size(px((cover_size * 0.4).min(80.))).text_color(p.text_secondary)))))
            .children(lyrics_pane.map(lyrics_panel))
            .into_any_element()
    }


    pub(super) fn now_playing_text(&self, cx: &App) -> (String, String) {
        let Some(path) = self.current.as_deref() else { return (String::new(), String::new()) };
        let Some(tags) = self.music_tags.as_ref().and_then(|tags| tags.tracks.get(path)) else {
            return self.media.as_ref().map(|m| m.read(cx).music_caption())
                .map(|(title, caption)| (title.unwrap_or_else(|| self.track_title(path)), caption))
                .unwrap_or_else(|| (self.track_title(path), String::new()));
        };
        let subtitle = [&tags.artist, &tags.album].into_iter().filter(|s| !s.is_empty()).map(String::as_str).collect::<Vec<_>>().join(" · ");
        (self.track_title(path), subtitle)
    }

    pub(super) fn set_music_visual(&mut self, visual: Visual, cx: &mut Context<Self>) {
        self.library.music_visual = visual;
        self.save_library();
        cx.notify();
    }

    pub(super) fn toggle_music_cover_stretch(&mut self, cx: &mut Context<Self>) {
        if !self.library_loaded { return; }
        self.library.stretch_music_cover = !self.library.stretch_music_cover;
        self.save_library();
        cx.notify();
    }

    pub(super) fn clear_queue_selection(&mut self) {
        if self.layout.selection == Some(Page::Queue) {
            self.layout.selection = None;
            self.layout.selected.clear();
        }
    }

    pub(super) fn reset_queue_details(&mut self) {
        self.queue_durations = Durations::default();
        self.queue_scroll = UniformListScrollHandle::default();
        self.clear_queue_selection();
    }

    pub(super) fn refresh_queue_times(&mut self, cx: &mut Context<Self>) {
        if self.queue_durations.task.is_some() || (!self.queue_open && self.page != Page::Queue) { return; }
        let pending: Vec<_> = self.paths.iter().filter(|path| !self.queue_durations.values.contains_key(path.as_path()))
            .cloned().collect::<HashSet<_>>().into_iter().collect();
        if pending.is_empty() { return; }
        let cancel = Arc::new(AtomicBool::new(false));
        self.queue_durations.cancel = Some(cancel.clone());
        self.queue_durations.task = Some(cx.spawn(async move |this, cx| {
            for files in pending.chunks(32) {
                let files = files.to_vec();
                let cancel = cancel.clone();
                let values = cx.background_executor().spawn(async move {
                    let source = rf_win::propcols::SystemSource::new(std::time::Duration::from_millis(120));
                    let names = [Arc::<str>::from("System.Media.Duration")];
                    files.into_iter().take_while(|_| !cancel.load(Relaxed)).map(|path| {
                        let duration = read_duration(&source, &names, &path);
                        (path, duration)
                    }).collect::<Vec<_>>()
                }).await;
                if this.update(cx, |this, cx| {
                    for (path, duration) in values { this.queue_durations.values.entry(path).or_insert(duration); }
                    cx.notify();
                }).is_err() { return; }
            }
            let _ = this.update(cx, |this, cx| {
                this.queue_durations.task = None;
                this.queue_durations.cancel = None;
                this.refresh_queue_times(cx);
            });
        }));
    }

    pub(super) fn queue_caption(&self) -> String {
        let mut duration = 0.;
        let (mut unknown, mut pending) = (0, 0);
        for index in &self.order {
            match self.queue_durations.values.get(&self.paths[*index]) {
                Some(Some(value)) => duration += value,
                Some(None) => unknown += 1,
                None => pending += 1,
            }
        }
        let count = self.order.len();
        let noun = if count == 1 { "item" } else { "items" };
        if pending != 0 { return format!("{count} {noun} · Calculating…"); }
        if unknown != 0 {
            return if duration > 0. { format!("{count} {noun} · {}+ ({unknown} unknown)", clock(duration)) }
                else { format!("{count} {noun} · Time unknown") };
        }
        format!("{count} {noun} · {}", clock(duration))
    }

    pub(super) fn clear_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.checkpoint_playlist(cx);
        self.playlist_queue = None;
        self.playlist_transport = None;
        self.paths.clear();
        self.order.clear();
        self.cursor = 0;
        self.queue_recovery.resume = None;
        self.save_queue_soon(cx);
        self.reset_queue_details();
        self.media_open = None;
        self.media_observer = None;
        self.media = None;
        self.converted = None;
        self.current = None;
        self.missing_format = None;
        self.last_transport = None;
        self.remembered_current = false;
        self.scrub = None;
        self.message = None;
        if self.expanded {
            // Leave an accessible empty queue instead of a blank expanded player.
            self.go(Page::Queue, window, cx);
        }
        cx.notify();
    }

    pub(super) fn remove_queue_positions(&mut self, positions: HashSet<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let (cursor, removed_current) = remove_positions(&mut self.paths, &mut self.order, self.cursor, &positions);
        self.cursor = cursor;
        self.clear_queue_selection();
        if self.order.is_empty() { self.clear_queue(window, cx); }
        else if removed_current {
            self.queue_recovery.resume = None;
            if self.current.is_some() { self.open_current(cx); }
        }
        self.save_queue_soon(cx);
        cx.notify();
    }

    pub(super) fn play_next_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if file_kind(&path) == FileKind::Image { return; }
        if self.order.is_empty() {
            self.open_paths(vec![path], cx);
            return;
        }
        if self.order.get(self.cursor).and_then(|&i| self.paths.get(i)) == Some(&path) { return; }
        if let Some(position) = self.order.iter().enumerate().skip(self.cursor + 1)
            .find_map(|(pos, &index)| (self.paths[index] == path).then_some(pos))
        {
            self.queue_play_next(position, cx);
        } else {
            let index = self.paths.len();
            self.paths.push(path);
            self.order.insert(self.cursor + 1, index);
            if !self.shuffle { adopt_order(&mut self.paths, &mut self.order); }
            self.clear_queue_selection();
            self.save_queue_soon(cx);
            self.refresh_queue_times(cx);
        }
        cx.notify();
    }

    pub(super) fn move_queue_row(&mut self, position: usize, step: isize, cx: &mut Context<Self>) {
        let Some(target) = position.checked_add_signed(step) else { return; };
        self.reorder_queue(position, target, cx);
    }

    pub(super) fn reorder_queue(&mut self, position: usize, target: usize, cx: &mut Context<Self>) {
        if super::playlists::move_row(&mut self.order, &mut self.cursor, position, target) {
            if !self.shuffle { adopt_order(&mut self.paths, &mut self.order); }
            self.save_queue_soon(cx);
            self.clear_queue_selection();
            cx.notify();
        }
    }

    pub(super) fn queue_play_next(&mut self, position: usize, cx: &mut Context<Self>) {
        self.play_queue_positions_next(HashSet::from([position]), cx);
    }

    pub(super) fn play_queue_positions_next(&mut self, positions: HashSet<usize>, cx: &mut Context<Self>) {
        if move_next(&mut self.order, &mut self.cursor, &positions) {
            if !self.shuffle { adopt_order(&mut self.paths, &mut self.order); }
            self.save_queue_soon(cx);
        } else if self.layout.selection != Some(Page::Queue) {
            return;
        }
        self.clear_queue_selection();
        cx.notify();
    }

    pub(super) fn show_current_queue_row(&mut self, cx: &mut Context<Self>) {
        if self.current.is_some() && self.cursor < self.order.len() {
            self.queue_scroll.scroll_to_item(self.cursor, ScrollStrategy::Center);
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn music_cover_fit_preserves_geometry_unless_stretched() {
        let close = |actual: (f32, f32), expected: (f32, f32)| {
            assert!((actual.0 - expected.0).abs() < 0.001 && (actual.1 - expected.1).abs() < 0.001);
        };
        close(cover_dimensions(400., 200., 202., false), (200., 100.));
        close(cover_dimensions(200., 400., 202., false), (100., 200.));
        close(cover_dimensions(200., 200., 202., false), (200., 200.));
        for (w, h) in [(400., 200.), (200., 400.), (200., 200.)] {
            close(cover_dimensions(w, h, 202., true), (200., 200.));
        }
        close(cover_dimensions(1., 1., 1., true), (1., 1.));
    }

    #[test]
    fn music_cover_stretch_defaults_off_and_round_trips() {
        use super::super::Library;
        let legacy: Library = serde_json::from_str("{}").unwrap();
        assert!(!legacy.stretch_music_cover);
        let mut library = Library::default();
        library.stretch_music_cover = true;
        let saved = serde_json::to_vec(&library).unwrap();
        assert!(serde_json::from_slice::<Library>(&saved).unwrap().stretch_music_cover);
    }

    #[test]
    fn bulk_next_keeps_the_active_occurrence_and_visible_relative_order() {
        let mut order = vec![5, 3, 4, 2, 0, 1];
        let mut cursor = 3;
        assert!(move_next(&mut order, &mut cursor, &HashSet::from([5, 0, 3, 2, 99])));
        assert_eq!(cursor, 1);
        assert_eq!(order, [3, 2, 5, 4, 1, 0]);
    }

    #[test]
    fn play_next_with_no_change_cannot_shift_the_active_slot() {
        let mut order = vec![3, 1, 2, 0];
        let mut cursor = 1;
        for selection in [HashSet::from([1, 99]), HashSet::from([2]), HashSet::new()] {
            assert!(!move_next(&mut order, &mut cursor, &selection));
            assert_eq!((order.as_slice(), cursor), (&[3, 1, 2, 0][..], 1));
        }
    }

    #[test]
    fn committing_queue_edits_retains_duplicate_occurrences_for_shuffle_restore() {
        let mut paths = vec![("same.mp3", 0), ("same.mp3", 1), ("another.mp3", 2), ("last.mp3", 3)];
        let mut order = vec![0, 1, 2, 3];
        let mut cursor = 2;
        assert!(move_next(&mut order, &mut cursor, &HashSet::from([1])));
        adopt_order(&mut paths, &mut order);
        assert_eq!(order, [0, 1, 2, 3]);
        assert_eq!(paths[cursor], ("another.mp3", 2));
        assert_eq!(paths[cursor + 1], ("same.mp3", 1));
        assert_eq!(paths.iter().map(|entry| entry.1).collect::<Vec<_>>(), [0, 2, 1, 3]);
    }

    #[test]
    fn removing_shuffled_rows_keeps_the_current_song_and_order() {
        let mut paths = vec!['a', 'b', 'c', 'd', 'e'];
        let mut order = vec![3, 1, 2, 0, 4];
        assert_eq!(remove_positions(&mut paths, &mut order, 2, &HashSet::from([0, 3])), (1, false));
        assert_eq!(order.iter().map(|&i| paths[i]).collect::<Vec<_>>(), ['b', 'c', 'e']);
        assert_eq!(remove_positions(&mut paths, &mut order, 1, &HashSet::from([1])), (1, true));
        assert_eq!(paths[order[1]], 'e');
    }
}

