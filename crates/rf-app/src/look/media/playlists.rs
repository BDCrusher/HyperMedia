//! Named playlists, legacy migration, and local M3U interchange.
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use serde::{Deserialize, Deserializer, Serialize};

use super::{FileKind, MediaApp, Page, file_kind, is_video};

const MAX_PLAYLIST_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub(super) struct Playlist {
    pub(super) name: String,
    pub(super) tracks: Vec<PathBuf>,
    pub(super) save_progress: bool,
    progress: Option<Bookmark>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Bookmark {
    row: usize,
    path: PathBuf,
    millis: u64,
}

pub(super) struct ProgressSession {
    index: Option<usize>,
    row_hint: usize,
    pending: Option<u64>,
    seeking: Option<(f64, Instant)>,
    last_saved: Option<Instant>,
}

impl ProgressSession {
    pub(super) fn new(index: usize, row_hint: usize, pending: Option<u64>) -> Self {
        Self { index: Some(index), row_hint, pending, seeking: None, last_saved: None }
    }

    fn restore(&mut self, status: rf_player::PlayerState) -> Option<f64> {
        if !status.playing || !status.duration.is_finite() || status.duration <= 0. { return None; }
        let at = self.pending.take()? as f64 / 1000.;
        if at <= 0. || at >= status.duration { return None; }
        self.seeking = Some((at, Instant::now()));
        Some(at / status.duration)
    }

    fn can_record(&mut self, status: rf_player::PlayerState, force: bool) -> bool {
        if self.pending.is_some() || !status.duration.is_finite() || status.duration <= 0.
            || !status.position.is_finite() { return false; }
        if let Some((at, requested)) = self.seeking {
            if (status.position - at).abs() > 1. && !status.ended && requested.elapsed() < Duration::from_secs(2) {
                return false;
            }
            self.seeking = None;
        }
        if !force && !status.ended && self.last_saved.is_some_and(|last| last.elapsed() < Duration::from_secs(2)) {
            return false;
        }
        self.last_saved = Some(Instant::now());
        true
    }
}

impl Playlist {
    pub(super) fn new(tracks: Vec<PathBuf>) -> Self {
        let name = tracks.first()
            .map(|path| crate::look::viewers::file_name(path))
            .unwrap_or_else(|| "New playlist".into());
        Self::named(name, tracks)
    }

    fn named(name: String, tracks: Vec<PathBuf>) -> Self {
        Self { name, tracks, save_progress: false, progress: None }
    }

    fn duplicate(&self, existing: impl Iterator<Item = String>) -> Self {
        let names: std::collections::HashSet<_> = existing.map(|name| name.to_lowercase()).collect();
        let base = self.name.chars().take(100).collect::<String>();
        let mut name = format!("{base} - Copy");
        for n in 2.. {
            if !names.contains(&name.to_lowercase()) { break; }
            name = format!("{base} - Copy {n}");
        }
        Self { name, tracks: self.tracks.clone(), save_progress: self.save_progress, progress: None }
    }

    fn selected_tracks(&self, rows: &std::collections::HashSet<usize>) -> Vec<PathBuf> {
        self.tracks.iter().enumerate().filter(|(row, _)| rows.contains(row))
            .map(|(_, path)| path.clone()).collect()
    }

    fn remove_rows(&mut self, rows: &std::collections::HashSet<usize>) -> usize {
        let before = self.tracks.len();
        if let Some((current, _)) = self.saved_position() {
            if rows.contains(&current) {
                self.progress = None;
            } else if let Some(mark) = &mut self.progress {
                mark.row = current - rows.iter().filter(|&&row| row < current).count();
            }
        } else {
            self.progress = None;
        }
        let mut row = 0;
        self.tracks.retain(|_| {
            let keep = !rows.contains(&row);
            row += 1;
            keep
        });
        before - self.tracks.len()
    }

    fn row_for(&self, path: &Path, hint: usize) -> Option<usize> {
        if self.tracks.get(hint).is_some_and(|entry| entry == path) { return Some(hint); }
        self.tracks.iter().position(|entry| entry == path)
    }

    pub(super) fn saved_position(&self) -> Option<(usize, u64)> {
        if !self.save_progress { return None; }
        let mark = self.progress.as_ref()?;
        self.row_for(&mark.path, mark.row).map(|row| (row, mark.millis))
    }

    fn update_progress(&mut self, path: &Path, hint: usize, status: rf_player::PlayerState) -> bool {
        if !self.save_progress { return false; }
        let Some(row) = self.row_for(path, hint) else { return false; };
        let mark = if status.ended {
            // Mark the next episode at its beginning, or clear progress when the series ends.
            self.tracks.get(row + 1).map(|path| Bookmark { row: row + 1, path: path.clone(), millis: 0 })
        } else {
            let millis = (status.position.clamp(0., status.duration) * 1000.).round() as u64;
            Some(Bookmark { row, path: path.to_path_buf(), millis })
        };
        if self.progress == mark { return false; }
        self.progress = mark;
        true
    }
}

impl<'de> Deserialize<'de> for Playlist {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Disk {
            Named {
                name: String, tracks: Vec<PathBuf>,
                #[serde(default)] save_progress: bool,
                #[serde(default)] progress: Option<Bookmark>,
            },
            Legacy(Vec<PathBuf>),
        }
        Ok(match Disk::deserialize(d)? {
            Disk::Named { name, tracks, save_progress, progress } => Self {
                name, tracks, save_progress, progress: progress.filter(|_| save_progress),
            },
            Disk::Legacy(tracks) => Self::new(tracks),
        })
    }
}

