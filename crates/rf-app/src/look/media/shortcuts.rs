//! Keyboard shortcuts for the full media window, separate from the Explorer and preview.
use super::{MediaApp, Page};
use crate::theme::Palette;
use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::collections::BTreeMap;

macro_rules! commands {
    ($($action:ident => ($label:literal, $key:literal, $group:literal)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, serde::Serialize, serde::Deserialize)]
        pub(super) enum Command { $($action),+ }

        impl Command {
            const ALL: &'static [Self] = &[$(Self::$action),+];
            fn info(self) -> (&'static str, &'static str, &'static str) {
                match self { $(Self::$action => ($label, $key, $group)),+ }
            }
        }
    };
}

commands! {
    Home => ("Home", "1", "Navigation"),
    Music => ("Music", "2", "Navigation"),
    Images => ("Images", "3", "Navigation"),
    Videos => ("Videos", "4", "Navigation"),
    Network => ("Network", "5", "Navigation"),
    Queue => ("Play queue", "6", "Navigation"),
    Playlists => ("Playlists", "7", "Navigation"),
    Settings => ("Settings", "8", "Navigation"),
    Sidebar => ("Show or hide sidebar", "tab", "Navigation"),
    Back => ("Close or go back", "escape", "Navigation"),
    NextFocus => ("Next control", "ctrl-tab", "Navigation"),
    PrevFocus => ("Previous control", "shift-tab", "Navigation"),
    Search => ("Search", "ctrl-f", "Navigation"),
    Open => ("Open files (add to queue in Play queue)", "ctrl-o", "Navigation"),
    Refresh => ("Refresh library", "f5", "Navigation"),
    Play => ("Play or pause", "space", "Player"),
    Expand => ("Expand player", "ctrl-enter", "Player"),
    Fullscreen => ("Fullscreen", "f11", "Player"),
    PictureInPicture => ("Compact video window", "ctrl-m", "Player"),
    SaveFrame => ("Save current video frame", "shift-s", "Player"),
    PreviousFrame => ("Previous frame (supported local video)", ",", "Player"),
    NextFrame => ("Next frame (supported local video)", ".", "Player"),
    PrevChapter => ("Previous or restart chapter", "ctrl-shift-pageup", "Player"),
    NextChapter => ("Next chapter", "ctrl-shift-pagedown", "Player"),
    ToggleCaptions => ("Turn subtitles on or off", "v", "Player"),
    CaptionsEarlier => ("Show subtitles 100 ms earlier", "ctrl-shift-left", "Player"),
    CaptionsLater => ("Show subtitles 100 ms later", "ctrl-shift-right", "Player"),
    LoopStart => ("Set A-B loop start", "ctrl-shift-f6", "Player"),
    LoopEnd => ("Set A-B loop end", "ctrl-shift-f7", "Player"),
    LoopClear => ("Clear A-B loop", "ctrl-shift-f8", "Player"),
    Cast => ("Cast current media", "ctrl-k", "Player"),
    PrevTrack => ("Previous track", "pageup", "Player"),
    NextTrack => ("Next track", "pagedown", "Player"),
    Mute => ("Mute or unmute", "m", "Player"),
    Shuffle => ("Shuffle", "ctrl-s", "Player"),
    Repeat => ("Repeat", "ctrl-r", "Player"),
    Left => ("Previous tab/image, or back 5 sec", "left", "Contextual"),
    Right => ("Next tab/image, or forward 5 sec", "right", "Contextual"),
    VolumeUp => ("Volume up in expanded player", "up", "Contextual"),
    VolumeDown => ("Volume down in expanded player", "down", "Contextual"),
    SliderStart => ("Start of focused slider", "home", "Contextual"),
    SliderEnd => ("End of focused slider", "end", "Contextual"),
    Larger => ("Make window larger", "ctrl-equal", "Window"),
    Smaller => ("Make window smaller", "ctrl-minus", "Window"),
    VideoHalf => ("Size window to 50% of video", "ctrl-1", "Window"),
    VideoNatural => ("Size window to 100% of video", "ctrl-2", "Window"),
    VideoLarge => ("Size window to 150% of video", "ctrl-3", "Window"),
    VideoFit => ("Fit video window to screen", "ctrl-4", "Window"),
}

impl Command {
    pub(super) fn page(self) -> Option<Page> {
        Some(match self {
            Self::Home => Page::Home, Self::Music => Page::Music, Self::Images => Page::Images,
            Self::Videos => Page::Videos, Self::Network => Page::Network, Self::Queue => Page::Queue,
            Self::Playlists => Page::Playlists, Self::Settings => Page::Settings, _ => return None,
        })
    }

    fn new_playback_default(self) -> bool {
        matches!(self, Self::PrevChapter | Self::NextChapter | Self::ToggleCaptions | Self::CaptionsEarlier | Self::CaptionsLater | Self::LoopStart | Self::LoopEnd | Self::LoopClear)
    }

    fn fixed(self) -> bool {
        matches!(self, Self::Sidebar | Self::Back | Self::NextFocus | Self::PrevFocus |
            Self::Left | Self::Right | Self::VolumeUp | Self::VolumeDown | Self::SliderStart | Self::SliderEnd)
    }
}

