use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, atomic::AtomicBool};
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{FileKind, Page, file_kind};

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Folders {
    music: Vec<PathBuf>,
    pictures: Vec<PathBuf>,
    videos: Vec<PathBuf>,
}

impl Folders {
    pub(super) fn get(&self, page: Page) -> &[PathBuf] {
        match page {
            Page::Music => &self.music,
            Page::Images => &self.pictures,
            Page::Videos => &self.videos,
            _ => &[],
        }
    }

    fn get_mut(&mut self, page: Page) -> &mut Vec<PathBuf> {
        match page {
            Page::Music => &mut self.music,
            Page::Images => &mut self.pictures,
            Page::Videos => &mut self.videos,
            _ => unreachable!("not a media folder page"),
        }
    }

    pub(super) fn add(&mut self, page: Page, path: PathBuf) {
        let folders = self.get_mut(page);
        if !folders.iter().any(|existing| path_key(existing) == path_key(&path)) {
            folders.push(path);
        }
    }

    pub(super) fn remove(&mut self, page: Page, index: usize) {
        let folders = self.get_mut(page);
        if index < folders.len() {
            folders.remove(index);
        }
    }
}

#[derive(Default)]
pub(super) struct MediaIndex {
    pub(super) music: Vec<PathBuf>,
    pub(super) pictures: Vec<PathBuf>,
    pub(super) videos: Vec<PathBuf>,
    pub(super) video_folders: BTreeMap<PathBuf, Vec<PathBuf>>,
    pub(super) roots: Folders,
    pub(super) unreadable: usize,
    scan_errors: BTreeMap<Page, usize>,
    pub(super) optional: BTreeMap<Page, std::collections::BTreeSet<&'static str>>,
}

pub(super) fn path_key(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_lowercase()
}

/// A single directory only. Used to scope image navigation and remembered folder browsing.
pub(super) fn image_children(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new(); };
    let mut files: Vec<_> = entries.flatten()
        .filter(|entry| entry.file_type().is_ok_and(|ty| ty.is_file() && !ty.is_symlink()))
        .map(|entry| entry.path())
        .filter(|path| file_kind(path) == FileKind::Image)
        .collect();
    files.sort_by_cached_key(|path| (path.file_name().unwrap_or_default().to_string_lossy().to_lowercase(), path.clone()));
    files
}

/// Avoid automatically retaining remote shares, volume roots or non-file paths.
pub(super) fn ordinarily_rememberable_image_dir(dir: &Path) -> bool {
    use std::path::{Component, Prefix};
    matches!(dir.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        && dir.parent().is_some()
}

fn roots_for(home: &Path, known: Option<PathBuf>, name: &str, one_drive: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();
    for path in known.into_iter().chain(std::iter::once(home.join(name))).chain(one_drive.map(|root| root.join(name))) {
        if seen.insert(path_key(&path)) {
            roots.push(path);
        }
    }
    roots
}

fn defaults() -> Folders {
    use rf_win::KnownFolder;
    // An isolated portable QA run can substitute fixtures without reading the user's collections.
    let fixture = std::env::var_os("DIRECTLOOK_MEDIA_TEST_LIBRARY").map(PathBuf::from);
    let home = fixture.clone().or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from)).unwrap_or_default();
    let known = |folder: KnownFolder| if fixture.is_some() { None } else { folder.path() };
    let one_drive = home.join("OneDrive");
    let mut pictures = roots_for(&home, known(KnownFolder::Pictures), "Pictures", Some(&one_drive));
    if fixture.is_none()
        && let Some(drive) = std::env::var_os("OneDrive")
    {
        pictures.push(PathBuf::from(drive).join("Pictures"));
    }
    Folders {
        music: roots_for(&home, known(KnownFolder::Music), "Music", None),
        pictures,
        videos: roots_for(&home, known(KnownFolder::Videos), "Videos", None),
    }
}