pub(super) struct Rename {
    pub(super) index: usize,
    pub(super) input: Entity<InputState>,
    _subscription: Subscription,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) fn media_entry(path: &Path) -> bool {
    // Reject internal URL-backed pseudo-paths and NTFS alternate streams.
    (path.is_absolute() || !path.to_string_lossy().contains(':'))
        && !path.to_string_lossy().get(2..).is_some_and(|tail| tail.contains(':'))
        && (file_kind(path) == FileKind::Music || is_video(path))
}

fn parse_m3u(contents: &str, source: &Path) -> Playlist {
    let name = source.file_stem().and_then(|s| s.to_str()).unwrap_or("Imported playlist").to_owned();
    let root = source.parent().unwrap_or_else(|| Path::new(""));
    let tracks = contents.trim_start_matches('\u{feff}').lines().filter_map(|line| {
        let line = line.trim().trim_matches('"');
        if line.is_empty() || line.starts_with('#') || line.contains("://")
            || line.starts_with("\\\\") || line.starts_with("//")
            || line.chars().any(char::is_control)
        {
            return None;
        }
        let path = Path::new(line);
        // Never interpret device, drive-relative, or single-rooted paths as media URLs.
        if !path.is_absolute() && (path.has_root() || line.contains(':')) { return None; }
        media_entry(path).then(|| root.join(path))
    }).collect();
    Playlist::named(name, tracks)
}

fn read_m3u(path: &Path) -> io::Result<Playlist> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(MAX_PLAYLIST_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PLAYLIST_BYTES { return Err(invalid("Playlist is too large.")); }
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => std::borrow::Cow::Borrowed(text),
        Err(_) if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("m3u")) => {
            std::borrow::Cow::Owned(rf_win::encoding::decode_text(&bytes))
        }
        Err(_) => return Err(invalid("M3U8 playlists must use UTF-8.")),
    };
    let result = parse_m3u(&text, path);
    if result.tracks.is_empty() { return Err(invalid("No supported local audio or video paths were found.")); }
    Ok(result)
}

