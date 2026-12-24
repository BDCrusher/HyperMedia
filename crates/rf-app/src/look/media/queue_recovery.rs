//! Recover the local play queue, without restoring a player or autoplaying.
use super::{MediaApp, Repeat};
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const LIMIT: usize = 4096;
const BYTES: u64 = 4 * 1024 * 1024;
const VERSION: u32 = 1;

#[derive(Deserialize, Serialize)]
struct Snapshot {
    version: u32,
    paths: Vec<PathBuf>,
    order: Vec<usize>,
    cursor: usize,
    shuffle: bool,
    repeat: Repeat,
    seconds: Option<f64>,
}

impl Snapshot {
    fn valid(&self) -> bool {
        if self.version != VERSION || self.paths.len() > LIMIT || self.paths.len() != self.order.len()
            || (!self.order.is_empty() && self.cursor >= self.order.len()) {
            return false;
        }
        let mut seen = vec![false; self.paths.len()];
        for &index in &self.order {
            let Some(slot) = seen.get_mut(index) else { return false; };
            if std::mem::replace(slot, true) { return false; }
        }
        true
    }
}

fn scrub(paths: &[PathBuf], order: &[usize], cursor: usize, shuffle: bool, repeat: Repeat,
    seconds: Option<f64>, allowed: impl Fn(&Path) -> bool) -> Snapshot {
    let cursor = cursor.min(order.len().saturating_sub(1));
    // For a huge queue, keep the current entry and prioritize upcoming tracks.
    let start = cursor.saturating_sub(LIMIT / 4).min(order.len().saturating_sub(LIMIT));
    let mut kept = Vec::new();
    let mut unique = std::collections::HashSet::new();
    let mut before = 0usize;
    let mut retained_current = false;
    for (relative, &index) in order.iter().skip(start).take(LIMIT).enumerate() {
        let row = start + relative;
        let Some(path) = paths.get(index) else { continue; };
        if !allowed(path) || !unique.insert(index) { continue; }
        before += usize::from(row < cursor);
        retained_current |= row == cursor;
        kept.push(index);
    }
    let mut canonical = kept.clone();
    canonical.sort_unstable();
    let map = canonical.iter().enumerate().map(|(new, &old)| (old, new)).collect::<HashMap<_, _>>();
    let current = before.min(kept.len().saturating_sub(1));
    Snapshot {
        version: VERSION,
        paths: canonical.into_iter().map(|index| paths[index].clone()).collect(),
        order: kept.into_iter().map(|index| map[&index]).collect(),
        cursor: current, shuffle, repeat,
        seconds: seconds.filter(|&at| retained_current && at.is_finite() && at >= 0.5 && at <= 366. * 24. * 3600.),
    }
}

fn allowed(path: &Path) -> bool {
    // No URL-backed pseudo-paths, temporary access tokens, UNC or alternate data streams.
    path.is_absolute() && !path.as_os_str().to_string_lossy().starts_with(r"\\")
        && !crate::look::stream::is_network(path) && super::playlists::media_entry(path)
        && path.as_os_str().len() <= 10_000
}

fn state_path() -> Option<PathBuf> {
    crate::settings::app_dir().map(|dir| dir.join("directlook-queue-v1.json"))
}

