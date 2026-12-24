//! Now-playing artwork lifecycle. Keep one current and one outgoing image, and render the tunnel off the UI thread.
use super::{
    MediaApp,
    music::Visual,
    tunnel::{Texture, Warp},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

const FRAME: Duration = Duration::from_micros(33_334);

/// Saved in DirectLook's media library, independent of RustyFiles appearance.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub(super) struct TunnelSettings {
    square: bool,
    speed: u8,    // 0..=100, hundredths of the original shader uniform
    blur: u8,     // 0..=100, tenths of a CSS reference pixel
    backdrop: u8, // 0..=200
    parallax: u8, // 0..=5
    scaling: u8,  // 10..=100 relative to DirectLook's bounded raster
    fps30: bool,
}

impl Default for TunnelSettings {
    fn default() -> Self {
        Self {
            square: true,
            speed: 10,
            blur: 50,
            backdrop: 100,
            parallax: 1,
            scaling: 100,
            fps30: true,
        }
    }
}

impl TunnelSettings {
    fn frame_interval(self) -> Duration {
        if self.fps30 {
            FRAME
        } else {
            Duration::from_micros(16_667)
        }
    }

    pub(super) fn parallax(self) -> f32 {
        f32::from(self.parallax.min(5))
    }

    fn geometry(self, extent: (f32, f32)) -> Geometry {
        let dimensions = dimensions(extent, self.scaling);
        Geometry {
            dimensions,
            square: self.square,
            backdrop: self.backdrop.min(200),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Geometry {
    dimensions: (u32, u32),
    square: bool,
    backdrop: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FrameKey {
    epoch: u64,
    geometry: Geometry,
    knobs: TunnelSettings,
    finished: bool,
    animated: bool,
}

#[derive(Clone, Default)]
struct Art {
    cover: Option<Arc<RenderImage>>,
    backdrop: Option<Arc<RenderImage>>,
}

struct Fallback {
    image: Arc<RenderImage>,
    texture: Arc<Texture>,
}

fn fallback() -> &'static Fallback {
    static FALLBACK: OnceLock<Fallback> = OnceLock::new();
    FALLBACK.get_or_init(|| {
        let mut picture =
            ::image::load_from_memory(include_bytes!("music_stage_assets/tunnel-fallback.jpg"))
                .map(|img| img.thumbnail(400, 400).into_rgba8())
                .unwrap_or_else(|_| {
                    ::image::RgbaImage::from_pixel(1, 1, ::image::Rgba([78, 39, 126, 255]))
                });
        for pixel in picture.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        let texture = Texture::from_bgra(picture.width(), picture.height(), picture.as_raw())
            .expect("valid fallback artwork");
        Fallback {
            image: Arc::new(RenderImage::new(vec![::image::Frame::new(picture)])),
            texture: Arc::new(texture),
        }
    })
}

#[derive(Default)]
pub(super) struct MusicStage {
    revision: Option<u64>,
    art: Art,
    outgoing: Option<Art>,
    epoch: u64,
    drift_clock: DriftClock,
    change: Option<Instant>,
    visual: Option<Visual>,

    tick: Option<Task<()>>,
    worker: Option<Task<()>>,
    phase: f32,
    last: Option<(Instant, bool)>,
    submitted: Option<Instant>,
    frame: Option<Arc<RenderImage>>,
    frame_key: Option<FrameKey>,
    cached: Option<(Geometry, Arc<Warp>)>,
    current_tex: Option<(u64, Arc<Texture>)>,
    old_tex: Option<(u64, Arc<Texture>)>,
}

fn same_image(a: &Option<Arc<RenderImage>>, b: &Option<Arc<RenderImage>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

impl MusicStage {
    fn release_backdrop(&mut self, cx: &mut Context<MediaApp>) {
        if let Some(Art {
            backdrop: Some(old),
            ..
        }) = self.outgoing.take()
        {
            cx.drop_image(old, None);
        }
    }

    pub(super) fn tunnel_font(cx: &App) -> SharedString {
        static FONT: OnceLock<bool> = OnceLock::new();
        if *FONT.get_or_init(|| {
            cx.text_system()
                .add_fonts(vec![std::borrow::Cow::Borrowed(include_bytes!(
                    "music_stage_assets/Montserrat-Regular.otf"
                ))])
                .is_ok()
        }) {
            "Montserrat".into()
        } else {
            "Segoe UI".into()
        }
    }
    pub(super) fn clear(app: &mut MediaApp, cx: &mut Context<MediaApp>) {
        if app.music_stage.visual.is_some() {
            if let Some(img) = app.music_stage.frame.take() {
                cx.drop_image(img, None);
            }
            app.music_stage.release_backdrop(cx);
            if let Some(old) = app.music_stage.art.backdrop.take() {
                cx.drop_image(old, None);
            }
            app.music_stage = Self::default();
        }
    }

    pub(super) fn sync(
        app: &mut MediaApp,
        extent: (f32, f32),
        playing: bool,
        active: bool,
        hwnd: Option<isize>,
        cx: &mut Context<MediaApp>,
    ) {
        let now = Instant::now();
        if super::music::minimized(hwnd) {
            app.music_stage.drift_clock.set_running(now, false);
            app.music_stage.last = Some((now, false));
            app.music_stage.tick = None;
            return;
        }
        let visual = app.library.music_visual;
        let knobs = app.library.tunnel_settings;
        let animations = super::motion::allowed();
        let images = app.media.as_ref().and_then(|m| m.read(cx).music_artwork());
        let state = &mut app.music_stage;
        let visual_changed = state.visual != Some(visual);
        state.visual = Some(visual);
        let sample = images
            .map(|(cover, backdrop)| Art { cover, backdrop })
            .or_else(|| {
                app.media
                    .is_none()
                    .then_some(Art::default())
                    .filter(|_| app.media_open.is_none())
            });

        if let Some(art) = sample {
            let changed = state.revision != Some(app.media_revision)
                || !same_image(&state.art.cover, &art.cover);
            if changed {
                state.revision = Some(app.media_revision);
                // Do not fade via a placeholder while the next track's artwork is still being read.
                state.release_backdrop(cx);
                state.outgoing = Some(std::mem::replace(&mut state.art, art));
                state.change = Some(now);
                state.epoch = state.epoch.wrapping_add(1);
                state.old_tex = state.current_tex.take();
            }
        }
        let amount = state.blend(visual);
        if amount >= 1. || !animations {
            state.release_backdrop(cx);
            state.old_tex = None;
        }

        if visual_changed && visual == Visual::Default {
            if let Some(img) = state.frame.take() {
                cx.drop_image(img, None);
            }
            state.worker = None;
            state.frame_key = None;
            state.cached = None;
            state.current_tex = None;
            state.old_tex = None;
            state.last = None;
        }

        let animated = animations && active;
        if visual == Visual::Default {
            let running = animated && playing && state.art.backdrop.is_some();
            state.drift_clock.set_running(now, running);
            // A new cover can still crossfade while paused, then the redraw timer stops.
            if running || (animated && state.outgoing.is_some()) {
                Self::wake(app, FRAME, hwnd, cx);
            }
            return;
        }

        state.drift_clock.set_running(now, false);
        let running = playing && animated && knobs.speed != 0;
        if let Some((last, was_running)) = state.last.replace((now, running))
            && was_running
            && animated
        {
            state.phase = (state.phase
                + now.duration_since(last).as_secs_f32().min(0.10)
                    * 0.002
                    * f32::from(knobs.speed.min(100)))
            .rem_euclid(2.);
        }
        let geometry = knobs.geometry(extent);
        let finished = amount >= 1. || !animations;
        let key = FrameKey {
            epoch: state.epoch,
            geometry,
            knobs,
            finished,
            animated: animations,
        };
        let needs = state.frame_key != Some(key) || running || (!finished && animated);
        if needs
            && state.worker.is_none()
            && (state
                .submitted
                .is_none_or(|sent| now.duration_since(sent) >= knobs.frame_interval())
                || visual_changed)
        {
            state.submitted = Some(now);
            let art = state.art.cover.clone();
            let old = state.outgoing.as_ref().map(|a| a.cover.clone());
            let cached = state
                .cached
                .as_ref()
                .filter(|entry| entry.0 == geometry)
                .map(|entry| entry.1.clone());
            let current_tex = state
                .current_tex
                .as_ref()
                .filter(|entry| entry.0 == key.epoch)
                .map(|entry| entry.1.clone());
            let old_tex = state.old_tex.as_ref().map(|entry| entry.1.clone());
            let phase = if animations { state.phase } else { 0. };
            let task = cx.background_spawn(async move {
                let warp = cached.unwrap_or_else(|| {
                    Arc::new(Warp::new(
                        geometry.dimensions.0,
                        geometry.dimensions.1,
                        geometry.square,
                        geometry.backdrop,
                    ))
                });
                let texture = |source: Option<Arc<RenderImage>>| {
                    source
                        .as_ref()
                        .and_then(|img| Texture::from_render(img))
                        .map(Arc::new)
                        .unwrap_or_else(|| fallback().texture.clone())
                };
                let present = current_tex.unwrap_or_else(|| texture(art));
                let prior = old.map(|source| old_tex.unwrap_or_else(|| texture(source)));
                let image = warp.render(
                    &present,
                    prior.as_deref(),
                    if finished { 1. } else { amount },
                    phase,
                    knobs.blur,
                );
                (warp, present, prior, image)
            });
            state.worker = Some(cx.spawn(async move |this, cx| {
                let (warp, texture, previous, img) = task.await;
                let _ = this.update(cx, |app, cx| {
                    let state = &mut app.music_stage;
                    state.worker = None;
                    state.cached = Some((geometry, warp));
                    if state.epoch == key.epoch
                        && state.visual == Some(Visual::Tunnel)
                        && app.expanded
                        && app.library.tunnel_settings == key.knobs
                    {
                        if let Some(old) = state.frame.replace(img) {
                            cx.drop_image(old, None);
                        }
                        state.frame_key = Some(key);
                        state.current_tex = Some((key.epoch, texture));
                        state.old_tex = previous.map(|prev| (key.epoch, prev));
                    }
                    if !super::music::minimized(hwnd) { cx.notify(); }
                });
            }));
        }
        if needs && state.worker.is_none() {
            let wait = state.submitted.map_or(FRAME, |sent| {
                knobs
                    .frame_interval()
                    .saturating_sub(now.duration_since(sent))
            });
            Self::wake(app, wait.max(Duration::from_millis(1)), hwnd, cx);
        }
    }

    fn wake(app: &mut MediaApp, frame: Duration, hwnd: Option<isize>, cx: &mut Context<MediaApp>) {
        if app.music_stage.tick.is_none() {
            app.music_stage.tick = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(frame).await;
                let _ = this.update(cx, |app, cx| {
                    app.music_stage.tick = None;
                    if super::music::minimized(hwnd) {
                        let now = Instant::now();
                        app.music_stage.drift_clock.set_running(now, false);
                        app.music_stage.last = Some((now, false));
                    } else {
                        cx.notify();
                    }
                });
            }));
        }
    }

    pub(super) fn blend(&self, visual: Visual) -> f32 {
        let duration = if visual == Visual::Tunnel { 0.5 } else { 1. };
        let t = self.change.map_or(1., |change| {
            (change.elapsed().as_secs_f32() / duration).clamp(0., 1.)
        });
        if visual == Visual::Default {
            t * t * (3. - 2. * t)
        } else {
            t
        }
    }

    pub(super) fn default_images(&self) -> (Option<Arc<RenderImage>>, Option<Arc<RenderImage>>) {
        (
            self.outgoing.as_ref().and_then(|a| a.backdrop.clone()),
            self.art.backdrop.clone(),
        )
    }

    pub(super) fn default_cover(&self) -> Option<Arc<RenderImage>> {
        self.art.cover.clone()
    }

    pub(super) fn tunnel(
        &self,
    ) -> (
        Option<Arc<RenderImage>>,
        Option<Arc<RenderImage>>,
        [u8; 3],
        [u8; 3],
    ) {
        let palette = self
            .current_tex
            .as_ref()
            .map(|(_, tex)| tex.palette())
            .unwrap_or(([28, 22, 35], [255, 255, 255]));
        let cover = self
            .art
            .cover
            .clone()
            .or_else(|| self.current_tex.is_some().then(|| fallback().image.clone()));
        (self.frame.clone(), cover, palette.0, palette.1)
    }

    pub(super) fn drift(&self) -> (f32, f32) {
        let t = self.drift_clock.elapsed(Instant::now()).as_secs_f32();
        (pan(t), pan(t - 30.))
    }
}

#[derive(Default)]
struct DriftClock {
    accumulated: Duration,
    running_since: Option<Instant>,
}

impl DriftClock {
    fn elapsed(&self, now: Instant) -> Duration {
        self.accumulated + self.running_since.map_or(Duration::ZERO, |since| now.saturating_duration_since(since))
    }

