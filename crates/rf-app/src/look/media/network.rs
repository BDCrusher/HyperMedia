//! User-initiated network discovery and folder/URL picking.

use std::path::{Path, PathBuf};
use std::collections::HashSet;

use gpui_kit::*;
use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Disableable, Icon, h_flex, v_flex};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use crate::theme::Palette;
use crate::look::{stream, viewers::file_name};
use super::{FileKind, MediaApp, Page, cast, file_kind, is_video};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc};
use std::time::Duration;
use super::view::press_button;

pub(super) fn network_card(glyph: L, title: &'static str, subtitle: &'static str, p: Palette) -> Div {
    v_flex().w_full().min_w_0().gap_3().p_4().rounded(px(12.))
        .border_1().border_color(p.border).bg(p.tile_bg)
        .child(h_flex().gap_3().items_center()
            .child(h_flex().size(px(36.)).flex_shrink_0().justify_center().rounded(px(8.)).bg(p.selection)
                .child(Icon::new(glyph).size(px(17.)).text_color(p.accent)))
            .child(v_flex().min_w_0().gap(px(2.))
                .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(title))
                .child(div().text_sm().text_color(p.text_secondary).child(subtitle))))
}

pub(super) fn network_state(glyph: L, title: impl Into<SharedString>, description: Option<&'static str>, warning: bool, p: Palette) -> Div {
    h_flex().w_full().min_w_0().items_start().gap_3().px_3().py_2().rounded(px(8.)).bg(p.tile_bg)
        .child(div().mt(px(2.)).flex_shrink_0().child(Icon::new(glyph).size(px(15.))
            .text_color(if warning { p.danger } else { p.text_secondary })))
        .child(v_flex().min_w_0().gap(px(2.))
            .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(p.text).child(title.into()))
            .when_some(description, |d, text| d.child(div().text_sm().text_color(p.text_secondary).child(text))))
}

pub(super) fn network_location(id: &'static str, path: String, p: Palette) -> Div {
    h_flex().w_full().min_w_0().gap_2().px_3().py_2().rounded(px(8.)).bg(p.address_bg)
        .child(Icon::new(L::Folder).size(px(15.)).flex_shrink_0().text_color(p.text_secondary))
        .child(div().id(id).aria_label(path.clone()).flex_1().min_w_0().truncate()
            .text_sm().text_color(p.text).child(path))
}

pub(super) fn network_entry(
    id: impl Into<ElementId>, glyph: L, title: String, subtitle: Option<String>, affordance: L,
    app: &MediaApp, p: Palette, cx: &Context<MediaApp>,
) -> Button {
    press_button(id, app, cx).ghost().w_full().h(px(if subtitle.is_some() { 44. } else { 36. })).px_2()
        .accessibility_label(title.clone())
        .child(h_flex().w_full().min_w_0().gap_3().items_center()
            .child(Icon::new(glyph).size(px(16.)).flex_shrink_0().text_color(p.text_secondary))
            .child(v_flex().min_w_0().flex_1().items_start()
                .child(div().w_full().truncate().text_sm().text_color(p.text).child(title))
                .when_some(subtitle, |d, text| d.child(div().w_full().truncate().text_xs().text_color(p.text_secondary).child(text))))
            .child(Icon::new(affordance).size(px(14.)).flex_shrink_0().text_color(p.text_secondary)))
}

#[derive(Clone)]
struct Entry {
    label: String,
    path: PathBuf,
    folder: bool,
}

#[derive(Default)]
pub(super) struct Network {
    prompt: Option<(Purpose, Entity<InputState>, Subscription)>,
    entries: Vec<Entry>,
    location: Option<PathBuf>,
    listing: Option<Task<()>>,
    folder_scan: Option<Task<()>>,
    discovered: bool,
    status: Option<&'static str>,
    cast_devices: Vec<cast::Device>,
    manual_cast_devices: Vec<cast::Device>,
    cast_scan: Option<Task<()>>,
    cast_job: Option<Task<()>>,
    cast_stop: Option<Arc<AtomicBool>>,
    cast_controls: Option<mpsc::SyncSender<cast::Command>>,
    cast_status: Option<cast::Status>,
    cast_info: Option<String>,
}

impl Drop for Network {
    fn drop(&mut self) {
        if let Some(stop) = self.cast_stop.take() { stop.store(true, Ordering::Relaxed); }
    }
}

