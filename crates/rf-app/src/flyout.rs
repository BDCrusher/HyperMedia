//! Windows 11 style flyouts with arbitrary content (the "Layout" panel…): a borderless
//! Acrylic popup window under a toolbar button, as tall as its content, closed by clicking
//! elsewhere or Esc. Menus use `fluent_menu`; this is for panels with controls.
//!
//! Opened from a window that shows glass the flyout is drawn on glass itself (`glass_watch::PopupGlass`) and its controls take the
//! liquid look; until the glass runs, and for good if it fails, it paints a plain panel fill.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::glass_watch::{self, PopupGlass};
use crate::theme::Palette;

/// Builds the flyout content on every frame (so it always shows the current state).
pub type Body = Rc<dyn Fn(&Palette, &mut Window, &mut App) -> AnyElement>;

struct Host {
    window: Option<AnyWindowHandle>,
    key: &'static str,
    /// When a flyout closed itself (focus left): a click on its button right after is the
    /// click that closed it, not a request to reopen.
    closed: Option<(&'static str, Instant)>,
}
impl Global for Host {}

fn host(cx: &mut App) -> &mut Host {
    if !cx.has_global::<Host>() {
        cx.set_global(Host { window: None, key: "", closed: None });
    }
    cx.global_mut::<Host>()
}

/// Whether this particular flyout is open.
pub(crate) fn is_open_key(key: &'static str, cx: &App) -> bool {
    cx.try_global::<Host>().is_some_and(|h| h.window.is_some() && h.key == key)
}

pub(crate) fn close_explicitly(cx: &mut App) {
    let Some(handle) = host(cx).window else { return };
    // The key and click handlers can be running in the popup being removed. Its
    // WindowHandle isn't readable then, so wait until its event update returns.
    cx.defer(move |cx| {
        if host(cx).window != Some(handle) { return; }
        let Some(w) = handle.downcast::<FlyoutView>() else { return };
        let (owner, focus) = match w.read(cx) {
            Ok(view) => (view.owner, view.restore.clone()),
            Err(_) => return,
        };
        close(cx);
        let _ = owner.update(cx, |_, window, cx| {
            window.activate_window();
            if let Some(focus) = focus { window.focus(&focus, cx); }
            window.refresh();
        });
    });
}

/// Whether a flyout is open (toolbar buttons hide their tooltips meanwhile).
pub fn is_open(cx: &App) -> bool {
    cx.try_global::<Host>().is_some_and(|h| h.window.is_some())
}

/// Closes the open flyout, if any.
pub fn close(cx: &mut App) {
    if let Some(w) = host(cx).window.take() {
        gpui_windows::KEEP_ACTIVE_LOOK.store(false, std::sync::atomic::Ordering::Relaxed);
        let _ = w.update(cx, |_, window, _| window.remove_window());
    }
}

/// Opens (or, when the same one is open, closes) the flyout `key` under `pos` (owner window
/// coordinates, the flyout's top-left), `width` logical pixels wide.
pub fn toggle(key: &'static str, pos: Point<Pixels>, width: f32, body: Body, explorer_style: bool, owner: &mut Window, cx: &mut App) {
    toggle_impl(key, pos, width, 80., None, body, explorer_style, owner, cx);
}

/// Opens a DirectLook controls flyout with a known size before the compositor paints it.
/// The optional anchor is given in owner coordinates, with room checked on both sides.
pub(crate) fn toggle_media<T: 'static>(
    key: &'static str,
    anchor: Bounds<Pixels>,
    above: bool,
    size: Size<Pixels>,
    body: Body,
    source: &Entity<T>,
    owner: &mut Window,
    cx: &mut App,
) {
    let y = if above { anchor.top() - size.height - px(6.) } else { anchor.bottom() + px(6.) };
    if let Some(w) = toggle_impl(key, point(anchor.right() - size.width, y),
        f32::from(size.width), f32::from(size.height), Some((anchor, above)), body, false, owner, cx)
    {
        let _ = w.update(cx, |view, window, view_cx| {
            view._subs.push(window.observe(source, view_cx, |_, window, _| window.refresh()));
        });
        owner.refresh();
    }
}