fn m3u(playlist: &Playlist, destination: &Path) -> String {
    let mut out = String::from("#EXTM3U\n");
    let folder = destination.parent().unwrap_or_else(|| Path::new(""));
    for track in &playlist.tracks {
        if !media_entry(track) { continue; }
        let local = track.strip_prefix(folder).unwrap_or(track);
        let display = local.to_string_lossy();
        if display.contains(['\n', '\r']) { continue; }
        if display.starts_with('#') { out.push_str("./"); }
        out.push_str(&display);
        out.push('\n');
    }
    out
}

impl MediaApp {
    pub(super) fn new_playlist(&mut self, tracks: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.library_loaded { return; }
        let playlist = Playlist::new(tracks);
        let initial = playlist.name.clone();
        let app = cx.entity().downgrade();
        let create = crate::prompt::Button::new("Create", crate::prompt::Kind::Primary, move |value, _, cx| {
            let value = value.unwrap_or_default();
            let name = value.trim().chars().take(120).collect::<String>();
            if name.is_empty() { return Err("Enter a playlist name.".to_owned()); }
            let _ = app.update(cx, |this, cx| {
                let index = this.library.playlists.len();
                this.library.playlists.push(Playlist::named(name, playlist.tracks.clone()));
                if this.page == Page::Playlists {
                    this.layout.playlist = Some(index);
                    this.layout.playlist_rename = None;
                    this.layout.playlist_delete = None;
                }
                this.save_library();
                cx.notify();
            });
            Ok(())
        });
        crate::prompt::show("Create playlist", None, Some((initial, "Playlist name".to_owned())),
            vec![create, crate::prompt::Button::cancel()], window, cx);
    }