#[derive(Clone, Copy)]
enum Purpose { Url(bool), AdaptiveUrl, Share, CastSeek, CastAddress }

#[derive(Clone, Copy, PartialEq, Eq)]
enum CastSource { File, Compatible, Url }

fn cast_time(text:&str)->Option<f64> {
    let items:Vec<_>=text.trim().split(':').collect();
    if items.is_empty() || items.len()>3 {return None;}
    let mut total=0f64;
    for (i,part) in items.iter().enumerate() {
        let tail=i+1==items.len();
        if part.is_empty() || !part.bytes().all(|b|b.is_ascii_digit() || (tail && b==b'.')) {return None;}
        let n=part.parse::<f64>().ok()?;
        if !n.is_finite() || (i>0 && n>=60.) {return None;}
        total=total*60.+n;
    }
    (total<=7.*24.*3600.).then_some(total)
}

fn net_path(s: &str) -> Option<PathBuf> {
    let text = s.trim();
    let smb = text.get(..6).is_some_and(|prefix| prefix.eq_ignore_ascii_case("smb://"));
    let normalized;
    let s = if smb {
        let parts = &text[6..];
        // Deliberately do not parse URI userinfo or expand URL-encoded separators.
        if parts.contains(['\\', '@', '%', '#']) { return None; }
        normalized = format!(r"\\{}", parts.replace('/', "\\"));
        normalized.as_str()
    } else { text };
    let remainder = s.strip_prefix(r"\\")?;
    if remainder.is_empty() || remainder.starts_with(['\\', '?', '.'])
        || s.chars().any(|c| c.is_control() || matches!(c, '/' | ':' | '<' | '>' | '*' | '|' | '?' | '"'))
        || remainder.trim_end_matches('\\').split('\\').any(|part| {
            part.is_empty() || part.trim_end_matches([' ', '.']).is_empty() || part.ends_with([' ', '.'])
        })
    {
        return None;
    }
    Some(PathBuf::from(s.trim_end_matches('\\')))
}

fn network_parent(path: &Path) -> Option<PathBuf> {
    if let Some(text) = path.to_str().and_then(|s| s.strip_prefix(r"\\")) {
        let mut parts = text.trim_end_matches('\\').split('\\').collect::<Vec<_>>();
        if parts.len() < 2 { return None; }
        parts.pop();
        return Some(PathBuf::from(format!(r"\\{}", parts.join("\\"))));
    }
    path.parent().filter(|p| p.has_root() && *p != path).map(Path::to_path_buf)
}

fn is_media(path: &Path) -> bool {
    match file_kind(path) {
        FileKind::Music => true,
        FileKind::Image => false,
        FileKind::Video => is_video(path),
    }
}

fn entries(path: Option<&Path>) -> anyhow::Result<Vec<Entry>> {
    use rf_win::{network, shellfolder};
    let mut out = Vec::new();
    if let Some(path) = path {
        if let Some(server) = network::server_root(path) {
            out = network::shares(&server)?.into_iter().map(|share| Entry {
                path: PathBuf::from(format!(r"\\{server}\{}", share.name)),
                label: share.name,
                folder: true,
            }).collect();
        } else {
            for entry in std::fs::read_dir(path)?.take(32_768).flatten() {
                let path = entry.path();
                let Ok(kind) = entry.file_type() else { continue };
                if kind.is_dir() || is_media(&path) {
                    out.push(Entry { label: entry.file_name().to_string_lossy().into_owned(), path, folder: kind.is_dir() });
                }
            }
        }
    } else {
        out.extend(rf_win::drives::mapped_drives().into_iter().map(|(drive, share)| Entry {
            label: format!("{drive}: {share}"), path: PathBuf::from(format!("{drive}:\\")), folder: true,
        }));
        out.extend(network::network_shortcuts().into_iter().filter_map(|(label, path)| Some(Entry {
            path: net_path(path.to_str()?)?, label, folder: true,
        })));
        let _ = shellfolder::list(shellfolder::NETWORK, &|| false, &mut |batch| {
            for item in batch {
                if item.is_folder && let Some(path) = item.fs_path.as_ref().and_then(|p| net_path(&p.to_string_lossy()))
                    .or_else(|| net_path(&item.parsing))
                {
                    out.push(Entry { label: item.name, path, folder: true });
                }
            }
        });
    }
    let mut seen = HashSet::new();
    out.retain(|entry| seen.insert(entry.path.to_string_lossy().to_lowercase()));
    out.sort_by(|a, b| b.folder.cmp(&a.folder).then_with(|| rf_core::sort::natural_cmp(&a.label, &b.label)));
    Ok(out)
}

