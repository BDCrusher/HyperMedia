//! Compact, resolution-aware cache for the DirectLook catalog, not the full-size viewer.
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

pub(super) const THUMB_MAX: u32 = 256;
pub(super) const KEYS: usize = 96;
const REUSE_BYTES: usize = 12 * 1024 * 1024;

pub(super) fn side(logical_side: f32, scale: f32) -> u32 {
    (logical_side * scale).ceil().clamp(1., THUMB_MAX as f32) as u32
}

/// A file can occur more than once in user queues. Keep its first occurrence and
/// count only distinct visible items before the bounded prefetch tail.
pub(super) fn demand(paths: Vec<PathBuf>, visible: usize) -> (Vec<PathBuf>, usize) {
    let mut seen = HashSet::with_capacity(KEYS);
    let mut desired = Vec::with_capacity(paths.len().min(KEYS));
    let mut visible_keys = 0;
    for (index, path) in paths.into_iter().enumerate() {
        if seen.insert(path.clone()) {
            desired.push(path);
            visible_keys += usize::from(index < visible);
            if desired.len() == KEYS { break; }
        }
    }
    (desired, visible_keys)
}

struct ColdThumb { width:u32, height:u32, pixels:usize, compressed:Vec<u8> }
struct Entry<T, S> {
    cold: Option<ColdThumb>,
    side: u32,
    bytes: usize,
    value: Option<T>,
    stamp: S,
}

pub(super) struct Cache<T, S> {
    entries: HashMap<PathBuf, Entry<T, S>>,
    order: VecDeque<PathBuf>,
    bytes: usize,
}

impl<T, S: Copy> Cache<T, S> {
    pub(super) fn new() -> Self {
        Self { entries: HashMap::new(), order: VecDeque::new(), bytes: 0 }
    }

    pub(super) fn get(&self, path: &Path) -> Option<&T> {
        self.entries.get(path)?.value.as_ref()
    }

    pub(super) fn mark_visible(&mut self, paths: &[PathBuf]) {
        // One pass over the small reuse cache. Prefetch must not promote a tile
        // above a thumbnail that the user actually saw.
        self.order.retain(|path| !paths.contains(path));
        self.order.extend(paths.iter().filter(|&path| self.entries.contains_key(path)).cloned());
    }

    pub(super) fn footprint(&self) -> (usize, usize) {
        (self.entries.len(), self.bytes)
    }

    pub(super) fn ready(&self, path: &Path, side: u32) -> bool {
        self.entries.get(path).is_some_and(|entry| entry.side >= side)
    }

    pub(super) fn stamp(&self, path: &Path) -> Option<S> {
        self.entries.get(path).map(|entry| entry.stamp)
    }

    pub(super) fn stamps(&self) -> impl Iterator<Item = (&Path, S)> {
        self.entries.iter().map(|(path, entry)| (path.as_path(), entry.stamp))
    }

    pub(super) fn insert(&mut self, path: PathBuf, side: u32, stamp: S, image: Option<(T, usize)>) -> Option<T>
    where
        S: PartialEq,
    {
        if let Some(old) = self.entries.get_mut(&path)
            && image.is_none()
            && old.stamp == stamp
        {
            // A provider that cannot produce a larger thumbnail should not erase the smaller one.
            old.side = old.side.max(side);
            return None;
        }
        let retired = self.remove(&path);
        let (value, bytes) = image.map_or((None, 0), |(value, bytes)| (Some(value), bytes));
        self.bytes += bytes;
        self.order.push_back(path.clone());
        self.entries.insert(path, Entry { side, bytes, value, stamp, cold: None });
        retired
    }

    pub(super) fn remove(&mut self, path: &Path) -> Option<T> {
        let old = self.entries.remove(path)?;
        self.order.retain(|existing| existing != path);
        self.bytes -= old.bytes;
        old.value
    }

    pub(super) fn trim(&mut self, wanted: &[PathBuf]) -> Vec<T> {
        let mut retired = Vec::new();
        while self.bytes > REUSE_BYTES || self.entries.len() > KEYS {
            let Some(path) = self.order.iter().find(|path| !wanted.contains(path)).cloned() else { break };
            if let Some(value) = self.remove(&path) { retired.push(value); }
        }
        // Keep the active viewport/prefetch intact at high DPI. With at most KEYS active
        // thumbnails of up to THUMB_MAX square, the worst case remains 24 MiB of CPU pixels.
        retired
    }
}