    fn set_running(&mut self, now: Instant, running: bool) {
        if running {
            self.running_since.get_or_insert(now);
        } else {
            self.accumulated = self.elapsed(now);
            self.running_since = None;
        }
    }
}

#[cfg(test)]
mod followup_tests {
    use super::{DriftClock, Duration, Instant};

    #[test]
    fn paused_backdrop_keeps_its_phase() {
        let start = Instant::now();
        let mut clock = DriftClock::default();
        clock.set_running(start, true);
        clock.set_running(start + Duration::from_secs(5), false);
        let resumed = start + Duration::from_secs(50);
        assert_eq!(clock.elapsed(resumed), Duration::from_secs(5));
        clock.set_running(resumed, true);
        assert_eq!(clock.elapsed(resumed + Duration::from_secs(2)), Duration::from_secs(7));
    }
}

fn pan(t: f32) -> f32 {
    let t = t.max(0.) % 120.;
    let position = match t {
        s if s < 30. => smooth(s / 30.),
        s if s < 60. => 1.,
        s if s < 90. => 1. - smooth((s - 60.) / 30.),
        _ => 0.,
    };
    -100. + 200. * position
}

fn smooth(t: f32) -> f32 {
    if t < 0.5 {
        2. * t * t
    } else {
        1. - (-2. * t + 2.).powi(2) / 2.
    }
}

fn dimensions((w, h): (f32, f32), scaling: u8) -> (u32, u32) {
    let scale = (640. / w.max(h).max(1.)).min(1.) * f32::from(scaling.clamp(10, 100)) / 100.;
    // Quantize dimensions so interactive window dragging rarely has to re-create the UV map.
    let align = |n: f32| ((n * scale / 16.).round() as u32 * 16).clamp(32, 640);
    (align(w), align(h))
}

#[derive(Clone, Copy)]
enum TunnelSlider {
    Speed,
    Blur,
    Backdrop,
    Parallax,
    Scaling,
}

impl TunnelSlider {
    const ALL: [Self; 5] = [
        Self::Speed,
        Self::Blur,
        Self::Backdrop,
        Self::Parallax,
        Self::Scaling,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Speed => "Speed",
            Self::Blur => "Blur",
            Self::Backdrop => "Album backdrop",
            Self::Parallax => "Parallax",
            Self::Scaling => "Render scale",
        }
    }