fn read_snapshot() -> Option<Snapshot> {
    let file = fs::File::open(state_path()?).ok()?;
    let mut bytes = Vec::new();
    file.take(BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > BYTES { return None; }
    let data: Snapshot = serde_json::from_slice(&bytes).ok()?;
    if !data.valid() { return None; }
    Some(scrub(&data.paths, &data.order, data.cursor, data.shuffle, data.repeat, data.seconds, allowed))
}

type SaveGate = Arc<Mutex<u64>>;

fn write_at(path: &Path, snapshot: &Snapshot, sequence: u64, gate: &SaveGate) -> anyhow::Result<()> {
    let mut latest = gate.lock().map_err(|_| anyhow::anyhow!("queue saver lock"))?;
    if sequence <= *latest { return Ok(()); }
    *latest = sequence;
    let raw = serde_json::to_vec(snapshot)?;
    anyhow::ensure!(raw.len() as u64 <= BYTES, "queue snapshot exceeds the storage budget");
    if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
    let tick = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().as_nanos();
    let temp = path.with_extension(format!("{}.{}.{}.tmp", std::process::id(), tick, sequence));
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
    let result = (|| -> anyhow::Result<()> {
        file.write_all(&raw)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() { let _ = fs::remove_file(temp); }
    result
}

fn write_snapshot(snapshot: Snapshot, sequence: u64, gate: SaveGate) {
    if let Some(path) = state_path()
        && let Err(err) = write_at(&path, &snapshot, sequence, &gate) {
        log::warn!("DirectLook queue recovery: {err:#}");
    }
}

#[derive(Default)]
pub(super) struct Recovery {
    changed: bool,
    next: u64,
    gate: SaveGate,
    scheduled: bool,
    last_progress: Option<Instant>,
    pub(super) resume: Option<f64>,
}

impl MediaApp {
    pub(super) fn load_queue_recovery(&mut self, cx: &mut Context<Self>) {
        let job = cx.background_spawn(async { read_snapshot() });
        cx.spawn(async move |this, cx| {
            let Some(saved) = job.await else { return };
            let _ = this.update(cx, |this, cx| {
                // Command-line files, IPC, or an early user open outrank the recovered queue.
                if this.queue_recovery.changed || !this.order.is_empty() { return; }
                this.paths = saved.paths;
                this.order = saved.order;
                this.cursor = saved.cursor;
                this.shuffle = saved.shuffle;
                this.repeat = saved.repeat;
                this.queue_recovery.resume = saved.seconds;
                this.refresh_queue_times(cx);
                cx.notify();
            });
        }).detach();
    }

    pub(super) fn resume_recovered_queue(&mut self, cx: &mut Context<Self>) {
        if self.current.is_none() && self.cursor < self.order.len() {
            self.play_queue_row(self.cursor, cx);
        }
    }

    fn snapshot_queue(&mut self, cx: &App) -> (Snapshot, u64, SaveGate) {
        let status = self.status(cx);
        let seconds = self.queue_recovery.resume.or_else(|| {
            (self.current.is_some() && !status.ended && status.duration > 0.).then_some(status.position)
        });
        let saved = scrub(&self.paths, &self.order, self.cursor, self.shuffle, self.repeat, seconds, allowed);
        self.queue_recovery.next += 1;
        (saved, self.queue_recovery.next, self.queue_recovery.gate.clone())
    }

    pub(super) fn save_queue_soon(&mut self, cx: &mut Context<Self>) {
        self.queue_recovery.changed = true;
        if self.queue_recovery.scheduled { return; }
        self.queue_recovery.scheduled = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(460)).await;
            let Ok((snapshot, seq, gate)) = this.update(cx, |this, cx| {
                this.queue_recovery.scheduled = false;
                this.snapshot_queue(cx)
            }) else { return; };
            cx.background_executor().spawn(async move { write_snapshot(snapshot, seq, gate) }).detach();
        }).detach();
    }

    pub(super) fn checkpoint_recovery(&mut self, cx: &App) {
        // If the recovered queue was never changed, don't overwrite it during startup or exit.
        if !self.queue_recovery.changed { return; }
        let (snapshot, seq, gate) = self.snapshot_queue(cx);
        write_snapshot(snapshot, seq, gate);
    }

    pub(super) fn queue_progress(&mut self, status: rf_player::PlayerState, paused: bool, cx: &mut Context<Self>) -> Option<f64> {
        if !status.duration.is_finite() || status.duration <= 0. || !status.position.is_finite() { return None; }
        if status.playing && let Some(at) = self.queue_recovery.resume.take()
            && at < status.duration - 0.25 {
            return Some(at / status.duration);
        }
        if paused || status.ended || (status.playing && self.queue_recovery.last_progress.is_none_or(|t| t.elapsed() >= Duration::from_secs(15))) {
            self.queue_recovery.last_progress = Some(Instant::now());
            self.save_queue_soon(cx);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn paths(values: &[&str]) -> Vec<PathBuf> { values.iter().map(PathBuf::from).collect() }

    #[test]
    fn shuffled_snapshot_roundtrips_duplicates_and_cursor() {
        let saved = scrub(&paths(&["a", "dup", "dup", "b"]), &[3, 2, 0, 1], 1, true, Repeat::All, Some(42.5), |_|true);
        let saved:Snapshot=serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        assert!(saved.valid() && saved.shuffle && saved.repeat==Repeat::All);
        assert_eq!(saved.paths, paths(&["a", "dup", "dup", "b"]));
        assert_eq!(saved.order, [3, 2, 0, 1]);
        assert_eq!((saved.cursor, saved.seconds), (1, Some(42.5)));
    }

    #[test]
    fn filtered_current_does_not_apply_its_time_to_the_next_track() {
        let saved = scrub(&paths(&["url", "a", "b"]), &[1, 0, 2], 1, false, Repeat::Off, Some(15.), |p|p!=Path::new("url"));
        assert_eq!((saved.paths, saved.order, saved.cursor, saved.seconds),
            (paths(&["a","b"]), vec![0,1], 1, None));
    }

    #[test]
    fn large_queue_prioritizes_remaining_tracks_without_losing_active() {
        let list = (0..5000).map(|i|PathBuf::from(i.to_string())).collect::<Vec<_>>();
        let order = (0..list.len()).rev().collect::<Vec<_>>();
        let saved=scrub(&list,&order,4600,true,Repeat::One,Some(13.), |_|true);
        assert_eq!(saved.paths[saved.order[saved.cursor]],list[order[4600]]);
        assert_eq!(saved.seconds,Some(13.));
        assert_eq!(saved.order.len(),LIMIT);
    }

    #[test]
    fn repeated_slot_in_persisted_order_is_invalid() {
        let mut saved=scrub(&paths(&["a","b"]),&[0,1],0,false,Repeat::Off,None, |_|true);
        saved.order=vec![0,0];
        assert!(!saved.valid());
    }

    #[test]
    fn late_background_write_cannot_replace_a_newer_checkpoint() {
        let path=std::env::temp_dir().join(format!("directlook-queue-recovery-{}.json",std::process::id()));
        let gate=SaveGate::default();
        let fresh = scrub(&paths(&["fresh"]), &[0], 0, true, Repeat::All, Some(15.), |_|true);
        let old = scrub(&paths(&["old"]), &[0], 0, false, Repeat::Off, None, |_|true);
        write_at(&path,&old,1,&gate).unwrap();
        write_at(&path,&fresh,3,&gate).unwrap();
        write_at(&path,&old,2,&gate).unwrap();
        let actual:Snapshot=serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let _=fs::remove_file(path);
        assert_eq!(actual.paths,paths(&["fresh"]));
    }
}
