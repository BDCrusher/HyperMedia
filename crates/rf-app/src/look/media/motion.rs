use std::time::{Duration, Instant};

use gpui_kit::{ElementId, Window};
use super::Page;

const NAV_DURATION: Duration = Duration::from_millis(200);
const SIDEBAR_DURATION: Duration = Duration::from_millis(225);
const PLAYER_DURATION: Duration = Duration::from_millis(200);
const ADAPTIVE_DURATION: Duration = Duration::from_millis(167);
// RustyFiles uses 200 ms for workspace tab motion and 167 ms for menus.
const CONTENT_DURATION: Duration = Duration::from_millis(200);
const PHOTO_DURATION: Duration = Duration::from_millis(140);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Pane {
    #[default]
    Minimal,
    Rail,
    Wide,
}

impl Pane {
    fn width(self) -> f32 {
        match self {
            Self::Minimal => 0.,
            Self::Rail => 48.,
            Self::Wide => 320.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ContentKey {
    pub page: Page,
    pub tab: u8,
    pub detail: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Layout {
    pub pane: Pane,
    pub overlay: bool,
    pub full: bool,
    pub mini: bool,
    pub compact: bool,
    pub content: ContentKey,
    pub ready_photo: bool,
    pub media_revision: u64,
    pub queue_panel: bool,
}

#[derive(Clone, Copy, Default)]
struct Tween {
    from: f32,
    start: Option<Instant>,
}

impl Tween {
    fn begin(&mut self, from: f32, now: Instant) {
        *self = Self { from, start: (from != 0.).then_some(now) };
    }

    fn sample(&mut self, now: Instant, duration: Duration, linear: bool) -> f32 {
        let Some(start) = self.start else { return 0. };
        let fraction = now.duration_since(start).as_secs_f32() / duration.as_secs_f32();
        if fraction >= 1. {
            self.start = None;
            return 0.;
        }
        let remaining = 1. - fraction;
        self.from * if linear { remaining } else { remaining.powi(3) }
    }

    fn sample_slide(&mut self, now: Instant, duration: Duration) -> f32 {
        let Some(start) = self.start else { return 0. };
        let t = (now.duration_since(start).as_secs_f32() / duration.as_secs_f32()).min(1.);
        if t >= 1. {
            self.start = None;
            return 0.;
        }
        // Smoothstep gives both edges of the slide a soft arrival.
        self.from * (1. - t * t * (3. - 2. * t))
    }
}

#[derive(Default)]
pub(super) struct Motion {
    layout: Option<Layout>,
    title: Tween,
    nav_label: Tween,
    dock_width: Tween,
    overlay: Tween,
    player_x: Tween,
    player_y: Tween,
    secondary: Tween,
    route: Tween,
    horizontal: Tween,
    indicator: Tween,
    photo: Tween,
    queue: Tween,
    artwork: Tween,
    press: Option<Press>,
}

/// Only one pointer press is active, so large scrolling libraries don't need per-tile state.
struct Press {
    id: ElementId,
    released: Option<Instant>,
}

const RELEASE: Duration = Duration::from_millis(145);

#[derive(Clone,Copy,PartialEq)]
pub(super) struct Frame {
    pub title_x: f32,
    pub nav_label_opacity: f32,
    pub dock_width: f32,
    pub dock_label_opacity: f32,
    pub overlay_x: f32,
    pub overlay_leaving: bool,
    pub player_x: f32,
    pub player_y: f32,
    pub secondary_x: f32,
    pub content_x: f32,
    pub content_y: f32,
    pub content_alpha: f32,
    pub indicator_progress: f32,
    pub photo_progress: f32,
    pub queue_progress: f32,
    pub artwork_progress: f32,
}

pub(super) fn allowed() -> bool {
    crate::settings::animations() && rf_win::sysparams::client_area_animation()
}

impl Motion {
    pub(super) fn press_down(&mut self, id: ElementId) {
        if allowed() {
            self.press = Some(Press { id, released: None });
        }
    }

    pub(super) fn press_up(&mut self) -> bool {
        if let Some(press) = &mut self.press && press.released.is_none() {
            press.released = Some(Instant::now());
            return true;
        }
        false
    }

    pub(super) fn press_amount(&self, id: &ElementId) -> f32 {
        let Some(press) = self.press.as_ref().filter(|p| p.id == *id) else { return 0.; };
        press.released.map_or(1., |time| {
            let t = (time.elapsed().as_secs_f32() / RELEASE.as_secs_f32()).clamp(0., 1.);
            (1. - t).powi(2)
        })
    }

    pub fn frame(&mut self, next: Layout, window: &mut Window) -> Frame {
        let now = Instant::now();
        let enabled = allowed();
        let previous = self.layout.replace(next);
        if !enabled {
            *self = Self { layout: Some(next), ..Default::default() };
        }
        if let Some(previous) = previous.filter(|state| *state != next) {
            log::debug!("layout {previous:?} -> {next:?}, motion={enabled}");
            if enabled {
                self.transition(previous, next, now);
            }
        }
        let overlay_offset = self.overlay.sample_slide(now, SIDEBAR_DURATION);
        let dock_width = next.pane.width() + self.dock_width.sample_slide(now, SIDEBAR_DURATION);
        let entrance = self.route.sample(now, CONTENT_DURATION, false);
        let horizontal = self.horizontal.sample(now, CONTENT_DURATION, false);
        let frame = Frame {
            title_x: self.title.sample(now, NAV_DURATION, false),
            nav_label_opacity: 1. - self.nav_label.sample(now, NAV_DURATION, true),
            dock_width,
            dock_label_opacity: ((dock_width - 66.) / 108.).clamp(0., 1.),
            overlay_x: if next.overlay { overlay_offset } else { overlay_offset - 320. },
            overlay_leaving: !next.overlay && self.overlay.start.is_some() && !next.full,
            player_x: self.player_x.sample(now, NAV_DURATION, false),
            player_y: self.player_y.sample(now, PLAYER_DURATION, false),
            secondary_x: self.secondary.sample(now, ADAPTIVE_DURATION, false),
            content_x: horizontal,
            content_y: 10. * entrance,
            content_alpha: 1. - 0.38 * entrance,
            indicator_progress: 1. - self.indicator.sample(now, CONTENT_DURATION, false),
            photo_progress: 1. - self.photo.sample(now, PHOTO_DURATION, false),
            queue_progress: 1. - self.queue.sample(now, CONTENT_DURATION, false),
            artwork_progress: 1. - self.artwork.sample(now, PHOTO_DURATION, false),
        };
        let releasing = self.press.as_ref().and_then(|press| press.released).is_some();
        if releasing && self.press.as_ref().is_some_and(|press| self.press_amount(&press.id) == 0.) {
            self.press = None;
        }
        let rolling = [self.title, self.nav_label, self.dock_width, self.overlay, self.player_x, self.player_y, self.secondary,
            self.route, self.horizontal, self.indicator, self.photo, self.queue, self.artwork]
            .iter().any(|tween| tween.start.is_some());
        if releasing && self.press.is_some() { window.request_animation_frame(); }
        if rolling {
            window.request_animation_frame();
            log::trace!(
                "frame sidebar_width={:.1} sidebar_overlay_x={:.1} route=({:.1},{:.1},{:.2}) tab={:.2} picture={:.2} queue={:.2} artwork={:.2} player=({:.1},{:.1})",
                frame.dock_width, frame.overlay_x, frame.content_x, frame.content_y, frame.content_alpha,
                frame.indicator_progress, frame.photo_progress, frame.queue_progress, frame.artwork_progress, frame.player_x, frame.player_y,
            );
        }
        frame
    }

    fn transition(&mut self, previous: Layout, next: Layout, now: Instant) {
        if !next.full && (previous.content != next.content || previous.full) {
            self.route.begin(1., now);
            let tab_change = previous.content.page == next.content.page && previous.content.tab != next.content.tab;
            let direction = if previous.full {
                0.
            } else if previous.content.page != next.content.page {
                if previous.content.page < next.content.page { 1. } else { -1. }
            } else if tab_change {
                if previous.content.tab < next.content.tab { 1. } else { -1. }
            } else if previous.content.detail != next.content.detail {
                if next.content.detail { 1. } else { -1. }
            } else { 0. };
            self.horizontal.begin(direction * 14., now);
            if tab_change || previous.content.page != next.content.page { self.indicator.begin(1., now); }
        }
        if next.ready_photo && !previous.ready_photo {
            self.photo.begin(1., now);
        }
        if next.queue_panel && (!previous.queue_panel || next.full != previous.full) {
            self.queue.begin(1., now);
        }
        if next.media_revision != previous.media_revision && next.full {
            self.artwork.begin(1., now);
            self.player_y.begin(12., now);
        } else if next.full && !previous.full {
            self.artwork.begin(1., now);
        }
        // MainPage's Compact/Expanded and Compact/Minimal reposition storyboards.
        if previous.pane != next.pane {
            let offset = match (previous.pane, next.pane) {
                (Pane::Rail, Pane::Minimal) => -28.,
                (Pane::Minimal, Pane::Rail) => 28.,
                _ => 0.,
            };
            self.title.begin(offset, now);
            if matches!((previous.pane, next.pane), (Pane::Rail, Pane::Wide) | (Pane::Wide, Pane::Rail))
                && !next.full && !previous.full
            {
                // Reversals start at the actual visible width, not at a snapped endpoint.
                let visible = previous.pane.width() + self.dock_width.sample_slide(now, SIDEBAR_DURATION);
                self.dock_width.begin(visible - next.pane.width(), now);
                self.player_x = Tween::default();
            } else {
                self.dock_width = Tween::default();
                if next.mini { self.player_x.begin(previous.pane.width() - next.pane.width(), now); }
            }
        }
        if next.overlay != previous.overlay {
            let unfinished = self.overlay.sample_slide(now, SIDEBAR_DURATION);
            let offset = if next.overlay { unfinished - 320. } else { unfinished + 320. };
            self.overlay.begin(offset, now);
        }
        if next.overlay && !previous.overlay {
            self.nav_label.begin(1., now);
        }
        // PaneThemeTransition enters from the bottom. Only the GPUI controls travel;
        // the video surface keeps its final bounds throughout.
        if (next.mini && !previous.mini) || (next.full && previous.mini) {
            self.player_y.begin(if next.mini { 44. } else { 32. }, now);
        }
        if next.compact && !previous.compact && next.full == previous.full {
            self.secondary.begin(-100., now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slide_is_continuous_and_settles() {
        let start = Instant::now();
        let mut slide = Tween::default();
        slide.begin(272., start);
        assert_eq!(slide.sample_slide(start, SIDEBAR_DURATION), 272.);
        let halfway = start + SIDEBAR_DURATION / 2;
        let before = slide.sample_slide(halfway, SIDEBAR_DURATION);
        assert!((before - 136.).abs() < 0.01);
        // Restore the other endpoint while the first animation is still running.
        let visible = 48. + before;
        slide.begin(visible - 320., halfway);
        assert!((320. + slide.sample_slide(halfway, SIDEBAR_DURATION) - visible).abs() < 0.01);
        assert_eq!(slide.sample_slide(halfway + SIDEBAR_DURATION, SIDEBAR_DURATION), 0.);
        assert!(slide.start.is_none());
    }
}

