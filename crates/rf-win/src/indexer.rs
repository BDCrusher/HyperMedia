//! Keeps [`crate::nameindex::Index`]es of chosen roots (drives) ready for searching.
//!
//! [`start`] loads each root's saved index (usable at once), then catches up with what changed
//! while the app wasn't running: from the volume's change journal when it can tell (only the
//! changed folders are listed again, see [`crate::usn`]), else by walking the root again in the
//! background and swapping the fresh index in. A recursive watcher on
//! each root collects changed folders; once a second they are listed again
//! ([`crate::nameindex::Index::refresh_dirs`]). Indexes are saved after a build and at most every
//! ten minutes while they change. [`stop`] ends it all.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use notify::{RecursiveMode, Watcher};
use parking_lot::{Mutex, RwLock};

use crate::nameindex::Index;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Nothing usable yet: the first walk is running.
    Building,
    /// Searchable (a saved index may be refreshing behind it).
    Ready,
    /// The root couldn't be indexed.
    Failed,
}

struct Slot {
    root: PathBuf,
    file: PathBuf,
    index: RwLock<Option<Index>>,
    state: AtomicU8,
    dirty: Mutex<HashSet<PathBuf>>,
    changed_since_save: AtomicBool,
    /// Followed through the volume's change journal (NTFS) instead of a recursive watcher.
    journaled: bool,
    /// A disk with a seek penalty (a hard drive): every walk of it waits until the PC is idle.
    spinning: bool,
    /// A network share (SMB): walked like any root, but its watcher is not to be trusted — a
    /// re-walk keeps it honest (see [`follow`]).
    network: bool,
    /// A re-walk of a network root is running on a thread of its own.
    rescanning: AtomicBool,
}

/// How long nobody has touched the keyboard or mouse before a walk that can wait starts: a walk reads the whole drive (minutes and
/// audible on a hard drive, a burst on every core on an SSD). WHY (Discord, 2026-11-23: fans at full speed for days on an older PC
/// with hard drives, gone once rustyfiles was uninstalled).
const IDLE_BEFORE_WALK: Duration = Duration::from_secs(60);

/// How often a network root (SMB) is walked again whole: its change reports cannot be counted on
/// (a watcher on a share may report nothing at all), so this is what keeps its index honest.
const RESCAN_NETWORK: Duration = Duration::from_secs(30 * 60);

/// Time since the last keyboard or mouse input in this session.
fn idle_for() -> Duration {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut li = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    if !unsafe { GetLastInputInfo(&mut li) }.as_bool() {
        return Duration::MAX;
    }
    Duration::from_millis(unsafe { GetTickCount() }.wrapping_sub(li.dwTime) as u64)
}

/// Waits until the PC has been idle for [`IDLE_BEFORE_WALK`]; false when cancelled meanwhile.
fn wait_until_idle(root: &Path, cancel: &AtomicBool) -> bool {
    // (tests walk temporary folders and must not wait for the person at the keyboard)
    if cfg!(test) {
        return true;
    }
    let mut said = false;
    while !cancel.load(Ordering::Relaxed) {
        if idle_for() >= IDLE_BEFORE_WALK {
            return true;
        }
        if !said {
            log::info!("indexer: {}: walking once the PC is idle", root.display());
            said = true;
        }
        std::thread::sleep(Duration::from_secs(5));
    }
    false
}

struct Service {
    slots: Vec<Arc<Slot>>,
    cancel: Arc<AtomicBool>,
    _watchers: Vec<notify::RecommendedWatcher>,
}

static SERVICE: OnceLock<Mutex<Option<Service>>> = OnceLock::new();

fn service() -> &'static Mutex<Option<Service>> {
    SERVICE.get_or_init(|| Mutex::new(None))
}

fn file_for(dir: &Path, root: &Path) -> PathBuf {
    let tag: String = root.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
    dir.join(format!("{}.rfidx", tag.trim_matches('_')))
}