fn pretty(keys: &str) -> String {
    if keys.is_empty() { return "Unassigned".into(); }
    keys.split('-').map(|key| match key {
        "left" => "←".into(), "right" => "→".into(), "up" => "↑".into(), "down" => "↓".into(),
        "pageup" => "Page Up".into(), "pagedown" => "Page Down".into(), "escape" => "Esc".into(),
        "minus" => "−".into(), "equal" => "=".into(), "backspace" => "Backspace".into(),
        other => crate::keymap_editor::pretty(other),
    }).collect::<Vec<_>>().join("+")
}

fn key_of(stroke: &Keystroke) -> Option<String> {
    let key = match stroke.key.as_str() {
        "-" => "minus", "=" => "equal", "comma" => ",", "period" => ".", "" | "control" | "shift" | "alt" | "platform" | "function" => return None,
        k => k,
    };
    let m = stroke.modifiers;
    if m.platform || m.alt { return None; }
    let mut chord = String::new();
    if m.control { chord.push_str("ctrl-"); }
    if m.shift { chord.push_str("shift-"); }
    chord.push_str(key);
    Some(chord)
}

fn can_assign(chord: &str) -> bool {
    let repeated = chord.strip_prefix("ctrl-").unwrap_or(chord);
    let key = repeated.strip_prefix("shift-").unwrap_or(repeated);
    // Keep editing, focus traversal, and menu/slider navigation predictable.
    if matches!(key, "tab" | "escape" | "home" | "end" | "left" | "right" | "up" | "down" |
        "backspace" | "delete" | "insert") || (key == "enter" && chord == "enter") {
        return false;
    }
    if matches!(chord, "ctrl-a" | "ctrl-c" | "ctrl-v" | "ctrl-x" | "ctrl-z" | "ctrl-y" | "ctrl-w" | "ctrl-shift-z") {
        return false;
    }
    let fkey = key.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| (1..=12).contains(&n));
    fkey || matches!(key, "space" | "pageup" | "pagedown" | "enter" | "minus" | "equal" | "," | ".")
        || (key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric())
}

fn load_file() -> Option<std::path::PathBuf> {
    super::library_path().map(|path| path.with_file_name("directlook-shortcuts.json"))
}

#[derive(Default)]
pub(super) struct Shortcuts {
    overrides: BTreeMap<Command, String>,
    recording: Option<Command>,
    feedback: Option<String>,
}

impl Shortcuts {
    pub(super) fn load() -> Self {
        let mut shortcuts = Self::default();
        if let Some(changes) = load_file()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<BTreeMap<Command, String>>(&bytes).ok()) {
            for (command, key) in changes {
                if shortcuts.set(command, key.clone()).is_err()
                    && !command.fixed()
                    && Command::ALL.iter().any(|other| *other != command
                        && other.new_playback_default() && other.info().1 == key)
                    && !shortcuts.overrides.values().any(|existing| existing == &key)
                {
                    // A pre-existing custom shortcut wins over a newly introduced default.
                    shortcuts.overrides.insert(command, key);
                }
            }
        }
        shortcuts
    }

    fn keys(&self, cmd: Command) -> &str {
        if let Some(key) = self.overrides.get(&cmd) { return key; }
        let default = cmd.info().1;
        if cmd.new_playback_default()
            && self.overrides.values().any(|key| key == default)
        {
            return "";
        }
        default
    }

    pub(super) fn keycap(&self, cmd: Command) -> SharedString {
        pretty(self.keys(cmd)).into()
    }

    pub(super) fn hint(&self, label: &str, cmd: Command) -> SharedString {
        format!("{label} ({})", pretty(self.keys(cmd))).into()
    }

    fn set(&mut self, command: Command, chord: String) -> Result<(), String> {
        let default = command.info().1;
        if command.fixed() || !can_assign(&chord) {
            return Err("Try a letter, number, or function key. Navigation and editing keys are reserved.".into());
        }
        // Reserve other commands' defaults, even after customization, so any
        // row can always be reset without silently replacing another command.
        if let Some(other) = Command::ALL.iter().copied().find(|&other|
            other != command && (self.keys(other) == chord || other.info().1 == chord)) {
            return Err(format!("{} is reserved for {}. Try another shortcut.", pretty(&chord), other.info().0));
        }
        if chord == default {
            self.overrides.remove(&command);
        } else {
            self.overrides.insert(command, chord);
        }
        Ok(())
    }

    fn save(&mut self) {
        let result = (|| -> std::io::Result<()> {
            let Some(path) = load_file() else { return Err(std::io::Error::other("No settings folder")); };
            let bytes = serde_json::to_vec_pretty(&self.overrides)?;
            if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, bytes)?;
            std::fs::rename(tmp, path)
        })();
        if let Err(e) = result {
            log::warn!("Couldn't save DirectLook shortcuts: {e}");
            self.feedback = Some("These changes work now, but couldn't be saved.".into());
        }
    }

    pub(super) fn action(&self, stroke: &Keystroke) -> Option<Command> {
        let key = key_of(stroke)?;
        Command::ALL.iter().copied().find(|&cmd| self.keys(cmd) == key)
    }

    pub(super) fn record(&mut self, event: &KeyDownEvent) -> bool {
        let Some(command) = self.recording else { return false };
        if event.is_held { return true; }
        let stroke = &event.keystroke;
        if stroke.key == "escape" && !stroke.modifiers.modified() {
            self.recording = None;
            self.feedback = None;
        } else if let Some(key) = key_of(stroke) {
            self.feedback = self.set(command, key).err();
            if self.feedback.is_none() {
                self.recording = None;
                self.save();
            }
        }
        true
    }

    pub(super) fn cancel_recording(&mut self) {
        if self.recording.take().is_some() { self.feedback = None; }
    }
}

