//! Compact, disposable status cache for the visible Music rows. Never stores
//! lyric text and never enumerates the library; the virtual list supplies paths.
use std::{collections::{HashMap, VecDeque}, path::{Path, PathBuf}, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant, SystemTime}};
use super::lyrics_data::{self, LyricsStatus};

const CAP: usize = 256;
const BATCH: usize = 12;
pub(super) const MAX_VISIBLE: usize = 64;
const RECHECK: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp { len: u64, modified: SystemTime, created: Option<SystemTime> }
fn stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() { return None; }
    Some(Stamp { len: meta.len(), modified: meta.modified().ok()?, created: meta.created().ok() })
}

struct Entry { status: LyricsStatus, stamp: Option<Stamp>, checked: Instant }
pub(super) struct Request { path: PathBuf, previous: Option<(Stamp, LyricsStatus)> }
pub(super) struct ResultRow { path: PathBuf, stamp: Option<Stamp>, status: LyricsStatus }

/// One optional cache allocation only when the verified pack is active and
/// visible Music rows are being rendered. Dropping it cancels pending work.
pub(super) struct Cache {
    entries: HashMap<PathBuf, Entry>,
    order: VecDeque<PathBuf>,
    pub(super) cancel: Arc<AtomicBool>,
}
impl Default for Cache {
    fn default() -> Self {
        Self { entries: HashMap::new(), order: VecDeque::new(), cancel: Arc::new(AtomicBool::new(false)) }
    }
}
impl Drop for Cache {
    fn drop(&mut self) { self.cancel.store(true, Ordering::Release); }
}
impl Cache {
    pub(super) fn status(&self, path: &Path) -> Option<LyricsStatus> {
        self.entries.get(path).map(|entry| entry.status)
    }
    pub(super) fn requests(&self, visible: impl IntoIterator<Item = PathBuf>) -> Vec<Request> {
        let now = Instant::now();
        let mut requests = Vec::new();
        for path in visible.into_iter().take(MAX_VISIBLE) {
            if self.entries.get(&path).is_some_and(|e| now.duration_since(e.checked) < RECHECK) { continue; }
            if requests.iter().any(|r: &Request| r.path == path) { continue; }
            let previous = self.entries.get(&path).filter(|e| e.status != LyricsStatus::Unavailable).and_then(|e| e.stamp.map(|stamp| (stamp, e.status)));
            requests.push(Request { path, previous });
            if requests.len() == BATCH { break; }
        }
        requests
    }
    pub(super) fn complete(&mut self, rows: Vec<ResultRow>) {
        let checked = Instant::now();
        for row in rows {
            if !self.entries.contains_key(&row.path) {
                self.order.push_back(row.path.clone());
            }
            self.entries.insert(row.path, Entry { status: row.status, stamp: row.stamp, checked });
            while self.entries.len() > CAP {
                if let Some(path) = self.order.pop_front() { self.entries.remove(&path); } else { break; }
            }
        }
    }
}

pub(super) fn label(status: Option<LyricsStatus>) -> &'static str {
    match status {
        Some(LyricsStatus::None) => "None",
        Some(LyricsStatus::Plain) => "Plain",
        Some(LyricsStatus::Line) => "Line",
        Some(LyricsStatus::Word) => "Word",
        Some(LyricsStatus::Syllable) => "Syllable",
        Some(LyricsStatus::Synced) => "Synced",
        Some(LyricsStatus::Unavailable) => "Unknown",
        None => "…",
    }
}

/// This executes only in a background task, at most one bounded batch at a
/// time. For a still-identical file a recheck is metadata-only, not a DLL probe.
pub(super) fn probe_batch(requests: Vec<Request>, cancel: &AtomicBool) -> Vec<ResultRow> {
    probe_batch_with(requests, cancel, lyrics_data::probe)
}
fn probe_batch_with(requests: Vec<Request>, cancel: &AtomicBool, mut probe: impl FnMut(&Path) -> LyricsStatus) -> Vec<ResultRow> {
    let mut rows = Vec::new();
    for request in requests.into_iter().take(BATCH) {
        if cancel.load(Ordering::Acquire) { break; }
        let current = stamp(&request.path);
        let status = if let Some((_, status)) = request.previous.filter(|(previous, _)| Some(*previous) == current) {
            status
        } else if current.is_some() { probe(&request.path) } else { LyricsStatus::Unavailable };
        if cancel.load(Ordering::Acquire) { break; }
        rows.push(ResultRow { path: request.path, stamp: current, status });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn status_cache_is_bounded_and_never_requests_a_whole_list() {
        let mut cache = Cache::default();
        let paths = (0..1000).map(|n| PathBuf::from(format!("{n}.opus")));
        assert_eq!(cache.requests(paths).len(), BATCH);
        for i in 0..1000 {
            cache.complete(vec![ResultRow { path: PathBuf::from(format!("{i}.opus")), stamp: None, status: LyricsStatus::Plain }]);
        }
        assert_eq!(cache.entries.len(), CAP);
        assert_eq!(cache.order.len(), CAP);
        assert_eq!(label(cache.status(Path::new("999.opus"))), "Plain");
        assert_eq!(label(cache.status(Path::new("0.opus"))), "…");
        assert!(cache.requests([PathBuf::from("999.opus")]).is_empty());
        let token = cache.cancel.clone();
        drop(cache);
        assert!(token.load(Ordering::Acquire));
    }
    #[test]
    fn rechecking_identical_visible_file_only_uses_metadata() {
        let i = Instant::now();
        let path = std::env::temp_dir().join(format!("hypermedia-lyrics-status-{}-{:?}.opus", std::process::id(), i).replace(['(', ')', '{', '}', ':', ',', ' '], "-"));
        std::fs::write(&path, b"synthetic").unwrap();
        let mut cache = Cache::default();
        let cancel = AtomicBool::new(false);
        let count = std::cell::Cell::new(0);
        let mut probe = |_: &Path| { count.set(count.get()+1); LyricsStatus::Word };
        let rows = probe_batch_with(cache.requests([path.clone()]), &cancel, &mut probe);
        cache.complete(rows);
        assert_eq!(count.get(), 1);
        cache.entries.get_mut(&path).unwrap().checked -= RECHECK;
        let rows = probe_batch_with(cache.requests([path.clone()]), &cancel, &mut probe);
        assert_eq!(count.get(), 1);
        cache.complete(rows);
        std::fs::write(&path, b"different size").unwrap();
        cache.entries.get_mut(&path).unwrap().checked -= RECHECK;
        let rows = probe_batch_with(cache.requests([path.clone()]), &cancel, &mut probe);
        assert_eq!(count.get(), 2);
        cache.complete(rows);
        cancel.store(true, Ordering::Release);
        cache.entries.get_mut(&path).unwrap().checked -= RECHECK;
        assert!(probe_batch_with(cache.requests([path.clone()]), &cancel, &mut probe).is_empty());
        std::fs::remove_file(path).unwrap();
    }
}