/// Indexes `roots`, saving the indexes in `dir`. Replaces a running set.
pub fn start(roots: Vec<PathBuf>, dir: PathBuf) {
    stop();
    let _ = std::fs::create_dir_all(&dir);
    let cancel = Arc::new(AtomicBool::new(false));
    let mut slots = Vec::new();
    let mut watchers = Vec::new();
    for root in roots {
        let journaled = crate::usn::query(&root).is_some();
        let spinning = crate::drives::seek_penalty(&root) == Some(true);
        let network = crate::drives::is_network_path(&root);
        let slot = Arc::new(Slot {
            file: file_for(&dir, &root),
            root,
            index: RwLock::new(None),
            state: AtomicU8::new(State::Building as u8),
            dirty: Mutex::new(HashSet::new()),
            changed_since_save: AtomicBool::new(false),
            journaled,
            spinning,
            network,
            rescanning: AtomicBool::new(false),
        });
        // NTFS: the change journal says which folders changed, once a second (cheaper than a
        // watcher on a whole drive, which a build floods with events, and it can't overflow)
        if slot.journaled {
            slots.push(slot);
            continue;
        }
        // changed folders, collected from the start (a walk running meanwhile misses nothing:
        // the fresh index is refreshed with them once it's swapped in)
        let s2 = slot.clone();
        let ignore = dir.clone();
        match notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(ev) = res else { return };
            if matches!(ev.kind, notify::EventKind::Access(_)) {
                return;
            }
            let mut d = s2.dirty.lock();
            for p in ev.paths {
                if p.starts_with(&ignore) {
                    continue;
                }
                if let Some(parent) = p.parent() {
                    d.insert(parent.to_path_buf());
                }
            }
        }) {
            Ok(mut w) => {
                if let Err(e) = w.watch(&slot.root, RecursiveMode::Recursive) {
                    log::info!("indexer: no watch on {}: {e}", slot.root.display());
                } else {
                    watchers.push(w);
                }
            }
            Err(e) => log::info!("indexer: watcher: {e}"),
        }
        slots.push(slot);
    }
    for slot in &slots {
        let (slot, cancel) = (slot.clone(), cancel.clone());
        let _ = std::thread::Builder::new().name("rf-indexer".into()).spawn(move || run(slot, cancel));
    }
    *service().lock() = Some(Service { slots, cancel, _watchers: watchers });
}

/// Stops indexing (the indexes are dropped; saved files stay).
pub fn stop() {
    if let Some(s) = service().lock().take() {
        s.cancel.store(true, Ordering::Relaxed);
        for slot in &s.slots {
            save(slot);
        }
    }
}

fn save(slot: &Slot) {
    if !slot.changed_since_save.swap(false, Ordering::Relaxed) {
        // unchanged: only the journal position moves on (16 bytes, not the whole file); a file
        // that doesn't match the index is written whole below
        match slot.index.read().as_ref().map(|ix| ix.save_position(&slot.file)) {
            None | Some(Ok(true)) => return,
            Some(_) => {}
        }
    }
    // compacting changes ids: the only step that needs the index to itself
    {
        let mut guard = slot.index.write();
        if let Some(ix) = guard.as_mut() {
            if ix.len() > 0 && ix.len() - ix.live() > ix.len() / 5 {
                ix.compact();
            }
        }
    }
    // writing the file only reads it: searches go on meanwhile
    if let Some(ix) = slot.index.read().as_ref() {
        if let Err(e) = ix.save(&slot.file) {
            log::info!("indexer: saving {}: {e}", slot.file.display());
        }
    }
}