fn unique_roots(roots: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen_roots = HashSet::new();
    roots.into_iter().filter(|path| path.is_absolute() && seen_roots.insert(path_key(path))).collect()
}

fn collect(roots: Vec<PathBuf>, kind: FileKind) -> (Vec<PathBuf>, Vec<PathBuf>, usize) {
    let roots = unique_roots(roots);
    let mut seen_dirs = HashSet::new();
    let mut seen_files = HashSet::new();
    let mut files = Vec::new();
    let mut unreadable = 0;
    for root in &roots {
        let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        let mut pending = vec![root.clone()];
        while let Some(dir) = pending.pop() {
            // Resolve aliases once per root; do not follow junctions below it.
            let relative = dir.strip_prefix(root).unwrap_or(Path::new(""));
            let key = path_key(&canonical.join(relative));
            let key = key.trim_start_matches(r"\\?\").trim_end_matches('\\').to_string();
            if !seen_dirs.insert(key.clone()) {
                continue;
            }
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) => {
                    if e.kind() != std::io::ErrorKind::NotFound || &dir != root { unreadable += 1; }
                    continue;
                }
            };
            for entry in entries {
                let Ok(entry) = entry else { unreadable += 1; continue; };
                let Ok(ty) = entry.file_type() else { unreadable += 1; continue; };
                let path = entry.path();
                if ty.is_symlink() {
                    continue;
                }
                if ty.is_dir() {
                    // OneDrive directories may be reparse points without being links.
                    if !entry.metadata().is_ok_and(|md| md.file_attributes() & 0x400 != 0 && fs::read_link(&path).is_ok()) {
                        pending.push(path);
                    }
                } else if ty.is_file()
                    && (if kind == FileKind::Image { file_kind(&path) }
                        else { super::mp4_kind::refresh_kind(&path).unwrap_or_else(|| file_kind(&path)) }) == kind
                    && (kind != FileKind::Video || super::is_video(&path))
                    && seen_files.insert(format!("{key}\\{}", entry.file_name().to_string_lossy().to_lowercase()))
                {
                    files.push(path);
                }
            }
        }
    }
    files.sort_by_cached_key(|path| (path.file_name().unwrap_or_default().to_string_lossy().to_lowercase(), path_key(path)));
    (roots, files, unreadable)
}

pub(super) struct CatalogSection {
    roots: Vec<PathBuf>,
    pub(super) files: Vec<PathBuf>,
    groups: BTreeMap<PathBuf, Vec<PathBuf>>,
    unreadable: usize,
    optional: std::collections::BTreeSet<&'static str>,
}

pub(super) fn section_roots(extra: &Folders, page: Page) -> Vec<PathBuf> {
    let mut roots = defaults();
    unique_roots(std::mem::take(roots.get_mut(page)).into_iter().chain(extra.get(page).iter().cloned()))
}

pub(super) fn scan_section(extra: Folders, page: Page) -> CatalogSection {
    let roots = section_roots(&extra, page);
    let kind = match page {
        Page::Music => FileKind::Music,
        Page::Images => FileKind::Image,
        Page::Videos => FileKind::Video,
        _ => unreachable!("not a catalog page"),
    };
    let (roots, files, unreadable) = collect(roots, kind);
    make_section(page, roots, files, unreadable)
}

fn make_section(page: Page, roots: Vec<PathBuf>, files: Vec<PathBuf>, unreadable: usize) -> CatalogSection {
    let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
    if page == Page::Videos {
        for path in &files {
            if let Some(parent) = path.parent() {
                groups.entry(parent.to_path_buf()).or_default().push(path.clone());
            }
        }
    }
    let optional = files.iter().filter_map(|file| super::formats::additional(&super::Probe::ext_of(file)).map(|(_, label)| label)).collect();
    CatalogSection { roots, files, groups, unreadable, optional }
}

// Separate, regenerable state: never modifies the user's media-library configuration.
#[derive(Serialize, Deserialize)]
struct MusicSnapshot {
    roots: Vec<PathBuf>,
    files: Vec<PathBuf>,
}

