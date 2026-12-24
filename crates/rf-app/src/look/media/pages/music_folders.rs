//! An on-demand view of real Music directories. It does not change the Songs index.
use super::*;
use std::{fs, io, os::windows::fs::MetadataExt};

const ENTRY_LIMIT: usize = 60_000;
const DEPTH_LIMIT: usize = 64;
const REPARSE_POINT: u32 = 0x400;

#[derive(Default)]
pub(super) struct Browser {
    pub(super) stack: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
    pub(super) files: Vec<PathBuf>,
    scan: Option<Task<()>>,
    create: Option<Task<()>>,
    error: Option<String>,
}

impl Browser {
    pub(super) fn audio_file_for_row(&self, row: usize) -> Option<&PathBuf> {
        row.checked_sub(self.dirs.len()).and_then(|i| self.files.get(i))
    }
}

struct Listing {
    dirs: Vec<PathBuf>,
    files: Vec<PathBuf>,
    clipped: bool,
}

fn entry_key(path: &Path) -> (String, PathBuf) {
    (path.file_name().unwrap_or_default().to_string_lossy().to_lowercase(), path.to_path_buf())
}

fn is_folder_alias(path: &Path, attributes: u32) -> bool {
    attributes & REPARSE_POINT != 0 && fs::read_link(path).is_ok()
}

fn scan_folder(path: &Path, is_media: impl Fn(&Path) -> bool) -> io::Result<Listing> {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let mut clipped = false;
    for (i, entry) in fs::read_dir(path)?.enumerate() {
        if i >= ENTRY_LIMIT { clipped = true; break; }
        let Ok(entry) = entry else { continue; };
        let Ok(kind) = entry.file_type() else { continue; };
        let full = entry.path();
        if kind.is_symlink() { continue; }
        if kind.is_dir() {
            if entry.metadata().is_ok_and(|m| !is_folder_alias(&full, m.file_attributes())) {
                dirs.push(full);
            }
        } else if kind.is_file() && is_media(&full) {
            files.push(full);
        }
    }
    dirs.sort_by_cached_key(|p| entry_key(p));
    files.sort_by_cached_key(|p| entry_key(p));
    Ok(Listing { dirs, files, clipped })
}

fn valid_name(raw: &str) -> Result<&str, &'static str> {
    if raw.trim().is_empty() || raw == "." || raw == ".." {
        return Err("Enter a folder name.");
    }
    if raw.ends_with([' ', '.']) || raw.encode_utf16().count() > 255
        || raw.chars().any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
    {
        return Err("Use one folder name, without reserved characters or a trailing dot or space.");
    }
    let stem = raw.split('.').next().unwrap_or(raw).trim_end().to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ["COM", "LPT"].iter().any(|prefix| stem.strip_prefix(prefix).is_some_and(|n|
            matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")))
    {
        return Err("Windows reserves that folder name.");
    }
    Ok(raw)
}

/// Resolve the selected parent against the current library and derive a bounded breadcrumb.
/// Checking the resolved location prevents a link from creating outside the chosen library.
fn location(roots: &[PathBuf], parent: &Path) -> io::Result<(PathBuf, Vec<PathBuf>)> {
    let resolved = fs::canonicalize(parent)?;
    if !resolved.is_dir() { return Err(io::Error::other("Choose an existing folder.")); }
    let mut best = None;
    for root in roots {
        let Ok(real_root) = fs::canonicalize(root) else { continue; };
        let mut rp = resolved.components();
        let mut count = 0usize;
        let matches = real_root.components().all(|c| {
            count += 1;
            rp.next().is_some_and(|other| super::super::catalog::path_key(Path::new(other.as_os_str()))
                == super::super::catalog::path_key(Path::new(c.as_os_str())))
        });
        if !matches || best.as_ref().is_some_and(|(length, _)| *length >= count) { continue; }
        let mut stack = vec![root.clone()];
        let mut here = root.clone();
        for item in rp {
            if let std::path::Component::Normal(name) = item {
                here.push(name); stack.push(here.clone());
            }
        }
        if stack.len() <= DEPTH_LIMIT { best = Some((count, stack)); }
    }
    best.map(|(_, stack)| (resolved, stack))
        .ok_or_else(|| io::Error::other("Choose a folder inside an existing Music library location."))
}

fn create_child(roots: &[PathBuf], parent: &Path, name: &str) -> io::Result<(PathBuf, Vec<PathBuf>)> {
    let name = valid_name(name).map_err(io::Error::other)?;
    let (real, stack) = location(roots, parent)?;
    fs::create_dir(real.join(name)).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists { io::Error::other("A file or folder already uses that name.") }
        else { e }
    })?;
    Ok((parent.join(name), stack))
}