fn run(slot: Arc<Slot>, cancel: Arc<AtomicBool>) {
    // 1. the saved index, searchable at once
    match Index::load(&slot.file) {
        Ok(ix) if ix.root() == slot.root => {
            log::info!("indexer: {} loaded, {} entries", slot.root.display(), ix.live());
            *slot.index.write() = Some(ix);
            slot.state.store(State::Ready as u8, Ordering::Relaxed);
        }
        _ => {}
    }
    // 2. what changed while the app was closed: from the change journal, else a fresh walk
    let t = Instant::now();
    // (the folders are listed with no lock held: searches use the loaded index meanwhile)
    // (the read guard must be gone before the catch-up: it ends by taking the write lock, and a guard kept to the end of the statement
    // made the thread wait for itself, holding every search of the drive behind the waiting writer: the C: index of a PC whose journal
    // still had the saved position was never searched nor saved again)
    let loaded = slot.index.read().is_some();
    let caught = loaded.then(|| crate::nameindex::catch_up_locked(&slot.index, &cancel));
    match caught {
        Some(Ok(n)) => {
            log::info!("indexer: {} caught up from the change journal in {:.2} s, {n} folders listed again", slot.root.display(), t.elapsed().as_secs_f32());
            slot.changed_since_save.store(true, Ordering::Relaxed);
            save(&slot);
            follow(slot, &cancel);
            return;
        }
        Some(Err(e)) => {
            let saved = slot.index.read().as_ref().and_then(|ix| ix.journal());
            log::info!("indexer: {}: the change journal can't tell ({e:?}; saved at {saved:?}, journal now {:?}), walking", slot.root.display(), crate::usn::query(&slot.root));
        }
        None => {}
    }
    // a walk again (the saved index stays searchable meanwhile) or any walk of a hard drive: once the PC is idle. Only an SSD's first
    // walk starts at once: until it is done there is nothing to search.
    if (loaded || slot.spinning) && !wait_until_idle(&slot.root, &cancel) {
        return;
    }
    let fresh = Index::build(&slot.root, &cancel);
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    log::info!("indexer: {} walked in {:.1} s, {} entries, {} MB", slot.root.display(), t.elapsed().as_secs_f32(), fresh.live(), fresh.memory() >> 20);
    if fresh.is_empty() && slot.index.read().is_none() {
        slot.state.store(State::Failed as u8, Ordering::Relaxed);
    } else {
        *slot.index.write() = Some(fresh);
        slot.state.store(State::Ready as u8, Ordering::Relaxed);
        slot.changed_since_save.store(true, Ordering::Relaxed);
        save(&slot);
    }
    follow(slot, &cancel);
}

/// 3. keeps up with changes until cancelled.
fn follow(slot: Arc<Slot>, cancel: &Arc<AtomicBool>) {
    if slot.journaled {
        return follow_journal(&slot, cancel);
    }
    let mut last_save = Instant::now();
    // A share's change reports are not to be trusted (many servers send few or none): once in
    // a while the root is walked again on a thread of its own, so a forgotten rename or a
    // dropped watch does not grow into a stale index. The index on hand keeps answering
    // searches meanwhile, and an empty walk (the share away) changes nothing.
    let rescan_period = slot.network.then_some(RESCAN_NETWORK);
    let mut last_rescan = Instant::now();
    // The journal position one round ago: by now the watcher has reported every change
    // before it and the folders were listed again, so the saved index is current up to there
    // (a start reads from it; reading a little twice costs nothing).
    let mut seen = crate::usn::query(&slot.root).map(|j| j.next);
    while !cancel.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_secs(1));
        let now = crate::usn::query(&slot.root).map(|j| j.next);
        let dirs: Vec<PathBuf> = slot.dirty.lock().drain().collect();
        if !dirs.is_empty() {
            crate::nameindex::refresh_locked(&slot.index, &dirs, cancel);
            slot.changed_since_save.store(true, Ordering::Relaxed);
        }
        if let Some(next) = seen {
            if let Some(ix) = slot.index.write().as_mut() {
                ix.set_journal_next(next);
            }
        }
        seen = now;
        if let Some(period) = rescan_period
            && !slot.rescanning.swap(true, Ordering::Relaxed)
            && last_rescan.elapsed() >= period
        {
            last_rescan = Instant::now();
            let (s2, c2) = (slot.clone(), cancel.clone());
            let _ = std::thread::Builder::new().name("rf-indexer".into()).spawn(move || {
                let fresh = Index::build(&s2.root, &c2);
                if !c2.load(Ordering::Relaxed) && !fresh.is_empty() {
                    log::info!("indexer: {} re-walked, {} entries", s2.root.display(), fresh.live());
                    *s2.index.write() = Some(fresh);
                    s2.changed_since_save.store(true, Ordering::Relaxed);
                    save(&s2);
                }
                s2.rescanning.store(false, Ordering::Relaxed);
            });
        }
        // the position alone every minute (a crash or a shutdown then costs little re-reading),
        // the whole index at most every ten minutes when it changed
        if !slot.changed_since_save.load(Ordering::Relaxed) && last_save.elapsed() > Duration::from_secs(60) {
            save(slot.as_ref());
            last_save = Instant::now();
        } else if last_save.elapsed() > Duration::from_secs(600) {
            save(&slot);
            last_save = Instant::now();
        }
    }
}

