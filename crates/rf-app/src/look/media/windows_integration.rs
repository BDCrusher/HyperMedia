//! Opt-in Windows setup. Never changes the user's chosen Windows defaults.
use std::{os::windows::process::CommandExt, path::PathBuf, process::Command};
use gpui_kit::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::component::{Sizable, Disableable, h_flex, v_flex};
use gpui_kit::component::button::{Button, ButtonVariants};
use super::MediaApp;
use crate::theme::Palette;

fn setup_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let script = exe.with_file_name("DirectLook Windows Integration.ps1");
    (exe.with_file_name("build.json").is_file() && script.is_file()).then_some(script)
}

fn paired() -> bool {
    std::env::var_os("LOCALAPPDATA").is_some_and(|p| {
        PathBuf::from(p).join("rustyfiles").join("directlook-media-pairing.json").is_file()
    })
}

fn extensions() -> String {
    let mut list = super::image::EXTENSIONS.to_vec();
    list.extend(rf_player::AUDIO_EXTENSIONS);
    list.extend(rf_player::VIDEO_EXTENSIONS);
    list.extend(["wmv", "wma", "jp2", "j2k", "jpf", "jpx", "j2c", "hevc", "h265", "265",
        "flv", "f4v", "rm", "rmvb", "ogv", "dv", "dif", "asf", "3g2", "mjpeg", "mjpg",
        "eac3", "ec3", "dts", "dtshd", "ape", "wv", "caf", "tta", "amr", "au", "snd"]);
    list.sort_unstable();
    list.dedup();
    list.join(",")
}

impl MediaApp {
    fn run_windows_setup(&mut self, action: &'static str, cx: &mut Context<Self>) {
        if self.windows_setup_busy { return; }
        let Some(script) = setup_path() else {
            self.message = Some("Open HyperMedia from Builds\\Latest to use Windows integration.".into());
            cx.notify();
            return;
        };
        let shell = std::env::var_os("SystemRoot").map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        self.windows_setup_busy = true;
        self.message = Some("Applying Windows integration…".into());
        let work = cx.background_spawn(async move {
            let output = Command::new(shell)
                .creation_flags(0x0800_0000)
                .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "RemoteSigned", "-File"])
                .arg(script).args(["-Action", action])
                .env("DIRECTLOOK_ASSOC_EXTENSIONS", extensions()).output();
            match output {
                Ok(result) if result.status.success() => String::from_utf8_lossy(&result.stdout).trim().to_owned(),
                Ok(result) => {
                    let error = String::from_utf8_lossy(&result.stderr);
                    let message = error.lines().find_map(|line| line.split_once("DIRECTLOOK_SETUP: ").map(|(_, message)| message))
                        .unwrap_or("Windows setup could not finish. No restart was forced.");
                    message.to_owned()
                }
                Err(error) => format!("Could not start Windows setup: {error}"),
            }
        });
        cx.spawn(async move |weak, cx| {
            let result = work.await;
            let _ = weak.update(cx, |this, cx| {
                this.windows_setup_busy = false;
                this.message = Some(result.into());
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    pub(super) fn windows_integration_settings(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        use gpui_kit::assets::IconName as L;
        use crate::settings_view::{card,section};
        let paired = paired();
        let ready = setup_path().is_some();
        let blocked = !ready || self.windows_setup_busy;
        let preview = h_flex().gap_2().flex_wrap().child(
            Button::new("pair-rustyfiles-preview").small().ghost().disabled(blocked)
                .label(if paired { "Sync preview" } else { "Use HyperMedia for Space" })
                .on_click(cx.listener(move |app, _, _, cx| app.run_windows_setup("Enable", cx))))
            .when(paired, |row| row.child(
                Button::new("restore-rustyfiles-preview").small().ghost().disabled(blocked).label("Restore original preview")
                    .on_click(cx.listener(|app, _, _, cx| app.run_windows_setup("Restore", cx))))).into_any_element();
        let defaults=Button::new("directlook-default-apps").small().ghost().disabled(blocked).label("Open Windows Default apps")
            .on_click(cx.listener(|app, _, _, cx| app.run_windows_setup("Defaults", cx))).into_any_element();
        let cleanup=Button::new("directlook-cleanup-legacy").small().ghost().disabled(blocked).label("Remove unused legacy entry")
            .on_click(cx.listener(|app, _, _, cx| app.run_windows_setup("CleanupLegacy", cx))).into_any_element();
        v_flex().gap_2().child(section(&p,"Windows integration"))
            .child(card(&p,L::Monitor,"RustyFiles Space preview",Some(if paired {
                "Paired. Verified Media updates sync when RustyFiles is closed. Restore the original preview anytime."
            } else {
                "Optional pairing only for compatible RustyFiles versions. Does not change double-click file defaults."
            }),preview))
            .child(card(&p,L::Folder,"Default app for media files",Some("Registers supported image, video and audio formats. Choose defaults in Windows Settings."),defaults))
            .child(card(&p,L::Settings,"Advanced: duplicate Windows entry",Some("Removes the unused old launcher from the Windows picker without changing defaults."),cleanup))
            .when(!ready, |view| view.child(div().text_xs().child("Available when the Windows integration helper is installed.")))
    }
}
