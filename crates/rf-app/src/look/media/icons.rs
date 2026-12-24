//! Screenbox's standard symbols are drawn with the fonts that ship with Windows.
//! Codes that exist only in Screenbox's modified font use the nearest system symbol.

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub(super) fn system_code(icon: L) -> Option<char> {
    Some(match icon {
        L::Music => '\u{E8D6}',
        L::Images | L::Image => '\u{E8B9}',
        L::Clapperboard => '\u{E8B2}',
        L::Network => '\u{E8CE}',
        L::ListMusic => '\u{E90B}',
        L::Layers => '\u{E8FD}',
        L::Settings => '\u{E713}',
        L::Settings2 => '\u{E714}',
        L::Search => '\u{E721}',
        L::Menu => '\u{E700}',
        L::ChevronUp => '\u{E70E}',
        L::Play => '\u{E768}',
        L::Pause => '\u{E769}',
        L::SkipBack => '\u{E892}',
        L::SkipForward => '\u{E893}',
        L::Shuffle => '\u{E8B1}',
        L::Repeat => '\u{E8EE}',
        L::Repeat1 => '\u{E8ED}',
        L::Volume2 => '\u{E995}',
        L::VolumeX => '\u{E74F}',
        L::Captions => '\u{ED1F}',
        L::PictureInPicture2 => '\u{EE49}',
        L::Maximize => '\u{E740}',
        L::Minimize => '\u{E73F}',
        L::FolderOpen => '\u{E838}',
        L::Folder => '\u{E8B7}',
        L::Globe => '\u{E774}',
        L::ExternalLink => '\u{E7AC}',
        L::Info => '\u{E946}',
        L::Gauge => '\u{EC49}',
        L::Ratio => '\u{E799}',
        L::Cast => '\u{EC15}',
        L::Download => '\u{EDE1}',
        L::Pencil => '\u{E70F}',
        L::X => '\u{E8BB}',
        L::ArrowUp => '\u{E74A}',
        L::ArrowDown => '\u{E74B}',
        // Windows maps RotateCw to Refresh and RotateCcw to an unrelated
        // downward-looking glyph. Use the existing mirrored circular SVG pair.
        L::RotateCcw | L::RotateCw => return None,
        _ => return crate::icons::windows_theme_icon_glyph(icon),
    })
}

pub(super) fn symbol(icon: L, size: Pixels) -> AnyElement {
    system_code(icon)
        .map(|code| glyph(code, size))
        .unwrap_or_else(|| Icon::new(icon).size(size).into_any_element())
}

pub(super) fn glyph(code: char, size: Pixels) -> AnyElement {
    crate::icons::windows_theme_glyph(code, size)
}

pub(super) fn labelled(icon: L, text: &'static str) -> impl IntoElement {
    h_flex().items_center().gap_2().child(symbol(icon, px(16.))).child(text)
}

pub(super) fn volume(muted: bool, volume: f32) -> char {
    if muted {
        '\u{E74F}'
    } else if volume < 0.25 {
        '\u{E992}'
    } else if volume < 0.50 {
        '\u{E993}'
    } else if volume < 0.75 {
        '\u{E994}'
    } else {
        '\u{E995}'
    }
}

pub(super) fn shuffle(on: bool) -> AnyElement {
    div().size(px(16.)).relative().child(symbol(L::Shuffle, px(16.))).when(!on, |icon| {
        icon.child(canvas(|_, _, _| (), |b, _, window, _| {
            let mut slash = PathBuilder::stroke(px(1.15));
            slash.move_to(b.origin + point(px(2.), px(2.)));
            slash.line_to(b.origin + point(px(14.), px(14.)));
            if let Ok(path) = slash.build() {
                window.paint_path(path, window.text_style().color);
            }
        }).absolute().inset_0())
    }).into_any_element()
}
