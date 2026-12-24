//! Windows MediaServerDevices browser (DLNA/UPnP). No provider call happens until clicked.
use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::*;
use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Disableable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use windows::Storage::{KnownFolders, StorageFile, StorageFolder};
use windows::Storage::Search::{CommonFileQuery, CommonFolderQuery};
use windows::Storage::Streams::{DataReader, IRandomAccessStreamWithContentType};
use windows::core::AgileReference;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

struct Apartment(bool);
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 { unsafe { CoUninitialize(); } }
    }
}
thread_local! {
    static APARTMENT: Apartment = Apartment(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok());
}
fn init_com() { APARTMENT.with(|_| ()); }

use crate::theme::Palette;
use super::{FileKind, MediaApp, file_kind, is_video};
use super::network::{network_card, network_entry, network_location, network_state};
use super::view::press_button;

type Folder = AgileReference<StorageFolder>;
pub(super) type File = AgileReference<StorageFile>;
type Source = AgileReference<IRandomAccessStreamWithContentType>;

#[derive(Clone)]
enum Item {
    Directory { name: String, folder: Arc<Folder> },
    Media { name: String, file: Arc<File> },
}

impl Item {
    fn name(&self) -> &str {
        match self { Item::Directory { name, .. } | Item::Media { name, .. } => name }
    }
}

#[derive(Default)]
pub(super) struct Browser {
    location: Vec<(String, Arc<Folder>)>,
    entries: Vec<Item>,
    request: Option<Task<()>>,
    state: Option<&'static str>,
    truncated: bool,
    active: Option<(PathBuf, Arc<File>)>,
    serial: u64,
}

const FOLDER_MAX: u32 = 800;
const FILE_MAX: u32 = 1500;
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(12);