const MUSIC_SNAPSHOT_LIMIT: u64 = 8 * 1024 * 1024;

fn read_limited<T: serde::de::DeserializeOwned>(file: &Path, limit: u64) -> Option<T> {
    use std::io::Read;
    let handle = fs::File::open(file).ok()?;
    if handle.metadata().ok()?.len() > limit { return None; }
    let mut bytes = Vec::new();
    handle.take(limit + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > limit { return None; }
    serde_json::from_slice(&bytes).ok()
}

fn write_cache<T: Serialize>(file: &Path, value: &T, limit: u64) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() as u64 > limit { return Ok(()); }
    if fs::metadata(file).is_ok_and(|m| m.len() == bytes.len() as u64)
        && fs::read(file).is_ok_and(|old| old == bytes)
    {
        return Ok(());
    }
    let temporary = file.with_extension(format!("{}.tmp", std::process::id()));
    if let Some(dir) = file.parent() { fs::create_dir_all(dir)?; }
    fs::write(&temporary, bytes)?;
    fs::rename(temporary, file)
}

pub(super) fn load_music_snapshot(extra: &Folders, file: &Path, tags: &Path) -> Option<(CatalogSection, MusicTags)> {
    let roots = section_roots(extra, Page::Music);
    let (files, cached) = read_music_snapshot(&roots, file, tags)?;
    Some((make_section(Page::Music, roots, files, 0), cached))
}

fn read_music_snapshot(roots: &[PathBuf], file: &Path, tags: &Path) -> Option<(Vec<PathBuf>, MusicTags)> {
    let snapshot: MusicSnapshot = read_limited(file, MUSIC_SNAPSHOT_LIMIT)?;
    if snapshot.roots != roots { return None; }
    let mut previous: HashMap<PathBuf, (FileStamp, TrackTags)> =
        read_limited(tags, TAG_CACHE_LIMIT).unwrap_or_default();
    let mut cached = MusicTags::default();
    // No per-file metadata calls on this path. The real scan still reconciles drops and edits.
    for path in &snapshot.files {
        super::mp4_kind::remember_music(path);
        if let Some((_, tags)) = previous.remove(path) {
            cached.tracks.insert(path.clone(), tags);
        }
    }
    cached.build_groups(&snapshot.files);
    Some((snapshot.files, cached))
}

pub(super) fn save_music_snapshot(file: &Path, section: &CatalogSection) {
    if section.unreadable != 0 { return; }
    let result = write_cache(file, &MusicSnapshot {
        roots: section.roots.clone(),
        files: section.files.clone(),
    }, MUSIC_SNAPSHOT_LIMIT);
    if let Err(error) = result { log::warn!("DirectLook could not cache music library: {error}"); }
}

impl MediaIndex {
    pub(super) fn set_section(&mut self, page: Page, result: CatalogSection) {
        *self.roots.get_mut(page) = result.roots;
        self.scan_errors.insert(page, result.unreadable);
        self.unreadable = self.scan_errors.values().sum();
        self.optional.insert(page, result.optional);
        match page {
            Page::Music => self.music = result.files,
            Page::Images => self.pictures = result.files,
            Page::Videos => {
                self.videos = result.files;
                self.video_folders = result.groups;
            }
            _ => unreachable!("not a catalog page"),
        }
    }
}

