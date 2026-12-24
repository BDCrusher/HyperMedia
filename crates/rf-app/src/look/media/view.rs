use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::assets::IconName as L;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Selectable, Sizable, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::look::viewers::{file_name, video::clock};
use crate::theme::Palette;

use super::icons;
use super::menus::Menu;
use super::motion::{self, Frame, Pane};
use super::{FileKind, MediaApp, Page, Photo, Repeat, TITLE, file_kind};

pub(super) const DOCKED_SIDEBAR_WIDTH: f32 = 1058.;

pub(super) fn pressable<E: InteractiveElement>(element: E, id: ElementId, cx: &Context<MediaApp>) -> E {
    element.on_mouse_down(MouseButton::Left, cx.listener(move |app, _, _, cx| {
        if motion::allowed() { app.motion.press_down(id.clone()); cx.notify(); }
    }))
}

pub(super) fn press_button(id: impl Into<ElementId>, app: &MediaApp, cx: &Context<MediaApp>) -> Button {
    let id = id.into();
    let amount = app.motion.press_amount(&id);
    pressable(Button::new(id.clone()).relative().top(px(amount)).opacity(1. - 0.32 * amount), id, cx)
}

pub(super) fn icon_button(id: &'static str, glyph: L, label: impl Into<SharedString>, app: &MediaApp, cx: &Context<MediaApp>) -> Button {
    let label = label.into();
    press_button(id, app, cx).small().ghost().child(icons::symbol(glyph, px(16.))).accessibility_label(label.clone())
        .when(!crate::fluent_menu::is_open(cx) && !crate::flyout::is_open(cx), |button| button.tooltip(label))
}

fn glyph_button(id: &'static str, glyph: char, label: impl Into<SharedString>, app: &MediaApp, cx: &Context<MediaApp>) -> Button {
    let label = label.into();
    press_button(id, app, cx).small().ghost().child(icons::glyph(glyph, px(16.))).accessibility_label(label.clone())
        .when(!crate::fluent_menu::is_open(cx) && !crate::flyout::is_open(cx), |button| button.tooltip(label))
}

fn transport_toggle(id: &'static str, icon: AnyElement, label: impl Into<SharedString>, app: &MediaApp, cx: &Context<MediaApp>) -> Button {
    let label = label.into();
    press_button(id, app, cx).small().ghost()
        .child(icon)
        .accessibility_label(label.clone())
        .when(!crate::fluent_menu::is_open(cx) && !crate::flyout::is_open(cx), |button| button.tooltip(label))
}
fn title_control(id: &'static str, button: impl IntoElement) -> impl IntoElement {
    div()
        .id(id)
        // Keep the press inside this control instead of starting a title bar drag.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(button)
}