/// How long a search waits for an index that is being changed (a refresh swaps it in within milliseconds). Longer means something holds
/// it far too long: the search then answers `None` (the disk is searched instead) rather than hang the search box with it.
const SEARCH_WAIT: Duration = Duration::from_secs(2);

/// Searches the index whose root holds `under`: `None` when no ready index covers it (search
/// the disk then).
pub fn search(pattern: &str, under: &Path, include_hidden: bool, max: usize) -> Option<Vec<PathBuf>> {
    let slot = {
        let g = service().lock();
        let s = g.as_ref()?;
        s.slots.iter().find(|s| under.starts_with(&s.root) || under.to_string_lossy().to_lowercase().starts_with(&s.root.to_string_lossy().to_lowercase())).cloned()?
    };
    if slot.state.load(Ordering::Relaxed) != State::Ready as u8 {
        return None;
    }
    let ix = slot.index.try_read_for(SEARCH_WAIT)?;
    ix.as_ref()?.search(pattern, Some(under), include_hidden, max)
}

/// [`search`] with the best matches first ([`Index::search_ranked`]): `rank` scores a name.
pub fn search_ranked(pattern: &str, under: &Path, include_hidden: bool, max: usize, rank: &(dyn Fn(&str) -> Option<i32> + Sync)) -> Option<Vec<(i32, PathBuf)>> {
    let slot = {
        let g = service().lock();
        let s = g.as_ref()?;
        s.slots.iter().find(|s| under.starts_with(&s.root) || under.to_string_lossy().to_lowercase().starts_with(&s.root.to_string_lossy().to_lowercase())).cloned()?
    };
    if slot.state.load(Ordering::Relaxed) != State::Ready as u8 {
        return None;
    }
    let ix = slot.index.try_read_for(SEARCH_WAIT)?;
    ix.as_ref()?.search_ranked(pattern, Some(under), include_hidden, max, rank)
}

/// (root, state, live entries, bytes in memory) per root.
pub fn status() -> Vec<(PathBuf, State, usize, usize)> {
    let g = service().lock();
    let Some(s) = g.as_ref() else { return Vec::new() };
    s.slots
        .iter()
        .map(|slot| {
            let state = match slot.state.load(Ordering::Relaxed) {
                x if x == State::Ready as u8 => State::Ready,
                x if x == State::Failed as u8 => State::Failed,
                _ => State::Building,
            };
            let (live, mem) = slot.index.try_read().and_then(|i| i.as_ref().map(|i| (i.live(), i.memory()))).unwrap_or((0, 0));
            (slot.root.clone(), state, live, mem)
        })
        .collect()
}

/// The drives worth indexing: local, fixed, NTFS or ReFS. Cloud drives (Google Drive, a
/// mounted share) and removable disks stay out: walking them would download files or wake disks.
pub fn local_roots(hard_drives: bool) -> Vec<PathBuf> {
    crate::drives::list_drives()
        .into_iter()
        .filter(|d| d.kind == crate::drives::DriveKind::Fixed && matches!(d.fs.to_ascii_uppercase().as_str(), "NTFS" | "REFS"))
        // hard drives only when asked for (Settings): walking one is minutes of seeking that can be heard; unknown counts as an SSD
        .filter(|d| hard_drives || crate::drives::seek_penalty(&d.root) != Some(true))
        .map(|d| d.root)
        .collect()
}

/// The mapped network drives worth indexing: reachable SMB shares (a drive whose server did not
/// answer lists with an empty file system and is skipped — indexing it would only fail). There
/// is no change journal over SMB, so these are walked and watched (see [`follow`]).
pub fn network_roots() -> Vec<PathBuf> {
    crate::drives::list_drives()
        .into_iter()
        .filter(|d| d.kind == crate::drives::DriveKind::Network && !d.fs.is_empty())
        .map(|d| d.root)
        .collect()
}