pub(super) fn cold_enabled()->bool {
    static COLD:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
    *COLD.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_UI_COLD_THUMBS").as_deref()==Some(std::ffi::OsStr::new("1")))
}

impl<S:Copy> Cache<std::sync::Arc<gpui_kit::RenderImage>,S> {
    pub(super) fn compress_offscreen(&mut self,wanted:&[PathBuf])->Vec<std::sync::Arc<gpui_kit::RenderImage>> {
        use rf_core::diagnostics as diag;
        let started=std::time::Instant::now();
        let mut retired=Vec::new();
        for path in &self.order {
            // Drop only inactive reuse data, never the current viewport or prefetch.
            if wanted.contains(path) {continue;}
            if started.elapsed().as_millis()>=4 {break;}
            let Some(entry)=self.entries.get_mut(path) else {continue};
            if entry.cold.is_some() || entry.bytes<64*1024 {continue;}
            let Some(image)=entry.value.as_ref() else {continue};
            if image.frame_count()!=1 {continue;}
            let size=image.size(0);
            let width:u32=size.width.into();let height:u32=size.height.into();
            let Some(raw)=image.as_bytes(0) else {continue};
            if raw.len()!=(width as usize).saturating_mul(height as usize).saturating_mul(4) {continue;}
            let Ok(compressed)=zstd::bulk::compress(raw,1) else {continue};
            if compressed.len().saturating_mul(100)>=entry.bytes.saturating_mul(85) {continue;}
            let raw_len=raw.len();let new_bytes=compressed.len();
            let Some(image)=entry.value.take() else {continue};
            self.bytes=self.bytes-entry.bytes+new_bytes;
            diag::count("thumb.cold_saved_bytes",(entry.bytes-new_bytes) as u64);
            entry.bytes=new_bytes;
            entry.cold=Some(ColdThumb{width,height,pixels:raw_len,compressed});
            retired.push(image);
            diag::count("thumb.cold_compressed",1);
        }
        retired
    }
    pub(super) fn restore_wanted(&mut self,wanted:&[PathBuf])->usize {
        use rf_core::diagnostics as diag;
        let mut restored=0;
        for path in wanted {
            let Some(entry)=self.entries.get_mut(path) else {continue};
            let Some(cold)=entry.cold.take() else {continue};
            let _span=diag::Span::new("thumb.cold_restore");
            let expected=cold.pixels;
            self.bytes-=entry.bytes;
            entry.bytes=0;
            let decoded=zstd::bulk::decompress(&cold.compressed,expected).ok()
                .filter(|data| data.len()==expected)
                .and_then(|data|::image::RgbaImage::from_raw(cold.width,cold.height,data));
            if let Some(rgba)=decoded {
                entry.bytes=expected;self.bytes+=expected;
                entry.value=Some(std::sync::Arc::new(gpui_kit::RenderImage::new(vec![::image::Frame::new(rgba)])));
                restored+=1;
                diag::count("thumb.cold_restored",1);
            } else {
                // The normal decode worker will replace this invalid entry.
                entry.side=0;
                diag::count("thumb.cold_restore_fail",1);
            }
        }
        restored
    }
    pub(super) fn cold_metrics(&self)->(usize,usize,usize) {
        self.entries.values().filter_map(|e|e.cold.as_ref()).fold((0,0,0),|(n,b,r),c|(n+1,b+c.compressed.len(),r+c.pixels))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_pixel_sizes_are_dpi_aware_and_bounded() {
        assert_eq!(side(160., 1.), 160);
        assert_eq!(side(160., 1.25), 200);
        assert_eq!(side(224., 1.), 224);
        assert_eq!(side(224., 2.), 256);
    }

    #[test]
    fn demand_is_unique_and_preserves_visible_priority() {
        let paths = ["b", "b", "a", "x", "a", "y"].into_iter().map(PathBuf::from).collect();
        let (wanted, visible) = demand(paths, 3);
        assert_eq!(visible, 2);
        assert_eq!(wanted, ["b", "a", "x", "y"].map(PathBuf::from));
    }

    #[test]
    fn visible_hits_extend_reuse_lifetime() {
        let mut cache = Cache::new();
        for i in 0..3 {
            cache.insert(i.to_string().into(), 224, (), Some((i, REUSE_BYTES / 2)));
        }
        cache.mark_visible(&[PathBuf::from("0")]);
        assert_eq!(cache.trim(&[]), vec![1]);
        assert!(cache.get(Path::new("0")).is_some());
    }

    #[test]
    fn byte_budget_removes_non_visible_images_first() {
        let mut cache = Cache::new();
        let visible: Vec<_> = (0..12).map(|i| PathBuf::from(i.to_string())).collect();
        for i in 0..96 {
            cache.insert(i.to_string().into(), 224, (), Some((i, 224 * 224 * 4)));
        }
        let old = cache.trim(&visible);
        assert!(!old.is_empty());
        assert!(old.iter().all(|&i| i >= 12));
        assert_eq!(cache.footprint(), (62, 62 * 224 * 224 * 4));
        assert!(cache.bytes <= 12 * 1024 * 1024);
        assert!(visible.iter().all(|path| cache.ready(path, 224)));
    }

    #[test]
    fn giant_viewport_never_loses_current_thumbnail_or_requeues_forever() {
        let mut cache = Cache::new();
        let wanted: Vec<_> = (0..KEYS).map(|i| PathBuf::from(i.to_string())).collect();
        for (i, path) in wanted.iter().enumerate() {
            cache.insert(path.clone(), THUMB_MAX, (), Some((i, 256 * 256 * 4)));
        }
        assert!(cache.trim(&wanted).is_empty());
        assert_eq!(cache.bytes, 24 * 1024 * 1024);
        assert_eq!(cache.trim(&[]).len(), 48);
    }

    #[test]
    fn reuses_a_larger_image_and_only_forgets_on_a_changed_file_or_upgrade() {
        let mut cache = Cache::new();
        let path = PathBuf::from("track");
        cache.insert(path.clone(), 160, 1, Some(("small", 10)));
        assert!(cache.ready(&path, 144));
        assert!(!cache.ready(&path, 224));
        assert_eq!(cache.insert(path.clone(), 224, 1, None), None);
        assert_eq!(cache.get(&path), Some(&"small"));
        assert!(cache.ready(&path, 224));
        assert_eq!(cache.insert(path.clone(), 224, 2, Some(("large", 20))), Some("small"));
        assert_eq!(cache.stamps().next().map(|(_, stamp)| stamp), Some(2));
        assert_eq!(cache.remove(&path), Some("large"));
        assert_eq!(cache.bytes, 0);
    }
}


#[cfg(test)]
mod cold_thumb_tests {
    use super::*;
    use std::sync::Arc;
    #[test]
    fn inactive_thumbnail_round_trips_exactly_and_retains_stamp() {
        let path=PathBuf::from("synthetic-thumb.png");
        let mut pixels=Vec::with_capacity(256*256*4);
        for y in 0..256 { for x in 0..256 { pixels.extend_from_slice(&[x as u8,y as u8,42,255]); } }
        let rgba=::image::RgbaImage::from_raw(256,256,pixels.clone()).unwrap();
        let image=Arc::new(gpui_kit::RenderImage::new(vec![::image::Frame::new(rgba)]));
        let mut cache=Cache::<Arc<gpui_kit::RenderImage>,u32>::new();
        cache.insert(path.clone(),256,7,Some((image,pixels.len())));
        assert!(cache.compress_offscreen(&[path.clone()]).is_empty());
        assert_eq!(cache.compress_offscreen(&[]).len(),1);
        assert!(cache.get(&path).is_none());
        assert_eq!(cache.cold_metrics().0,1);
        assert!(cache.footprint().1<pixels.len());
        assert_eq!(cache.restore_wanted(&[path.clone()]),1);
        assert_eq!(cache.cold_metrics().0,0);
        assert_eq!(cache.get(&path).unwrap().as_bytes(0),Some(pixels.as_slice()));
        assert_eq!(cache.stamp(&path),Some(7));
        assert_eq!(cache.footprint().1,pixels.len());
        assert!(cache.ready(&path,256));
    }
}