impl MediaApp {
    fn open_music_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.layout.music_folders.stack.len() >= DEPTH_LIMIT { return; }
        let before = self.navigation_location(); self.layout.music_folders.stack.push(path); self.record_location_change(before);
        self.refresh_music_folders(cx);
    }

    pub(super) fn refresh_music_folders(&mut self, cx: &mut Context<Self>) {
        let dir = self.layout.music_folders.stack.last().cloned();
        let roots = super::super::catalog::section_roots(&self.library.folders, Page::Music);
        let expected = dir.clone();
        let pending = cx.background_spawn(async move {
            if let Some(path) = dir {
                let _ = location(&roots, &path)?;
                scan_folder(&path, |p| super::super::mp4_kind::refresh_kind(p)
                    .unwrap_or_else(|| file_kind(p)) == FileKind::Music)
            } else {
                let mut dirs: Vec<_> = roots.into_iter().filter(|p| p.is_dir()).collect();
                dirs.sort_by_cached_key(|p| entry_key(p));
                Ok(Listing { dirs, files: Vec::new(), clipped: false })
            }
        });
        let b = &mut self.layout.music_folders;
        b.dirs.clear(); b.files.clear(); b.error = None;
        self.reset_catalog_page();
        self.layout.music_folders.scan = Some(cx.spawn(async move |this, cx| {
            let result = pending.await;
            let _ = this.update(cx, |this, cx| {
                let b = &mut this.layout.music_folders;
                if b.stack.last() != expected.as_ref() { return; }
                b.scan = None;
                match result {
                    Ok(items) => {
                        b.dirs = items.dirs;
                        b.files = items.files;
                        if items.clipped { b.error = Some("Only the first 60,000 folder entries are shown.".into()); }
                    }
                    Err(e) => b.error = Some(format!("Could not read this folder: {e}")),
                }
                this.rebuild_music_rows();
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn music_folder_up(&mut self, cx: &mut Context<Self>) {
        let before = self.navigation_location(); if self.layout.music_folders.stack.pop().is_some() { self.record_location_change(before); self.refresh_music_folders(cx); }
    }

    fn new_music_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.library_loaded || self.layout.music_folders.create.is_some() { return; }
        if let Some(parent) = self.layout.music_folders.stack.last().cloned() {
            self.prompt_music_folder(parent, window, cx);
            return;
        }
        let owner = crate::look::window::hwnd_of(window);
        let recv = crate::look::media::dialogs::select_one(
            cx, "Choose a parent inside your Music library", None, None, owner,
        );
        self.layout.music_folders.create = Some(cx.spawn_in(window, async move |this, cx| {
            let selection = recv.await.ok().and_then(Result::ok).flatten();
            let _ = this.update_in(cx, |this, window, cx| {
                this.layout.music_folders.create = None;
                if this.page == Page::Music && this.layout.music == MusicTab::Folders
                    && let Some(parent) = selection
                {
                    this.prompt_music_folder(parent, window, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn prompt_music_folder(&mut self, parent: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let app = cx.entity().downgrade();
        let shown = format!("Create a real folder inside {}.", parent.display());
        let button = crate::prompt::Button::new("Create folder", crate::prompt::Kind::Primary, move |value, _, cx| {
            let value = value.unwrap_or_default();
            let name = valid_name(&value)?.to_owned();
            let parent = parent.clone();
            let _ = app.update(cx, |this, cx| {
                let roots = super::super::catalog::section_roots(&this.library.folders, Page::Music);
                let job = cx.background_spawn(async move { create_child(&roots, &parent, &name) });
                let expected = this.layout.music_folders.stack.clone();
                this.layout.music_folders.create = Some(cx.spawn(async move |this, cx| {
                    let result = job.await;
                    let _ = this.update(cx, |this, cx| {
                        this.layout.music_folders.create = None;
                        this.message = Some(match result {
                            Ok((path, stack)) => {
                                if this.page == Page::Music && this.layout.music == MusicTab::Folders
                                    && this.layout.music_folders.stack == expected
                                {
                                    let before = this.navigation_location(); this.layout.music_folders.stack = stack; this.record_location_change(before);
                                    this.refresh_music_folders(cx);
                                }
                                format!("Created {}.", file_name(&path))
                            }
                            Err(e) => format!("Could not create the folder: {e}"),
                        }.into());
                        cx.notify();
                    });
                }));
                cx.notify();
            });
            Ok(())
        });
        crate::prompt::show("New music folder", Some(shown), Some(("".into(), "Folder name".into())),
            vec![button, crate::prompt::Button::cancel()], window, cx);
    }

    pub(super) fn music_folder_page(&self, width: f32, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let b = &self.layout.music_folders;
        let mut toolbar = h_flex().items_center().flex_wrap().gap_2()
            .child(press_button("music-folder-back", self, cx).small().ghost()
                .accessibility_label("Back to parent folder").child(icons::labelled(L::ArrowLeft, "Back"))
                .disabled(b.stack.is_empty()).on_click(cx.listener(|this, _, _, cx| this.music_folder_up(cx))))
            .child(press_button("music-folder-root", self, cx).small().ghost().label("Library folders")
                .on_click(cx.listener(|this, _, _, cx| {
                    let before = this.navigation_location(); this.layout.music_folders.stack.clear(); this.record_location_change(before);
                    this.refresh_music_folders(cx);
                })));
        for (i, path) in b.stack.iter().enumerate().rev().take(5).collect::<Vec<_>>().into_iter().rev() {
            toolbar = toolbar.child(icons::symbol(L::ChevronRight, px(12.))).child(
                press_button(("music-folder-crumb", i), self, cx).small().ghost().label(file_name(path))
                    .tooltip(path.to_string_lossy().into_owned())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let before = this.navigation_location(); this.layout.music_folders.stack.truncate(i + 1); this.record_location_change(before);
                        this.refresh_music_folders(cx);
                    })));
        }
        toolbar = toolbar.child(div().flex_1()).child(
            press_button("new-music-folder", self, cx).small().child(icons::labelled(L::Plus, "New folder"))
                .accessibility_label("New folder").disabled(!self.library_loaded || b.create.is_some())
                .on_click(cx.listener(|this, _, window, cx| this.new_music_folder(window, cx))));
        if !b.files.is_empty() {
            toolbar = toolbar.child(press_button("play-music-folder", self, cx).small()
                .accessibility_label("Play this folder").child(icons::labelled(L::Play, "Play folder"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.shuffle = false;
                    this.play_music_library_at(0, cx);
                })));
        }
        if !b.files.is_empty() {
            toolbar = toolbar.child(self.select_button(Page::Music, "select-folder-songs", true, cx));
        }
        let count = b.dirs.len() + b.files.len();
        let mut page = v_flex().flex_1().min_h_0().gap_3().child(toolbar);
        if self.layout.selection == Some(Page::Music) {
            page = page.child(self.selection_toolbar(p, cx));
        }
        if let Some(warning) = b.error.clone() {
            page = page.child(secondary(warning, p));
        }
        if let Some(path) = b.stack.last() {
            page = page.child(secondary(path.to_string_lossy().into_owned(), p).truncate());
        }
        if b.scan.is_some() {
            return page.child(empty(L::Folder, "Reading music folders", "Looking at this folder only.", p)).into_any_element();
        }
        if count == 0 {
            return if b.stack.is_empty() {
                page.child(empty(L::Folder, "No music folders yet", "Add an existing folder to your Music library to browse it here.", p))
            } else {
                page.child(empty(L::Folder, "No subfolders or music", "Supported files and subfolders appear here.", p))
            }.into_any_element();
        }
        let depth = b.stack.len();
        page.when(self.lyrics_pack_available() && !b.files.is_empty(), |d| d.child(self.lyrics_status_header(p)))
            .child(uniform_list("music-folder-rows", count, cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
            let b = &this.layout.music_folders;
            range.filter_map(|i| {
                if let Some(path) = b.dirs.get(i).cloned() {
                    return Some(v_flex().h(px(46.)).child(h_flex().id(("music-folder-item", i))
                        .h(px(44.)).w_full().gap_3().px_3().items_center().cursor_pointer()
                        .rounded(px(5.)).bg(p.tile_bg).hover(move |row| row.bg(p.hover))
                        .role(Role::Button).aria_label(format!("Open folder {}", file_name(&path)))
                        .child(Icon::new(L::Folder).size(px(17.)).text_color(p.accent))
                        .child(div().text_sm().min_w_0().truncate().child(file_name(&path)))
                        .children((depth == 0).then(|| secondary(path.to_string_lossy().into_owned(), p).truncate()))
                        .child(div().flex_1()).child(icons::symbol(L::ChevronRight, px(13.)))
                        .on_click(cx.listener(move |this, _, _, cx| this.open_music_folder(path.clone(), cx))))
                        .into_any_element());
                }
                let row = i.checked_sub(b.dirs.len())?;
                let path = b.files.get(row)?.clone();
                Some(v_flex().h(px(46.)).child(this.media_row(("music-folder-track", row), path.clone(),
                    Target::Recent(path), row, width < 520., p, cx)).into_any_element())
            }).collect::<Vec<_>>()
        })).when(self.lyrics_pack_available(), |list| list.with_decoration(super::LyricsRows { app: cx.entity().downgrade(), folders: true }))
            .track_scroll(&self.layout.catalog_scroll).w_full().flex_1().min_h_0()).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    fn fixture() -> PathBuf {
        let path = std::env::temp_dir().join(format!("directlook-music-folders-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir(&path).unwrap();
        path
    }

    #[test]
    fn rejects_multi_component_reserved_and_trailing_windows_names() {
        for name in ["", ".", "..", "foo/bar", "foo\\bar", "C:escape", "COM1.mp3", "Lpt¹", "nul.abc", "end.", "end ", "a\nb"] {
            assert!(valid_name(name).is_err(), "accepted {name:?}");
        }
        for name in ["OPUS", "2026 mixes", "JP · 世界", "COM12"] { assert_eq!(valid_name(name), Ok(name)); }
        assert!(valid_name(&"x".repeat(256)).is_err());
    }

    #[test]
    fn lists_nested_and_empty_directories_without_recursing_for_playback() {
        let root = fixture();
        let opus = root.join("OPUS");
        fs::create_dir(&opus).unwrap();
        fs::create_dir(root.join("Empty")).unwrap();
        fs::write(opus.join("Nested.opus"), b"fixture").unwrap();
        fs::write(root.join("Z.opus"), b"fixture").unwrap();
        fs::write(root.join("a.opus"), b"fixture").unwrap();
        fs::write(root.join("detail.png"), b"fixture").unwrap();
        let identify = |f: &Path| f.extension().is_some_and(|e| e == "opus");
        let listing = scan_folder(&root, identify).unwrap();
        assert_eq!(listing.dirs, [root.join("Empty"), opus.clone()]);
        assert_eq!(listing.files, [root.join("a.opus"), root.join("Z.opus")]);
        assert!(scan_folder(&root.join("Empty"), identify).unwrap().files.is_empty());
        assert_eq!(scan_folder(&opus, identify).unwrap().files, [opus.join("Nested.opus")]);
        fs::remove_file(opus.join("Nested.opus")).unwrap();
        for n in ["Z.opus","a.opus","detail.png"] { fs::remove_file(root.join(n)).unwrap(); }
        fs::remove_dir(root.join("Empty")).unwrap();
        fs::remove_dir(opus).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn creates_one_new_directory_under_the_most_specific_registered_root_only() {
        let root = fixture();
        let sibling = root.join("Music Other");
        let music = root.join("Music");
        let library = music.join("Live");
        fs::create_dir(&music).unwrap();
        fs::create_dir(&library).unwrap();
        fs::create_dir(&sibling).unwrap();
        fs::write(library.join("existing"), b"keep").unwrap();
        let roots = [music.clone(), library.clone()];
        assert!(create_child(&roots, &sibling, "Escape").is_err());
        assert!(create_child(&roots, &library, "existing").is_err());
        assert!(create_child(&roots, &library, "../Escape").is_err());
        let (created, stack) = create_child(&roots, &library, "New Folder").unwrap();
        assert_eq!(stack, [library.clone()]);
        assert_eq!(created, library.join("New Folder"));
        assert!(created.is_dir());
        assert!(!sibling.join("Escape").exists());
        assert_eq!(fs::read(library.join("existing")).unwrap(), b"keep");
        fs::remove_file(library.join("existing")).unwrap();
        for p in [created, library, music, sibling, root] { fs::remove_dir(p).unwrap(); }
    }
}