/// The roots of the drive letters the user picked (Settings): every listed letter that is
/// mounted, whatever its kind — a letter asked for by name is indexed even when it is a USB
/// disk or a share. A letter that is not mounted now is left out (and comes back when it is).
pub fn roots_for_letters(letters: &[String]) -> Vec<PathBuf> {
    let want: HashSet<String> = letters
        .iter()
        .filter_map(|s| s.trim().trim_end_matches(':').trim_end_matches('\\').chars().next())
        .map(|c| c.to_ascii_uppercase().to_string())
        .collect();
    if want.is_empty() {
        return Vec::new();
    }
    crate::drives::list_drives()
        .into_iter()
        .filter(|d| want.contains(&d.letter.to_ascii_uppercase().to_string()))
        .map(|d| d.root)
        .collect()
}

pub fn running() -> bool {
    service().lock().is_some()
}

/// [`follow`] for a volume with a change journal: once a second the folders it names are listed
/// again ([`Index::catch_up`]). When it can't tell (records dropped while the app was suspended,
/// a reset journal, a flood of changes), the root is walked again.
fn follow_journal(slot: &Slot, cancel: &AtomicBool) {
    let mut last_save = Instant::now();
    let mut unreadable = 0;
    while !cancel.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_secs(1));
        let r = crate::nameindex::catch_up_locked(&slot.index, cancel);
        match r {
            Ok(0) => unreadable = 0,
            Ok(_) => {
                unreadable = 0;
                slot.changed_since_save.store(true, Ordering::Relaxed);
            }
            Err(crate::usn::Gap::Unreadable) if unreadable < 10 => unreadable += 1,
            Err(e) => {
                log::info!("indexer: {}: lost the change journal ({e:?}), walking again", slot.root.display());
                // (the index we have keeps answering searches until then)
                if !wait_until_idle(&slot.root, cancel) {
                    return;
                }
                let fresh = Index::build(&slot.root, cancel);
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                *slot.index.write() = Some(fresh);
                slot.changed_since_save.store(true, Ordering::Relaxed);
                unreadable = 0;
            }
        }
        if !slot.changed_since_save.load(Ordering::Relaxed) && last_save.elapsed() > Duration::from_secs(60) {
            save(slot);
            last_save = Instant::now();
        } else if last_save.elapsed() > Duration::from_secs(600) {
            save(slot);
            last_save = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A start whose saved index can be caught up from the change journal must get through: it caught up, saved the index and went on
    /// following the drive. (It used to wait for itself for ever.)
    #[test]
    fn a_start_that_catches_up_from_the_journal_saves_and_searches() {
        let dir = std::env::temp_dir().join(format!("rf-indexer-start-{}", std::process::id()));
        let root = dir.join("tree");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        if crate::usn::query(&root).is_none() {
            eprintln!("no change journal on this volume, skipped");
            return;
        }
        std::fs::write(root.join("sub").join("eski.txt"), b"x").unwrap();
        let file = dir.join("tree.rfidx");
        Index::build(&root, &AtomicBool::new(false)).save(&file).unwrap();
        let saved_at = std::fs::metadata(&file).unwrap().modified().unwrap();
        // a change after the save: the start catches up with it from the journal
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(root.join("sub").join("yeni.txt"), b"x").unwrap();
        let slot = Arc::new(Slot {
            root: root.clone(),
            file: file.clone(),
            index: RwLock::new(None),
            state: AtomicU8::new(State::Building as u8),
            dirty: Mutex::new(HashSet::new()),
            changed_since_save: AtomicBool::new(false),
            journaled: true,
            spinning: false,
            network: false,
            rescanning: AtomicBool::new(false),
        });
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let (slot, cancel) = (slot.clone(), cancel.clone());
            std::thread::spawn(move || run(slot, cancel));
        }
        let start = Instant::now();
        loop {
            let saved = std::fs::metadata(&file).ok().and_then(|m| m.modified().ok()).is_some_and(|m| m > saved_at);
            let found = slot
                .index
                .try_read_for(Duration::from_millis(100))
                .and_then(|g| g.as_ref().and_then(|ix| ix.search("yeni", None, false, 10)))
                .is_some_and(|hits| !hits.is_empty());
            if saved && found {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "the start did not catch up, save and search in 20 s (saved {saved}, found {found})");
            std::thread::sleep(Duration::from_millis(100));
        }
        cancel.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(1200));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