const FOLDER_LIMIT: usize = 25_000;

fn folder_media(roots: Vec<PathBuf>) -> (Vec<PathBuf>, bool) {
    use std::os::windows::fs::MetadataExt;
    const REPARSE_POINT: u32 = 0x400;
    let mut todo = roots;
    let mut files = Vec::new();
    let mut visited = HashSet::new();
    let mut budget = FOLDER_LIMIT;
    while let Some(folder) = todo.pop() {
        if !visited.insert(folder.to_string_lossy().to_lowercase()) { continue; }
        let Ok(items) = std::fs::read_dir(folder) else { continue };
        for item in items {
            if budget == 0 { break; }
            budget -= 1;
            let Ok(item) = item else { continue };
            let Ok(kind) = item.file_type() else { continue };
            if kind.is_dir() {
                // Skip junctions, symlinks and other reparse directories to avoid cycling
                // and wandering out of the selected tree.
                if item.metadata().is_ok_and(|m| m.file_attributes() & REPARSE_POINT == 0) {
                    todo.push(item.path());
                }
            } else if kind.is_file() && is_media(&item.path()) {
                files.push(item.path());
            }
        }
        if budget == 0 { break; }
    }
    let mut seen = HashSet::new();
    files.retain(|p| seen.insert(p.to_string_lossy().to_lowercase()));
    files.sort_by(|a, b| rf_core::sort::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    (files, budget == 0)
}

impl MediaApp {
    pub(super) fn network_prompt_open(&self) -> bool { self.network.prompt.is_some() }

    pub(super) fn close_network_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.network.prompt = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn show_network_prompt(&mut self, purpose: Purpose, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = match purpose { Purpose::Url(_) => "https://example.com/video.mp4", Purpose::AdaptiveUrl => "https://example.com/live.m3u8", Purpose::Share => r"\\Server\Share", Purpose::CastSeek => "Minutes:seconds, e.g. 12:30", Purpose::CastAddress => "192.168.1.25" };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) { this.submit_network_prompt(window, cx); }
        });
        window.focus(&input.read(cx).focus_handle(cx), cx);
        self.network.prompt = Some((purpose, input, sub));
        self.message = None;
        cx.notify();
    }

    pub(super) fn pick_network_url(&mut self, append: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.show_network_prompt(Purpose::Url(append), window, cx);
    }

    fn submit_network_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((purpose, input, _)) = &self.network.prompt else { return };
        let value = input.read(cx).value();
        match *purpose {
            Purpose::CastAddress => match cast::manual_device(&value) {
                Ok(device) => {
                    let known=self.network.cast_devices.iter().chain(&self.network.manual_cast_devices)
                        .any(|previous|previous.address==device.address);
                    if !known {
                        if self.network.manual_cast_devices.len()>=8 { self.network.manual_cast_devices.remove(0); }
                        self.network.manual_cast_devices.push(device);
                    }
                    self.network.cast_info=None;
                    self.close_network_prompt(window,cx);
                }
                Err(e) => {
                    self.message=Some(e.to_string().into());
                    cx.notify();
                }
            },
            Purpose::CastSeek => {
                if let Some(at)=cast_time(&value) {
                    if self.network.cast_status.is_some_and(|s|s.can_seek)
                        && let Some(controls)=&self.network.cast_controls
                    { let _=controls.try_send(cast::Command::SeekTo(at)); }
                    self.close_network_prompt(window,cx);
                } else {
                    self.message=Some("Enter a time like 12:30, or a number of seconds.".into());
                    cx.notify();
                }
            }
            Purpose::Share => {
                if let Some(path) = net_path(&value) {
                    self.close_network_prompt(window, cx);
                    self.discover_network(Some(path), cx);
                } else {
                    self.message = Some(r"Enter a share such as \\Server\Share or smb://Server/Share.".into());
                    cx.notify();
                }
            }
            Purpose::AdaptiveUrl => {
                if let Some(path)=stream::adaptive_path(&value) {
                    self.close_network_prompt(window,cx);
                    self.open_paths(vec![path],cx);
                } else {
                    self.message=Some("Enter a direct HTTP or HTTPS HLS or DASH manifest URL.".into());
                    cx.notify();
                }
            }
            Purpose::Url(append) => {
                if let Some(path) = stream::network_path(&value) {
                    self.close_network_prompt(window, cx);
                    if append { self.append(vec![path], cx); } else { self.open_paths(vec![path], cx); }
                } else {
                    self.message = Some("Enter a direct HTTP or HTTPS media URL.".into());
                    cx.notify();
                }
            }
        }
    }

    pub(super) fn render_network_prompt(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (purpose, input, _) = self.network.prompt.as_ref()?;
        let (title, action) = match purpose {
            Purpose::Share => ("Browse network", "Browse"),
            Purpose::CastSeek => ("Jump to time on receiver", "Jump"),
            Purpose::CastAddress => ("Add Chromecast by local IP address", "Add device"),
            Purpose::AdaptiveUrl => ("Open live or adaptive HLS / DASH", "Open stream"),
            Purpose::Url(true) => ("Add URL to play queue", "Add"),
            Purpose::Url(false) => ("Open media URL", "Open"),
        };
        Some(h_flex().w_full().px_3().py_2().gap_3().flex_wrap().items_center()
            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
            .child(div().flex_1().min_w_0().child(Input::new(input).w_full()))
            .child(press_button("submit-network-address", self, cx).label(action)
                .on_click(cx.listener(|this, _, w, cx| this.submit_network_prompt(w, cx))))
            .child(press_button("close-network-address", self, cx).label("Cancel")
                .on_click(cx.listener(|this, _, w, cx| this.close_network_prompt(w, cx))))
            .into_any_element())
    }

    fn discover_network(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.network.listing.is_some() { return; }
        let scan_path = path.clone();
        self.network.location = path;
        self.network.status = None;
        self.network.entries.clear();
        let job = cx.background_spawn(async move { entries(scan_path.as_deref()) });
        self.network.listing = Some(cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.network.listing = None;
                this.network.discovered = true;
                match result {
                    Ok(entries) => this.network.entries = entries,
                    Err(_) => this.network.status = Some("Couldn’t open this location. Check the connection and permissions."),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn show_cast_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.expanded { self.collapse(window, cx); }
        self.go(Page::Network, window, cx);
        self.find_cast_devices(cx);
    }

    fn find_cast_devices(&mut self, cx: &mut Context<Self>) {
        if self.network.cast_scan.is_some() || self.network.cast_stop.is_some() { return; }
        self.network.cast_info = None;
        self.network.cast_devices.clear();
        let job = cx.background_spawn(async { cast::discover() });
        self.network.cast_scan = Some(cx.spawn(async move |this, cx| {
            let devices = job.await;
            let _ = this.update(cx, |this, cx| {
                this.network.cast_scan = None;
                match devices {
                    Ok(devices) if devices.is_empty() => {
                        this.network.cast_info = Some("No Chromecast devices found on this network.".into());
                    }
                    Ok(devices) => { this.network.cast_devices = devices; }
                    Err(_) => { this.network.cast_info = Some("Could not discover Chromecast devices.".into()); }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn begin_cast(&mut self, device: cast::Device, mode: CastSource, cx: &mut Context<Self>) {
        let Some(path) = self.current.clone().filter(|file| match mode {
            CastSource::File=>cast::can_cast(file),
            CastSource::Compatible=>cast::can_cast_compatible(file),
            CastSource::Url=>cast::can_cast_network(file),
        }) else {return};
        let ffmpeg=if mode==CastSource::Compatible {
            let Some(exe)=super::formats::installed() else {
                self.network.cast_info=Some("The optional FFmpeg pack is not installed.".into());
                cx.notify();
                return;
            };
            Some(exe)
        } else {None};
        if self.network.cast_stop.is_some() {return;}
        let name = device.label.clone();
        let title = file_name(&path);
        let chosen_path = path.clone();
        let local = self.status(cx);
        let position = if local.ended { 0. } else { local.position };
        let autoplay = local.playing || local.ended || local.duration <= 0.;
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let (sender, receiver) = mpsc::channel();
        let (commands, commands_rx) = mpsc::sync_channel(16);
        if std::thread::Builder::new().name("directlook-cast".into()).spawn(move || {
            if let Some(exe)=ffmpeg {
                cast::run_compatible(device,path,title,position,autoplay,exe,worker_stop,commands_rx,sender);
            } else if mode==CastSource::Url {
                cast::run_network(device,path,title,position,autoplay,worker_stop,commands_rx,sender);
            } else {
                cast::run(device,path,title,position,autoplay,worker_stop,commands_rx,sender);
            }
        }).is_err() {
            self.network.cast_info = Some("Could not start casting.".into());
            cx.notify();
            return;
        }
        self.network.cast_stop = Some(stop);
        self.network.cast_controls = Some(commands);
        self.network.cast_status = None;
        self.network.cast_info = Some(if mode==CastSource::Compatible {format!("Preparing a temporary compatible copy for {name}.")} else {format!("Connecting to {name}.")});
        self.network.cast_job = Some(cx.spawn(async move |this, cx| {
            loop {
                match receiver.try_recv() {
                    Ok(cast::Event::Status(reported)) => {
                        let _ = this.update(cx, |this, cx| {
                            if this.network.cast_stop.as_ref().is_none_or(|stop| stop.load(Ordering::Relaxed)) { return; }
                            if this.network.cast_status.is_none()
                                && this.current.as_ref() == Some(&chosen_path) && this.status(cx).playing
                            {
                                this.toggle_play(cx);
                            }
                            this.network.cast_status = Some(reported);
                            this.network.cast_info = Some(format!("Casting to {name}"));
                            cx.notify();
                        });
                    }
                    outcome => {
                        if matches!(outcome, Err(mpsc::TryRecvError::Empty)) {
                            cx.background_executor().timer(Duration::from_millis(100)).await;
                            continue;
                        }
                        let _ = this.update(cx, |this, cx| {
                            this.network.cast_stop = None;
                            this.network.cast_controls = None;
                            this.network.cast_status = None;
                            this.network.cast_info = Some(match outcome {
                                Ok(cast::Event::Failed(message)) => message,
                                _ => "Casting ended.".into(),
                            });
                            cx.notify();
                        });
                        break;
                    }
                }
            }
        }));
        cx.notify();
    }

    fn cast_panel(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        use cast::Command;
        use crate::look::viewers::video::clock;

        let active = self.network.cast_stop.is_some();
        let scanning = self.network.cast_scan.is_some();
        let source = self.current.as_deref().filter(|path| cast::can_cast(path));
        let compatible = self.current.as_deref().is_some_and(cast::can_cast_compatible);
        let url_source = self.current.as_deref().is_some_and(cast::can_cast_network);
        let ffmpeg_installed = compatible && super::formats::installed().is_some();
        let status = self.network.cast_status;
        let devices = self.network.cast_devices.iter()
            .chain(self.network.manual_cast_devices.iter().filter(|manual| !self.network.cast_devices.iter()
                .any(|known| known.address==manual.address)))
            .enumerate().map(|(i, device)| {
            let direct=device.clone();
            let convert=device.clone();
            let url=device.clone();
            v_flex().w_full().gap_1()
                .when(!url_source, |row| row.child(network_entry(("cast-to-device", i), L::Monitor, device.label.clone(),
                    Some("Cast original file".into()), L::Cast, self, p, cx)
                    .disabled(active || source.is_none())
                    .on_click(cx.listener(move |this, _, _, cx| this.begin_cast(direct.clone(), CastSource::File, cx)))))
                .when(url_source, |row| row.child(network_entry(("cast-public-url", i), L::Globe,
                    format!("Cast direct URL to {}",device.label), Some("Receiver fetches the link directly. Use a trusted URL.".into()),
                    L::Cast, self, p, cx).disabled(active)
                    .on_click(cx.listener(move |this, _, _, cx| this.begin_cast(url.clone(), CastSource::Url, cx)))))
                .when(ffmpeg_installed, |row| row.child(network_entry(("cast-compatible-device", i),
                    L::Cast, format!("Cast compatible copy to {}",device.label), Some("Uses installed FFmpeg: temporary H.264/AAC MP4".into()),
                    L::ChevronRight, self,p,cx).disabled(active)
                    .on_click(cx.listener(move |this, _, _, cx| this.begin_cast(convert.clone(), CastSource::Compatible, cx)))))
        }).collect::<Vec<_>>();
        let message = if scanning {
            Some(network_state(L::LoaderCircle, "Looking for Chromecasts", Some("Keep your receiver on and connected to the same network."), false, p))
        } else if let Some(ref info) = self.network.cast_info {
            let detail = info.starts_with("No Chromecast").then_some("Check that your receiver is on and connected to the same network.");
            let warning = !active && !info.starts_with("No Chromecast") && info != "Casting ended.";
            let glyph = if warning { L::CircleAlert } else if active && status.is_none() { L::LoaderCircle } else { L::Cast };
            Some(network_state(glyph, info.clone(), detail, warning, p))
        } else if devices.is_empty() {
            Some(network_state(L::Monitor, "No devices searched yet", Some("Find devices on a trusted network to get started."), false, p))
        } else {
            None
        };

        network_card(L::Cast, "Cast to a device", "Cast a local file or a supported public HTTPS media URL.", p)
            .child(h_flex().gap_2().flex_wrap()
                .child(press_button("scan-for-chromecast", self, cx).icon(L::Search).label(if self.network.cast_devices.is_empty() { "Find Chromecast devices" } else { "Scan again" })
                    .disabled(scanning || active)
                    .on_click(cx.listener(|this, _, _, cx| this.find_cast_devices(cx))))
                .child(press_button("add-chromecast-address", self, cx).label("Add by IP")
                    .disabled(active)
                    .on_click(cx.listener(|this, _, w, cx| this.show_network_prompt(Purpose::CastAddress, w, cx))))
                .when(active, |row| row.child(press_button("stop-chromecast", self, cx).icon(L::Square).label("Stop casting")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(stop) = &this.network.cast_stop { stop.store(true, Ordering::Relaxed); }
                        this.network.cast_info = Some("Stopping cast.".into());
                        this.network.cast_status = None;
                        cx.notify();
                    })))))
            .children(message)
            .when_some(status, |row, status| {
                let transport = [
                    ("cast-pause-toggle", if status.paused {"Resume"} else {"Pause"}, if status.paused { L::Play } else { L::Pause }, Command::Toggle, status.can_pause || status.paused),
                    ("cast-back", "Back 10 sec", L::RotateCcw, Command::SeekBy(-10.), status.can_seek && status.position.is_some()),
                    ("cast-forward", "Forward 10 sec", L::RotateCw, Command::SeekBy(10.), status.can_seek && status.position.is_some()),
                    ("cast-volume-down", "Volume down", L::Volume1, Command::VolumeBy(-0.1), status.can_volume && status.volume.is_some()),
                    ("cast-volume-up", "Volume up", L::Volume2, Command::VolumeBy(0.1), status.can_volume && status.volume.is_some()),
                    ("cast-mute-toggle", if status.muted==Some(true) {"Unmute receiver"} else {"Mute receiver"},
                        L::Volume1, Command::ToggleMute, status.can_volume && status.muted.is_some()),
                ];
                row.child(h_flex().gap_2().items_center().flex_wrap()
                    .children(transport.into_iter().map(|(id, label, icon, command, enabled)| {
                        press_button(id, self, cx).icon(icon).label(label).disabled(!enabled)
                            .on_click(cx.listener(move |this, _, _, _| {
                                if let Some(controls) = &this.network.cast_controls { let _ = controls.try_send(command); }
                            }))
                    }))
                    .when(status.can_seek,|view|view.child(press_button("cast-jump",self,cx).label("Jump to time")
                        .on_click(cx.listener(|this,_,w,cx|this.show_network_prompt(Purpose::CastSeek,w,cx)))))
                    .when_some(status.position, |view, at| {
                        let time = status.duration.map_or_else(|| clock(at), |duration| format!("{} / {}", clock(at), clock(duration)));
                        view.child(div().px_2().text_sm().text_color(p.text_secondary).child(time))
                    }))
            })
            .when(!active && source.is_none() && !ffmpeg_installed && !url_source && !devices.is_empty(), |row| {
                row.child(network_state(L::CirclePlay, "Open a compatible file first",
                    Some("Try an H.264 MP4 video or an MP3 track, then choose a device below."), false, p))
            })
            .when(!active && source.is_some() && !devices.is_empty(), |row| {
                let file = source.map(file_name).unwrap_or_default();
                row.child(div().text_sm().text_color(p.text_secondary).truncate().child(format!("Ready to cast: {file}")))
            })
            .when(!active && compatible && !ffmpeg_installed && !devices.is_empty(), |row| {
                row.child(div().text_sm().text_color(p.text_secondary).child("Compatible copies require the optional FFmpeg pack. Nothing is downloaded automatically."))
            })
            .when(!devices.is_empty(), |row| row.child(v_flex().w_full().min_w_0().gap_2().border_t_1().border_color(p.divider).pt_1().children(devices)))
    }

    pub(super) fn network_page(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let location = self.network.location.as_deref();
        let busy = self.network.listing.is_some();
        let target = self.network.location.clone();
        let has_files=self.network.entries.iter().any(|entry|!entry.folder);
        let entries = self.network.entries.iter().take(2000).enumerate().map(|(i, entry)| {
            let path = entry.path.clone();
            let folder = entry.folder;
            let context = location.is_none().then(|| path.to_string_lossy().into_owned()).filter(|text| *text != entry.label);
            network_entry(("network-entry", i), if folder { L::Folder } else { L::CirclePlay }, entry.label.clone(), context,
                if folder { L::ChevronRight } else { L::Play }, self, p, cx)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if folder { this.discover_network(Some(path.clone()), cx); }
                    else { this.open_paths(vec![path.clone()], cx); }
                }))
        }).collect::<Vec<_>>();
        let recent: Vec<_> = self.library.recent.iter().filter(|path| net_path(&path.to_string_lossy()).is_some())
            .enumerate().map(|(i, path)| {
                let path = path.clone();
                network_entry(("recent-network-file", i), L::CirclePlay, file_name(&path),
                    network_parent(&path).map(|parent| parent.to_string_lossy().into_owned()), L::Play, self, p, cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.open_paths(vec![path.clone()], cx)))
            }).collect();
        let state = if busy {
            Some(network_state(L::LoaderCircle, if location.is_some() { "Opening shared folder" } else { "Finding shared folders" },
                Some("Windows may take a moment to respond."), false, p))
        } else if self.network.status.is_some() {
            Some(network_state(L::CircleAlert, "Couldn't open this share", Some("Check the address, connection and permissions, then retry."), true, p))
        } else if !entries.is_empty() {
            None
        } else if location.is_some() {
            Some(network_state(L::FolderOpen, "Nothing playable here", Some("No music, videos or subfolders were found."), false, p))
        } else if self.network.discovered {
            Some(network_state(L::Network, "No shared folders found", Some("Enter a share address directly if you know it."), false, p))
        } else {
            Some(network_state(L::Network, "No shares searched yet", Some("Find mapped drives and nearby servers, or enter a share address."), false, p))
        };

        v_flex().gap_3().w_full().min_w_0()
            .child(network_card(L::Globe, "Open a media URL", "Play a direct HTTP(S) file, on-demand HLS, or supported DASH (.mpd).", p)
                .child(h_flex().gap_2().flex_wrap()
                    .child(press_button("open-network-url", self, cx).icon(L::Globe).label("Open URL")
                        .on_click(cx.listener(|this, _, w, cx| this.pick_network_url(false, w, cx))))
                    .child(press_button("queue-network-url", self, cx).label("Add URL to queue")
                        .on_click(cx.listener(|this, _, w, cx| this.pick_network_url(true, w, cx))))
                    .child(press_button("open-adaptive-hls", self, cx).label("Open live / adaptive")
                        .on_click(cx.listener(|this,_,w,cx|this.show_network_prompt(Purpose::AdaptiveUrl,w,cx))))))
            .child(network_card(L::Network, "Shared folders", "Browse Windows shares (SMB), mapped drives and network locations.", p)
                .child(h_flex().gap_2().flex_wrap()
                    .when_some(location, |row, path| {
                        let parent = network_parent(path);
                        row.child(press_button("network-up", self, cx).icon(L::ArrowUp).label("Up").disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| this.discover_network(parent.clone(), cx))))
                    })
                    .child(press_button("open-network-share", self, cx).icon(L::FolderOpen).label("Enter share address").disabled(busy)
                        .on_click(cx.listener(|this, _, w, cx| this.show_network_prompt(Purpose::Share, w, cx))))
                    .child(press_button("refresh-network-servers", self, cx)
                        .icon(if location.is_some() { L::RefreshCw } else { L::Search })
                        .label(if self.network.status.is_some() { "Retry" } else if location.is_some() { "Refresh" } else { "Find servers" })
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| this.discover_network(target.clone(), cx)))))
                .when(location.is_some() && !busy && has_files, |card| {
                    card.child(h_flex().gap_2().flex_wrap()
                        .child(press_button("play-share-folder", self, cx).icon(L::Play).label("Play files in folder")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let files=this.network.entries.iter().filter(|entry|!entry.folder)
                                    .map(|entry|entry.path.clone()).collect::<Vec<_>>();
                                if !files.is_empty(){this.open_paths(files,cx);}
                            })))
                        .child(press_button("queue-share-folder", self, cx).label("Add folder files to queue")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let files=this.network.entries.iter().filter(|entry|!entry.folder)
                                    .map(|entry|entry.path.clone()).collect::<Vec<_>>();
                                if !files.is_empty(){this.append(files,cx);}
                            }))))
                })
                .when_some(location, |card, path| card.child(network_location("smb-current-location", path.to_string_lossy().into_owned(), p)))
                .children(state)
                .when(!entries.is_empty(), |card| card.child(v_flex().w_full().min_w_0().border_t_1().border_color(p.divider).pt_1().children(entries)))
                .when(self.network.entries.len() > 2000, |card| card.child(div().text_sm().text_color(p.text_secondary).child("Showing the first 2,000 items in this location."))))
            .child(self.dlna_panel(p, cx))
            .child(self.cast_panel(p, cx))
            .when(!recent.is_empty(), |view| view.child(
                network_card(L::CirclePlay, "Recently opened", "Return to an audio or video file on a share.", p)
                    .child(v_flex().w_full().min_w_0().border_t_1().border_color(p.divider).pt_1().children(recent))))
    }

    pub(super) fn pick_playback_folders(&mut self, append: bool, cx: &mut Context<Self>) {
        let picker = super::dialogs::open(cx, if append { "Add folders to play queue" } else { "Open media folders" }, true, true, None);
        cx.spawn(async move |this, cx| {
            match picker.await {
                Ok(Ok(Some(paths))) => {
                    let _ = this.update(cx, |this, cx| this.scan_playback_folders(paths, append, cx));
                }
                Ok(Ok(None)) => (),
                _ => { let _ = this.update(cx, |this, cx| {
                    this.message = Some("The folder picker couldn’t open.".into());
                    cx.notify();
                }); }
            }
        }).detach();
    }

    fn scan_playback_folders(&mut self, paths: Vec<PathBuf>, append: bool, cx: &mut Context<Self>) {
        self.message = Some("Finding audio and video…".into());
        let job = cx.background_spawn(async move { folder_media(paths) });
        self.network.folder_scan = Some(cx.spawn(async move |this, cx| {
            let (paths, limited) = job.await;
            let _ = this.update(cx, |this, cx| {
                this.network.folder_scan = None;
                this.message = None;
                if paths.is_empty() {
                    this.message = Some("No playable audio or video found in those folders.".into());
                } else if append {
                    this.append(paths, cx);
                } else {
                    this.open_paths(paths, cx);
                }
                if limited { this.message = Some("Stopped after scanning 25,000 folder entries.".into()); }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unc_navigation_goes_up_through_the_server() {
        assert_eq!(network_parent(Path::new(r"\\server\share\Folder")), Some(PathBuf::from(r"\\server\share")));
        assert_eq!(network_parent(Path::new(r"\\server\share")), Some(PathBuf::from(r"\\server")));
        assert!(network_parent(Path::new(r"\\server")).is_none());
    }

    #[test]
    fn permits_unc_and_rejects_devices_or_parent_components() {
        assert_eq!(net_path(r" \\Server\Share\ "), Some(PathBuf::from(r"\\Server\Share")));
        assert_eq!(net_path("SMB://Server/Share/Folder/"), Some(PathBuf::from(r"\\Server\Share\Folder")));
        for invalid in ["smb://user@server/share", "smb://server/share/%2e%2e", "smb://server//share",
            "smb://server/share/.. ", "smb://server/share./child", "smb://server/share?bad", "smb://server/share#bad"] {
            assert!(net_path(invalid).is_none(), "{invalid}");
        }
        for invalid in [r"C:\tmp", r"\\?\C:\", r"\\.\pipe", r"\\server\share\..", r"\\server", r"\\"] {
            if invalid == r"\\server" { assert!(net_path(invalid).is_some()); }
            else { assert!(net_path(invalid).is_none(), "{invalid}"); }
        }
    }
}