#[allow(clippy::too_many_arguments)]
fn toggle_impl(
    key: &'static str, pos: Point<Pixels>, width: f32, height: f32,
    anchor: Option<(Bounds<Pixels>, bool)>, body: Body, explorer_style: bool,
    owner: &mut Window, cx: &mut App,
) -> Option<WindowHandle<FlyoutView>> {
    let h = host(cx);
    if h.window.is_some() && h.key == key {
        if anchor.is_some() { close_explicitly(cx); } else { close(cx); }
        return None;
    }
    if h.closed.is_some_and(|(k, t)| k == key && t.elapsed() < Duration::from_millis(350)) {
        h.closed = None;
        return None;
    }
    close(cx);
    let vw = f32::from(owner.viewport_size().width);
    let x = f32::from(pos.x).min(vw - width - 8.).max(8.);
    let mut origin = owner.bounds().origin + point(px(x), pos.y);
    // and inside the owner's display: a window that reaches over onto the next monitor must not take its flyout there (issue 47)
    let area = if anchor.is_some() && crate::glass_watch::directlook_popups(cx) {
        Some(crate::fluent_menu::owner_popup_area(owner, cx, size(px(width), px(height))))
    } else {
        owner.display(cx).map(|d| d.bounds())
    };
    if let Some(area) = area {
        let right = area.origin.x + area.size.width - px(width + 8.);
        origin.x = origin.x.min(right).max(area.origin.x + px(8.));
        if let Some((trigger, above)) = anchor {
            let top = area.origin.y + px(8.);
            let bottom = (area.origin.y + area.size.height - px(height + 8.)).max(top);
            let owner_y = owner.bounds().origin.y;
            if above && origin.y < top { origin.y = owner_y + trigger.bottom() + px(6.); }
            if !above && origin.y > bottom { origin.y = owner_y + trigger.top() - px(height + 6.); }
            origin.y = origin.y.clamp(top, bottom);

        }
    }
    let dark = Palette::for_window(owner).dark;
    // opened from a window that shows glass (or from a popup that does): on real glass, not Windows' acrylic
    let liquid = !explorer_style && crate::glass::liquid(crate::look::window::hwnd_of(owner));
    // Settings › Appearance › the popup menus' material, when it is not Automatic: this flyout follows it as the menus do (issue
    // 380); an opaque one is drawn as the Explorer look's card
    let material = cx.global::<crate::settings::Settings>().menu_material;
    let chosen = material.for_panel(crate::glass::liquid(crate::look::window::hwnd_of(owner)), explorer_style, crate::settings::materials_available());
    let (liquid, explorer_style, backdrop) = match chosen {
        Some((liquid, bg, opaque)) => (liquid, opaque, bg),
        None => (liquid, explorer_style, if explorer_style { WindowBackgroundAppearance::Opaque } else { crate::theme::popup_material(liquid) }),
    };
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, size(px(width), px(height))))),
        display_id: crate::theme::popup_display(owner, cx),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: backdrop,
        ..Default::default()
    };
    // the app window keeps its active look (Mica, caption) while the flyout has focus
    gpui_windows::KEEP_ACTIVE_LOOK.store(true, std::sync::atomic::Ordering::Relaxed);
    let owner_handle = owner.window_handle();
    let restore = owner.focused(cx);
    let r = cx.open_window(opts, move |w, cx| {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if anchor.is_some() {
            w.set_window_title(match key {
                "format-support" => "Format support",
                "media-volume" => "Volume",
                _ => "DirectLook",
            });
        }
        if let Ok(h) = w.window_handle() {
            if let RawWindowHandle::Win32(h) = h.as_raw() {
                rf_win::window::set_dark_mode(h.hwnd.get(), dark);
                crate::glass::keep_out_of_capture(h.hwnd.get());
            }
        }
        cx.new(|cx| FlyoutView::new(key, width, body, liquid.then_some(dark), explorer_style, owner_handle, restore, anchor.is_some(), w, cx))
    });
    match r {
        Ok(w) => {
            let h = host(cx);
            h.window = Some(w.into());
            h.key = key;
            Some(w)
        }
        Err(e) => {
            gpui_windows::KEEP_ACTIVE_LOOK.store(false, std::sync::atomic::Ordering::Relaxed);
            log::warn!("flyout: {e:#}");
            None
        }
    }
}

