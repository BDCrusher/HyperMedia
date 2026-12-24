//! DirectLook's Open, Folder, and Save dialogs. A closed RustyFiles picker is
//! a cancellation, not a reason to show a second dialog.
use std::path::{Path, PathBuf};

use futures::channel::oneshot;
use gpui_kit::{App, Global, PathPromptOptions};
use rustyfiles_dialog::proto::{Filter, Mode, Request};

type Reply<T> = oneshot::Receiver<anyhow::Result<Option<T>>>;

pub(super) struct Owner(pub isize);
impl Global for Owner {}

fn dispatch<T: 'static>(
    cx: &App,
    mut request: Request,
    fallback: impl FnOnce(&mut App) -> Reply<T> + 'static,
    selected: impl FnOnce(Vec<PathBuf>) -> Option<T> + 'static,
) -> Reply<T> {
    let (answer, receiver) = oneshot::channel();
    if request.owner == 0 {
        request.owner = cx.try_global::<Owner>().map_or(0, |owner| owner.0);
    }
    request.app = if crate::look::media_mode::standalone(){"hypermedia.exe"}else{"directlook.exe"}.into();
    let windows_only = cx.global::<crate::settings::Settings>().dialog_windows_apps
        .iter().any(|app| app.eq_ignore_ascii_case(&request.app));
    let (tx, rx) = oneshot::channel();
    if !windows_only&&!crate::look::media_mode::standalone() {
        let _ = std::thread::Builder::new().name("directlook-picker".into()).spawn(move || {
            let sibling = std::env::current_exe().ok().map(|exe| exe.with_file_name("rustyfiles.exe"));
            let installed = std::env::var_os("LOCALAPPDATA").map(|root|
                PathBuf::from(root).join("rustyfiles").join("current").join("rustyfiles.exe"));
            let profile=crate::look::media_mode::host_profile().map(Path::to_owned);
            let picked = sibling.into_iter().chain(installed).find(|exe| exe.is_absolute() && exe.is_file())
                .and_then(|exe| rustyfiles_dialog::pick_from_executable(&request, &exe, profile.as_deref()));
            let _ = tx.send(picked);
        });
    } else {
        drop(tx);
    }
    cx.spawn(async move |cx| {
        let value = match rx.await.ok().flatten() {
            Some(reply) if !reply.windows => {
                Ok(reply.ok.then(|| reply.paths.into_iter().map(PathBuf::from).collect()).and_then(selected))
            }
            _ => match cx.update(fallback).await {
                Ok(value) => value,
                Err(_) => Ok(None),
            },
        };
        let _ = answer.send(value);
    }).detach();
    receiver
}

pub(super) fn open(
    cx: &App, title: &'static str, folders: bool, multi: bool,
    filter: Option<(&str, &str)>,
) -> Reply<Vec<PathBuf>> {
    let filters = if folders { Vec::new() } else {
        filter.into_iter().chain(std::iter::once(("All files", "*.*")))
            .map(|(name, spec)| Filter { name: name.into(), spec: spec.into() }).collect()
    };
    let request = Request {
        mode: if folders { Mode::Folder } else { Mode::Open },
        multi, title: title.into(), ok_label: if folders { "Select" } else { "Open" }.into(),
        filters, filter_index: 1, ..Default::default()
    };
    dispatch(cx, request, move |app| app.prompt_for_paths(PathPromptOptions {
        files: !folders, directories: folders, multiple: multi, prompt: Some(title.into()),
    }), move |mut paths| {
        if !multi { paths.truncate(1); }
        (!paths.is_empty()).then_some(paths)
    })
}

pub(super) fn save(
    cx: &App, title: &str, folder: &Path, name: &str, filter: (&str, &str),
    owner: Option<isize>,
) -> Reply<PathBuf> {
    let ext = rustyfiles_dialog::proto::first_ext(filter.1).unwrap_or_default();
    let request = Request {
        mode: Mode::Save, title: title.into(), ok_label: "Save".into(),
        folder: folder.is_absolute().then(|| folder.to_string_lossy().into_owned()),
        file_name: name.into(), default_ext: ext, overwrite_prompt: true,
        filters: vec![Filter { name: filter.0.into(), spec: filter.1.into() }],
        filter_index: 1, owner: owner.unwrap_or_default(), ..Default::default()
    };
    let folder = folder.to_path_buf();
    let name = name.to_owned();
    let title = title.to_owned();
    let filters = (filter.0.to_owned(), filter.1.to_owned());
    dispatch(cx, request, move |app| {
        if let Some(owner) = owner.filter(|owner| *owner != 0) {
            // Crop's Windows fallback must keep the dedicated image window as owner.
            let (tx, rx) = oneshot::channel();
            let suggested = folder.join(&name).to_string_lossy().into_owned();
            rf_win::sta::run(move |_| {
                let result = rf_win::dialogs::pick(windows::Win32::Foundation::HWND(owner as *mut _),
                    &title, rf_win::dialogs::Pick::Save {
                        filters: &[(&filters.0, &filters.1)], default_name: &suggested,
                    });
                let _ = tx.send(Ok(result));
            });
            rx
        } else {
            app.prompt_for_new_path(&folder, Some(&name))
        }
    }, |paths| paths.into_iter().next())
}

/// Pick one existing file or folder for an export tool. Use the actual viewer
/// as the owner, including when its Tools menu is still losing focus.
pub(super) fn select_one(
    cx: &App, title: &str, filter: Option<(&str, &str)>,
    start: Option<&Path>, owner: isize,
) -> Reply<PathBuf> {
    let folders = filter.is_none();
    let filters = filter.into_iter().map(|(name, spec)| Filter { name: name.into(), spec: spec.into() }).collect();
    let request = Request {
        mode: if folders { Mode::Folder } else { Mode::Open },
        title: title.into(), ok_label: if folders { "Select" } else { "Open" }.into(),
        folder: start.filter(|p| p.is_absolute()).map(|p| p.to_string_lossy().into_owned()),
        filters, filter_index: 1, owner, ..Default::default()
    };
    let title = title.to_owned();
    let filter = filter.map(|(name, spec)| (name.to_owned(), spec.to_owned()));
    dispatch(cx, request, move |_| {
        let (send, reply) = oneshot::channel();
        rf_win::sta::run(move |fallback| {
            let hwnd = if owner == 0 { fallback } else { windows::Win32::Foundation::HWND(owner as *mut _) };
            let path = if let Some((label, spec)) = filter {
                rf_win::dialogs::pick(hwnd, &title, rf_win::dialogs::Pick::File { filters: &[(&label, &spec)] })
            } else {
                rf_win::dialogs::pick(hwnd, &title, rf_win::dialogs::Pick::Folder)
            };
            let _ = send.send(Ok(path));
        });
        reply
    }, |paths| paths.into_iter().next())
}

/// Older photo tools specify a proposed absolute path. Split it into the
/// RustyFiles dialog's initial directory and file-name fields.
pub(super) fn save_suggested(
    cx: &App, title: &str, suggested: &Path, filter: (&str, &str), owner: isize,
) -> Reply<PathBuf> {
    let folder = suggested.parent().unwrap_or_else(|| Path::new("."));
    let name = suggested.file_name().unwrap_or_default().to_string_lossy();
    save(cx, title, folder, &name, filter, Some(owner))
}