fn wait_until_done(
    completed: impl Fn() -> windows::core::Result<bool>,
    cancel: impl FnOnce(),
) -> anyhow::Result<()> {
    let until = Instant::now() + PROVIDER_TIMEOUT;
    while !completed()? {
        if Instant::now() >= until {
            cancel();
            anyhow::bail!("The Windows media device did not reply.");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

fn playable_name(name: &str) -> bool {
    let path = Path::new(name);
    match file_kind(path) {
        FileKind::Image => false,
        FileKind::Music => true,
        FileKind::Video => is_video(path),
    }
}

fn enumerate(folder: Option<Arc<Folder>>) -> anyhow::Result<(Vec<Item>, bool)> {
    init_com();
    let mut items = Vec::new();
    let devices_only = folder.is_none();
    let folder = match folder {
        Some(folder) => folder.resolve()?,
        None => KnownFolders::MediaServerDevices()?,
    };
    let folders = folder.GetFoldersAsync(CommonFolderQuery::DefaultQuery, 0, FOLDER_MAX + 1)?;
    wait_until_done(|| Ok(folders.Status()?.0 != 0), || { let _ = folders.Cancel(); })?;
    let roots = folders.GetResults()?;
    let root_count = roots.Size()?;
    let mut truncated = root_count > FOLDER_MAX;
    for index in 0..root_count.min(FOLDER_MAX) {
        if let Ok(dir) = roots.GetAt(index)
            && let (Ok(name), Ok(folder)) = (dir.Name(), AgileReference::new(&dir))
        {
            items.push(Item::Directory { name: name.to_string(), folder: Arc::new(folder) });
        }
    }
    if !devices_only {
        let files = folder.GetFilesAsync(CommonFileQuery::DefaultQuery, 0, FILE_MAX + 1)?;
        wait_until_done(|| Ok(files.Status()?.0 != 0), || { let _ = files.Cancel(); })?;
        let files = files.GetResults()?;
        let file_count = files.Size()?;
        truncated |= file_count > FILE_MAX;
        for index in 0..file_count.min(FILE_MAX) {
            if let Ok(file) = files.GetAt(index)
                && let (Ok(name), Ok(reference)) = (file.Name(), AgileReference::new(&file))
            {
                let name = name.to_string();
                if playable_name(&name) {
                    items.push(Item::Media { name, file: Arc::new(reference) });
                }
            }
        }
    }
    items.sort_by(|a, b| {
        matches!(b, Item::Directory { .. }).cmp(&matches!(a, Item::Directory { .. }))
            .then_with(|| rf_core::sort::natural_cmp(a.name(), b.name()))
    });
    Ok((items, truncated))
}

fn device_path(serial: u64, name: &str) -> PathBuf {
    let name: String = name.chars().map(|c| {
        if c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '*' | '|' | '?' | '"') { '_' } else { c }
    }).collect();
    PathBuf::from(format!(r"netdevice:\{serial}\{name}"))
}

/// Bounded block cache: the decoder seeks rather than copying the entire media item.
const BLOCK: u64 = 256 * 1024;
const KEEP: usize = 8;
struct SourceReader {
    source: Source,
    size: u64,
    blocks: Mutex<VecDeque<(u64, Arc<[u8]>)>>,
}

impl SourceReader {
    fn at(&self, start: u64) -> io::Result<Arc<[u8]>> {
        {
            let mut kept = self.blocks.lock().map_err(|_| io::Error::other("Media device cache unavailable"))?;
            if let Some(index) = kept.iter().position(|(key, _)| *key == start)
                && let Some(item) = kept.remove(index)
            {
                let bytes = item.1.clone();
                kept.push_back(item);
                return Ok(bytes);
            }
        }
        init_com();
        let count = (self.size - start).min(BLOCK) as u32;
        let stream = self.source.resolve().map_err(io::Error::other)?;
        let input = stream.GetInputStreamAt(start).map_err(io::Error::other)?;
        let reader = DataReader::CreateDataReader(&input).map_err(io::Error::other)?;
        let loaded = reader.LoadAsync(count).and_then(|r| r.join()).map_err(io::Error::other)?;
        if loaded != count { return Err(io::ErrorKind::UnexpectedEof.into()); }
        let mut data = vec![0; loaded as usize];
        reader.ReadBytes(&mut data).map_err(io::Error::other)?;
        let bytes: Arc<[u8]> = data.into();
        let mut kept = self.blocks.lock().map_err(|_| io::Error::other("Media device cache unavailable"))?;
        // Simultaneous readers may have fetched the same block. Store only one copy.
        if let Some(index) = kept.iter().position(|(key, _)| *key == start) { kept.remove(index); }
        if kept.len() >= KEEP { kept.pop_front(); }
        kept.push_back((start, bytes.clone()));
        Ok(bytes)
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> io::Result<()> {
        if offset.checked_add(out.len() as u64).is_none_or(|end| end > self.size) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut copied = 0;
        while copied < out.len() {
            let at = offset + copied as u64;
            let block_start = at / BLOCK * BLOCK;
            let start = (at - block_start) as usize;
            let block = self.at(block_start)?;
            let count = (block.len() - start).min(out.len() - copied);
            out[copied..copied + count].copy_from_slice(&block[start..start + count]);
            copied += count;
        }
        Ok(())
    }
}

pub(super) fn open(file: &File, path: &Path) -> anyhow::Result<rf_player::Media> {
    init_com();
    let file = file.resolve()?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("Device media");
    let operation = file.OpenReadAsync()?;
    wait_until_done(|| Ok(operation.Status()?.0 != 0), || { let _ = operation.Cancel(); })?;
    let stream = operation.GetResults()?;
    let size = stream.Size()?;
    anyhow::ensure!(size > 0 && stream.CanRead()?, "The device did not return a readable media stream.");
    let reader = SourceReader { source: AgileReference::new(&stream)?, size, blocks: Mutex::new(VecDeque::new()) };
    rf_player::open_random_access(name, size, move |offset, bytes| reader.read(offset, bytes))
}

impl MediaApp {
    pub(super) fn dlna_file(&self, path: &Path) -> Option<Arc<File>> {
        self.dlna.active.as_ref().filter(|(id, _)| id == path).map(|(_, file)| file.clone())
    }

    fn browse_dlna(&mut self, cx: &mut Context<Self>) {
        if self.dlna.request.is_some() { return; }
        let folder = self.dlna.location.last().map(|(_, folder)| folder.clone());
        self.dlna.entries.clear();
        self.dlna.state = None;
        self.dlna.truncated = false;
        let job = cx.background_spawn(async move { enumerate(folder) });
        self.dlna.request = Some(cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.dlna.request = None;
                match result {
                    Ok((items, false)) if items.is_empty() => {
                        this.dlna.state = Some(if this.dlna.location.is_empty() {
                            "No Windows media devices found."
                        } else { "No media in this folder." });
                    }
                    Ok((items, truncated)) => {
                        this.dlna.entries = items;
                        this.dlna.truncated = truncated;
                    }
                    Err(_) => this.dlna.state = Some("Windows could not browse media devices. Check network discovery."),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn dlna_panel(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let busy = self.dlna.request.is_some();
        let inside = !self.dlna.location.is_empty();
        let location = inside.then(|| self.dlna.location.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(" / "));
        let items = self.dlna.entries.iter().enumerate().map(|(index, item)| {
            let target = item.clone();
            let folder = matches!(item, Item::Directory { .. });
            let glyph = if !folder { L::CirclePlay } else if inside { L::Folder } else { L::HardDrive };
            network_entry(("dlna-entry", index), glyph, item.name().to_string(), None,
                if folder { L::ChevronRight } else { L::Play }, self, p, cx)
                .on_click(cx.listener(move |this, _, _, cx| match target.clone() {
                    Item::Directory { name, folder } => {
                        this.dlna.location.push((name, folder));
                        this.browse_dlna(cx);
                    }
                    Item::Media { name, file } => {
                        this.dlna.serial = this.dlna.serial.wrapping_add(1);
                        let path = device_path(this.dlna.serial, &name);
                        this.dlna.active = Some((path.clone(), file));
                        this.open_paths(vec![path], cx);
                    }
                }))
        }).collect::<Vec<_>>();
        let message = if busy {
            Some(network_state(L::LoaderCircle, if inside { "Opening media folder" } else { "Finding media servers" },
                Some("Waiting for Windows media discovery."), false, p))
        } else if let Some(state) = self.dlna.state {
            let warning = state.starts_with("Windows could not");
            let detail = if warning || !inside {
                Some("Check that network discovery is on and your server is on the same network.")
            } else { None };
            Some(network_state(if warning { L::CircleAlert } else { L::HardDrive }, state, detail, warning, p))
        } else if items.is_empty() {
            Some(network_state(L::HardDrive, "No servers searched yet", Some("Find media servers to see what they share."), false, p))
        } else {
            None
        };
        network_card(L::HardDrive, "Media servers", "Browse the music and videos a DLNA device shares with Windows.", p)
            .child(h_flex().gap_2().flex_wrap()
                .when(inside, |row| row.child(press_button("dlna-back", self, cx).icon(L::ArrowUp).label("Up").disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dlna.location.pop();
                        this.browse_dlna(cx);
                    }))))
                .child(press_button("discover-dlna", self, cx)
                    .icon(if inside { L::RefreshCw } else { L::Search })
                    .label(if inside { "Refresh" } else { "Find media devices" })
                    .disabled(busy).on_click(cx.listener(|this, _, _, cx| this.browse_dlna(cx)))))
            .when_some(location, |card, path| card.child(network_location("dlna-current-location", path, p)))
            .children(message)
            .when(!items.is_empty(), |card| card.child(v_flex().w_full().min_w_0().border_t_1().border_color(p.divider).pt_1().children(items)))
            .when(self.dlna.truncated, |col| {
                col.child(div().text_sm().text_color(p.text_secondary).child("Showing the first 800 folders and 1,500 files."))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_stream_reads_across_cache_block_boundaries() {
        init_com();
        let path = std::env::temp_dir().join(format!("directlook-winrt-{}.bin", std::process::id()));
        let data = (0..BLOCK as usize + 113).map(|i| ((i * 29) % 231) as u8).collect::<Vec<_>>();
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).unwrap();
        use std::io::Write as _;
        file.write_all(&data).unwrap();
        drop(file);
        let device_file = StorageFile::GetFileFromPathAsync(&windows::core::HSTRING::from(path.to_string_lossy().as_ref()))
            .unwrap().join().unwrap();
        let stream = device_file.OpenReadAsync().unwrap().join().unwrap();
        let len = stream.Size().unwrap();
        let reader = SourceReader { source: AgileReference::new(&stream).unwrap(), size: len, blocks: Mutex::new(VecDeque::new()) };
        let mut got = [0; 31];
        let position = BLOCK as usize - 9;
        reader.read(position as u64, &mut got).unwrap();
        assert_eq!(&got, &data[position..position + got.len()]);
        assert!(reader.read(len, &mut got).is_err());
        assert!(reader.read(u64::MAX, &mut got).is_err());
        assert!(reader.read(len, &mut []).is_ok());
        reader.at(0).unwrap();
        let kept = reader.blocks.lock().unwrap();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept.back().unwrap().0, 0, "cache hits update recency");
        drop(kept);
        drop(reader);
        drop(stream);
        drop(device_file);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn virtual_device_media_is_private_and_uses_a_safe_filename() {
        let path = device_path(8, r"Chapter: Test/clip.mp4");
        assert!(crate::look::stream::is_network(&path));
        assert_eq!(path.file_name().unwrap().to_string_lossy(), "Chapter_ Test_clip.mp4");
        assert!(file_kind(&path) == FileKind::Video);
    }
}