struct FlyoutView {
    key: &'static str,
    width: f32,
    body: Body,
    explorer_style: bool,
    focus: FocusHandle,
    owner: AnyWindowHandle,
    restore: Option<FocusHandle>,
    fixed: bool,
    /// The glass behind the flyout, in the liquid look.
    glass: Option<PopupGlass>,
    glass_presentation: glass_watch::PopupPresentation,
    _watch: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl FlyoutView {
    /// `liquid`: `Some(dark)` to sit on glass, `None` for the Acrylic flyout.
    #[allow(clippy::too_many_arguments)]
    fn new(
        key: &'static str,
        width: f32,
        body: Body,
        liquid: Option<bool>,
        explorer_style: bool,
        owner: AnyWindowHandle,
        restore: Option<FocusHandle>,
        fixed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subs = vec![cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if window.is_window_active() {
                return;
            }
            let key = this.key;
            let popup = window.window_handle();
            let owner = this.owner;
            cx.defer(move |cx| {
                let h = host(cx);
                if h.window == Some(popup) {
                    h.closed = Some((key, Instant::now()));
                    close(cx);
                    let _ = owner.update(cx, |_, window, _| window.refresh());
                }
            });
        })];
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let glass_presentation = glass_watch::PopupPresentation::new(cx);
        let glass = liquid.map(|dark| glass_presentation.start_glass(crate::look::window::hwnd_of(window), dark));
        let watch = glass.is_some().then(|| glass_watch::watch(cx, |this: &mut Self| this.glass.as_mut()));
        Self { key, width, body, explorer_style, focus, owner, restore, fixed, glass, glass_presentation, _watch: watch, _subs: subs }
    }
}

impl Render for FlyoutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let vh = window.viewport_size().height;
        let width = self.width;
        let fill = self.glass.as_ref().map_or_else(
            || crate::theme::popup_fill(&p),
            |glass| self.glass_presentation.fill(p.dark, glass),
        );
        let waiting = self.glass.is_some() && fill.is_none();
        let content = (!waiting).then(|| (self.body)(&p, window, cx));
        v_flex()
            .size_full()
            .when(self.explorer_style, |d| d.rounded(crate::theme::RADIUS).bg(p.card_bg).border_1().border_color(p.border).shadow_lg())
            .when(!self.explorer_style, |d| d.when_some(fill, |d, f| d.bg(f)))
            .track_focus(&self.focus)
            .text_color(p.text)
            .on_key_down({
                let media = self.fixed;
                move |ev: &KeyDownEvent, window, cx| match ev.keystroke.key.as_str() {
                    "escape" if media => { close_explicitly(cx); cx.stop_propagation(); }
                    "escape" => close(cx),
                    "tab" if media && !waiting => {
                        if ev.keystroke.modifiers.shift { window.focus_prev(cx); } else { window.focus_next(cx); }
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            })
            .when_some(content, |root, content| root.child(
                div().relative().w_full().child(content).when(!self.fixed, |d| d.child(
                    // The library/volume panels have a known height; legacy flyouts measure.
                    canvas(
                        move |b, window, _| {
                            let h = b.size.height.ceil();
                            if (f32::from(h) - f32::from(vh)).abs() > 1. {
                                window.on_next_frame(move |w, _| w.resize(size(px(width), h)));
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )),
            ))
    }
}