    pub(super) fn rename_playlist(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(playlist) = self.library.playlists.get(index) else { return; };
        let name = playlist.name.clone();
        let end = name.len();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Playlist name").default_value(name));
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            match event {
                InputEvent::PressEnter { .. } => this.finish_playlist_rename(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            }
        });
        self.layout.playlist = Some(index);
        self.layout.selection = None;
        self.layout.selected.clear();
        self.layout.playlist_rename = Some(Rename { index, input: input.clone(), _subscription: subscription });
        input.update(cx, |state, cx| {
            state.focus(window, cx);
            state.set_selected_range(0..end, cx);
        });
        cx.notify();
    }

    pub(super) fn finish_playlist_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.layout.playlist_rename else { return; };
        let value = edit.input.read(cx).value().to_string();
        let name = value.trim().chars().take(120).collect::<String>();
        if name.is_empty() { return; }
        if let Some(playlist) = self.library.playlists.get_mut(edit.index) {
            playlist.name = name;
        }
        self.cancel_playlist_rename(window, cx);
        self.save_library();
    }

    pub(super) fn cancel_playlist_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.layout.playlist_rename = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn request_playlist_delete(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.library.playlists.get(index).is_none() { return; }
        self.layout.playlist = Some(index);
        self.layout.playlist_rename = None;
        self.layout.playlist_delete = Some(index);
        cx.notify();
    }

    pub(super) fn confirm_playlist_delete(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.layout.playlist_delete != Some(index) || index >= self.library.playlists.len() { return; }
        self.library.playlists.remove(index);
        let shift = |active: usize| (active != index).then(|| active - usize::from(active > index));
        self.playlist_queue = self.playlist_queue.and_then(shift);
        if let Some(session) = &mut self.playlist_transport {
            session.index = session.index.and_then(shift);
            if session.index.is_none() { session.pending = None; }
        }
        self.layout.playlist_delete = None;
        self.layout.playlist = None;
        self.layout.selection = None;
        self.layout.selected.clear();
        self.save_library();
        cx.notify();
    }

    pub(super) fn duplicate_playlist(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.library_loaded { return; }
        let Some(original) = self.library.playlists.get(index) else { return; };
        let copy = original.duplicate(self.library.playlists.iter().map(|p| p.name.clone()));
        self.layout.playlist = Some(self.library.playlists.len());
        self.layout.playlist_rename = None;
        self.layout.playlist_delete = None;
        self.layout.selection = None;
        self.layout.selected.clear();
        self.library.playlists.push(copy);
        self.save_library();
        cx.notify();
    }

    pub(super) fn selected_playlist_paths(&self, index: usize) -> Vec<PathBuf> {
        if self.layout.playlist != Some(index) || self.layout.selection != Some(Page::Playlists) {
            return Vec::new();
        }
        self.library.playlists.get(index).map_or_else(Vec::new, |p| p.selected_tracks(&self.layout.selected))
    }

    pub(super) fn remove_selected_playlist_tracks(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.layout.playlist != Some(index) || self.layout.selection != Some(Page::Playlists) { return; }
        let rows = self.layout.selected.clone();
        self.remove_playlist_rows(index, &rows, cx);
    }

    pub(super) fn remove_playlist_track(&mut self, index: usize, row: usize, cx: &mut Context<Self>) {
        self.remove_playlist_rows(index, &[row].into_iter().collect(), cx);
    }

    fn remove_playlist_rows(&mut self, index: usize, rows: &std::collections::HashSet<usize>, cx: &mut Context<Self>) {
        let Some(playlist) = self.library.playlists.get_mut(index) else { return; };
        let mut detach = false;
        if let Some(session) = &mut self.playlist_transport
            && session.index == Some(index)
            && let Some(path) = &self.current
            && let Some(current) = playlist.row_for(path, session.row_hint)
        {
            if rows.contains(&current) { detach = true; }
            else { session.row_hint = current - rows.iter().filter(|&&row| row < current).count(); }
        }
        if playlist.remove_rows(rows) == 0 { return; }
        if detach { self.playlist_transport = None; }
        self.layout.selection = None;
        self.layout.selected.clear();
        self.save_library();
        cx.notify();
    }

    pub(super) fn move_playlist_track(&mut self, index: usize, row: usize, direction: isize, cx: &mut Context<Self>) {
        let Some(other) = row.checked_add_signed(direction) else { return; };
        self.reorder_playlist_track(index, row, other, cx);
    }

    pub(super) fn reorder_playlist_track(&mut self, index: usize, row: usize, other: usize, cx: &mut Context<Self>) {
        let Some(playlist) = self.library.playlists.get_mut(index) else { return; };
        let mut saved_cursor = playlist.saved_position().map_or(usize::MAX, |(row, _)| row);
        if move_row(&mut playlist.tracks, &mut saved_cursor, row, other) {
            if let Some(mark) = &mut playlist.progress { mark.row = saved_cursor; }
            if let Some(session) = &mut self.playlist_transport && session.index == Some(index) {
                session.row_hint = moved_index(session.row_hint, row, other);
            }
            self.layout.selection = None;
            self.layout.selected.clear();
            self.save_library();
            cx.notify();
        }
    }

    pub(super) fn play_playlist(&mut self, index: usize, row: usize, cx: &mut Context<Self>) {
        let Some(playlist) = self.library.playlists.get(index) else { return; };
        let seek = playlist.saved_position().filter(|(saved, _)| *saved == row).map(|(_, at)| at);
        self.open_playlist_paths(playlist.tracks.clone(), row, index, seek, cx);
    }

    pub(super) fn play_playlist_start(&mut self, index: usize, from_beginning: bool, cx: &mut Context<Self>) {
        self.checkpoint_playlist(cx);
        let Some(playlist) = self.library.playlists.get(index) else { return; };
        let saved = (!from_beginning).then(|| playlist.saved_position()).flatten();
        let row = saved.map_or(0, |(row, _)| row);
        self.open_playlist_paths(playlist.tracks.clone(), row, index, saved.map(|(_, at)| at), cx);
    }

    pub(super) fn toggle_playlist_progress(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(playlist) = self.library.playlists.get_mut(index) else { return; };
        playlist.save_progress = !playlist.save_progress;
        if !playlist.save_progress {
            playlist.progress = None;
            if let Some(session) = &mut self.playlist_transport && session.index == Some(index) {
                session.pending = None;
                session.seeking = None;
            }
        }
        self.checkpoint_playlist(cx);
        self.save_library();
        cx.notify();
    }

    pub(super) fn checkpoint_playlist(&mut self, cx: &App) {
        if self.media.as_ref().is_some_and(|media| !media.read(cx).failed())
            && let Some(path) = self.current.clone()
        {
            let status = self.status(cx);
            self.record_playlist(&path, status, true);
        }
    }

    pub(super) fn restore_playlist(&mut self, status: rf_player::PlayerState) -> Option<f64> {
        self.playlist_transport.as_mut()?.restore(status)
    }

    pub(super) fn record_playlist(&mut self, path: &Path, status: rf_player::PlayerState, force: bool) {
        if crate::look::stream::is_network(path) { return; }
        let Some(session) = &mut self.playlist_transport else { return; };
        let Some(playlist) = session.index.and_then(|index| self.library.playlists.get_mut(index)) else { return; };
        if !playlist.save_progress || !session.can_record(status, force) { return; }
        if playlist.update_progress(path, session.row_hint, status) {
            self.save_library();
        }
    }

    pub(super) fn import_playlists(&mut self, cx: &mut Context<Self>) {
        if !self.library_loaded { return; }
        let picker = super::dialogs::open(cx, "Import M3U or M3U8 playlists", false, true, Some(("M3U playlists", "*.m3u;*.m3u8")));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picker.await else { return; };
            let done = cx.background_executor().spawn(async move {
                paths.into_iter().map(|path| {
                    if path.extension().and_then(|s| s.to_str()).is_some_and(|s| s.eq_ignore_ascii_case("m3u") || s.eq_ignore_ascii_case("m3u8")) {
                        read_m3u(&path)
                    } else { Err(invalid("Choose an M3U or M3U8 playlist.")) }
                }).collect::<Vec<_>>()
            }).await;
            let _ = this.update(cx, |this, cx| {
                let before = this.library.playlists.len();
                let mut errors = Vec::new();
                for result in done {
                    match result { Ok(playlist) => this.library.playlists.push(playlist), Err(error) => errors.push(error) }
                }
                let count = this.library.playlists.len() - before;
                this.message = if let Some(error) = errors.first() {
                    Some(format!("Imported {count} playlist(s). {} skipped: {error}", errors.len()).into())
                } else { Some(format!("Imported {count} playlist(s).").into()) };
                if count > 0 {
                    if this.page == Page::Playlists && this.layout.playlist_rename.is_none() && this.layout.playlist_delete.is_none() {
                        this.layout.playlist = Some(before);
                        this.layout.selection = None;
                        this.layout.selected.clear();
                    }
                    this.save_library();
                }
                cx.notify();
            });
        }).detach();
    }

    pub(super) fn add_playlist_files(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(original) = self.library.playlists.get(index).cloned() else { return; };
        let picker = super::dialogs::open(cx, "Add audio or video files to playlist", false, true, None);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picker.await else { return; };
            let _ = this.update(cx, |this, cx| {
                let Some(playlist) = this.library.playlists.get_mut(index) else { return; };
                if playlist.name != original.name || playlist.tracks != original.tracks { return; }
                let before = playlist.tracks.len();
                playlist.tracks.extend(paths.into_iter().filter(|path| media_entry(path)));
                if playlist.tracks.len() == before {
                    this.message = Some("No supported audio or video files selected.".into());
                } else {
                    this.save_library();
                }
                cx.notify();
            });
        }).detach();
    }

    pub(super) fn export_playlist(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(playlist) = self.library.playlists.get(index).cloned() else { return; };
        let directory = playlist.tracks.first().and_then(|p| p.parent()).map(Path::to_path_buf)
            .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from)).unwrap_or_default();
        let name = playlist.name.replace(['<', '>', ':', '"', '/', '\\', '|', '?', '*'], "_");
        let file = format!("{name}.m3u8");
        let picker = super::dialogs::save(cx, "Export playlist", &directory, &file, ("M3U playlists", "*.m3u8;*.m3u"), None);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = picker.await else { return; };
            let result = cx.background_executor().spawn(async move {
                if !path.extension().and_then(|s| s.to_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case("m3u") || s.eq_ignore_ascii_case("m3u8"))
                {
                    return Err(invalid("Use the .m3u or .m3u8 extension."));
                }
                std::fs::write(&path, m3u(&playlist, &path))
            }).await;
            let _ = this.update(cx, |this, cx| {
                this.message = Some(match result {
                    Ok(()) => "Playlist exported.".into(),
                    Err(error) => format!("Playlist export failed: {error}").into(),
                });
                cx.notify();
            });
        }).detach();
    }
}