// Keep the caption buttons in Windows' non-client hit testing so Snap, maximize/restore,
// and native close behavior continue to work. Only this media window wears this chrome.
fn media_title_bar(p: &Palette, window: &mut Window, content: impl IntoElement) -> AnyElement {
    let height = crate::theme::titlebar_h();
    if !cfg!(target_os = "windows") {
        return TitleBar::new().h(height).bg(p.titlebar_bg).border_color(p.border)
            .child(content).into_any_element();
    }

    let supported = window.window_controls();
    let maximized = window.is_maximized();
    let foreground = p.text.opacity(if window.is_window_active() { 1. } else { 0.68 });
    let neutral = if p.dark { white() } else { black() };
    let button = |id: &'static str, label: &'static str, glyph, area| {
        let close = area == WindowControlArea::Close;
        let hover: Hsla = if close { rgb(0xc42b30).into() } else { neutral.opacity(0.14) };
        let pressed: Hsla = if close { rgb(0xa21a23).into() } else { neutral.opacity(0.23) };
        let hovered_fg = if close { white() } else { p.text };
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .window_control_area(area)
            .w(px(44.))
            .h(px(28.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(crate::theme::RADIUS_SM)
            .text_color(foreground)
            .hover(move |s| s.bg(hover).text_color(hovered_fg))
            .active(move |s| s.bg(pressed).text_color(hovered_fg))
            .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(label).build(w, cx))
            .child(Icon::new(glyph).size(px(15.)))
    };

    h_flex()
        .id("media-window-title-bar")
        .w_full()
        .h(height)
        .flex_shrink_0()
        .pl_3()
        .border_b_1()
        .border_color(p.border)
        .bg(p.titlebar_bg)
        .items_center()
        .child(h_flex().id("media-window-drag").h_full().flex_1().min_w_0()
            .window_control_area(WindowControlArea::Drag).child(content))
        .child(h_flex().id("media-caption-controls").h_full().flex_shrink_0()
            .items_center().gap(px(2.)).pl(px(4.)).pr(px(5.))
            .when(supported.minimize, |bar| bar.child(button(
                "media-minimize", "Minimize", L::WindowMinimize, WindowControlArea::Min,
            )))
            .when(supported.maximize, |bar| bar.child(if maximized {
                button("media-maximize", "Restore down", L::WindowRestore, WindowControlArea::Max)
            } else {
                button("media-maximize", "Maximize", L::WindowMaximize, WindowControlArea::Max)
            }))
            .child(button("media-close", "Close", L::WindowClose, WindowControlArea::Close)))
        .into_any_element()
}

pub(super) fn heading(title: impl Into<SharedString>) -> Div {
    let title = title.into();
    div().child(
        div()
            .id("page-heading")
            .role(Role::Heading)
            .aria_label(title.clone())
            .text_size(px(30.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(title),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slider {
    Seek,
    Volume,
}

struct SeekLabel {
    fraction: f64,
    track_width: f32,
    title: String,
    has_chapter: bool,
    preview: Option<std::sync::Arc<RenderImage>>,
}

fn seek_hover_geometry(fraction: f64, track_width: f32, chapter: bool, preview: bool) -> (f32, f32) {
    let track = track_width.max(0.);
    let preferred = if chapter { 230. } else if preview { 170. } else { 84. };
    let width = track.min(preferred);
    let anchor = ((fraction.clamp(0., 1.) as f32) * track - width * 0.5)
        .clamp(0., (track - width).max(0.));
    (anchor, width)
}

#[cfg(test)]
#[test]
fn seek_hover_cards_stay_inside_both_track_edges() {
    for track in [0., 32., 84., 120., 360., 940.] {
        for fraction in [0., 0.01, 0.5, 0.99, 1.] {
            for (chapter, preview) in [(false, false), (true, false), (false, true), (true, true)] {
                let (left, width) = seek_hover_geometry(fraction, track, chapter, preview);
                assert!(left >= 0.);
                assert!(left + width <= track + 0.001);
            }
        }
    }
    assert_eq!(seek_hover_geometry(0.5, 600., true, false), (185., 230.));
    assert_eq!(seek_hover_geometry(0.5, 600., true, true), (185., 230.));
}

struct SliderGhost;

impl Render for SliderGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl Slider {
    fn render(self, value: f64, enabled: bool, seek_label: Option<SeekLabel>, markers: Vec<f32>, loop_marks: Option<(f32, Option<f32>)>, p: Palette, cx: &mut Context<MediaApp>) -> AnyElement {
        let id = match self {
            Self::Seek => "media-seek",
            Self::Volume => "media-volume",
        };
        let bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
        let measure = bounds.clone();
        let bar = div()
            .id(id)
            .relative()
            .w_full()
            .h(px(19.))
            .flex()
            .items_center()
            .child(canvas(move |b, _, _| measure.set(Some(b)), |_, _, _, _| {}).absolute().size_full())
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(3.))
                    .rounded_full()
                    .bg(p.divider)
                    .child(div().h_full().w(relative(value.clamp(0.0, 1.0) as f32)).rounded_full().bg(p.accent))
                    .children(markers.into_iter().map(|at| div().absolute().top(px(-1.)).left(relative(at))
                        .w(px(2.)).h(px(5.)).rounded_full().bg(p.text_secondary)))
                    .when_some(loop_marks, |bar, (a, b)| {
                        bar.when_some(b, |bar, end| bar.child(div().absolute().top(px(-1.5))
                            .left(relative(a)).w(relative((end - a).max(0.0))).h(px(6.))
                            .rounded_full().bg(p.accent.opacity(0.42))))
                            .children([Some(a), b].into_iter().flatten().map(|point| div().absolute()
                                .left(relative(point)).ml(px(-1.5)).top(px(-4.5)).w(px(3.)).h(px(12.))
                                .border_1().border_color(p.card_bg).rounded_full().bg(p.accent)))
                    })
                    .when(enabled, |bar| {
                        bar.child(
                            div()
                                .absolute()
                                .top(px(-3.5))
                                .left(relative(value.clamp(0.0, 1.0) as f32))
                                .ml(px(-5.))
                                .size(px(10.))
                                .rounded_full()
                                .bg(p.accent),
                        )
                    }),
            )
            .when_some(seek_label.filter(|_| enabled), |bar, label| {
                let preview = label.preview.is_some();
                let (anchor, card_width) = seek_hover_geometry(
                    label.fraction, label.track_width, label.has_chapter, preview,
                );
                bar.child(
                    v_flex()
                        .absolute()
                        .bottom(px(19.))
                        .left(px(anchor))
                        .id("seek-hover-card")
                        .role(Role::Group)
                        .aria_label(format!("Seek to {}", label.title))
                        .w(px(card_width))
                        .overflow_hidden()
                        .when(preview, |card| card.gap_1().px_1())
                        .when(!preview, |card| card.px_2())
                        .py_1()
                        .bg(p.card_bg)
                        .border_1()
                        .border_color(p.border)
                        .rounded(px(5.))
                        .text_xs()
                        .text_color(p.text)
                        .when_some(label.preview, |card, image| card.child(
                            div().id("video-seek-preview").role(Role::Image).aria_label("Seek preview")
                                .w_full().h(px(super::seek_preview::HEIGHT as f32)).rounded(px(3.))
                                .overflow_hidden().child(img(image).size_full().object_fit(ObjectFit::Contain))
                        ))
                        .child(div().w_full().min_w_0().truncate()
                            .when(preview || !label.has_chapter, |text| text.text_center()).child(label.title)),
                )
            });
        if !enabled {
            return bar.into_any_element();
        }
        let fraction = |x: Pixels, b: Bounds<Pixels>| (f32::from(x - b.origin.x) / f32::from(b.size.width).max(1.)).clamp(0.0, 1.0) as f64;
        let hover_bounds = bounds.clone();
        bar.cursor_pointer().tab_index(0).tab_stop(true)
            .role(Role::Slider)
            .aria_label(match self { Self::Seek => "Playback position", Self::Volume => "Volume" })
            .aria_value(format!("{:.0}%", 100. * value.clamp(0., 1.)))
            .rounded(px(4.)).border_1().border_color(black().opacity(0.))
            .focus_visible(move |d| d.border_color(p.accent))
            .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
                let m = ev.keystroke.modifiers;
                if m.control || m.alt || m.platform || m.shift { return; }
                let step = |backwards| match self {
                    Self::Volume => if backwards { -0.05 } else { 0.05 },
                    Self::Seek => this.player_settings.step(backwards) / this.status(cx).duration.max(0.001),
                };
                let next = match ev.keystroke.key.as_str() {
                    "left" | "down" => value + step(true),
                    "right" | "up" => value + step(false),
                    "home" => 0.,
                    "end" => 1.,
                    _ => return,
                }.clamp(0., 1.);
                self.update(this, next, cx);
                self.finish(this, cx);
                window.refresh();
                cx.stop_propagation();
            }))
            .when(self == Self::Seek, |bar| {
                bar.on_hover(cx.listener(|this, hovered, _, cx| {
                    if !hovered && this.clear_seek_hover() {
                        cx.notify();
                    }
                }))
                .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                    if let Some(b) = hover_bounds.get() {
                        this.hover_seek(fraction(ev.position.x, b), f32::from(b.size.width), cx);
                    }
                }))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    if let Some(b) = bounds.get() {
                        self.update(this, fraction(ev.position.x, b), cx);
                        window.refresh();
                    }
                    cx.stop_propagation();
                }),
            )
            .on_drag(self, |_, _, _, cx| cx.new(|_| SliderGhost))
            .on_drag_move(cx.listener(move |this, ev: &DragMoveEvent<Slider>, window, cx| {
                if *ev.drag(cx) == self && ev.event.pressed_button == Some(MouseButton::Left) {
                    self.update(this, fraction(ev.event.position.x, ev.bounds), cx);
                    window.refresh();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(move |this, _: &MouseUpEvent, _, cx| self.finish(this, cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(move |this, _: &MouseUpEvent, _, cx| self.finish(this, cx)))
            .into_any_element()
    }

    fn update(self, this: &mut MediaApp, fraction: f64, cx: &mut Context<MediaApp>) {
        match self {
            Self::Seek => {
                this.scrub = Some(fraction);
                cx.notify();
            }
            Self::Volume => this.set_audio(fraction as f32, false, cx),
        }
    }

    fn finish(self, this: &mut MediaApp, cx: &mut Context<MediaApp>) {
        if self == Self::Seek
            && let Some(fraction) = this.scrub.take()
        {
            this.seek(fraction, cx);
        }
    }
}

impl MediaApp {
    fn layout_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Palette {
        let mut p = self.appearance.palette(window, cx);
        if super::reference_style() {
            if p.dark {
                p.window_bg = rgb(0x202020).into();
                p.titlebar_bg = p.window_bg;
                p.sidebar_bg = p.window_bg;
                p.content_bg = rgb(0x272727).into();
                p.card_bg = rgb(0x303030).into();
                p.tile_bg = rgb(0x1d1d1d).into();
                p.accent = rgb(0x60cdff).into();
                p.divider = rgb(0x555555).into();
            }
        }
        // The photo viewer uses the shared shell's real toolbar material,
        // not the opaque player cards used by the media reference layout.
        if super::reference_style() || self.page != Page::Images || self.photo.is_none() || self.expanded {
            p.toolbar_bg = p.card_bg;
        }
        p
    }

    fn volume_trigger(&self, cx: &mut Context<Self>) -> AnyElement {
        let measured = Rc::new(Cell::new(Bounds::<Pixels>::default()));
        let anchor = measured.clone();
        let button = glyph_button("volume-options", icons::volume(self.muted, self.volume), "Volume", self, cx)
            .selected(self.layout.volume_open || crate::flyout::is_open_key("media-volume", cx));
        let button = if super::reference_style() {
            button.on_click(cx.listener(|this, _, _, cx| {
                this.layout.volume_open = !this.layout.volume_open;
                cx.notify();
            }))
        } else {
            let app = cx.entity().downgrade();
            button.on_click(move |_, window, cx| {
                let Some(owner) = app.upgrade() else { return };
                // Opening a native flyout renders its body synchronously, so the owner must
                // be available for that render when the new window is opened.
                let app = app.clone();
                let body: crate::flyout::Body = Rc::new(move |palette, _, cx| {
                    app.update(cx, |this, cx| this.volume_panel(*palette, cx).into_any_element())
                        .unwrap_or_else(|_| div().into_any_element())
                });
                let bounds = anchor.get();
                crate::flyout::toggle_media("media-volume", bounds, true, size(px(224.), px(48.)), body, &owner, window, cx);
            })
        };
        div().relative().flex_shrink_0().child(button)
            .child(canvas(move |bounds, _, _| measured.set(bounds), |_, _, _, _| {}).absolute().inset_0())
            .into_any_element()
    }

    fn volume_panel(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        h_flex().w_full().h(px(48.)).px(px(6.)).gap_2().items_center()
            .child(Button::new("flyout-mute").small().ghost()
                .child(icons::glyph(icons::volume(self.muted, self.volume), px(16.)))
                .accessibility_label(if self.muted { "Unmute" } else { "Mute" })
                .on_click(cx.listener(|this, _, window, cx| {
                    this.set_audio(this.volume, !this.muted, cx);
                    window.refresh();
                })))
            .child(div().flex_1().child(Slider::Volume.render(self.volume.into(), true, None, Vec::new(), None, p, cx)))
            .child(div().w(px(34.)).text_right().text_xs().child(format!("{:.0}%", self.volume * 100.)))
    }

    fn chapter_fractions(&self, duration: f64) -> Vec<f32> {
        if !self.player_settings.show_chapters() { return Vec::new(); }
        self.playback.streams.chapters.iter().filter(|c| c.start > 0.0 && c.start < duration)
            .map(|c| (c.start / duration) as f32).collect()
    }

    fn transport(&self, compact: bool, music: bool, secondary_x: f32, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let status = self.status(cx);
        let ready = status.duration > 0.0 && self.media.as_ref().is_some_and(|media| !media.read(cx).failed());
        let elapsed = self.scrub.map_or(status.position, |fraction| fraction * status.duration);
        if let Some(media)=&self.media {media.read(cx).trace_transport(status,elapsed);}
        let progress = if ready { (elapsed / status.duration).clamp(0.0,1.0) } else { 0.0 };
        let time = format!("{} / {}", clock(elapsed), clock(status.duration));
        let seek_label = self.layout.seek_hover.map(|(fraction, track_width)| {
            let at = fraction * status.duration;
            let chapter = self.player_settings.show_chapters().then(|| self.current_chapter(at)).flatten();
            let title = chapter.map_or_else(|| clock(at), |c| format!("{}  {}", clock(at), c.title));
            SeekLabel { fraction, track_width, title, has_chapter: chapter.is_some(), preview: self.seek_preview_image() }
        });
        let previous = self.cursor > 0 || (self.repeat == Repeat::All && self.order.len() > 1);
        let next = self.cursor + 1 < self.order.len() || (self.repeat == Repeat::All && self.order.len() > 1);
        let (repeat_icon, repeat_label) = match self.repeat {
            Repeat::Off => ('\u{F5E7}', "Repeat off"),
            Repeat::All => ('\u{E8EE}', "Repeat queue"),
            Repeat::One => ('\u{E8ED}', "Repeat current file"),
        };
        let volume = |id, cx: &mut Context<Self>| {
            glyph_button(id, icons::volume(self.muted, self.volume), self.shortcuts.hint(if self.muted { "Unmute" } else { "Mute" }, super::shortcuts::Command::Mute), self, cx)
                .on_click(cx.listener(|this, _, _, cx| this.set_audio(this.volume, !this.muted, cx)))
        };
        let volume_controls = if compact {
            self.volume_trigger(cx)
        } else {
            h_flex()
                .items_center()
                .gap_1()
                .child(volume("mute", cx))
                .child(div().w(px(88.)).child(Slider::Volume.render(self.volume.into(), true, None, Vec::new(), None, p, cx)))
                .into_any_element()
        };
        let row = h_flex()
            .items_center()
            .gap(px(5.))
            .w_full()
            .min_w_0()
            .child(
                icon_button(
                    "play-pause",
                    if status.playing { L::Pause } else { L::Play },
                    self.shortcuts.hint(if status.playing { "Pause" } else { "Play" }, super::shortcuts::Command::Play), self, cx,
                )
                .disabled(!ready)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx))),
            )
            .child(
                icon_button("previous", L::SkipBack, self.shortcuts.hint("Previous", super::shortcuts::Command::PrevTrack), self, cx)
                    .disabled(!previous)
                    .on_click(cx.listener(|this, _, _, cx| this.advance(-1, false, cx))),
            )
            .child(
                icon_button("next", L::SkipForward, self.shortcuts.hint("Next", super::shortcuts::Command::NextTrack), self, cx)
                    .disabled(!next)
                    .on_click(cx.listener(|this, _, _, cx| this.advance(1, false, cx))),
            )
            .child(
                div()
                    .id("playback-clock")
                    .role(Role::Label)
                    .aria_label(time.clone())
                    .ml_1()
                    .text_sm()
                    .whitespace_nowrap()
                    .text_color(p.text_secondary)
                    .child(time),
            )
            // Keep the lyrics toggle in the primary transport for both the full
            // and docked music player. A docked player has no lyric surface:
            // open the full player with lyrics shown rather than hiding them there.
            .when(music && self.lyrics_pack_available() && if self.expanded { self.lyrics_stage.available() } else { self.docked_lyrics_available() }, |row| {
                let showing = self.expanded && self.lyrics_stage.shown;
                row.child(
                    icon_button("embedded-lyrics", L::Captions, if showing { "Hide lyrics" } else { "Show lyrics" }, self, cx)
                        .selected(showing)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if !this.lyrics_pack_available() { return; }
                            if this.expanded {
                                if !this.lyrics_stage.available() { return; }
                                this.lyrics_stage.shown = !this.lyrics_stage.shown;
                                cx.notify();
                            } else {
                                if !this.docked_lyrics_available() { return; }
                                this.open_compact_player(cx);
                                // Initialize selection for this song before overriding
                                // the default; explicit Show must win on first load.
                                super::lyrics_stage::LyricsStage::sync(this, cx);
                                this.lyrics_stage.shown = true;
                                cx.notify();
                            }
                        })),
                )
            })
            .child(div().flex_1());
        let secondary = h_flex().relative().left(px(secondary_x)).gap(px(5.)).items_center()
            .child(volume_controls)
            .child(
                transport_toggle("shuffle", icons::shuffle(self.shuffle), self.shortcuts.hint(if self.shuffle { "Shuffle on" } else { "Shuffle off" }, super::shortcuts::Command::Shuffle), self, cx)
                    .disabled(self.order.len() < 2)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_shuffle(cx))),
            )
            .child(
                transport_toggle("repeat", icons::glyph(repeat_icon, px(16.)), self.shortcuts.hint(repeat_label, super::shortcuts::Command::Repeat), self, cx)
                    .on_click(cx.listener(|this, _, _, cx| this.cycle_repeat(cx))),
            );
        let row = row.child(secondary)
            .when(!compact && !music, |row| {
                row.child(self.popup(
                    "player-tracks-anchor",
                    transport_toggle("player-tracks", icons::symbol(L::Captions, px(16.)), "Subtitles", self, cx),
                    Menu::Tracks,
                    true,
                    cx,
                ))
                .when(!music, |row| row.child(transport_toggle("compact-overlay", icons::symbol(L::PictureInPicture2, px(16.)), "Compact video window", self, cx)
                    .on_click(cx.listener(|this, _, w, cx| this.compact_video(w, cx)))))
                .child(
                    icon_button(
                        "fullscreen",
                        if self.layout.fullscreen { L::Minimize } else { L::Maximize },
                        self.shortcuts.hint(if self.layout.fullscreen { "Exit fullscreen" } else { "Fullscreen" }, super::shortcuts::Command::Fullscreen), self, cx,
                    )
                        .disabled(!ready)
                        .on_click(cx.listener(|this, _, window, cx| this.fullscreen(window, cx))),
                )
            })
            .child(self.playback_popup(compact || music, cx));
        v_flex()
            .relative()
            .flex_1()
            .min_w_0()
            .gap_1()
            .when(compact && self.layout.volume_open, |bar| {
                bar.child(div().id("reference-volume").absolute().bottom(px(52.)).right(px(60.)).w(px(224.))
                    .rounded(px(6.)).border_1().border_color(p.border).bg(p.card_bg).occlude()
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.layout.volume_open = false;
                            cx.notify();
                        }))
                    .child(self.volume_panel(p, cx)))
            })
            .child(Slider::Seek.render(progress, ready, seek_label, self.chapter_fractions(status.duration), self.playback.range_fractions(status.duration), p, cx))
            .child(row)
            .into_any_element()
    }

    pub(super) fn surface(&self, p: Palette) -> AnyElement {
        self.media.as_ref().map_or_else(
            || {
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(p.text_secondary)
                    .child("Opening media…")
                    .into_any_element()
            },
            |media| media.clone().into_any_element(),
        )
    }

    fn music_player(&mut self, window: &mut Window, compact: bool, motion: &Frame, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let size = window.viewport_size();
        let queue_width = (f32::from(size.width) - 68.).clamp(300., 432.);
        let queue_height = (f32::from(size.height) - 150.).clamp(166., 510.);
        v_flex().relative().flex_1().w_full().min_h_0()
            .child(div().relative().flex_1().w_full().min_h_0().overflow_hidden()
                .child(self.audio_visual(window, motion, p, cx)))
            .child(div().relative().px(px(18.)).py_2().bg(p.window_bg).border_t_1().border_color(p.border)
                .child(self.transport(compact, true, motion.secondary_x, p, cx)))
            .when(self.queue_open, |root| root.child(div().id("music-queue-flyout")
                .absolute().left(px(48.)).top(px(2. + 8. * (1. - motion.queue_progress)))
                .w(px(queue_width)).h(px(queue_height)).occlude()
                .rounded(px(8.)).overflow_hidden().border_1().border_color(p.border).bg(p.card_bg)
                .shadow_lg()
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(self.queue(true, queue_width - 24., 12., p, cx))))
            .into_any_element()
    }

    fn player(&mut self, window: &mut Window, compact: bool, motion: &Frame, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let name = self.current.as_deref().map(|path| self.track_title(path)).unwrap_or_default();
        let audio = self.current.as_deref().is_some_and(|path| super::file_kind(path) == super::FileKind::Music);
        if self.expanded && audio {
            return self.music_player(window, compact, motion, p, cx);
        }
        if self.expanded {
            let full = window.is_fullscreen();
            let ready = self.status(cx);
            let can_overlay = self.media.as_ref().is_some_and(|media| media.read(cx).can_scale());
            let reference_overlay=can_overlay && self.playback.reference_captions();
            let reference_caption=if reference_overlay {
                self.reference_subtitle_overlay(ready.position,window.scale_factor(),cx)
            } else {None};
            let styled_overlay = can_overlay && !reference_overlay && self.playback.styled_captions();
            let bitmap_caption = self.bitmap_overlay(ready.position, !can_overlay, cx);
            let bitmap_strip = if can_overlay { None } else { bitmap_caption.clone() };
            let caption = self.playback.plain_caption(ready.position);
            let caption_size = self.player_settings.caption_size();
            let plain_strip = !can_overlay && self.playback.captions_on() && !self.playback.bitmap_captions();
            let plain_overlay = if can_overlay && !caption.is_empty() {
                Some(div().absolute().bottom(px(if compact { 13. } else { 26. })).left_0().right_0()
                    .flex().justify_center().px_5()
                    .child(div().id("video-visible-captions").role(Role::Label).aria_label(caption.clone())
                        .max_w(relative(0.9)).px_2().py_1().rounded(px(3.))
                        .bg(rgba(0x000000C9)).text_color(rgb(0xFFFFFF))
                        .text_size(px(if compact { 17. } else { 22. } * caption_size))
                        .text_center().line_clamp(5).child(caption.clone())))
            } else { None };
            let styled_strip = if !can_overlay && self.playback.styled_captions() { self.playback.ass_strip(ready.position) } else { Vec::new() };
            let styled_caption = if styled_overlay { self.playback.ass_frame(ready.position, window.viewport_size()) }
                else { Vec::new() };
            let controls_visible = !full || !ready.playing || self.queue_open || self.scrub.is_some()
                || self.player_settings.hovered || crate::fluent_menu::is_open(cx) || crate::flyout::is_open(cx)
                || self.player_settings.hide_after().is_none_or(|delay| self.player_settings.activity.elapsed() < delay);
            if let Some(media)=self.media.as_ref() {
                let quiet_window=!full && crate::look::viewers::video::surface_only_windowed_enabled() &&
                    ready.playing && !self.player_settings.hovered && self.layout.seek_hover.is_none() &&
                    !self.layout.volume_open && !crate::fluent_menu::is_open(cx) && !crate::flyout::is_open(cx) &&
                    motion.player_x.abs()<0.01 && motion.player_y.abs()<0.01 && motion.secondary_x.abs()<0.01;
                let allowed=(full && !controls_visible || quiet_window) && !self.playback.captions_on() &&
                    !self.queue_open && self.scrub.is_none() && !audio;
                if media.read(cx).surface_only_allowed()!=allowed {media.update(cx,|view,_|view.set_surface_only_allowed(allowed));}
            }
            let transport = |this: &Self, cx: &mut Context<Self>| {
                div().id("expanded-video-transport").relative().top(px(motion.player_y))
                    .px(px(18.)).py_2().bg(p.window_bg).border_t_1().border_color(p.border)
                    .on_hover(cx.listener(|this, hover: &bool, _, cx| {
                        this.player_settings.hovered = *hover;
                        this.mark_playback_activity(cx);
                    }))
                    .child(this.transport(compact, audio, motion.secondary_x, p, cx))
            };
            return v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    h_flex()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .bg(p.content_bg)
                        .child(div().id("expanded-video-gestures").flex_1().min_w_0().h_full().overflow_hidden()
                            .when_else(audio,
                                |surface| surface.flex().items_center().justify_center().p_4().child(
                                    div().h_full().max_w(px(if compact { 360. } else { 620. })).aspect_ratio(1.).overflow_hidden()
                                        .relative().top(px(8. * (1. - motion.artwork_progress)))
                                        .opacity(0.5 + 0.5 * motion.artwork_progress)
                                        .rounded(crate::theme::RADIUS).child(self.surface(p))
                                ),
                                |surface| surface.relative()
                                    .child(self.surface(p))
                                    .children(styled_caption)
                                    .children(reference_caption)
                                    .children(plain_overlay)
                                    .children(bitmap_caption.filter(|_| can_overlay).map(|bitmap| img(bitmap).absolute().inset_0().size_full().object_fit(ObjectFit::Contain)))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                        if this.media.is_none() { return; }
                                        this.player_settings.drag = Some(super::player_settings::VideoDrag {
                                            origin: ev.position, position: this.status(cx).position, volume: this.volume,
                                            double_click: ev.click_count % 2 == 0,
                                        });
                                    }))
                                    .on_mouse_up(MouseButton::Left, cx.listener(|this, ev: &MouseUpEvent, window, cx| {
                                        this.video_gesture(ev, window, cx);
                                    }))
                                    .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, _| {
                                        this.player_settings.drag = None;
                                    }))
                            ))
                        .when(self.queue_open && !compact, |row| {
                            row.child(
                                div()
                                    .w(px(348.))
                                    .h_full()
                                    .flex_shrink_0()
                                    .relative()
                                    .left(px(12. * (1. - motion.queue_progress)))
                                    .border_l_1()
                                    .border_color(p.border)
                                    .bg(p.card_bg)
                                    .child(self.queue(true, 324., 12., p, cx)),
                            )
                        }),
                )
                .when(self.playback.bitmap_captions() && !can_overlay, |root| {
                    root.child(div().w_full().h(px(76.)).px_6().py_2().bg(p.content_bg)
                        .children(bitmap_strip.map(|bitmap| img(bitmap).size_full().object_fit(ObjectFit::Contain))))
                })
                .when(plain_strip, |root| {
                    root.child(div().w_full().h(px(62. * caption_size)).px_6().bg(p.content_bg)
                        .flex().flex_col().items_center().justify_center().text_center().overflow_hidden()
                        .text_color(p.text).text_size(px(16. * caption_size))
                        .when_else(styled_strip.is_empty(), |bar| bar.children((!caption.is_empty()).then(|| div().id("video-visible-captions").role(Role::Label)
                            .aria_label(caption.clone()).line_clamp(3).child(caption))),
                            |bar| bar.children(styled_strip)))
                })
                .when(controls_visible, |root| root.child(transport(self, cx)))
                .into_any_element();
        }
        let (art_w, art_h, margin) = match (audio, compact) {
            (true, true) => (88., 88., 6.),
            (true, false) => (108., 108., 12.),
            (false, true) => (100., 64., 6.),
            (false, false) => (160., 94., 12.),
        };
        let cover_id: ElementId = "restore-player-cover".into();
        let squash = self.motion.press_amount(&cover_id);
        div()
            .w_full()
            .px(px(margin))
            .pb(px(margin))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(12.))
                    .p_2()
                    .items_center()
                    .rounded(px(9.))
                    .bg(p.toolbar_bg)
                    .border_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .relative()
                            .w(px(art_w))
                            .h(px(art_h))
                            .flex_shrink_0()
                            .rounded(px(5.))
                            .overflow_hidden()
                            .bg(p.tile_bg)
                            .child(div().absolute().top(px(3.5 * squash)).bottom(px(3.5 * squash)).left(px(3.5 * squash)).right(px(3.5 * squash)).overflow_hidden()
                                .rounded(px(5.)).opacity(1. - 0.22 * squash).child(self.surface(p)))
                            // The live picture (and any embedded playback handlers) sits behind
                            // this explicit Open target. Transport buttons are separate siblings.
                            .child(pressable(div().id("restore-player-cover"), cover_id, cx)
                                .absolute().inset_0().occlude().cursor_pointer()
                                .role(Role::Button)
                                .aria_label(if audio { "Open full player" } else { "Open video" })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_compact_player(cx);
                                    cx.stop_propagation();
                                }))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when(motion.player_x.abs() > 0.5 || motion.player_y.abs() > 0.5, |slot| slot.overflow_hidden())
                            .child(v_flex()
                            .relative()
                            .left(px(motion.player_x))
                            .top(px(motion.player_y))
                            .w_full()
                            .min_w_0()
                            .gap_1()
                            .pr_1()
                            .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(name))
                            .when(!compact, |d| {
                                d.child(
                                    div().text_xs().text_color(p.text_secondary).child(
                                        self.current
                                            .as_deref()
                                            .and_then(|path| path.extension())
                                            .map(|ext| ext.to_string_lossy().to_uppercase())
                                            .unwrap_or_default(),
                                    ),
                                )
                            })
                            .child(self.transport(compact, audio, motion.secondary_x, p, cx))),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn open_compact_player(&mut self, cx: &mut Context<Self>) {
        self.expanded = true;
        self.layout.volume_open = false;
        cx.notify();
    }

    pub(super) fn fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.current.is_some() {
            self.clear_seek_hover();
            if self.playback.compact_size.is_some() { self.compact_video(window, cx); }
            self.expanded = true;
            self.more_open = false;
            self.queue_open = false;
            self.layout.volume_open = false;
            self.player_settings.hovered = false;
            self.player_settings.activity = std::time::Instant::now();
            window.toggle_fullscreen();
            cx.notify();
        }
    }

    pub(super) fn collapse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.go(self.page, window, cx);
    }

    pub(super) fn show_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.expanded && (self.music_mode() || window.viewport_size().width >= px(720.)) {
            self.queue_open = !self.queue_open;
            if self.queue_open { self.refresh_queue_times(cx); } else { self.clear_queue_selection(); }
            self.more_open = false;
            cx.notify();
        } else {
            self.go(Page::Queue, window, cx);
        }
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == Page::Settings { return; } let from_player = self.expanded;
        if from_player { self.collapse(window, cx); }
        if window.viewport_size().width >= px(DOCKED_SIDEBAR_WIDTH) {
            self.layout.narrow_nav_open = false;
            self.sidebar = from_player || !self.sidebar;
        } else {
            self.layout.narrow_nav_open = from_player || !self.layout.narrow_nav_open;
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn key(&mut self, key: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        use super::shortcuts::Command as C;

        if crate::fluent_menu::is_open_for(window.window_handle().window_id(), cx)
            || crate::prompt::current(window, cx).is_some() { return; }
        if self.export_prompt.is_some() {
            if key.keystroke.key == "escape" {
                self.close_export_prompt(window,cx);
                cx.stop_propagation();
            }
            return;
        }
        if self.network_prompt_open() {
            if key.keystroke.key == "escape" {
                self.close_network_prompt(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        if !self.expanded && self.page == Page::Settings && self.shortcuts.record(key) {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if !self.expanded && self.page == Page::Settings && key.keystroke.key == "escape" { if !self.settings_up(cx) { self.close_settings(window, cx); }
            cx.stop_propagation();
            return;
        }
        if self.photo.is_some() && self.page == Page::Images && !self.expanded
            && !self.layout.search.as_ref().is_some_and(|s|s.read(cx).focus_handle(cx).is_focused(window))
            && self.photo_bound_key(key,window,cx) {
            cx.stop_propagation();
            return;
        }
        if self.photo.is_some() && self.page==Page::Images && !self.expanded {
            let k=&key.keystroke;
            if k.key=="tab" && !k.modifiers.control && !k.modifiers.alt && !k.modifiers.platform {
                if k.modifiers.shift {window.focus_prev(cx);} else {window.focus_next(cx);}
                cx.stop_propagation();
                return;
            }
        }
        if self.page == Page::Images && !self.expanded {
            let k=&key.keystroke;
            let editing=self.layout.search.as_ref().is_some_and(|s|s.read(cx).focus_handle(cx).is_focused(window));
            if !editing && k.modifiers.control && !k.modifiers.alt && !k.modifiers.platform
                && !k.modifiers.shift && k.key=="v" && !key.is_held {
                self.paste_photo(window,cx);
                cx.stop_propagation();
                return;
            }
        }
        if self.photo.is_some() && self.page == Page::Images && !self.expanded {
            let k=&key.keystroke;
            let context_space=!k.modifiers.alt&&!k.modifiers.platform&&!k.modifiers.control&&k.key=="space";
            let action=if context_space && self.motion_photo_playing() { Some(super::photo_view::PhotoAction::ToggleMotionPlayback) }
                else if context_space && self.photo_slideshow_active() { Some(super::photo_view::PhotoAction::ToggleShowPause) }
                else { None };
            if let Some(action)=action {
                if !key.is_held { self.photo_action(action,window,cx); }
                cx.stop_propagation();
                return;
            }
        }
        if self.photo.is_some() && self.page == Page::Images && key.keystroke.key == "escape" && self.dismiss_photo_tool(cx) {
            cx.stop_propagation();
            return;
        }
        let Some(command) = self.shortcuts.action(&key.keystroke) else { return; };
        if self.photo_view.focused {
            match command {
                C::Back | C::Fullscreen => self.toggle_photo_focus(window, cx),
                C::Left | C::Right => self.step_photo(command == C::Right, cx),
                C::NextFocus => window.focus_next(cx),
                C::PrevFocus => window.focus_prev(cx),
                _ => (),
            }
            cx.stop_propagation();
            return;
        }
        let renaming = self.layout.playlist_rename.as_ref().is_some_and(|r| r.input.read(cx).focus_handle(cx).is_focused(window));
        if renaming {
            if command == C::Back {
                self.cancel_playlist_rename(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        let typing = self.layout.search.as_ref().is_some_and(|s| s.read(cx).focus_handle(cx).is_focused(window));
        if typing && !matches!(command, C::Back | C::NextFocus | C::PrevFocus | C::Sidebar)
            && !(command == C::Search && key.keystroke.modifiers.control) { return; }

        if key.is_held && !matches!(command, C::Left | C::Right | C::VolumeUp | C::VolumeDown | C::Larger | C::Smaller) {
            cx.stop_propagation();
            return;
        }
        if let Some(page) = command.page() {
            self.go(page, window, cx);
            window.focus(&self.focus, cx);
            cx.stop_propagation();
            return;
        }

        let photo = !self.expanded && self.page == Page::Images && self.photo.is_some();
        match command {
            C::Sidebar => self.toggle_sidebar(window, cx),
            C::NextFocus => window.focus_next(cx),
            C::PrevFocus => window.focus_prev(cx),
            C::Open => self.pick_files((self.page == Page::Queue && !self.expanded) || (self.expanded && self.queue_open), window, cx),
            C::Search => self.focus_search(window, cx),
            C::Larger | C::Smaller if !window.is_fullscreen() => {
                let scale = if command == C::Smaller { 0.9 } else { 1.1 };
                let current = window.viewport_size();
                let work = window.display(cx).map(|display| display.visible_bounds().size);
                let limits = work.unwrap_or(size(px(1920.), px(1080.)));
                window.resize(size(
                    (current.width * scale).max(px(570.)).min(limits.width.max(px(570.))),
                    (current.height * scale).max(px(380.)).min(limits.height.max(px(380.))),
                ));
            }
            C::VideoHalf | C::VideoNatural | C::VideoLarge | C::VideoFit
                if self.expanded && !window.is_fullscreen() && self.playback.compact_size.is_none() =>
            {
                let dimensions = self.media.as_ref().and_then(|media| media.read(cx).video_pixel_size());
                if let Some((width, height)) = dimensions {
                    if command == C::VideoFit {
                        // Let Windows move and size the window to the monitor work area. A size-only
                        // resize from a centered origin can put the controls or title buttons off-screen.
                        if !window.is_maximized() { window.zoom_window(); }
                    } else {
                        let scale = match command { C::VideoHalf => 0.5, C::VideoNatural => 1., _ => 1.5 };
                        let resize = move |window: &mut Window, cx: &mut App| {
                            let current = window.bounds().origin;
                            let work = window.display(cx).map(|display| {
                                let bounds = display.visible_bounds();
                                size((bounds.origin.x + bounds.size.width - current.x.max(bounds.origin.x) - px(12.)).max(px(1.)),
                                     (bounds.origin.y + bounds.size.height - current.y.max(bounds.origin.y) - px(12.)).max(px(1.)))
                            }).unwrap_or(size(px(1920.), px(1080.)));
                            let native = window.scale_factor().max(0.5);
                            window.resize(video_preset_size(width / native, height / native, work, Some(scale)));
                        };
                        if window.is_maximized() {
                            window.zoom_window();
                            window.on_next_frame(resize);
                        } else {
                            resize(window, cx);
                        }
                    }
                }
            }
            C::Shuffle if self.order.len() > 1 => self.toggle_shuffle(cx),
            C::Repeat if self.current.is_some() => self.cycle_repeat(cx),
            C::Play if self.current.is_some() => self.toggle_play(cx),
            C::Fullscreen if photo => self.toggle_photo_focus(window, cx),
            C::Fullscreen if self.current.is_some() => self.fullscreen(window, cx),
            C::PictureInPicture if !photo && !window.is_fullscreen()
                && (self.playback.compact_size.is_some() || self.current.as_deref().is_some_and(|path| file_kind(path) == FileKind::Video)) => {
                self.compact_video(window, cx);
            }
            C::SaveFrame if !photo && self.current.as_deref().is_some_and(|path| file_kind(path) == FileKind::Video) => self.save_video_frame(window, cx),
            C::PreviousFrame | C::NextFrame if !photo && !typing
                && self.current.as_deref().is_some_and(|path| file_kind(path) == FileKind::Video) => {
                if !self.step_video_frame(command == C::NextFrame, cx) { return; }
                cx.notify();
            }
            C::ToggleCaptions if !photo && self.current.is_some() => self.toggle_captions(cx),
            C::CaptionsEarlier | C::CaptionsLater if !photo && self.playback.captions_on() => {
                self.shift_sync(true, Some(if command == C::CaptionsEarlier { -100 } else { 100 }), cx);
            }
            C::PrevChapter | C::NextChapter if !photo && self.current.is_some() => {
                if !self.skip_chapter(command == C::NextChapter, cx) { return; }
            }
            C::LoopStart | C::LoopEnd | C::LoopClear if !photo && self.current.is_some() => {
                use super::playback::LoopPoint;
                let point = match command { C::LoopStart => LoopPoint::Start, C::LoopEnd => LoopPoint::End, _ => LoopPoint::Clear };
                self.set_loop_point(point, cx);
            }
            C::Cast if !photo && self.current.is_some() => self.show_cast_devices(window, cx),
            C::Back if self.layout.narrow_nav_open || self.layout.volume_open => {
                self.layout.narrow_nav_open = false;
                self.layout.volume_open = false;
                window.focus(&self.focus, cx);
                cx.notify();
            }
            C::Back if self.queue_open && self.expanded => self.show_queue(window, cx),
            C::Back if window.is_fullscreen() => self.fullscreen(window, cx),
            C::Back if self.expanded => self.collapse(window, cx),
            C::Back if typing => window.focus(&self.focus, cx),
            C::Back if photo => self.close_photo(cx),
            C::Left | C::Right if photo => self.step_photo(command == C::Right, cx),
            C::Left | C::Right if !self.expanded && self.switch_library_tab(command == C::Right, cx) => {}
            C::Left | C::Right if self.expanded => {
                self.relative_seek(self.player_settings.step(command == C::Left), cx);
            }
            C::VolumeUp | C::VolumeDown if self.expanded => {
                self.set_audio(self.volume + if command == C::VolumeUp { 0.05 } else { -0.05 }, false, cx);
            }
            C::Refresh if !self.expanded && matches!(self.page, Page::Music | Page::Images | Page::Videos | Page::Search | Page::Settings) => {
                if self.index_scan.is_none() && self.library_loaded { self.refresh_index(cx); }
            }
            C::Expand if self.current.is_some() && !self.expanded => {
                self.expanded = true;
                cx.notify();
            }
            C::PrevTrack if self.current.is_some() && !photo => self.advance(-1, false, cx),
            C::NextTrack if self.current.is_some() && !photo => self.advance(1, false, cx),
            C::Mute => self.set_audio(self.volume, !self.muted, cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

/// A zero-size reactive child: a clock-only update dirties the child/window,
/// but not the Home library's retained subtree.
pub(super) struct HomeClockTick;
impl Render for HomeClockTick {
    fn render(&mut self,_:&mut Window,_:&mut Context<Self>)->impl IntoElement{
        div().absolute().size(px(0.))
    }
}
pub(super) struct CachedHomePane {
    owner:WeakEntity<MediaApp>,
    _changes:Subscription,
    inset:f32,
    width:f32,
    motion:Frame,
    palette:Palette,
}
impl CachedHomePane{
    fn new(owner:Entity<MediaApp>,inset:f32,width:f32,motion:Frame,palette:Palette,cx:&mut Context<Self>)->Self{
        let changes=cx.observe(&owner,|_,_,cx|cx.notify());
        Self{owner:owner.downgrade(),_changes:changes,inset,width,motion,palette}
    }
    fn inputs(&mut self,inset:f32,width:f32,motion:Frame,palette:Palette,cx:&mut Context<Self>){
        if self.inset!=inset || self.width!=width || self.motion!=motion || self.palette!=palette {
            self.inset=inset;self.width=width;self.motion=motion;self.palette=palette;cx.notify();
        }
    }
}
impl Render for CachedHomePane{
    fn render(&mut self,_:&mut Window,cx:&mut Context<Self>)->impl IntoElement{
        rf_core::diagnostics::count("ui.home_cache_render",1);
        self.owner.update(cx,|app,cx|app.library_page(self.inset,self.width,&self.motion,self.palette,cx))
            .unwrap_or_else(|_|div().into_any_element())
    }
}
impl Render for MediaApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.expanded || (!window.is_fullscreen() && !crate::look::viewers::video::surface_only_windowed_enabled()) || self.music_mode() {
            if let Some(media)=self.media.as_ref() {
                if media.read(cx).surface_only_allowed() {media.update(cx,|view,_|view.set_surface_only_allowed(false));}
            }
        }
        self.update_system_transport(window, cx);
        self.update_thumbnail_transport(window, cx);
        let p = self.layout_palette(window, cx);
        let width = f32::from(window.viewport_size().width);
        let dockable = width >= DOCKED_SIDEBAR_WIDTH;
        let settings_open = self.page == Page::Settings; let expanded_nav = !settings_open && dockable && self.sidebar;
        let rail = !settings_open && width >= 701.;
        if dockable { self.layout.narrow_nav_open = false; }
        let overlay = !settings_open && !dockable && self.layout.narrow_nav_open && !self.expanded;
        let nav_width = if expanded_nav {
            320.
        } else if rail {
            48.
        } else {
            0.
        };
        let pane = width - nav_width;
        let compact = pane < 720.;
        let inset = if pane >= 680. {
            52.
        } else if pane >= 490. {
            26.
        } else {
            14.
        };
        let fullscreen = window.is_fullscreen();
        self.layout.fullscreen = fullscreen;
        let content = self.content_key();
        let motion = self.motion.frame(motion::Layout {
            pane: if expanded_nav { Pane::Wide } else if rail { Pane::Rail } else { Pane::Minimal },
            overlay,
            full: self.expanded,
            mini: !self.expanded && self.current.is_some(),
            compact: if self.expanded { width < 720. } else { compact },
            content,
            ready_photo: matches!(self.photo, Some((_, Photo::Ready(_)))),
            media_revision: self.media_revision,
            queue_panel: self.expanded && self.queue_open,
        }, window);
        let overlay_visible = !settings_open && !dockable && (overlay || motion.overlay_leaving);
        let is_music = self.expanded && self.music_mode();
        self.sync_docked_lyrics(cx);
        if self.page != Page::Music || self.expanded { self.clear_lyrics_column(); }
        if !is_music { super::music_stage::MusicStage::clear(self, cx); self.lyrics_stage.clear(); }
        else { super::lyrics_stage::LyricsStage::sync(self, cx); }
        let (name, subtitle) = if is_music { self.now_playing_text(cx) } else { (self.current.as_deref().map(file_name).unwrap_or_default(), String::new()) };

        if let Some(desired) = self.non_catalog_thumbnails(width, f32::from(window.viewport_size().height)) {
            self.invalidate_catalog_thumbnails();
            let visible = desired.len();
            self.load_thumbnail(desired, visible, super::pages::thumbnail_side(160., window.scale_factor()), cx);
        }
        let photo_active = self.page == Page::Images && self.photo.is_some() && !self.expanded;
        if !photo_active {self.stop_inactive_photo_motion();}
        static HOME_CACHE_OFF:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
        let cache_home = !*HOME_CACHE_OFF.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_UI_HOME_CACHE_OFF").as_deref()==Some(std::ffi::OsStr::new("1")))
            && self.page==Page::Home && !photo_active && !self.expanded && !overlay_visible
            && self.layout.selection.is_none() && self.current.as_ref().is_some_and(|path|file_kind(path)==FileKind::Music)
            && !window.is_a11y_active() && !crate::fluent_menu::is_open(cx) && !crate::flyout::is_open(cx)
            && !window.is_window_active() && !window.is_window_hovered();
        rf_core::diagnostics::gauge("ui.home_cache_active",u64::from(cache_home));
        let cached_content=if cache_home {
            let owner=cx.entity();
            let cached=self.cached_home_view.get_or_insert_with(||cx.new(|cx|CachedHomePane::new(owner,inset,pane-2.*inset,motion,p,cx))).clone();
            cached.update(cx,|view,cx|view.inputs(inset,pane-2.*inset,motion,p,cx));
            self.home_clock_tick.get_or_insert_with(||cx.new(|_|HomeClockTick));
            Some(cached.cached(StyleRefinement::default().size_full()).into_any_element())
        } else { self.cached_home_view=None;self.home_clock_tick=None;None };
        let body = if photo_active {
            self.photo_panel(width, p, window, cx)
        } else if self.expanded {
            self.player(window, width < 720., &motion, p, cx)
        } else {
            h_flex()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .when(rail && overlay_visible, |row| row.child(div().w(px(nav_width)).h_full().flex_shrink_0()))
                .when(rail && !overlay_visible, |row| {
                    // Clip one pane at the moving edge. Keep catalog breakpoints at
                    // their destination so thumbnails don't jump columns mid-slide.
                    row.child(div().w(px(motion.dock_width)).h_full().flex_shrink_0().overflow_hidden()
                        .child(self.sidebar(motion.dock_width > 66., false, false,
                            motion.dock_label_opacity, motion.indicator_progress, p, cx)))
                })
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .bg(p.content_bg)
                        .child(div().flex_1().min_h_0().w_full().overflow_hidden().child(
                            div().relative().size_full().left(px(motion.content_x)).top(px(motion.content_y))
                                .opacity(motion.content_alpha)
                                .child(cached_content.unwrap_or_else(||self.library_page(inset, pane - 2. * inset, &motion, p, cx)))))
                        .when(self.current.is_some(), |column| column.child(self.player(window, compact, &motion, p, cx))),
                )
                .when(overlay_visible, |row| {
                    row.child(div()
                            .absolute()
                            .id("navigation-overlay")
                            .inset_0()
                            .bg(black().opacity(0.35 * (1. + motion.overlay_x / 320.).clamp(0., 1.)))
                            .when(overlay, |root| root.on_click(cx.listener(|this, _, _, cx| {
                                this.layout.narrow_nav_open = false;
                                cx.notify();
                            })))
                            .child(div().relative().left(px(motion.overlay_x)).h_full().when(overlay, |pane| pane.occlude())
                                .child(self.sidebar(false, true, !overlay, if overlay { motion.nav_label_opacity } else { 1. }, motion.indicator_progress, p, cx))))
                })
                .into_any_element()
        };
        let themes = is_music.then(|| title_control("theme-control", self.popup(
            "music-themes-anchor", icon_button("music-themes", L::AudioLines, "Themes", self, cx),
            Menu::MusicThemes, false, cx,
        )));
        v_flex()
            .id("directlook-media")
            .size_full()
            .relative()
            .bg(p.window_bg)
            .text_color(p.text)
            .font_family(cx.theme().font_family.clone())
            .track_focus(&self.focus)
            .when(!photo_active && self.page==Page::Images && !self.expanded,|el|el.on_drop(cx.listener(|this,paths:&ExternalPaths,_,cx| {
                if let Some(path)=paths.0.iter().find(|p| file_kind(p)==FileKind::Image) { this.open_photo(path.clone(),cx); }
            })))
            .on_mouse_down(MouseButton::Navigate(NavigationDirection::Back), cx.listener(|this, _, window, cx| {
                if this.page==Page::Images && this.photo.is_some() && !this.expanded {
                    this.photo_side_click(false,window,cx);
                } else { this.navigate_history(false,window,cx); }
                cx.stop_propagation();
            }))
            .on_mouse_down(MouseButton::Navigate(NavigationDirection::Forward), cx.listener(|this, _, window, cx| {
                if this.page==Page::Images && this.photo.is_some() && !this.expanded {
                    this.photo_side_click(true,window,cx);
                } else { this.navigate_history(true,window,cx); }
                cx.stop_propagation();
            }))
            .capture_any_mouse_up(cx.listener(|this, event: &MouseUpEvent, _, cx| {
                if event.button == MouseButton::Left && this.motion.press_up() { cx.notify(); }
            }))
            .on_mouse_move(cx.listener(|this, _, _, cx| {
                if this.expanded { this.mark_playback_activity(cx); }
            }))
            .on_key_down(cx.listener(|this, ev, window, cx| {
                if this.expanded { this.mark_playback_activity(cx); }
                this.key(ev, window, cx);
            }))
            .children(super::appearance::Appearance::backdrop_layers(&p, cx))
            .when(!fullscreen && !photo_active, |root| {
                root.child(media_title_bar(&p, window,
                    h_flex().gap_2().flex_1().min_w_0().items_center().overflow_hidden().when_else(
                        self.expanded,
                        |bar| {
                            bar.child(title_control(
                                "collapse-control",
                                icon_button("collapse-player", L::ChevronDown, "Collapse player (Esc)", self, cx)
                                    .on_click(cx.listener(|this, _, w, cx| this.collapse(w, cx))),
                            ))
                            .child(title_control(
                                "queue-control",
                                transport_toggle("player-queue", icons::symbol(L::ListMusic, px(16.)), "Play queue", self, cx)
                                    .on_click(cx.listener(|this, _, w, cx| this.show_queue(w, cx))),
                            ))
                            .children(themes)
                            .child(v_flex().min_w_0().child(div().id("current-media-title")
                                .role(Role::Label).aria_label(name.clone()).text_sm().font_weight(FontWeight::SEMIBOLD).truncate().child(name))
                                .when(!subtitle.is_empty(), |d| d.child(div().text_xs().text_color(p.text_secondary).truncate().child(subtitle))))
                        },
                        |bar| {
                            bar.child(title_control(
                                "back-control",
                                icon_button("navigate-back", L::ArrowLeft, "Back", self, cx)
                                    .disabled(!self.navigation.can_back() && self.photo.is_none())
                                    .on_click(cx.listener(|this, _, w, cx| this.navigate_history(false, w, cx))),
                            ))
                            .child(title_control(
                                "forward-control",
                                icon_button("navigate-forward", L::ArrowRight, "Forward", self, cx)
                                    .disabled(!self.navigation.can_forward())
                                    .on_click(cx.listener(|this, _, w, cx| this.navigate_history(true, w, cx))),
                            ))
                            .child(title_control(
                                "navigation-control",
                                icon_button("toggle-navigation", L::Menu, "Toggle sidebar (Tab)", self, cx).disabled(settings_open)
                                    .on_click(cx.listener(|this, _, window, cx| this.toggle_sidebar(window, cx))),
                            ))
                            .child(Icon::new(L::CirclePlay).size(px(16.)).text_color(p.accent))
                            .child(div().relative().left(px(motion.title_x)).text_sm().truncate().child(TITLE))
                        },
                    ),
                ))
            })
            .when_some(self.message.clone(), |root, message| {
                root.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1()
                        .justify_between()
                        .items_center()
                        .bg(p.tile_bg)
                        .child(div().text_sm().child(message))
                        .child(icon_button("close-message", L::X, "Dismiss message", self, cx).on_click(cx.listener(|this, _, _, cx| {
                            this.message = None;
                            cx.notify();
                        }))),
                )
            })
            .when_some(self.video_image_progress.as_ref(), |root, progress| {
                let value = progress.load(std::sync::atomic::Ordering::Relaxed);
                let label = match value {
                    0 => "Preparing animated image…".to_owned(),
                    100 => "Saving animated image…".to_owned(),
                    101 => "Exporting video frame…".to_owned(),
                    n => format!("Exporting animated image… {n}%"),
                };
                root.child(v_flex().id("video-image-progress").w_full().px_3().py_1().gap_1()
                    .bg(p.tile_bg)
                    .child(div().text_sm().child(label))
                    .when((1..100).contains(&value), |row| row.child(
                        div().w_full().h(px(3.)).rounded(px(2.)).bg(p.divider)
                            .child(div().w(relative(value as f32 / 100.)).h_full().rounded(px(2.)).bg(p.accent))
                    )))
            })
            .children(self.render_network_prompt(cx))
            .children(self.render_export_prompt(cx))
            .children(self.render_export_recovery(cx))
            .child(body)
            .children(self.home_clock_tick.clone())
            .when(self.expanded && self.missing_format.as_ref() == self.current.as_ref() && self.current.is_some(), |root| {
                root.child(div().absolute().top(px(54.)).right(px(22.)).child(self.format_toggle(cx)))
            })
            .children(crate::fluent_menu::current(window, cx))
            .children(crate::prompt::current(window, cx))
    }
}

impl MediaApp {
    pub(super) fn begin_video_image_progress(&mut self, cx: &mut Context<Self>) -> super::formats::VideoImageProgress {
        use std::sync::{Arc, atomic::{AtomicU8, Ordering}};
        let progress = Arc::new(AtomicU8::new(0));
        self.video_image_progress = Some(progress.clone());
        let watch = progress.clone();
        self.video_image_progress_watch = Some(cx.spawn(async move |this, cx| {
            let mut previous = 0;
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
                let value = watch.load(Ordering::Relaxed);
                if value != previous {
                    previous = value;
                    if this.update(cx, |_, cx| cx.notify()).is_err() { break; }
                }
            }
        }));
        cx.notify();
        progress
    }

    pub(super) fn end_video_image_progress(&mut self) {
        self.video_image_progress_watch = None;
        self.video_image_progress = None;
    }
}

/// Scale the video area uniformly, leaving room for player chrome and the title bar.
fn video_preset_size(width: f32, height: f32, work: Size<Pixels>, scale: Option<f32>) -> Size<Pixels> {
    let chrome = 100.;
    let (width, height) = (width.max(1.), height.max(1.));
    let (area_w, area_h) = (f32::from(work.width).max(1.), f32::from(work.height).max(1.));
    let fit = (area_w / width).min((area_h - chrome).max(1.) / height);
    let factor = scale.unwrap_or(fit).min(fit);
    size(px((width * factor).max(570.).min(area_w)),
        px((height * factor + chrome).max(380.).min(area_h)))
}

#[cfg(test)]
mod followup_tests {
    use super::{px, size, video_preset_size};

    #[test]
    fn video_resize_preset_bounds() {
        let work = size(px(1920.), px(1080.));
        assert_eq!(video_preset_size(1280., 720., work, Some(0.5)), size(px(640.), px(460.)));
        assert_eq!(video_preset_size(1280., 720., work, Some(1.)), size(px(1280.), px(820.)));
        assert_eq!(video_preset_size(1280., 720., work, None).height, px(1080.));
        let small = size(px(500.), px(320.));
        let result = video_preset_size(3840., 2160., small, Some(1.5));
        assert!(result.width <= small.width && result.height <= small.height);
    }
}