pub(super) fn thumbnail(path: &Path, size: u32) -> Option<rf_win::thumbs::Bgra> {
    if file_kind(path) == FileKind::Music
        && let Some(artwork) = crate::look::viewers::music_art::embedded(path, size)
    {
        rf_core::diagnostics::label("thumb.backend", "embedded music cover");
        return Some(artwork);
    }
    let frame = if file_kind(path) == FileKind::Image {
        // Do not depend on Explorer's cache or a registered Shell thumbnail provider for PNGs.
        // The existing image/WIC decoder tries the shell only as a last resort.
        rf_win::look::decode::decode_thumbnail(path, size).ok()?
    } else {
        // Shell artwork is shared between square and wide cards: retain its old resolution.
        let _span = rf_core::diagnostics::Span::new("thumb.shell_artwork_decode_and_copy");
        let output = rf_win::thumbs::picture_only(path, super::thumb_cache::THUMB_MAX)?;
        rf_core::diagnostics::label("thumb.backend", "Windows shell artwork");
        output
    };
    let size = super::thumb_cache::THUMB_MAX;
    if frame.width <= size && frame.height <= size { return Some(frame); }
    // Shell providers may return oversized artwork. Enforce the cache's per-image bound.
    let source = image::RgbaImage::from_raw(frame.width, frame.height, frame.data)?;
    let side = frame.width.max(frame.height) as u64;
    let scale = |n: u32| ((n as u64 * size as u64 / side) as u32).max(1);
    let _span = rf_core::diagnostics::Span::new("thumb.shell_artwork_resize_cpu");
    let resized = image::imageops::thumbnail(&source, scale(frame.width), scale(frame.height));
    Some(rf_win::thumbs::Bgra { width: resized.width(), height: resized.height(), data: resized.into_raw() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_is_recursive_sorted_and_deduplicated() {
        let fixture = std::env::temp_dir().join(format!("directlook-library-{}", std::process::id()));
        let folder = fixture.join("sub");
        fs::create_dir_all(&folder).unwrap();
        for path in [folder.join("Zebra.MP4"), fixture.join("a.webm"), fixture.join("b.txt"), folder.join("c.png")] {
            fs::write(path, []).unwrap();
        }
        let (_, videos, unreadable) = collect(vec![fixture.clone(), folder.clone(), fixture.clone()], FileKind::Video);
        assert_eq!(unreadable, 0);
        assert_eq!(videos, [fixture.join("a.webm"), folder.join("Zebra.MP4")]);
        assert_eq!(collect(vec![fixture.clone()], FileKind::Image).1, [folder.join("c.png")]);
    }

    #[test]
    fn warm_music_snapshot_reads_tags_without_accessing_media_and_detects_root_changes() {
        let dir = std::env::temp_dir().join(format!("directlook-snapshot-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let snapshot_path = dir.join("snapshot.json");
        let tags_path = dir.join("tags.json");
        let roots = [dir.join("music")];
        let paths = [roots[0].join("not-on-disk.flac"), roots[0].join("also-not-on-disk.mp3")];
        let section = make_section(Page::Music, roots.to_vec(), paths.to_vec(), 0);
        save_music_snapshot(&snapshot_path, &section);
        let data = HashMap::from([
            (paths[0].clone(), (FileStamp { bytes: 10, modified: 20 }, TrackTags {
                album: "Album".into(), artist: "A; B".into(), ..TrackTags::default()
            })),
            (dir.join("obsolete.flac"), (FileStamp { bytes: 2, modified: 1 }, TrackTags {
                album: "Old".into(), ..TrackTags::default()
            })),
        ]);
        write_cache(&tags_path, &data, TAG_CACHE_LIMIT).unwrap();
        let (ordered, cached) = read_music_snapshot(&roots, &snapshot_path, &tags_path).unwrap();
        assert_eq!(ordered, paths);
        assert_eq!(cached.tracks.len(), 1);
        assert_eq!(cached.albums[&("album".into(), "a; b".into())].paths, paths[..1]);
        assert_eq!(cached.artists[&("a".into(), String::new())].paths, paths[..1]);
        assert_eq!(cached.artists[&("b".into(), String::new())].paths, paths[..1]);
        assert!(read_music_snapshot(&[dir.join("different")], &snapshot_path, &tags_path).is_none());
        assert!(read_limited::<MusicSnapshot>(&snapshot_path, 10).is_none());
    }

    #[test]
    fn identical_album_names_are_separate_and_compilation_order_uses_disc_and_track() {
        let paths = [PathBuf::from("Z.mp3"), PathBuf::from("B.mp3"), PathBuf::from("A.mp3"), PathBuf::from("Other.mp3")];
        let mut music = MusicTags::default();
        for (i, p) in paths.iter().enumerate() {
            music.tracks.insert(p.clone(), TrackTags {
                title: format!("Track {i}"), album: "Greatest Hits".into(),
                artist: if i <= 2 {format!("Performer {i}")} else {"Another band".into()},
                album_artist: if i <= 2 {"Various Artists".into()} else {String::new()},
                disc: Some([2, 1, 1, 1][i]), track: Some([1, 3, 2, 1][i]),
                genre: if i % 2 == 0 {"Rock; Jazz".into()} else {"rock".into()}, ..TrackTags::default()
            });
        }
        music.build_groups(&paths);
        assert_eq!(music.albums.len(), 2);
        assert_eq!(music.albums[&("greatest hits".into(),"various artists".into())].paths, [paths[2].clone(),paths[1].clone(),paths[0].clone()]);
        assert_eq!(music.genres.keys().map(String::as_str).collect::<Vec<_>>(), ["jazz", "rock"]);
        music.retain_paths(&paths[3..]);
        assert_eq!(music.albums.len(), 1);
        assert_eq!(music.artists.len(), 1);
        assert_eq!(music.genres.len(), 1);
        assert_eq!(part_number("02/12"), Some(2));
        assert_eq!(part_number(" 0 "), None);
    }

    #[test]
    fn benchmark_warm_snapshot_vs_recursive_discovery() {
        use std::time::Instant;
        let fixture = std::env::temp_dir().join(format!("directlook-bench-{}", std::process::id()));
        let roots = vec![fixture.join("music")];
        for album in 0..60 {
            let folder = roots[0].join(format!("Album {album:02}"));
            fs::create_dir_all(&folder).unwrap();
            for track in 0..60 {
                fs::write(folder.join(format!("Track {track:02}.flac")), []).unwrap();
            }
        }
        let snapshot = fixture.join("snapshot.json");
        let tags = fixture.join("tags.json");
        let (_, files, errors) = collect(roots.clone(), FileKind::Music);
        assert_eq!((files.len(), errors), (3600, 0));
        save_music_snapshot(&snapshot, &make_section(Page::Music, roots.clone(), files.clone(), errors));
        let mut walks = Vec::new();
        let mut warms = Vec::new();
        for _ in 0..7 {
            let scan = Instant::now();
            let out = collect(roots.clone(), FileKind::Music);
            walks.push(scan.elapsed().as_micros());
            let start = Instant::now();
            let (warm, _) = read_music_snapshot(&roots, &snapshot, &tags).unwrap();
            warms.push(start.elapsed().as_micros());
            assert_eq!(warm, out.1);
        }
        walks.sort_unstable();
        warms.sort_unstable();
        println!("3600 synthetic music files, median 7 iterations: recursive discovery={}µs, snapshot={}µs", walks[3], warms[3]);
        // Reconcile a deleted and a new file on the same roots rather than trusting the cache.
        let missing = fs::metadata(&snapshot).unwrap().modified().unwrap();
        save_music_snapshot(&snapshot, &make_section(Page::Music, roots.clone(), files.clone(), 0));
        assert_eq!(missing, fs::metadata(&snapshot).unwrap().modified().unwrap());
        fs::remove_file(&files[0]).unwrap();
        let new_file = roots[0].join("A new song.mp3");
        fs::write(&new_file, []).unwrap();
        let (_, rescanned, errors) = collect(roots.clone(), FileKind::Music);
        assert!(!rescanned.contains(&files[0]));
        assert!(rescanned.contains(&new_file));
        save_music_snapshot(&snapshot, &make_section(Page::Music, roots.clone(), rescanned.clone(), errors));
        assert_eq!(read_music_snapshot(&roots, &snapshot, &tags).unwrap().0, rescanned);
    }

    #[test]
    fn home_and_redirected_picture_roots_are_both_included() {
        let home = Path::new(r"C:\Users\Test");
        let redirected = home.join("OneDrive").join("Pictures");
        let roots = roots_for(home, Some(redirected.clone()), "Pictures", Some(&home.join("OneDrive")));
        assert_eq!(roots, [redirected, home.join("Pictures")]);
    }
}

#[derive(Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct TrackTags {
    pub(super) title: String,
    pub(super) album: String,
    pub(super) artist: String,
    pub(super) album_artist: String,
    pub(super) track: Option<u16>,
    pub(super) disc: Option<u16>,
    pub(super) duration_ms: Option<u64>,
    pub(super) year: String,
    pub(super) genre: String,
}

impl TrackTags {
    pub(super) fn album_owner(&self) -> &str {
        if !self.album_artist.is_empty() { &self.album_artist } else { &self.artist }
    }

    pub(super) fn disc_track(&self) -> (u16, u16) {
        (self.disc.unwrap_or(1), self.track.unwrap_or(u16::MAX))
    }

    pub(super) fn genres(&self) -> impl Iterator<Item = &str> {
        self.genre.split(';').map(str::trim).filter(|s| !s.is_empty())
    }
}

fn part_number(text: &str) -> Option<u16> {
    text.trim().split(['/', ' ']).next()?.parse::<u16>().ok().filter(|&v| v > 0)
}

pub(super) type GroupKey = (String, String);

#[derive(Default)]
pub(super) struct MusicGroup {
    pub(super) name: String,
    pub(super) owner: String,
    pub(super) paths: Vec<PathBuf>,
}

impl MusicGroup {
    pub(super) fn label(&self) -> String {
        if self.owner.is_empty() { self.name.clone() } else { format!("{} · {}", self.name, self.owner) }
    }
}

#[derive(Default)]
pub(super) struct MusicTags {
    pub(super) tracks: HashMap<PathBuf, TrackTags>,
    pub(super) albums: BTreeMap<GroupKey, MusicGroup>,
    pub(super) artists: BTreeMap<GroupKey, MusicGroup>,
    pub(super) genres: BTreeMap<String, String>,
    pub(super) album_keys: Vec<GroupKey>,
    pub(super) artist_keys: Vec<GroupKey>,
    pub(super) album_covers: Vec<PathBuf>,
    pub(super) artist_covers: Vec<PathBuf>,
    groups_loaded: bool,
    group_build_us: u64,
}

impl MusicTags {
    fn build_groups(&mut self, paths: &[PathBuf]) {
        let started = std::time::Instant::now();
        self.albums.clear();
        self.artists.clear();
        self.genres.clear();
        for path in paths {
            let Some(tags) = self.tracks.get(path) else { continue; };
            if !tags.album.is_empty() {
                let owner = tags.album_owner();
                // Album titles are not unique. Album-artist tags keep compilations together.
                let key = (tags.album.to_lowercase(), owner.to_lowercase());
                self.albums.entry(key).or_insert_with(|| MusicGroup {
                    name: tags.album.clone(), owner: owner.to_owned(), paths: Vec::new(),
                }).paths.push(path.clone());
            }
            let mut seen = HashSet::new();
            for artist in tags.artist.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                let key = artist.to_lowercase();
                if seen.insert(key.clone()) {
                    self.artists.entry((key, String::new())).or_insert_with(|| MusicGroup {
                        name: artist.to_owned(), ..Default::default()
                    }).paths.push(path.clone());
                }
            }
            for genre in tags.genres() {
                self.genres.entry(genre.to_lowercase()).or_insert_with(|| genre.to_owned());
            }
        }
        for group in self.albums.values_mut() {
            let tracks = &self.tracks;
            group.paths.sort_by_cached_key(|p| {
                let tag = &tracks[p];
                (tag.disc_track(), tag.title.to_lowercase(), path_key(p))
            });
        }
        self.album_keys = self.albums.keys().cloned().collect();
        self.artist_keys = self.artists.keys().cloned().collect();
        self.album_covers = self.albums.values().filter_map(|g| g.paths.first().cloned()).collect();
        self.artist_covers = self.artists.values().filter_map(|g| g.paths.first().cloned()).collect();
        self.groups_loaded = true;
        self.group_build_us = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
        rf_core::diagnostics::count("ui.music_group_builds", 1);
        rf_core::diagnostics::gauge("ui.music_group_build_us", self.group_build_us);
        self.report_groups();
    }

    fn report_groups(&self) {
        if !rf_core::diagnostics::enabled() { return; }
        let paths: usize = self.albums.values().chain(self.artists.values()).map(|g| g.paths.len()).sum();
        rf_core::diagnostics::gauge("ui.music_group_paths", paths as u64);
        rf_core::diagnostics::gauge("ui.music_groups_loaded", u64::from(self.groups_loaded));
        rf_core::diagnostics::gauge("ui.music_tag_tracks", self.tracks.len() as u64);
    }

    pub(super) fn sync_groups(&mut self, paths: &[PathBuf], required: bool) {
        // Keep expensive or unmeasured catalogs resident. Only discard known-cheap derived data.
        if required || paths.len() > 8192 {
            if !self.groups_loaded { self.build_groups(paths); }
        } else if self.groups_loaded && self.group_build_us <= 25_000 {
            self.albums = BTreeMap::new();
            self.artists = BTreeMap::new();
            self.genres = BTreeMap::new();
            self.album_keys = Vec::new();
            self.artist_keys = Vec::new();
            self.album_covers = Vec::new();
            self.artist_covers = Vec::new();
            self.groups_loaded = false;
            rf_core::diagnostics::count("ui.music_group_releases", 1);
        }
        self.report_groups();
    }

    pub(super) fn retain_paths(&mut self, paths: &[PathBuf]) {
        let valid: HashSet<&PathBuf> = paths.iter().collect();
        self.tracks.retain(|path, _| valid.contains(path));
        if self.groups_loaded { self.build_groups(paths); } else { self.report_groups(); }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct FileStamp { bytes: u64, modified: u64 }

pub(super) fn file_stamp(path: &Path) -> Option<FileStamp> {
    let info = fs::symlink_metadata(path).ok()?;
    if rf_win::propcols::is_online_only(info.file_attributes()) { return None; }
    Some(FileStamp { bytes: info.file_size(), modified: info.last_write_time() })
}

const TAG_CACHE_LIMIT: u64 = 16 * 1024 * 1024;

pub(super) fn music_tags(paths: Vec<PathBuf>, cancel: &AtomicBool, cache: Option<PathBuf>) -> MusicTags {
    use rf_win::propcols::{SystemSource, read_batch};
    use std::sync::atomic::Ordering::Relaxed;
    let mut previous: HashMap<PathBuf, (FileStamp, TrackTags)> = cache.as_deref()
        .and_then(|file| read_limited(file, TAG_CACHE_LIMIT)).unwrap_or_default();
    let mut grouped = MusicTags::default();
    let mut stamps = HashMap::new();
    let mut pending = Vec::new();
    for path in &paths {
        if cancel.load(Relaxed) { return grouped; }
        let Ok(info) = fs::metadata(path) else { continue; };
        if rf_win::propcols::is_online_only(info.file_attributes()) { continue; }
        let stamp = FileStamp { bytes: info.file_size(), modified: info.last_write_time() };
        if let Some((old, tags)) = previous.remove(path) && old == stamp {
            grouped.tracks.insert(path.clone(), tags);
        } else {
            pending.push((path.clone(), path.clone()));
        }
        stamps.insert(path.clone(), stamp);
    }
    let hits = grouped.tracks.len();
    let misses = pending.len();
    let src = SystemSource::new(std::time::Duration::from_millis(140));
    let names = ["System.Title", "System.Music.AlbumTitle", "System.Music.Artist", "System.Media.Year", "System.Music.Genre",
        "System.Music.AlbumArtist", "System.Music.TrackNumber", "System.Music.PartOfSet", "System.Media.Duration"].map(Arc::<str>::from);
    let _ = read_batch(&src, pending, &names, cancel, |path, cells| {
        let Ok(cells) = cells else { return; };
        let value = |i: usize| cells.get(i).map_or("", |c| c.text.as_ref()).trim().to_string();
        let raw_number = |i: usize| match cells.get(i).map(|c| &c.value) {
            Some(rf_core::propcols::PropValue::Int(n)) if *n > 0 => Some(*n as u64),
            _ => None,
        };
        let tags = TrackTags { title: value(0), album: value(1), artist: value(2), year: value(3), genre: value(4),
            album_artist: value(5), track: raw_number(6).and_then(|v| u16::try_from(v).ok()).or_else(|| part_number(&value(6))),
            disc: part_number(&value(7)), duration_ms: raw_number(8).map(|v| (v / 10_000).max(1)) };
        grouped.tracks.insert(path, tags);
    });
    grouped.build_groups(&paths);
    if !cancel.load(Relaxed) {
        log::info!("DirectLook music cache: hits={hits}, misses={misses}");
        if (misses > 0 || !previous.is_empty()) && let Some(file) = cache {
            let snapshot: HashMap<_, _> = grouped.tracks.iter().filter_map(|(path, tags)| Some((path, (stamps.get(path)?, tags)))).collect();
            if let Err(error) = write_cache(&file, &snapshot, TAG_CACHE_LIMIT) {
                log::warn!("DirectLook could not cache music tags: {error}");
            }
        }
    }
    grouped
}


#[cfg(test)]
mod lazy_group_cache_tests {
    use super::*;
    #[test]
    fn released_groups_rebuild_exact_and_follow_index_removals() {
        let paths:Vec<_>=(0..24).map(|i|PathBuf::from(format!("track-{i:02}.m4a"))).collect();
        let mut music=MusicTags::default();
        for (i,p) in paths.iter().enumerate() {
            music.tracks.insert(p.clone(), TrackTags { title:format!("song {i}"), album:format!("Album {}",i/6), artist:format!("Artist {};Guest",i/12), album_artist:format!("Artist {}",i/12), track:Some((i%6+1) as u16), genre:"Rock; Folk".into(), ..Default::default() });
        }
        let fingerprint=|m:&MusicTags| {
            let albums:Vec<_>=m.albums.iter().map(|(k,g)|(k.clone(),g.label(),g.paths.clone())).collect();
            let artists:Vec<_>=m.artists.iter().map(|(k,g)|(k.clone(),g.label(),g.paths.clone())).collect();
            (albums,artists,m.genres.clone(),m.album_keys.clone(),m.artist_keys.clone(),m.album_covers.clone(),m.artist_covers.clone())
        };
        music.build_groups(&paths);
        let expected=fingerprint(&music);
        music.group_build_us=1; // deterministically exercise the cheap path
        music.sync_groups(&paths,false);
        assert!(!music.groups_loaded && music.albums.is_empty() && music.artists.is_empty());
        assert_eq!(music.tracks.len(),24);
        music.sync_groups(&paths,true);
        assert_eq!(fingerprint(&music),expected);
        music.group_build_us=1;
        music.sync_groups(&paths,false);
        music.retain_paths(&paths[..12]);
        assert!(!music.groups_loaded && music.tracks.len()==12);
        music.sync_groups(&paths[..12],true);
        assert_eq!(music.albums.values().map(|g|g.paths.len()).sum::<usize>(),12);
        assert_eq!(music.artists.values().map(|g|g.paths.len()).sum::<usize>(),24); // two artists per track
        music.group_build_us=25_001;
        music.sync_groups(&paths[..12],false);
        assert!(music.groups_loaded);
    }
}