impl MediaApp {
    pub(super) fn shortcut_card(&self, width: f32, p: Palette, cx: &mut Context<Self>) -> Div {
        let cols = if width >= 740. { 2 } else { 1 };
        let shortcuts = &self.shortcuts;
        let mut card = v_flex().w_full().flex_shrink_0().rounded(px(6.)).border_1().border_color(p.border).bg(p.tile_bg)
            .child(h_flex().px_4().py_3().gap_3().items_center()
                .child(Icon::new(L::Keyboard).size(px(17.)).text_color(p.text))
                .child(v_flex().min_w_0().gap_1().child(div().text_sm().child("Keyboard shortcuts"))
                    .child(div().text_xs().text_color(p.text_secondary)
                        .child("Click a shortcut to change it. Esc cancels. Use ↻ to restore the default."))))
            .child(div().w_full().h(px(1.)).bg(p.border));
        if let Some(message) = shortcuts.feedback.clone() {
            card = card.child(div().px_4().pt_2().text_sm().text_color(p.text).child(message));
        }

        for group in ["Navigation", "Player", "Contextual", "Window"] {
            let mut section = v_flex().px_4().pt_2().pb_3().gap_1()
                .child(div().text_xs().text_color(p.text_secondary).child(group));
            if group == "Contextual" {
                section = section.child(div().text_xs().text_color(p.text_secondary)
                    .child("Arrow keys adjust a focused seek or volume slider instead."));
            }
            let commands = Command::ALL.iter().copied().filter(|cmd| cmd.info().2 == group).collect::<Vec<_>>();
            for line in commands.chunks(cols) {
                let mut row = h_flex().w_full().gap_5().items_start();
                for &cmd in line {
                    let waiting = shortcuts.recording == Some(cmd);
                    let (label, _, _) = cmd.info();
                    let keys = if waiting { "Press keys…".into() } else { pretty(shortcuts.keys(cmd)) };
                    let keycap = div().px_2().py_0p5().rounded(px(4.)).border_1()
                        .border_color(if waiting { p.accent } else { p.border })
                        .text_xs().text_color(if waiting { p.accent } else { p.text_secondary }).child(keys);
                    let binding = h_flex().id(("shortcut-bind", cmd as usize)).gap_2().min_h(px(34.))
                        .flex_1().min_w_0().justify_between().items_center().px_2().rounded(px(4.))
                        .when(!cmd.fixed(), |item| item.cursor_pointer().hover(move |s| s.bg(p.pressed))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.shortcuts.recording = Some(cmd);
                                this.shortcuts.feedback = None;
                                window.focus(&this.focus, cx);
                                cx.notify();
                            })))
                        .child(div().text_sm().min_w_0().child(label))
                        .child(keycap);
                    row = row.child(h_flex().flex_1().min_w_0().gap_1().items_center()
                        .child(binding)
                        .when(shortcuts.overrides.contains_key(&cmd) && !waiting, |item| item.child(
                            div().id(("shortcut-reset", cmd as usize)).role(Role::Button).aria_label(format!("Restore {label} default"))
                                .cursor_pointer().px_2().py_1().rounded(px(4.)).text_sm().text_color(p.text_secondary)
                                .hover(move |s| s.bg(p.pressed)).child("↻")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.shortcuts.overrides.remove(&cmd);
                                    this.shortcuts.recording = None;
                                    this.shortcuts.feedback = None;
                                    this.shortcuts.save();
                                    cx.notify();
                                }))
                        )));
                }
                if cols == 2 && line.len() == 1 { row = row.child(div().flex_1()); }
                section = section.child(row);
            }
            card = card.child(section);
        }
        card
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_unique_and_custom_is_a_replacement() {
        let mut keys = Shortcuts::default();
        assert_eq!(Command::ALL.iter().map(|&cmd| keys.keys(cmd)).collect::<std::collections::BTreeSet<_>>().len(), Command::ALL.len());
        assert!(keys.set(Command::Play, "m".into()).is_err());
        assert!(keys.set(Command::Play, "left".into()).is_err());
        assert!(keys.set(Command::Play, "k".into()).is_ok());
        assert_eq!(keys.keys(Command::Play), "k");
        assert!(keys.set(Command::Mute, "k".into()).is_err());
        assert!(keys.set(Command::Mute, "space".into()).is_err());
        assert!(keys.set(Command::Play, "space".into()).is_ok());
        assert!(keys.overrides.is_empty());
    }
}

