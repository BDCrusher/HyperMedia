//! A bounded gallery viewport independent of the active image.

use std::cell::Cell;
use std::cmp::Ordering;
use std::rc::Rc;
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::ops::Range;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

// Use the same Windows logical filename comparison that Explorer uses for
// number groups (1, 2, 10), with a deterministic tie-break for this session.
#[link(name = "shlwapi")]
unsafe extern "system" {
    fn StrCmpLogicalW(left: *const u16, right: *const u16) -> i32;
}

#[derive(Eq, PartialEq)]
struct FileName(Vec<u16>);

impl FileName {
    fn new(path: &Path) -> Self {
        Self(
            path.file_name()
                .unwrap_or_default()
                .encode_wide()
                .chain([0])
                .collect(),
        )
    }
}

impl Ord for FileName {
    fn cmp(&self, other: &Self) -> Ordering {
        // Both buffers are owned, NUL-terminated strings.
        unsafe { StrCmpLogicalW(self.0.as_ptr(), other.0.as_ptr()) }
            .cmp(&0)
            .then_with(|| self.0.cmp(&other.0))
    }
}

impl PartialOrd for FileName {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PhotoSort {
    #[default]
    Name,
    Modified,
    Size,
    Type,
}

/// Sort by filename (Explorer's logical order), file modification time, or
/// bytes. Read metadata once per item, on the background folder worker.
pub(super) fn sort_files(files: &mut [PathBuf], sort: PhotoSort, descending: bool) {
    files.sort_by_cached_key(|path| {
        let metadata = match sort {
            PhotoSort::Name | PhotoSort::Type => None,
            PhotoSort::Modified | PhotoSort::Size => std::fs::metadata(path).ok(),
        };
        (
            metadata.as_ref().and_then(|data| {
                (sort == PhotoSort::Modified)
                    .then(|| data.modified().ok())
                    .flatten()
            }),
            metadata
                .as_ref()
                .and_then(|data| (sort == PhotoSort::Size).then(|| data.len())),
            (sort == PhotoSort::Type).then(|| path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase()),
            FileName::new(path),
        )
    });
    if descending {
        files.reverse();
    }
}

pub(super) fn name_position(
    files: &[PathBuf],
    path: &Path,
    descending: bool,
) -> Result<usize, usize> {
    let key = FileName::new(path);
    files.binary_search_by(|item| {
        let order = FileName::new(item).cmp(&key);
        if descending { order.reverse() } else { order }
    })
}
/// Keep the common (case-insensitive Windows folder) lookup inexpensive without
/// merging distinct names in a case-sensitive directory.
#[derive(Default)]
pub(super) struct GalleryPositions(HashMap<String, Position>);

enum Position {
    Unique(usize),
    Ambiguous(Vec<usize>),
}

impl GalleryPositions {
    pub(super) fn new(files: &[PathBuf]) -> Self {
        let mut positions = HashMap::with_capacity(files.len());
        for (index, path) in files.iter().enumerate() {
            match positions.entry(super::super::catalog::path_key(path)) {
                Entry::Vacant(entry) => { entry.insert(Position::Unique(index)); }
                Entry::Occupied(mut entry) => match entry.get_mut() {
                    position @ Position::Unique(_) => {
                        let Position::Unique(first) = *position else { unreachable!() };
                        *position = Position::Ambiguous(vec![first, index]);
                    }
                    Position::Ambiguous(indices) => indices.push(index),
                },
            }
        }
        Self(positions)
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    /// For filenames supplied by Explorer/the caller, accept a case alias only
    /// when it identifies exactly one entry. Actual stored marks use exact().
    pub(super) fn get(&self, files: &[PathBuf], path: &Path) -> Option<usize> {
        match self.0.get(&super::super::catalog::path_key(path))? {
            Position::Unique(index) => Some(*index),
            Position::Ambiguous(indices) => indices.iter().copied()
                .find(|&index| files.get(index).is_some_and(|item| item == path)),
        }
    }

    pub(super) fn exact(&self, files: &[PathBuf], path: &Path) -> Option<usize> {
        self.get(files, path)
            .filter(|&index| files.get(index).is_some_and(|item| item == path))
    }
}

/// Use path equality, not a folded string: Windows permits case-sensitive
/// directory namespaces. Do not merge two folders just because their case matches.
pub(super) fn folder_matches(current: Option<&Path>, expected: &Path) -> bool {
    current == Some(expected)
}

pub(super) fn scan_is_current(
    current: Option<&Path>, current_generation: u64, expected: &Path, scan_generation: u64,
) -> bool {
    current_generation == scan_generation && folder_matches(current, expected)
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(in crate::look::media) enum GallerySize {
    Compact,
    #[default]
    Standard,
    Large,
}
impl GallerySize {
    pub(super) fn pitch(self) -> f32 {
        match self { Self::Compact => 56., Self::Standard => 76., Self::Large => 112. }
    }
    pub(super) fn preview_height(self) -> f32 {
        match self { Self::Compact => 30., Self::Standard => 40., Self::Large => 68. }
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(in crate::look::media) struct ViewerPreferences {
    pub(in crate::look::media) gallery_size: GallerySize,
    pub(in crate::look::media) gallery_layout: GalleryLayout,
    pub(in crate::look::media) filenames: bool,
    pub(in crate::look::media) fullscreen_gallery: bool,
    pub(in crate::look::media) slideshow_secs: u64,
    pub(in crate::look::media) slideshow_loop: bool,
    pub(in crate::look::media) slideshow_countdown: bool,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(in crate::look::media) enum GalleryLayout {
    Top,
    #[default]
    Bottom,
    Left,
    Right,
}
impl GalleryLayout {
    pub(super) fn vertical(self) -> bool { matches!(self, Self::Left | Self::Right) }
}

impl Default for ViewerPreferences {
    fn default() -> Self {
        Self { gallery_size: GallerySize::Standard, gallery_layout: GalleryLayout::Bottom, filenames: true, fullscreen_gallery: true,
            slideshow_secs: 3, slideshow_loop: true, slideshow_countdown: true }
    }
}
impl ViewerPreferences {
    pub(super) fn load(path: &Path) -> Self {
        let mut prefs: Self = std::fs::File::open(path).ok()
            .and_then(|file| {
                use std::io::Read as _;
                let mut bytes = Vec::new();
                file.take(4097).read_to_end(&mut bytes).ok()?;
                if bytes.len() > 4096 { return None; }
                serde_json::from_slice(&bytes).ok()
            }).unwrap_or_default();
        prefs.slideshow_secs = prefs.slideshow_secs.clamp(1, 120);
        prefs
    }
    pub(super) fn save(self, path: &Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&temp, serde_json::to_vec_pretty(&self)?)?;
        std::fs::rename(temp, path)?;
        Ok(())
    }
}
const MAX_VISIBLE_TILES: usize = 64;

pub(super) const TILE_GAP: f32 = 2.;

/// Keep small sets centered; distribute the remainder across a full row so
/// the first and last thumbnail meet the edges, even at fractional DPI.
pub(super) fn horizontal_tile_width(width: f32, pitch: f32, visible: usize) -> f32 {
    let nominal = pitch - TILE_GAP;
    if visible == 0 || visible < ((width / pitch).floor() as usize).clamp(1, MAX_VISIBLE_TILES) {
        nominal
    } else {
        ((width - (visible - 1) as f32 * TILE_GAP) / visible as f32).max(1.0)
    }
}

#[derive(Default)]
pub(super) struct GalleryScrollPosition {
    // None tracks the selected image. Manual scrolling pins the viewport instead.
    first: Cell<Option<usize>>,
    pending_tiles: Cell<f32>,
}

impl GalleryScrollPosition {
    pub(super) fn seek(&self, first: usize) {
        self.first.set(Some(first));
        self.pending_tiles.set(0.);
    }

    pub(super) fn index(&self, fallback: usize, limit: usize) -> usize {
        self.first.get().unwrap_or(fallback).min(limit)
    }
}

#[derive(Default)]
pub(super) struct PhotoGallery {
    position: Rc<GalleryScrollPosition>,
    pub(super) tile_size: GallerySize,
}

impl PhotoGallery {
    pub(super) fn follow_selection(&mut self) {
        self.position.first.set(None);
        self.position.pending_tiles.set(0.);
    }

    pub(super) fn scrollbar_position(&self) -> Rc<GalleryScrollPosition> {
        self.position.clone()
    }

    pub(super) fn reanchor(
        &mut self,
        previous: &[PathBuf],
        next_len: usize,
        locate: impl FnOnce(&Path, usize) -> usize,
    ) {
        if let Some(anchor) = self.position.first.get().and_then(|first| previous.get(first)) {
            let index = locate(anchor, self.position.first.get().unwrap_or_default());
            self.position.seek(index.min(next_len.saturating_sub(1)));
            self.position.pending_tiles.set(0.);
        }
    }

    pub(super) fn range(&self, selected: usize, count: usize, width: f32) -> Range<usize> {
        let slots = ((width / self.tile_size.pitch()).floor() as usize)
            .clamp(1, MAX_VISIBLE_TILES)
            .min(count);
        let first = self.position.index(selected.saturating_sub(slots / 2), count - slots);
        first..first + slots
    }

    /// Scroll by signed tile units; retain small trackpad movements until a tile moves.
    /// Return whether the visible thumbnail demand changed.
    pub(super) fn scroll(&mut self, selected: usize, count: usize, width: f32, tiles: f32) -> bool {
        if !tiles.is_finite() || tiles == 0. {
            return false;
        }
        let visible = self.range(selected, count, width);
        let limit = count - visible.len();
        if (visible.start == 0 && tiles < 0.) || (visible.start == limit && tiles > 0.) {
            self.position.pending_tiles.set(0.);
            return false;
        }

        let pending = (self.position.pending_tiles.get() + tiles).clamp(-512., 512.);
        let step = pending.trunc() as isize;
        let next = visible.start.saturating_add_signed(step).min(limit);
        self.position.pending_tiles.set(if (next == 0 && pending < 0.) || (next == limit && pending > 0.) {
            0.
        } else {
            pending.fract()
        });
        if next == visible.start {
            return false;
        }
        self.position.first.set(Some(next));
        true
    }
}

impl PhotoGallery {
    pub(super) fn reveal(&mut self, index: usize, active: usize, count: usize, width: f32) {
        let visible = self.range(active, count, width);
        if visible.is_empty() || visible.contains(&index) {
            return;
        }
        let start = if index < visible.start {
            index
        } else {
            index + 1 - visible.len()
        };
        self.position.seek(start.min(count - visible.len()));
    }
}

#[derive(Default)]
pub(super) struct GallerySelection {
    mark: Option<HashSet<PathBuf>>,
    anchor: Option<PathBuf>,
    cursor: Option<PathBuf>,
    // Valid only while the filesystem order and exact contiguous mark are unchanged.
    range_mark: Option<(usize, Range<usize>)>,
}

impl GallerySelection {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(super) fn clear_mark(&mut self) -> bool {
        self.anchor = self.cursor.clone();
        self.range_mark = None;
        self.mark.take().is_some()
    }

    pub(super) fn focused(&self, file: &Path, is_active: bool) -> bool {
        self.cursor
            .as_deref()
            .map_or(is_active, |cursor| cursor == file)
    }

    pub(super) fn selected(&self, file: &Path, is_active: bool) -> bool {
        self.mark
            .as_ref()
            .map_or(is_active, |set| set.contains(file))
    }

    pub(super) fn has_mark(&self) -> bool {
        self.mark.is_some()
    }

    pub(super) fn count(&self) -> usize {
        self.mark.as_ref().map_or(0, HashSet::len)
    }

    pub(super) fn paths(&self, files: &[PathBuf]) -> Vec<PathBuf> {
        let Some(set) = &self.mark else {
            return Vec::new();
        };
        files
            .iter()
            .filter(|file| set.contains(*file))
            .cloned()
            .collect()
    }

    pub(super) fn cursor(&self) -> Option<&Path> {
        self.cursor.as_deref()
    }

    pub(super) fn retain(&mut self, mut present: impl FnMut(&Path) -> bool) {
        self.range_mark = None;
        if let Some(set) = &mut self.mark {
            set.retain(|file| present(file));
        }
        if self.anchor.as_deref().is_some_and(|file| !present(file)) {
            self.anchor = None;
        }
        if self.cursor.as_deref().is_some_and(|file| !present(file)) {
            self.cursor = None;
        }
    }

    pub(super) fn all(&mut self, files: &[PathBuf], cursor: usize) {
        self.range_mark = None;
        self.mark = Some(files.iter().cloned().collect());
        self.cursor = files.get(cursor).cloned();
        self.anchor = self.cursor.clone();
    }

    pub(super) fn point(&mut self, old_cursor: Option<&Path>, file: &Path, preserve_anchor: bool) {
        if !preserve_anchor {
            self.anchor = Some(file.to_owned());
        } else if self.anchor.is_none() {
            self.anchor = old_cursor.map(Path::to_owned);
        }
        self.cursor = Some(file.to_owned());
    }

    pub(super) fn select_range(
        &mut self,
        files: &[PathBuf],
        current: usize,
        target: usize,
        additive: bool,
    ) {
        if target >= files.len() {
            return;
        }
        let anchor = self.anchor.get_or_insert_with(|| {
            self.cursor.clone().unwrap_or_else(|| {
                files.get(current).unwrap_or(&files[target]).clone()
            })
        });
        let previous = self.range_mark.take();
        let first = previous
            .as_ref()
            .map(|(index, _)| *index)
            .filter(|&index| files.get(index) == Some(anchor))
            .or_else(|| files.iter().position(|file| file == anchor))
            .unwrap_or(target);
        let range = first.min(target)..first.max(target) + 1;
        let set = self.mark.get_or_insert_with(HashSet::new);
        if additive {
            set.extend(files[range].iter().cloned());
        } else {
            // A Shift-arrow in a large selection normally changes just one edge.
            // Avoid rebuilding the marked paths, or scanning all names for the anchor.
            if let Some((_, old)) = previous.filter(|(_, old)| {
                old.end <= files.len() && old.start < range.end && range.start < old.end
            }) {
                let shared_start = old.start.max(range.start);
                let shared_end = old.end.min(range.end);
                for file in files[old.start..shared_start]
                    .iter()
                    .chain(&files[shared_end..old.end])
                {
                    set.remove(file);
                }
                set.extend(files[range.start..shared_start].iter().cloned());
                set.extend(files[shared_end..range.end].iter().cloned());
            } else {
                set.clear();
                set.extend(files[range.clone()].iter().cloned());
            }
            self.range_mark = Some((first, range));
        }
        self.cursor = Some(files[target].clone());
    }

    pub(super) fn toggle(&mut self, active: Option<&Path>, target: &Path) {
        self.range_mark = None;
        let set = self
            .mark
            .get_or_insert_with(|| active.map(Path::to_owned).into_iter().collect());
        if !set.remove(target) {
            set.insert(target.to_owned());
        }
        self.cursor = Some(target.to_owned());
        self.anchor = self.cursor.clone();
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_rows_keep_nominal_width_while_full_rows_fill_to_both_edges() {
        for width in [360_f32, 570., 1094., 1173., 1920.5] {
            for pitch in [56., 76., 112.] {
                let slots = (width / pitch).floor() as usize;
                let tile = horizontal_tile_width(width, pitch, slots);
                let measured = slots as f32 * tile + (slots - 1) as f32 * TILE_GAP;
                assert!((measured - width).abs() < 0.001);
                assert_eq!(horizontal_tile_width(width, pitch, slots - 1), pitch - TILE_GAP);
            }
        }
    }

    #[test]
    fn configurable_tile_size_keeps_a_bounded_viewport() {
        let mut gallery = PhotoGallery::default();
        assert_eq!(gallery.range(500, 1000, 560.), 497..504);
        gallery.tile_size = GallerySize::Compact;
        assert_eq!(gallery.range(500, 1000, 560.), 495..505);
        gallery.tile_size = GallerySize::Large;
        assert_eq!(gallery.range(500, 1000, 560.), 498..503);
        assert_eq!(gallery.range(999, 1000, 560.), 995..1000);
        assert_eq!(gallery.range(2, 3, 560.), 0..3);
        assert!(gallery.scroll(500, 1000, 560., 1.));
        assert_eq!(gallery.range(500, 1000, 560.), 499..504);
    }

    #[test]
    fn file_type_sort_groups_case_insensitively_then_sorts_logical_names() {
        let mut files = ["10.PNG", "2.png", "1.jpg", "2.JPG"].map(PathBuf::from);
        sort_files(&mut files, PhotoSort::Type, false);
        assert_eq!(files, ["1.jpg", "2.JPG", "2.png", "10.PNG"].map(PathBuf::from));
        sort_files(&mut files, PhotoSort::Type, true);
        assert_eq!(files, ["10.PNG", "2.png", "2.JPG", "1.jpg"].map(PathBuf::from));
    }

    #[test]
    fn distinct_case_folders_and_stale_scans_are_kept_separate() {
        let upper = Path::new(r"C:\Pictures\Trip");
        let lower = Path::new(r"C:\Pictures\trip");
        assert!(folder_matches(Some(upper), upper));
        assert!(!folder_matches(Some(upper), lower));
        assert!(!folder_matches(None, lower));
        assert!(scan_is_current(Some(upper), 5, upper, 5));
        assert!(!scan_is_current(Some(lower), 5, upper, 5));
        // Returning to the original directory must not accept its first scan.
        assert!(!scan_is_current(Some(upper), 7, upper, 5));
    }

    #[test]
    fn follows_active_image_and_fills_either_folder_edge() {
        let gallery = PhotoGallery::default();
        assert_eq!(gallery.range(2, 1974, 1920.), 0..25);
        assert_eq!(gallery.range(500, 1974, 1920.), 488..513);
        assert_eq!(gallery.range(1973, 1974, 1920.), 1949..1974);
        assert_eq!(gallery.range(1, 3, 1920.), 0..3);
        assert_eq!(gallery.range(500, 1974, 500.), 497..503);
        assert_eq!(gallery.range(0, 0, 500.), 0..0);
        assert_eq!(gallery.range(500, 1974, 100_000.).len(), 64);
    }

    #[test]
    fn scroll_can_leave_selection_far_outside_view_then_follow_again() {
        let mut gallery = PhotoGallery::default();
        assert!(gallery.scroll(500, 1974, 500., 100.));
        assert_eq!(gallery.range(500, 1974, 500.), 597..603);
        assert!(!gallery.range(500, 1974, 500.).contains(&500));
        gallery.follow_selection();
        assert_eq!(gallery.range(501, 1974, 500.), 498..504);
    }

    #[test]
    fn accumulates_trackpad_deltas_and_reverses_immediately_at_limits() {
        let mut gallery = PhotoGallery::default();
        for _ in 0..3 {
            assert!(!gallery.scroll(0, 10, 380., 0.25));
        }
        assert!(gallery.scroll(0, 10, 380., 0.25));
        assert_eq!(gallery.range(0, 10, 380.), 1..6);
        assert!(gallery.scroll(0, 10, 380., 100.5));
        assert_eq!(gallery.range(0, 10, 380.), 5..10);
        assert!(!gallery.scroll(0, 10, 380., 20.));
        assert!(gallery.scroll(0, 10, 380., -1.));
        assert_eq!(gallery.range(0, 10, 380.), 4..9);
        assert!(!gallery.scroll(0, 10, 760., 4.));
        assert_eq!(gallery.range(0, 10, 760.), 0..10);
        assert!(!gallery.scroll(0, 10, 380., f32::NAN));
    }

    #[test]
    fn gallery_path_lookup_preserves_distinct_case_and_rejects_ambiguous_aliases() {
        let mut files = ["frame 10.png", "Frame 2.png", "frame 2.png", "frame 11.png"].map(PathBuf::from);
        for descending in [false, true] {
            sort_files(&mut files, PhotoSort::Name, descending);
            let positions = GalleryPositions::new(&files);
            for spelling in ["Frame 2.png", "frame 2.png"] {
                let path = Path::new(spelling);
                let located = positions.get(&files, path).unwrap();
                assert_eq!(files[located], path);
                assert_eq!(positions.exact(&files, path), Some(located));
                assert_eq!(name_position(&files, path, descending), Ok(located));
            }
            assert!(positions.get(&files, Path::new("FRAME 2.png")).is_none());
            let alias = Path::new("FRAME 10.PNG");
            let located = positions.get(&files, alias).unwrap();
            assert_eq!(files[located], Path::new("frame 10.png"));
            assert!(positions.exact(&files, alias).is_none());
        }
    }

    #[test]
    fn marked_case_distinct_files_only_retain_surviving_exact_names() {
        let files = ["Frame.png", "frame.png", "Other.png"].map(PathBuf::from);
        let mut selection = GallerySelection::default();
        selection.all(&files, 0);
        let updated = ["frame.png", "Other.png"].map(PathBuf::from);
        let positions = GalleryPositions::new(&updated);
        selection.retain(|path| positions.exact(&updated, path).is_some());
        assert_eq!(selection.count(), 2);
        assert_eq!(selection.paths(&updated), updated);
        assert!(selection.cursor().is_none());
    }

    #[test]
    fn windows_logical_order_and_insertion_point() {
        let mut files: Vec<_> = ["Photo 20.jpg", "photo 10.jpg", "photo 2.jpg", "photo 1.jpg"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        sort_files(&mut files, PhotoSort::Name, false);
        assert_eq!(
            files,
            ["photo 1.jpg", "photo 2.jpg", "photo 10.jpg", "Photo 20.jpg"].map(PathBuf::from)
        );
        assert_eq!(
            name_position(&files, Path::new("photo 10.jpg"), false),
            Ok(2)
        );
        assert_eq!(
            name_position(&files, Path::new("photo 3.jpg"), false),
            Err(2)
        );
    }

    #[test]
    fn live_update_keeps_the_browsed_anchor_or_its_successor() {
        let old: Vec<_> = ["1.jpg", "3.jpg", "4.jpg", "5.jpg", "6.jpg"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let new: Vec<_> = ["0.jpg", "1.jpg", "3.jpg", "4.jpg", "5.jpg", "6.jpg"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let mut gallery = PhotoGallery::default();
        assert!(gallery.scroll(0, old.len(), 152., 1.));
        assert_eq!(gallery.range(0, old.len(), 152.).start, 1);
        gallery.reanchor(&old, new.len(), |anchor, _| {
            name_position(&new, anchor, false).unwrap_or_else(|index| index)
        });
        assert_eq!(gallery.range(0, new.len(), 152.).start, 2);
        let mut after_delete = new.clone();
        after_delete.remove(2);
        gallery.reanchor(&new, after_delete.len(), |anchor, _| {
            name_position(&after_delete, anchor, false).unwrap_or_else(|index| index)
        });
        assert_eq!(
            &after_delete[gallery.range(0, after_delete.len(), 152.).start],
            Path::new("4.jpg")
        );
    }

    #[test]
    fn size_date_and_reverse_are_deterministic() {
        let dir =
            std::env::temp_dir().join(format!("directlook-gallery-sort-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("photo 10.png");
        let b = dir.join("photo 2.png");
        let c = dir.join("photo 3.png");
        for (path, bytes, time) in [
            (&a, &b"XX"[..], 5),
            (&b, &b"Z"[..], 10),
            (&c, &b"YYY"[..], 2),
        ] {
            std::fs::write(path, bytes).unwrap();
            let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(time))
                .unwrap();
        }
        let mut files = vec![a.clone(), b.clone(), c.clone()];
        sort_files(&mut files, PhotoSort::Size, false);
        assert_eq!(files, [b.clone(), a.clone(), c.clone()]);
        sort_files(&mut files, PhotoSort::Modified, false);
        assert_eq!(files, [c.clone(), a.clone(), b.clone()]);
        sort_files(&mut files, PhotoSort::Modified, true);
        assert_eq!(files, [b.clone(), a.clone(), c.clone()]);
        sort_files(&mut files, PhotoSort::Name, true);
        assert_eq!(files, [a, c, b]);
        assert_eq!(
            name_position(&files, &dir.join("photo 4.png"), true),
            Err(1)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn gallery_keyboard_reveal_preserves_position_until_needed() {
        let mut gallery = PhotoGallery::default();
        assert_eq!(gallery.range(2, 20, 380.), 0..5);
        gallery.reveal(4, 2, 20, 380.);
        assert_eq!(gallery.range(2, 20, 380.), 0..5);
        gallery.reveal(5, 2, 20, 380.);
        assert_eq!(gallery.range(2, 20, 380.), 1..6);
        gallery.reveal(19, 2, 20, 380.);
        assert_eq!(gallery.range(2, 20, 380.), 15..20);
    }

    #[test]
    fn large_gallery_shift_range_grows_and_shrinks_in_both_directions() {
        let files: Vec<_> = (0..50_000)
            .map(|i| PathBuf::from(format!("Synthetic photo {i}.png")))
            .collect();
        let mut selection = GallerySelection::default();
        let anchor = 25_000;
        selection.select_range(&files, anchor, 49_900, false);
        for edge in (49_900..50_000).rev() {
            selection.select_range(&files, anchor, edge, false);
            assert_eq!(selection.count(), edge - anchor + 1);
            assert!(selection.selected(&files[edge], false));
            if edge + 1 < files.len() {
                assert!(!selection.selected(&files[edge + 1], false));
            }
        }
        selection.select_range(&files, anchor, 0, false);
        assert_eq!(selection.count(), anchor + 1);
        selection.select_range(&files, anchor, 2, false);
        assert_eq!(selection.paths(&files), files[2..=anchor]);
    }

    #[test]
    fn shift_selection_recovers_after_reordering_and_noncontiguous_marks() {
        let mut files = ["a", "b", "c", "d", "e"].map(PathBuf::from);
        let mut selection = GallerySelection::default();
        selection.select_range(&files, 1, 3, false);
        selection.retain(|_| true);
        files.reverse();
        selection.select_range(&files, 1, 4, false);
        assert_eq!(selection.paths(&files), files[3..=4]);
        selection.toggle(None, &files[0]);
        selection.select_range(&files, 0, 1, true);
        assert_eq!(selection.paths(&files), [files[0].clone(), files[1].clone(), files[3].clone(), files[4].clone()]);
        selection.select_range(&files, 0, 2, false);
        assert_eq!(selection.paths(&files), files[..=2]);
    }

    #[test]
    fn ctrl_toggle_range_and_refresh_keep_the_expected_files() {
        let files = ["a", "b", "c", "d", "e"].map(PathBuf::from);
        let mut selection = GallerySelection::default();
        assert!(selection.selected(&files[0], true));
        assert_eq!(selection.count(), 0);
        selection.toggle(Some(&files[0]), &files[2]);
        assert_eq!(
            selection.paths(&files),
            [files[0].clone(), files[2].clone()]
        );
        selection.select_range(&files, 0, 4, false);
        assert_eq!(selection.paths(&files), files[2..5]);
        selection.select_range(&files, 0, 1, false);
        assert_eq!(selection.paths(&files), files[1..3]);
        selection.retain(|file| file != files[2]);
        assert_eq!(selection.paths(&files), files[1..2]);
        assert!(selection.clear_mark());
        assert!(selection.paths(&files).is_empty());
        assert!(selection.selected(&files[0], true));
    }
}