    fn range(self) -> (u8, u8, u8) {
        match self {
            Self::Speed | Self::Blur => (0, 100, 10),
            Self::Backdrop => (0, 200, 10),
            Self::Parallax => (0, 5, 1),
            Self::Scaling => (10, 100, 10),
        }
    }

    fn field(self, s: &mut TunnelSettings) -> &mut u8 {
        match self {
            Self::Speed => &mut s.speed,
            Self::Blur => &mut s.blur,
            Self::Backdrop => &mut s.backdrop,
            Self::Parallax => &mut s.parallax,
            Self::Scaling => &mut s.scaling,
        }
    }

    fn get(self, mut s: TunnelSettings) -> u8 {
        let (lo, hi, _) = self.range();
        (*self.field(&mut s)).clamp(lo, hi) - lo
    }

    fn text(self, slider_value: u8) -> String {
        let value = slider_value + self.range().0;
        match self {
            Self::Blur => format!("{:.1} px", f32::from(value) / 10.),
            Self::Parallax => value.to_string(),
            _ => format!("{value}%"),
        }
    }
}

impl MediaApp {
    fn settle_tunnel_settings(&mut self, cx: &mut Context<Self>) {
        self.tunnel_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(220))
                .await;
            let _ = this.update(cx, |this, _| {
                this.tunnel_save.take();
                this.save_library();
            });
        }));
        cx.notify();
    }

    pub(super) fn music_visual_settings(
        &self,
        p: crate::theme::Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use crate::settings_view::{SliderSpec, slider_dragged, slider_for};
        use gpui_kit::component::{h_flex, v_flex};
        use std::rc::Rc;
        let s = self.library.tunnel_settings;
        let button = |id: &'static str, text: &'static str| {
            div()
                .id(id)
                .px_3()
                .py_1()
                .rounded(px(4.))
                .border_1()
                .border_color(p.border)
                .cursor_pointer()
                .tab_index(0)
                .tab_stop(true)
                .role(Role::Button)
                .text_sm()
                .hover(move |b| b.bg(p.pressed))
                .focus_visible(move |b| b.border_color(p.accent))
                .child(text)
        };
        let stretch_cover = self.library.stretch_music_cover;
        let cover_fit = self.preference_switch("music-cover-fit","Stretch album artwork",stretch_cover,true,&p,cx,
            |app,cx| app.toggle_music_cover_stretch(cx));
        let shape_app = cx.weak_entity();
        let shape = crate::select_box::select_box("tunnel-shape",&p,if s.square { "Square" } else { "Round" },move |_| {
            [("Round",false),("Square",true)].into_iter().map(|(name,square)| {
                let app=shape_app.clone();
                crate::select_box::Choice::new(name,s.square==square,move |_,cx| {
                    let _=app.update(cx,|app,cx| {app.library.tunnel_settings.square=square;app.save_library();cx.notify();});
                })
            }).collect()
        });
        let fps_app = cx.weak_entity();
        let fps = crate::select_box::select_box("tunnel-fps",&p,if s.fps30 { "30 FPS" } else { "60 FPS" },move |_| {
            [("30 FPS",true),("60 FPS",false)].into_iter().map(|(name,fps30)| {
                let app=fps_app.clone();
                crate::select_box::Choice::new(name,s.fps30==fps30,move |_,cx| {
                    let _=app.update(cx,|app,cx| {app.library.tunnel_settings.fps30=fps30;app.save_library();cx.notify();});
                })
            }).collect()
        });
        let reset = button("tunnel-reset", "Reset")
            .aria_label("Reset Music Tunnel settings")
            .on_click(cx.listener(|app, _, _, cx| {
                app.tunnel_save = None;
                app.library.tunnel_settings = TunnelSettings::default();
                app.save_library();
                cx.notify();
            }));
        let row = |text: &'static str, control: AnyElement| {
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2()
                .min_h(px(32.))
                .child(text)
                .child(control)
        };
        let mut list = crate::settings_view::shell(&p).p_3().gap_2().child(row("Shape", shape));
        for (i, knob) in TunnelSlider::ALL.into_iter().enumerate() {
            // Keep separate drag/focus ids from the global HyperGlass and dock sliders.
            let id = 800 + i;
            let (lo, hi, big) = knob.range();
            let value = knob.get(s);
            let (app_read, app_write, app_done) =
                (cx.weak_entity(), cx.weak_entity(), cx.weak_entity());
            let spec = SliderSpec {
                id,
                max: hi - lo,
                big,
                get: Rc::new(move |cx| {
                    app_read.upgrade().map_or(value, |view| {
                        knob.get(view.read(cx).library.tunnel_settings)
                    })
                }),
                apply: Rc::new(move |val, cx| {
                    if let Some(view) = app_write.upgrade() {
                        view.update(cx, |app, cx| {
                            let field = knob.field(&mut app.library.tunnel_settings);
                            let new = val.min(hi - lo) + lo;
                            if *field != new {
                                *field = new;
                                app.settle_tunnel_settings(cx);
                            }
                        });
                    }
                }),
                release: Some(Rc::new(move |cx| {
                    if let Some(view) = app_done.upgrade() {
                        view.update(cx, |app, _| {
                            if app.tunnel_save.take().is_some() {
                                app.save_library();
                            }
                        });
                    }
                })),
            };
            let control = h_flex()
                .gap_2()
                .items_center()
                .child(slider_for(
                    spec,
                    &p,
                    value,
                    self.tunnel_focus[i].clone(),
                    slider_dragged(cx, id),
                ))
                .child(
                    div()
                        .w(px(64.))
                        .text_right()
                        .text_color(p.text_secondary)
                        .child(knob.text(value)),
                );
            list = list.child(row(knob.label(), control.into_any_element()));
        }
        v_flex()
            .gap_2()
            .child(crate::settings_view::section(&p,"Album artwork"))
            .when(self.library_loaded, |d| d.child(crate::settings_view::card(&p,gpui_kit::assets::IconName::Image,
                "Stretch album artwork",Some("Fills square foreground art without cropping. Turn off to preserve original proportions in both music themes."),cover_fit)))
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Music Tunnel"),
                    )
                    .when(self.library_loaded, |d| d.child(reset)),
            )
            .when(self.library_loaded, |d| {
                d.child(list.child(row("Frame limit", fps.into_any_element())))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drift_matches_reference_timing() {
        assert_eq!(
            [
                pan(0.),
                pan(15.),
                pan(30.),
                pan(60.),
                pan(75.),
                pan(90.),
                pan(120.)
            ],
            [-100., 0., 100., 100., 0., -100., -100.]
        );
    }

    #[test]
    fn render_target_stays_bounded() {
        let (w, h) = dimensions((3840., 2160.), 100);
        assert_eq!(w, 640);
        assert_eq!(h, 368);
    }

    #[test]
    fn tunables_are_backward_compatible_and_bound_the_raster() {
        let defaults: TunnelSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(defaults, TunnelSettings::default());
        assert!(defaults.fps30);
        let edited = TunnelSettings {
            square: false,
            blur: 0,
            speed: 60,
            scaling: 50,
            ..defaults
        };
        let roundtrip: TunnelSettings =
            serde_json::from_str(&serde_json::to_string(&edited).unwrap()).unwrap();
        assert_eq!(edited, roundtrip);
        assert_eq!(edited.geometry((3840., 2160.)).dimensions, (320, 176));
        assert!(!edited.geometry((3840., 2160.)).square);
        assert_eq!(
            TunnelSlider::Scaling.get(TunnelSettings {
                scaling: 0,
                ..defaults
            }),
            0
        );
        assert_eq!(
            TunnelSlider::Backdrop.get(TunnelSettings {
                backdrop: u8::MAX,
                ..defaults
            }),
            200
        );
    }
}