fn both_in_range(count: usize, row: usize, other: usize) -> bool {
    row < count && other < count && row != other
}

fn moved_index(cursor: usize, row: usize, other: usize) -> usize {
    if cursor == row { other }
    else if row < other && cursor > row && cursor <= other { cursor - 1 }
    else if other < row && cursor >= other && cursor < row { cursor + 1 }
    else { cursor }
}

/// Move a visible row and update the cursor by identity, not by filename.
pub(super) fn move_row<T>(order: &mut [T], cursor: &mut usize, row: usize, other: usize) -> bool {
    if !both_in_range(order.len(), row, other) { return false; }
    if row < other {
        order[row..=other].rotate_left(1);

    } else {
        order[other..=row].rotate_right(1);

    }
    *cursor = moved_index(*cursor, row, other);
    true
}

#[derive(Clone, Debug)]
pub(super) struct RowDrag {
    pub(super) list: Option<usize>,
    pub(super) row: usize,
    pub(super) path: PathBuf,
    pub(super) title: String,
}

impl Render for RowDrag {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = crate::theme::Palette::for_window(window);
        div().px_3().py_2().max_w(px(280.)).truncate().rounded(px(6.))
            .border_1().border_color(p.border).bg(p.card_bg).text_color(p.text).child(self.title.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlists_opt_in_and_continue_independently() {
        let mut show: Playlist = serde_json::from_str(r#"{"name":"Show","tracks":["one.mp4","two.mp4"]}"#).unwrap();
        let legacy: Playlist = serde_json::from_str(r#"["song.mp3"]"#).unwrap();
        assert!(!show.save_progress && !legacy.save_progress);
        let second = Path::new("two.mp4");
        let status = rf_player::PlayerState { position: 9.125, duration: 60., playing: true, ..Default::default() };
        assert!(!show.update_progress(second, 1, status));
        show.save_progress = true;
        let mut another = show.clone();
        assert!(show.update_progress(second, 1, status));
        assert_eq!(show.saved_position(), Some((1, 9125)));
        assert_eq!(another.saved_position(), None);
        assert!(!another.update_progress(Path::new("outside.mp4"), 0, status));
        let reloaded: Playlist = serde_json::from_slice(&serde_json::to_vec(&show).unwrap()).unwrap();
        assert_eq!(reloaded, show);
    }

    #[test]
    fn eof_moves_to_next_item_and_finishing_clears_the_bookmark() {
        let mut show = Playlist::new(vec!["one.mp4".into(), "two.mp4".into()]);
        show.save_progress = true;
        let eof = rf_player::PlayerState { position: 60., duration: 60., ended: true, ..Default::default() };
        assert!(show.update_progress(Path::new("one.mp4"), 0, eof));
        assert_eq!(show.saved_position(), Some((1, 0)));
        assert!(show.update_progress(Path::new("two.mp4"), 1, eof));
        assert_eq!(show.saved_position(), None);
    }

    #[test]
    fn restore_waits_for_playback_and_protects_bookmark_until_seek() {
        let mut active = ProgressSession::new(0, 0, Some(2000));
        let mut state = rf_player::PlayerState { duration: 8., ..Default::default() };
        assert!(active.restore(state).is_none());
        assert!(!active.can_record(state, true));
        state.playing = true;
        assert_eq!(active.restore(state), Some(0.25));
        assert!(!active.can_record(state, true));
        state.position = 2.;
        assert!(active.can_record(state, false));
        assert!(!active.can_record(state, false));
        assert!(active.can_record(state, true));
        let mut restart = ProgressSession::new(0, 0, None);
        assert!(restart.restore(state).is_none());
    }

    #[test]
    fn migrates_legacy_tracks_and_keeps_explicit_name() {
        let old: Playlist = serde_json::from_str(r#"["first.mp3","second.flac"]"#).unwrap();
        assert_eq!((old.name.as_str(), old.tracks.len()), ("first.mp3", 2));
        let renamed = Playlist { name: "Road trip".to_owned(), ..old };
        let new: Playlist = serde_json::from_str(&serde_json::to_string(&renamed).unwrap()).unwrap();
        assert_eq!(new, renamed);
    }

    #[test]
    fn preserves_order_and_unicode_without_importing_server_commands() {
        let source = Path::new("music/list.m3u8");
        let content = "\u{feff}#EXTM3U\r\n#EXTINF:123,title\r\nMúsica.flac\r\ntrack.mp3\nhttps://example.org/a.mp3\n\\\\example.org\\share\\fake.mp3\ntrack.mp3\ncover.png\n";
        let list = parse_m3u(content, source);
        assert_eq!(list.name, "list");
        assert_eq!(list.tracks, ["Música.flac", "track.mp3", "track.mp3"].map(|track| Path::new("music").join(track)));
        assert_eq!(parse_m3u(&m3u(&list, source), source), list);
    }

    #[test]
    fn bulk_selection_follows_playlist_order_and_removes_exact_duplicate_occurrences() {
        let mut p = Playlist::named("Mix".into(), ["a.mp3", "repeat.mp3", "c.mp3", "repeat.mp3", "d.mp3"].map(PathBuf::from).to_vec());
        p.save_progress = true;
        p.progress = Some(Bookmark { row: 3, path:"repeat.mp3".into(), millis:1234 });
        let rows = [4,1,42].into_iter().collect();
        assert_eq!(p.selected_tracks(&rows), ["repeat.mp3","d.mp3"].map(PathBuf::from));
        assert_eq!(p.remove_rows(&rows), 2);
        assert_eq!(p.saved_position(), Some((2,1234)));
        assert_eq!(p.remove_rows(&[2].into_iter().collect()), 1);
        assert_eq!(p.saved_position(), None);
    }

    #[test]
    fn duplicate_preserves_order_and_preferences_but_has_independent_progress() {
        let mut p = Playlist::named("Mix".into(), vec!["a.mp3".into(), "a.mp3".into()]);
        p.save_progress = true;
        p.progress = Some(Bookmark { row:1, path:"a.mp3".into(), millis:1000 });
        let copy = p.duplicate(["mix - copy", "MIX - COPY 2"].map(str::to_owned).into_iter());
        assert_eq!(copy.name, "Mix - Copy 3");
        assert_eq!(copy.tracks,p.tracks);
        assert!(copy.save_progress);
        assert_eq!(copy.saved_position(),None);
        assert_eq!(p.saved_position(),Some((1,1000)));
    }

    #[test]
    fn queue_swap_keeps_exact_active_entry() {
        let mut order = [4, 1, 3, 2];
        let mut cursor = 2;
        assert!(move_row(&mut order, &mut cursor, 0, 3));
        assert_eq!(order, [1, 3, 2, 4]);
        assert_eq!(order[cursor], 3);
        assert!(move_row(&mut order, &mut cursor, 1, 3));
        assert_eq!(order[cursor], 3);
        assert!(move_row(&mut order, &mut cursor, 2, 0));
        assert_eq!(order[cursor], 3);
        assert!(!move_row(&mut order, &mut cursor, 0, 4));
    }
}
