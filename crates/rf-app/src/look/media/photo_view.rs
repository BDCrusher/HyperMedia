//! Native DirectLook image presentation.
#[path = "photo_tools.rs"]
mod tools;
#[path = "photo_float_export.rs"]
mod float_export;
#[path = "photo_toolbar.rs"]
mod toolbar;
#[path = "photo_gallery.rs"]
mod gallery;
use gallery::{GalleryPositions, GalleryScrollPosition, GallerySelection, PhotoGallery, ViewerPreferences};
pub(super) use gallery::{GalleryLayout, GallerySize, PhotoSort};
type GallerySignal = Arc<std::sync::Mutex<futures::channel::mpsc::Sender<()>>>;
#[path = "photo_interpolation.rs"]
mod interpolation;
#[path = "photo_projector.rs"]
mod projector;
pub(super) use interpolation::PhotoSampling;
#[path = "photo_bindings.rs"]
mod bindings;
use bindings::{Click as PhotoClick, Wheel as PhotoWheel};
pub(super) use tools::{PhotoAction, PhotoChannels, PhotoFormat, PhotoScale, motion_photo_candidate};
use tools::{PhotoTool, PhotoTools};
use std::sync::Arc;
use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui_kit::assets::IconName as L;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarHandle, ScrollbarMode};
use gpui_kit::component::{Disableable, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{MediaApp, Photo};
use super::view::press_button;
use crate::theme::Palette;

// For a removed file, the insertion slot itself is the next photo. Ignore
// out-of-bounds moves individually: Right then Left at the end still goes left.
fn stepped_index(mut position: Result<usize, usize>, count: usize, steps: &[bool]) -> Option<usize> {
    let mut moved = None;
    for &forward in steps {
        let target = match (position, forward) {
            (Ok(i), true) => i.checked_add(1),
            (Err(i), true) => Some(i),
            (Ok(i) | Err(i), false) => i.checked_sub(1),
        };
        if let Some(target) = target.filter(|&i| i < count) {
            position = Ok(target);
            moved = Some(target);
        }
    }
    moved
}

#[cfg(test)]
#[test]
fn buffered_steps_respect_order_and_gallery_edges() {
    assert_eq!(stepped_index(Ok(0), 5, &[true, true]), Some(2));
    assert_eq!(stepped_index(Ok(4), 5, &[true, false]), Some(3));
    assert_eq!(stepped_index(Ok(0), 5, &[false, true]), Some(1));
    assert_eq!(stepped_index(Err(2), 5, &[true, false]), Some(1));
    assert_eq!(stepped_index(Err(5), 5, &[true, false]), Some(4));
    assert_eq!(stepped_index(Ok(0), 1, &[true, false]), None);
    assert_eq!(stepped_index(Err(0), 0, &[true, false]), None);
    assert_eq!(stepped_index(Ok(2), 5, &[]), None);
}

#[derive(Default)]
pub(super) struct PhotoView {
    pub(super) focused: bool,
    projector: Option<projector::Projection>,
    siblings_dir: Option<PathBuf>,
    siblings_generation: u64,
    siblings: Vec<PathBuf>,
    siblings_loading: bool,
    queued_steps: Vec<bool>,
    siblings_watch: Option<Task<()>>,
    siblings_signal: Option<GallerySignal>,
    sibling_positions: GalleryPositions,
    missing_sibling_position: Option<usize>,
    requested_sort: (PhotoSort, bool),
    current_sort: (PhotoSort, bool),
    pub(super) folders_tab: bool,
    pub(super) browsed_dir: Option<PathBuf>,
    pub(super) browsed_files: Vec<PathBuf>,
    pub(super) browsed_scan: Option<Task<()>>,
    owns_fullscreen: bool,
    fullscreen_drag: Option<Task<()>>,
    pub(super) metadata: Option<(u32, u32, Option<u64>)>,
    pub(super) modified: Option<std::time::SystemTime>,
    modified_label: Option<String>,
    pub(super) color: Option<super::photo_metadata::PhotoColor>,
    pub(super) jxl_plane: Option<(usize, String, Arc<RenderImage>)>,
    jxl_plane_task: Option<Task<()>>,
    jxl_plane_pending: Option<usize>,
    jxl_plane_sidecar: bool,
    pub(super) exif: Vec<(String,String)>,
    show_exif: bool,
    pub(super) frames: usize,
    pub(super) frame_index: usize,
    pub(super) frames_paused: bool,
    pub(super) frame_pages: bool,
    pub(super) original_page_sizes: Vec<(u32, u32)>,
    pub(super) motion_candidate: bool,
    pub(super) animation_stream: Option<super::photo_animation::Playback>,
    pub(super) frame_previews: Vec<(Option<Arc<RenderImage>>, u32)>,
    tools: PhotoTools,
    zoom_motion: Option<ZoomMotion>,
    zoom_base_percent: f32,
    orient: Orientation,
    exact: bool,
    scale: f32,
    pan: Point<Pixels>,
    drag: Option<(Point<Pixels>, Point<Pixels>)>,
    strip: Option<bool>,
    gallery: PhotoGallery,
    viewer_preferences: ViewerPreferences,
    gallery_selection: GallerySelection,
    gallery_focus: Option<FocusHandle>,
    cache: Option<(Arc<RenderImage>, Orientation, PhotoChannels, bool, Arc<RenderImage>)>,
    sampling: interpolation::Sampling,
    bindings: bindings::Bindings,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Orientation {
    quarter: u8,
    horizontal: bool,
    vertical: bool,
}

impl Orientation {
    fn dimensions(self, w: usize, h: usize) -> (usize, usize) {
        if self.quarter % 2 == 1 {
            (h, w)
        } else {
            (w, h)
        }
    }

    /// Map display coordinates to a source pixel; the mirrors use display axes.
    fn source(self, x: usize, y: usize, w: usize, h: usize) -> (usize, usize) {
        let (out_w, out_h) = self.dimensions(w, h);
        let x = if self.horizontal { out_w - 1 - x } else { x };
        let y = if self.vertical { out_h - 1 - y } else { y };
        match self.quarter % 4 {
            1 => (y, h - 1 - x),
            2 => (w - 1 - x, h - 1 - y),
            3 => (w - 1 - y, x),
            _ => (x, y),
        }
    }
}

/// Maps the toolkit's pixel scrollbar onto the virtualized thumbnail indices.
/// Only thumbnail slots in the current slice are created or decoded.
#[derive(Clone)]
struct FilmstripScroll {
    position: Rc<GalleryScrollPosition>,
    initial: usize,
    limit: usize,
    width: f32,
    pitch: f32,
    vertical: bool,
}

const GALLERY_SCROLLBAR_HEIGHT: f32 = 8.;

impl ScrollbarHandle for FilmstripScroll {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        Bounds::new(Point::default(), if self.vertical {size(px(GALLERY_SCROLLBAR_HEIGHT),px(self.width))} else {size(px(self.width), px(GALLERY_SCROLLBAR_HEIGHT))})
    }

    fn offset(&self) -> Point<Pixels> {
        let offset = px(-(self.position.index(self.initial, self.limit) as f32) * self.pitch);
        if self.vertical {point(px(0.), offset)} else {point(offset, px(0.))}
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        let first = (-f32::from(if self.vertical {offset.y} else {offset.x}) / self.pitch).round().clamp(0., self.limit as f32) as usize;
        self.position.seek(first);
    }

    fn content_size(&self) -> Size<Pixels> {
        let length = px(self.width + self.limit as f32 * self.pitch);
        if self.vertical {size(px(GALLERY_SCROLLBAR_HEIGHT),length)} else {size(length,px(GALLERY_SCROLLBAR_HEIGHT))}
    }
}

pub(super) const REMEMBERED_PICTURE_FOLDERS: usize = 32;

impl PhotoView {
    pub(super) fn with_preferences() -> Self {
        let mut view = Self::default();
        if let Some(path) = Self::preferences_path() {
            view.viewer_preferences = ViewerPreferences::load(&path);
            view.gallery.tile_size = view.viewer_preferences.gallery_size;
        }
        view
    }

    fn preferences_path() -> Option<PathBuf> {
        crate::settings::app_dir().map(|dir| dir.join("directlook-photo-viewer.json"))
    }

    pub(super) fn clear_siblings(&mut self) {
        self.siblings_generation = self.siblings_generation.wrapping_add(1);
        self.siblings_dir = None;
        self.siblings.clear();
        self.siblings_loading = false;
        self.queued_steps.clear();
        self.gallery.follow_selection();
        self.gallery_selection.reset();
        self.siblings_watch = None;
        self.siblings_signal = None;
        self.sibling_positions.clear();
        self.missing_sibling_position = None;
    }

    pub(super) fn clear_browsed(&mut self) {
        self.browsed_dir = None;
        self.browsed_files.clear();
        self.browsed_scan = None;
    }
    /// Count unique retained photo pixels; categories are disjoint among these
    /// Arc references, not OS resident memory or GPU texture allocations.
    pub(super) fn report_memory_metrics(&self,current:Option<&Arc<RenderImage>>) {
        use rf_core::diagnostics as diag;
        if !diag::enabled(){return}
        let mut seen=std::collections::HashSet::new();
        let mut bytes=|image:&Arc<RenderImage>|->u64 {
            if seen.insert(Arc::as_ptr(image)){image.as_bytes(0).map_or(0,|b|b.len() as u64)}else{0}
        };
        let main=current.map_or(0,&mut bytes);
        let buffered=self.frame_previews.iter().filter_map(|(image,_)|image.as_ref()).map(&mut bytes).fold(0u64,u64::saturating_add);
        let transform=self.cache.as_ref().map_or(0,|(src,_,_,_,out)|bytes(src).saturating_add(bytes(out)));
        let sampling=self.sampling.cache.as_ref().and_then(|(_,image)|image.as_ref()).map_or(0,&mut bytes);
        let plane=self.jxl_plane.as_ref().map_or(0,|(_,_,image)|bytes(image));
        diag::gauge("memory.photo_primary_pixels_bytes",main);
        diag::gauge("memory.photo_buffered_other_pixels_bytes",buffered);
        diag::gauge("memory.photo_transformed_other_pixels_bytes",transform);
        diag::gauge("memory.photo_sampling_other_pixels_bytes",sampling);
        diag::gauge("memory.photo_plane_other_pixels_bytes",plane);
        diag::gauge("memory.photo_retained_unique_pixels_bytes",main.saturating_add(buffered).saturating_add(transform).saturating_add(sampling).saturating_add(plane));
    }

    pub(super) fn strip_visible(&self) -> bool {
        self.strip.unwrap_or(true)
    }

    pub(super) fn clear_jxl_plane(&mut self,cx:&mut Context<MediaApp>) {
        self.jxl_plane_task=None;
        self.jxl_plane_pending=None;
        self.jxl_plane_sidecar=false;
        if let Some((_,_,plane))=self.jxl_plane.take() {
            self.reset_presentation(cx);
            cx.drop_image(plane,None);
        }
    }

    pub(super) fn set_modified(&mut self, modified: Option<std::time::SystemTime>) {
        self.modified = modified;
        self.modified_label = modified.map(|time| {
            let local: chrono::DateTime<chrono::Local> = time.into();
            format!("{} (m)", local.format("%Y/%m/%d %H:%M:%S"))
        });
    }

    pub(super) fn reset_picture(&mut self, cx: &mut Context<MediaApp>) {
        self.queued_steps.clear();
        self.clear_jxl_plane(cx);
        self.gallery_selection.reset();
        self.gallery.follow_selection();
        self.metadata = None;
        self.color = None;
        self.set_modified(None);
        self.frames = 0;
        self.frame_index = 0;
        self.frames_paused = false;
        self.frame_pages = false;
        self.original_page_sizes.clear();
        self.motion_candidate=false;
        self.frame_previews = Vec::new();
        self.animation_stream = None;
        self.tools.stop_motion();
        self.tools.reset_selection();
        let locked = self.tools.locked_zoom;
        let factor = self.scale;
        let exact = self.exact;
        self.reset_transform(cx);
        if locked { self.scale = factor; self.exact = exact; }
        else { self.tools.scale = PhotoScale::Auto; }
    }

    pub(super) fn reset_presentation(&mut self,cx:&mut Context<MediaApp>){
        self.sampling.clear(cx);
        if let Some((_,_,_,_,old))=self.cache.take(){cx.drop_image(old,None);}
    }

    fn reset_transform(&mut self, cx: &mut Context<MediaApp>) {
        self.orient = Orientation::default();
        self.zoom_base_percent = 0.;
        self.exif.clear();
        self.show_exif = false;
        self.exact = false;
        self.zoom_motion = None;
        self.scale = 1.;
        self.pan = Point::default();
        self.drag = None;
        self.sampling.clear(cx);
        self.bindings.reset_pointer();
        if let Some((_, _, _, _, old)) = self.cache.take() {
            cx.drop_image(old, None);
        }
    }

    fn presentation(
        &mut self,
        source: &Arc<RenderImage>,
        cx: &mut Context<MediaApp>,
    ) -> Arc<RenderImage> {
        let (channels, invert) = (self.tools.channels, self.tools.invert);
        if self.orient == Orientation::default() && channels == PhotoChannels::All && !invert {
            // Returning to the original view must not retain the previous transformed full raster.
            // The original pixels remain available; recreating a transform is only needed on demand.
            if self.cache.is_some() { self.reset_presentation(cx); }
            return source.clone();
        }
        if let Some((original, orient, old_channels, old_invert, cached)) = &self.cache {
            if Arc::ptr_eq(original, source) && *orient == self.orient && *old_channels == channels && *old_invert == invert {
                return cached.clone();
            }
        }
        let size = source.size(0);
        let (w, h) = (size.width.0 as usize, size.height.0 as usize);
        let Some(bytes) = source
            .as_bytes(0)
            .filter(|b| w > 0 && h > 0 && b.len() == w * h * 4)
        else {
            return source.clone();
        };
        let (out_w, out_h) = self.orient.dimensions(w, h);
        let mut output = vec![0; bytes.len()];
        for y in 0..out_h {
            for x in 0..out_w {
                let (sx, sy) = self.orient.source(x, y, w, h);
                let a = (sx + sy * w) * 4;
                let b = (x + y * out_w) * 4;
                let [blue,green,red,alpha] = bytes[a..a + 4].try_into().unwrap();
                output[b..b + 4].copy_from_slice(&channels.display([blue,green,red,alpha], invert));
            }
        }
        let image = crate::image_cache::into_render_image(rf_win::thumbs::Bgra {
            width: out_w as u32,
            height: out_h as u32,
            data: output,
        })
        .unwrap_or_else(|| source.clone());
        if let Some((_, _, _, _, old)) = self
            .cache
            .replace((source.clone(), self.orient, channels, invert, image.clone()))
        {
            if !Arc::ptr_eq(&old, source) {
                cx.drop_image(old, None);
            }
        }
        image
    }
}

#[path = "photo_zoom.rs"]
mod zoom;
use zoom::anchored_pan;

#[derive(Clone, Copy)]
struct ZoomMotion {
    frame: std::time::Instant,
    target: f32,
    pivot: Point<Pixels>,
}

impl PhotoView {
    fn zoom_factor(&self) -> f32 {
        if self.scale > 0. && self.scale.is_finite() { self.scale } else { 1. }
    }

    /// True only when the caller needs to request the first paint of a burst.
    /// Repeated input retargets the already-running display-clock animation.
    fn zoom_by(&mut self, multiplier: f32, pivot: Point<Pixels>) -> bool {
        let current = self.zoom_factor();
        let previous = self.zoom_motion.map_or(current, |m| m.target);
        let Some(target) = zoom::zoom_target(previous, multiplier) else { return false; };
        self.drag = None;
        if let Some(motion) = &mut self.zoom_motion {
            motion.target = target;
            motion.pivot = pivot;
            false
        } else {
            self.scale = current;
            self.zoom_motion = Some(ZoomMotion { frame: std::time::Instant::now(), target, pivot });
            true
        }
    }

    fn advance_zoom(&mut self, now: std::time::Instant) -> bool {
        let Some(motion) = &mut self.zoom_motion else { return false; };
        let old = self.scale;
        let dt = now.saturating_duration_since(motion.frame).as_secs_f32();
        let (scale, active) = zoom::sample_zoom(old, motion.target, dt);
        motion.frame = now;
        if old != scale {
            self.scale = scale;
            self.pan = point(
                px(anchored_pan(self.pan.x.into(), motion.pivot.x.into(), old, scale)),
                px(anchored_pan(self.pan.y.into(), motion.pivot.y.into(), old, scale)),
            );
        }
        if !active { self.zoom_motion = None; }
        active
    }
}

#[derive(Clone, Copy)]
struct PhotoLayout {
    viewport: Bounds<Pixels>,
    image: Bounds<Pixels>,
}

fn photo_toolbar_symbol(glyph: L) -> AnyElement {
    if super::reference_style() {
        super::photo_glyphs::symbol(glyph).into_any_element()
    } else {
        super::icons::symbol(glyph,px(16.))
    }
}

fn photo_button(
    id: &'static str,
    glyph: L,
    label: &'static str,
    app: &MediaApp,
    p: Palette,
    cx: &Context<MediaApp>,
) -> Button {
    let close = id == "close-photo";
    let reference = super::reference_style();
    let pinned = reference && id == "photo-focus";
    let tint = if close { p.danger } else { p.text };
    let mut button=press_button(id, app, cx)
        .small()
        .w(px(toolbar::BUTTON_WIDTH))
        .h(px(toolbar::BUTTON_HEIGHT))
        .p_0()
        .flex_shrink_0()
        .custom(
            ButtonCustomVariant::new(cx)
                .color(if pinned { p.accent.opacity(0.14) } else { transparent_black() })
                .foreground(p.text)
                .hover(if reference || close { tint.opacity(if close { 0.28 } else { 0.14 }) } else { p.hover })
                .active(if reference || close { tint.opacity(if close { 0.40 } else { 0.23 }) } else { p.pressed }),
        )
        .rounded(if p.liquid { px(toolbar::BUTTON_HEIGHT / 2.) } else { crate::theme::RADIUS_SM })
        .child(photo_toolbar_symbol(glyph))
        .accessibility_label(label);
    // MediaApp is a bare window, not a component Root: a Button's managed
    // tooltip needs that Root. Use the native window tooltip on its base.
    if !crate::fluent_menu::is_open(cx) && !crate::flyout::is_open(cx) {
        let interactivity=button.interactivity();
        interactivity.tooltip(move |window,cx|
            gpui_kit::component::tooltip::Tooltip::new(label).build(window,cx));
        interactivity.tooltip_show_delay(std::time::Duration::from_millis(350));
    }
    button
}

fn readable_size(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.)
    } else {
        format!("{bytes} B")
    }
}

impl MediaApp {
    pub(super) fn photo_preferences(&self) -> ViewerPreferences {
        self.photo_view.viewer_preferences
    }

    fn update_photo_preferences(&mut self, change: impl FnOnce(&mut ViewerPreferences), cx: &mut Context<Self>) {
        let view = &mut self.photo_view;
        let mut next = view.viewer_preferences;
        change(&mut next);
        let saved = PhotoView::preferences_path()
            .ok_or_else(|| anyhow::anyhow!("Settings directory is unavailable"))
            .and_then(|path| next.save(&path));
        if let Err(error) = saved {
            self.message = Some(format!("Could not save image viewer settings: {error}").into());
        } else {
            view.viewer_preferences = next;
            view.gallery.tile_size = next.gallery_size;
        }
        cx.notify();
    }

    // Keep the canvas usable in narrow windows and request only visible thumbnails.
    pub(super) fn photo_gallery_geometry(&self, width: f32, height: f32) -> (GalleryLayout, usize, f32, f32) {
        let p = self.photo_preferences();
        let layout = if width < 340. || height < 300. { GalleryLayout::Bottom } else { p.gallery_layout };
        if !layout.vertical() { return (layout, 1, width.max(1.), 0.); }
        let pitch = p.gallery_size.pitch();
        let columns = ((width * 0.36 - 16.) / pitch).floor().clamp(1., 3.) as usize;
        let row_pitch = p.gallery_size.preview_height() + if p.filenames { 34. } else { 12. };
        // Set aside the toolbar and leave spare room for selection controls.
        // A cap on visible rows also avoids increasing thumbnail demand on huge monitors.
        let rows = ((height - toolbar::TOP_HEIGHT - 52.) / row_pitch).floor().clamp(1., (64 / columns) as f32);
        (layout, columns, (rows * columns as f32 + 0.25) * pitch, rows * row_pitch)
    }

    pub(super) fn photo_sort(&self) -> (PhotoSort, bool) {
        self.photo_view.requested_sort
    }

    pub(super) fn set_photo_sort(&mut self, sort: PhotoSort, descending: bool, cx: &mut Context<Self>) {
        let photo = &mut self.photo_view;
        if photo.requested_sort != (sort, descending) {
            photo.requested_sort = (sort, descending);
            if let Some(signal) = photo.siblings_signal.as_ref()
                && let Ok(mut sender) = signal.lock()
            {
                let _ = sender.try_send(());
            }
            cx.notify();
        }
    }

    pub(super) fn load_photo_siblings(&mut self, path: &Path, cx: &mut Context<Self>) {
        use futures::{StreamExt as _, channel::mpsc};
        use std::{sync::Mutex, time::Duration};

        let Some(dir) = path
            .parent()
            .filter(|dir| dir.is_absolute() && !crate::look::stream::is_network(path))
        else {
            self.photo_view.clear_siblings();
            return;
        };
        if gallery::folder_matches(self.photo_view.siblings_dir.as_deref(), dir) {
            return;
        }
        self.photo_view.clear_siblings();
        self.photo_view.siblings_dir = Some(dir.to_path_buf());
        self.photo_view.siblings_loading = true;
        let generation = self.photo_view.siblings_generation;
        let dir = dir.to_path_buf();
        let watched = dir.clone();
        // A bounded, coalescing signal instead of a backlog of rescans during copies.
        let (sender, mut dirty) = mpsc::channel::<()>(1);
        let sender = Arc::new(Mutex::new(sender));
        self.photo_view.siblings_signal = Some(sender.clone());
        let setup = cx.background_spawn(async move {
            // Watch before scanning to close the race with files changed during setup.
            rf_win::watch::watch_dir_changes(&watched, Duration::from_millis(150), move |change| {
                if (change.rescan || change.names.iter().any(|name| {
                    super::file_kind(Path::new(name)) == super::FileKind::Image
                })) && let Ok(mut sender) = sender.lock() {
                    let _ = sender.try_send(());
                }
            }).ok()
        });
        self.photo_view.siblings_watch = Some(cx.spawn(async move |this, cx| {
            // Keeping the watcher in this scoped task also releases it on close/folder change.
            let _watch = setup.await;
            let mut changed = false;
            loop {
                let Ok(order) = this.update(cx, |this, _| this.photo_view.requested_sort) else {
                    break;
                };
                let scan_dir = dir.clone();
                let (files, positions) = cx.background_executor().spawn(async move {
                    let mut files = super::catalog::image_children(&scan_dir);
                    gallery::sort_files(&mut files, order.0, order.1);
                    let positions = GalleryPositions::new(&files);
                    (files, positions)
                }).await;
                let result = this.update(cx, |this, cx| {
                    let photo = &mut this.photo_view;
                    if !gallery::scan_is_current(
                        photo.siblings_dir.as_deref(), photo.siblings_generation, &dir, generation,
                    ) {
                        return None;
                    }
                    if order != photo.requested_sort {
                        // The user changed sort while this result was in flight.
                        return Some(false);
                    }
                    photo.current_sort = order;
                    if photo.siblings != files {
                        photo.gallery.reanchor(&photo.siblings, files.len(), |anchor, previous| {
                            positions.get(&files, anchor)
                                .unwrap_or_else(|| if order.0 == PhotoSort::Name {
                                    gallery::name_position(&files, anchor, order.1).unwrap_or_else(|index| index)
                                } else { previous })
                        });
                        if let Some((active, _)) = &this.photo {
                            photo.missing_sibling_position = if positions.get(&files, active).is_some() { None } else {
                                photo.sibling_positions.get(&photo.siblings, active).or(photo.missing_sibling_position)
                            };
                        }
                        photo.gallery_selection.retain(|file| positions.exact(&files, file).is_some());
                        photo.siblings = files;
                        photo.sibling_positions = positions;
                        cx.notify();
                    }
                    if photo.siblings_loading {
                        photo.siblings_loading = false;
                        let queued = std::mem::take(&mut photo.queued_steps);
                        if let Some((active, _)) = &this.photo
                            && let Some(index) = stepped_index(this.photo_sibling_position(active), this.photo_view.siblings.len(), &queued)
                        {
                            let target = this.photo_view.siblings[index].clone();
                            if target != *active {
                                this.open_photo(target, cx);
                                return Some(true);
                            }
                        }
                    }
                    if changed {
                        this.reconcile_thumbnails(cx);
                    }
                    this.prefetch_jpeg_neighbors(cx);
                    Some(true)
                });
                match result {
                    Ok(Some(false)) => continue,
                    Ok(Some(true)) => {}
                    _ => break,
                }
                if dirty.next().await.is_none() {
                    break;
                }
                changed = true;
            }
        }));
    }

    pub(super) fn focus_photo_gallery(&mut self,window:&mut Window,cx:&mut Context<Self>) {
        if self.photo_view.siblings.len()<2 || (self.photo_view.focused && !self.photo_preferences().fullscreen_gallery) {return;}
        let focus=self.photo_view.gallery_focus.get_or_insert_with(||cx.focus_handle().tab_stop(true)).clone();
        if focus.is_focused(window) {
            window.focus(&self.focus,cx);
        } else {
            self.photo_view.strip=Some(true);
            self.photo_view.tools.frameless=false;
            focus.focus(window,cx);
        }
        cx.notify();
    }

    pub(super) fn photo_gallery_selection_count(&self) -> usize {
        self.photo_view.gallery_selection.count()
    }

    pub(super) fn copy_photo_gallery_files(&mut self, cut: bool, window: &mut Window, cx: &mut Context<Self>) {
        let files = self.photo_view.gallery_selection.paths(&self.photo_view.siblings);
        self.write_gallery_clipboard(files, cut, window, cx);
    }

    fn write_gallery_clipboard(
        &mut self, mut files: Vec<PathBuf>, cut: bool, window: &mut Window, cx: &mut Context<Self>,
    ) {
        files.retain(|file| file.is_absolute() && !crate::look::stream::is_network(file));
        if files.is_empty() { return; }
        let count = files.len();
        let owner = crate::look::window::hwnd_of(window);
        let job = cx.background_spawn(async move {
            let hwnd = windows::Win32::Foundation::HWND(owner as *mut _);
            use rf_win::fileops::Transfer;
            rf_win::clipboard::set_files(hwnd, &files, if cut { Transfer::Move } else { Transfer::Copy })
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.message = Some(match result {
                    Ok(()) if cut => format!("{count} image file(s) marked for moving.").into(),
                    Ok(()) => format!("{count} image file(s) copied.").into(),
                    Err(error) => format!("Could not copy the selected image files: {error}").into(),
                });
                cx.notify();
            });
        }).detach();
    }

    fn photo_gallery_key(
        &mut self, ev: &KeyDownEvent, active: usize, width: f32, columns: usize, window: &mut Window, cx: &mut Context<Self>,
    ) {
        let m = ev.keystroke.modifiers;
        if m.alt || m.platform { return; }
        let photo = &mut self.photo_view;
        let files = &photo.siblings;
        let count = files.len();
        if count == 0 { return; }
        let selection = &mut photo.gallery_selection;
        let cursor = selection.cursor()
            .and_then(|path| photo.sibling_positions.get(files, path))
            .unwrap_or(active.min(count - 1));
        let key = ev.keystroke.key.as_str();
        match (m.control, key) {
            (true, "c" | "x") if !m.shift => {
                let selection_explicit = selection.has_mark();
                let mut picked = selection.paths(files);
                if !selection_explicit { picked.push(files[cursor].clone()); }
                self.write_gallery_clipboard(picked, key == "x", window, cx);
            }
            (true, "a") if !m.shift => selection.all(files, cursor),
            (false, "escape") => if !selection.clear_mark() { return; },
            (false, "enter") if !m.shift => {
                let file = files[cursor].clone();
                self.open_photo(file, cx);
            }
            (_, "space") => {
                if m.shift { selection.select_range(files, active, cursor, m.control); }
                else { selection.toggle(files.get(active).map(PathBuf::as_path), &files[cursor]); }
            }
            (_, "left" | "right" | "up" | "down" | "home" | "end" | "pageup" | "pagedown") => {
                let page = photo.gallery.range(active, count, width).len().max(1);
                let next = match key {
                    "left" => cursor.saturating_sub(1),
                    "right" => cursor.saturating_add(1),
                    "up" => cursor.saturating_sub(columns),
                    "down" => cursor.saturating_add(columns),
                    "home" => 0,
                    "end" => count - 1,
                    "pageup" => cursor.saturating_sub(page),
                    _ => cursor.saturating_add(page),
                }.min(count - 1);
                if m.shift {
                    selection.select_range(files, active, next, m.control);
                } else {
                    // Keep any marked files while browsing with the keyboard.
                    selection.point(files.get(cursor).map(PathBuf::as_path), &files[next], m.control);
                }
                photo.gallery.reveal(next, active, count, width);
            }
            _ => return,
        }
        cx.notify();
        cx.stop_propagation();
    }

    pub(super) fn photo_neighbors(&self, path: &Path, width: f32) -> (usize, usize, Vec<PathBuf>) {
        let files = &self.photo_view.siblings;
        if !files.is_empty() {
            let i = self.photo_sibling_position(path)
                .unwrap_or_else(|insertion| insertion.min(files.len() - 1));
            let visible = self.photo_view.gallery.range(i, files.len(), width);
            return (i, files.len(), files[visible].to_vec());
        }
        (0, 1, vec![path.to_path_buf()])
    }

    fn photo_sibling_position(&self, path: &Path) -> Result<usize, usize> {
        let photo = &self.photo_view;
        if let Some(index) = photo.sibling_positions.get(&photo.siblings, path) {
            return Ok(index);
        }
        let (sort, descending) = photo.current_sort;
        if sort == PhotoSort::Name {
            gallery::name_position(&photo.siblings, path, descending)
        } else {
            // A deleted file has no current size/date. Keep its former position
            // so Previous/Next still advance naturally from the displayed image.
            Err(photo.missing_sibling_position.unwrap_or_default().min(photo.siblings.len()))
        }
    }

    pub(super) fn adjacent_photo(&self, path: &Path, forward: bool) -> Option<PathBuf> {
        let files = &self.photo_view.siblings;
        let index = stepped_index(self.photo_sibling_position(path), files.len(), &[forward])?;
        files.get(index).cloned()
    }

    pub(super) fn step_photo(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some((path, _)) = &self.photo else { return };
        if self.photo_view.siblings_loading {
            // Replay the opening burst once the folder is known, without decoding
            // intermediate photos. Keep the queue bounded for slow directories.
            if self.photo_view.queued_steps.len() < 64 {
                self.photo_view.queued_steps.push(forward);
                rf_core::diagnostics::count("image.initial_steps_buffered", 1);
            }
        } else if let Some(path) = self.adjacent_photo(path, forward) {
            self.open_photo(path, cx);
        }
    }
    pub(super) fn remember_photo_folder(&mut self, path: &Path) {
        let Some(dir) = path
            .parent()
            .filter(|dir| super::catalog::ordinarily_rememberable_image_dir(dir))
        else {
            return;
        };
        let folders = &mut self.library.opened_picture_folders;
        if gallery::folder_matches(folders.first().map(PathBuf::as_path), dir) {
            return;
        }
        folders.retain(|p| p != dir);
        folders.insert(0, dir.to_path_buf());
        folders.truncate(REMEMBERED_PICTURE_FOLDERS);
        if self.library_loaded {
            self.save_library();
        }
    }

    pub(super) fn browse_picture_folder(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let before = self.navigation_location();
        self.restore_picture_folder(dir, cx);
        self.record_location_change(before);
    }

    pub(super) fn restore_picture_folder(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.photo_view.browsed_dir = Some(dir.clone());
        self.photo_view.browsed_files.clear();
        self.reset_catalog_page();
        let expected = dir.clone();
        let job = cx.background_spawn(async move { super::catalog::image_children(&dir) });
        self.photo_view.browsed_scan = Some(cx.spawn(async move |this, cx| {
            let files = job.await;
            let _ = this.update(cx, |this, cx| {
                let view = &mut this.photo_view;
                if view.browsed_dir.as_ref() == Some(&expected) {
                    view.browsed_files = files;
                    view.browsed_scan = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    pub(super) fn show_picture_folders(&mut self, folders: bool, cx: &mut Context<Self>) { let before = self.navigation_location();
        self.photo_view.folders_tab = folders;
        self.photo_view.clear_browsed();
        self.record_location_change(before);
        self.reset_catalog_page();
        cx.notify();
    }

    pub(super) fn toggle_photo_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.photo_view.focused {
            self.photo_view.focused = false;
            if std::mem::take(&mut self.photo_view.owns_fullscreen) && window.is_fullscreen() {
                window.toggle_fullscreen();
            }
        } else if self.photo.is_some() {
            self.photo_view.focused = true;
            self.photo_view.owns_fullscreen = !window.is_fullscreen();
            if self.photo_view.owns_fullscreen {
                window.toggle_fullscreen();
            }
            window.focus(&self.focus, cx);
        }
        if let Some(media) = &self.media {
            let hidden = self.photo_view.focused;
            media.update(cx, |media, _| media.set_embedded_picture_hidden(hidden));
        }
        cx.notify();
    }

    fn arm_fullscreen_photo_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, VK_LBUTTON, VK_RBUTTON};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowRect, HTCAPTION, IsZoomed,
            PostMessageW, SC_MOVE, SM_CXDRAG, SM_CYDRAG, SM_SWAPBUTTON, SW_RESTORE, SWP_NOACTIVATE,
            SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, ShowWindow, WM_SYSCOMMAND,
        };
        use std::time::Duration;
        let handle = crate::look::window::hwnd_of(window);
        if handle == 0 || !window.is_fullscreen() { return; }
        let hwnd = HWND(handle as *mut _);
        let mut cursor = POINT::default();
        let mut fullscreen = RECT::default();
        if unsafe { GetCursorPos(&mut cursor).is_err() || GetWindowRect(hwnd, &mut fullscreen).is_err() } { return; }
        let anchor = ((cursor.x - fullscreen.left) as f64 / (fullscreen.right - fullscreen.left).max(1) as f64)
            .clamp(0.0, 1.0);
        let top_offset = (cursor.y - fullscreen.top).max(0);
        let (dx, dy, button) = unsafe {
            (GetSystemMetrics(SM_CXDRAG).max(4), GetSystemMetrics(SM_CYDRAG).max(4),
             if GetSystemMetrics(SM_SWAPBUTTON) != 0 { VK_RBUTTON } else { VK_LBUTTON })
        };

        self.photo_view.fullscreen_drag = Some(cx.spawn_in(window, async move |this, cx| {
            let hwnd = HWND(handle as *mut _);
            let held = || unsafe { GetForegroundWindow() == hwnd && GetAsyncKeyState(i32::from(button.0)) < 0 };
            let wait = Duration::from_millis(12);
            // A press/click on the title does not exit fullscreen. Wait for
            // Windows' drag threshold, even if the pointer leaves the title.
            let mut next = POINT::default();
            loop {
                cx.background_executor().timer(wait).await;
                if !held() || unsafe { GetCursorPos(&mut next).is_err() } { return; }
                if (next.x - cursor.x).abs() >= dx || (next.y - cursor.y).abs() >= dy { break; }
            }
            let started = this.update_in(cx, |this, window, cx| {
                if !window.is_fullscreen() || this.photo.is_none() { return false; }
                if this.photo_view.focused {
                    let owns = this.photo_view.owns_fullscreen;
                    this.toggle_photo_focus(window, cx);
                    if !owns { window.toggle_fullscreen(); }
                } else {
                    window.toggle_fullscreen();
                }
                true
            }).unwrap_or(false);
            if !started { return; }
            // GPUI restores placement asynchronously. Wait for the old bounds
            // before positioning that window under the pointer.
            for _ in 0..40 {
                cx.background_executor().timer(wait).await;
                if !held() { return; }
                let ready = this.update_in(cx, |_, window, _| !window.is_fullscreen());
                if !matches!(ready, Ok(true)) { if ready.is_err() { return; } else { continue; } }
                unsafe {
                    if IsZoomed(hwnd).as_bool() { let _ = ShowWindow(hwnd, SW_RESTORE); }
                    let mut restored = RECT::default();
                    if GetCursorPos(&mut next).is_err() || GetWindowRect(hwnd, &mut restored).is_err() { return; }
                    let width = (restored.right - restored.left).max(1);
                    let margin = 8.min((width - 1) / 2);
                    let grab_x = ((width as f64 * anchor).round() as i32).clamp(margin, width - 1 - margin);
                    let x = next.x - grab_x;
                    let y = next.y - top_offset;
                    if SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE).is_err() || !held() { return; }
                    let _ = ReleaseCapture();
                    let screen = ((next.x as u16 as u32) | ((next.y as u16 as u32) << 16)) as isize;
                    // The normal Windows move loop handles release, Escape,
                    // monitor transitions, and window snapping.
                    let _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM((SC_MOVE | HTCAPTION) as usize), LPARAM(screen));
                }
                return;
            }
        }));
    }

    pub(super) fn close_photo_from_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.photo_view.focused {
            self.toggle_photo_focus(window, cx);
        }
        self.close_photo(cx);
    }

    fn nudge_photo_zoom(&mut self, up: bool, cx: &mut Context<Self>) {
        if self.photo_view.zoom_by(if up { 1.2 } else { 1. / 1.2 }, Point::default()) { cx.notify(); }
    }

    pub(super) fn reload_photo_file(&mut self,path:PathBuf,cx:&mut Context<Self>) {
        self.jpeg_browsing.forget(&path);
        self.photo_view.clear_siblings();
        self.open_photo(path,cx);
    }

    pub(super) fn stop_inactive_photo_motion(&mut self) {
        self.photo_view.tools.stop_motion();
    }

    pub(super) fn reset_photo_tools(&mut self) {
        self.photo_view.tools.stop_motion();
        self.photo_view.tools.close();
        self.photo_view.tools.slideshow = None;
        self.photo_view.tools.toolbar.editor_open=false;
        self.photo_view.tools.frameless=false;
    }

    pub(super) fn dismiss_photo_tool(&mut self, cx: &mut Context<Self>) -> bool {
        if self.photo_view.tools.stop_motion() || std::mem::take(&mut self.photo_view.tools.frameless) || std::mem::take(&mut self.photo_view.tools.toolbar.editor_open) || self.photo_view.tools.close() || self.photo_view.tools.slideshow.take().is_some() {
            cx.notify();
            true
        } else { false }
    }

    pub(super) fn pick_native_photo(&mut self,cx:&mut Context<Self>) {
        let paths=super::dialogs::open(cx, "Open image", false, false,
            Some(("Image files", &super::image::EXTENSIONS.iter().map(|ext| format!("*.{ext}")).collect::<Vec<_>>().join(";"))));
        cx.spawn(async move |this,cx| {
            if let Ok(Ok(Some(paths)))=paths.await && let Some(path)=paths.into_iter().next() {
                let _=this.update(cx,|this,cx| {
                    if super::file_kind(&path)==super::FileKind::Image { this.open_photo(path,cx); }
                    else { this.message=Some("Choose a supported image.".into()); cx.notify(); }
                });
            }
        }).detach();
    }

    fn photo_title(&self, path: &Path, index: usize, count: usize) -> (String, String) {
        use std::fmt::Write as _;
        let name = crate::look::viewers::file_name(path);
        let mut info = String::with_capacity(96);
        // Fast-changing info gets the leftmost space on its own line.
        let zoom = self.photo_view.zoom_base_percent * self.photo_view.zoom_factor();
        if zoom > 0. {
            let _ = write!(info, "{zoom:.2}%  |  ");
        }
        if let Some((w, h, _)) = self.photo_view.metadata {
            let _ = write!(info, "{w} × {h}  |  ");
        }
        if self.photo_view.frames > 1 {
            let kind = if self.photo_view.frame_pages { "Page" } else { "Frame" };
            let status = if !self.photo_view.frame_pages && self.photo_view.frames_paused { " (paused)" } else { "" };
            let _ = write!(info, "{kind} {}/{}{status}  |  ", self.photo_view.frame_index + 1, self.photo_view.frames);
        }
        let _ = write!(info, "{}/{} files", index + 1, count);
        if let Some((_, _, Some(bytes))) = self.photo_view.metadata {
            let _ = write!(info, "  |  {}", readable_size(bytes));
        }
        if let Some(color) = &self.photo_view.color { let _ = write!(info, "  |  {}", color.label()); }
        if let Some(modified) = &self.photo_view.modified_label { let _ = write!(info, "  |  {modified}"); }
        (name, info)
    }

    pub(super) fn photo_panel(
        &mut self,
        width: f32,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if std::mem::take(&mut self.photo_view.tools.close_pending) {
            self.close_photo_from_view(window,cx);
            return div().into_any_element();
        }
        let zoom_active=self.photo_view.advance_zoom(std::time::Instant::now());
        if zoom_active {
            rf_core::diagnostics::count("image.zoom_motion_frames",1);
            window.request_animation_frame();
        }
        if self.photo_view.exact || self.photo_view.scale>1.04 || self.photo_view.tools.mode!=PhotoTool::None
            || self.photo_view.sampling.mode==PhotoSampling::Nearest {
            self.request_jpeg_detail(cx);
        }
        let Some((path, photo)) = &self.photo else {
            return div().into_any_element();
        };
        let path = path.clone();
        let (gallery_layout, columns, strip_width, side_height) = self.photo_gallery_geometry(width, f32::from(window.viewport_size().height));
        let vertical = gallery_layout.vertical();
        let sibling_position = self.photo_sibling_position(&path);
        let active_sibling = sibling_position.ok();
        let siblings = &self.photo_view.siblings;
        let count = siblings.len().max(1);
        let i = sibling_position.unwrap_or_else(|insertion| insertion.min(count - 1));
        let focused = self.photo_view.focused;
        let (hide_toolbar,frameless)=self.photo_chrome();
        let prefs = self.photo_preferences();
        let strip = !frameless && (!focused || prefs.fullscreen_gallery) && self.photo_view.strip_visible()
            && (count > 1 || siblings.first().is_some_and(|item| item != &path));
        let ready = matches!(photo, Photo::Ready(_));
        let meta = self.photo_view.metadata;

        // Shared only for this rendered canvas and its pointer listener. Prepaint supplies
        // the exact viewport geometry, including the current inline or fullscreen layout.
        let photo_layout = Rc::new(Cell::new(None::<PhotoLayout>));
        let mut displayed = None;
        let mode = self.photo_view.tools.mode;
        let scale_mode = self.photo_view.tools.scale;
        let crop = if mode == PhotoTool::Crop { self.photo_view.tools.crop } else { None };
        let checker = self.photo_view.tools.checkerboard;
        let motion_video=self.photo_view.tools.motion_video.clone();
        let image = if let Some(clip)=motion_video {clip.into_any_element()} else {match photo {
            Photo::Loading(Some(preview)) => img(preview.clone()).size_full().object_fit(ObjectFit::Contain).into_any_element(),
            Photo::Loading(None) => div().text_sm().child("Opening image…").into_any_element(),
            Photo::Failed => div()
                .text_sm()
                .child("This image could not be opened.")
                .into_any_element(),
            Photo::Ready(picture) => {
                let source=self.photo_view.jxl_plane.as_ref().map(|(_,_,p)| p).unwrap_or(picture).clone();
                let picture = self.photo_view.presentation(&source, cx);
                displayed = Some(picture.clone());
                let image_size = picture.size(0);
                let sampling = &self.photo_view.sampling;
                // Keep cursor-anchored motion on the fast GPU path. Once settled, use exactly
                // one rasterized nearest tile for the visible part of this still image.
                let nearest = sampling.mode == PhotoSampling::Nearest && !zoom_active
                    && self.photo_view.drag.is_none() && self.photo_view.frames <= 1;
                let nearest_cached = sampling.cache.clone();
                let nearest_pending = sampling.pending.is_some();
                let nearest_source = picture.clone();
                let nearest_view = cx.entity().downgrade();
                let aspect = meta.filter(|_| self.jpeg_browsing.displays_jpeg()).map(|(w,h,_)| self.photo_view.orient.dimensions(w as usize,h as usize))
                    .filter(|&(w,h)|w>0 && h>0).map(|(w,h)|w as f32/h as f32)
                    .unwrap_or_else(||image_size.width.0 as f32 / (image_size.height.0.max(1) as f32));
                let exact = self.photo_view.exact;
                let pan = self.photo_view.pan;
                let factor = self.photo_view.zoom_factor();
                let exact_width = meta
                    .map(|(w, h, _)| {
                        self.photo_view.orient.dimensions(w as usize, h as usize).0 as f32
                    })
                    .unwrap_or(image_size.width.0 as f32);
                let measured = photo_layout.clone();
                let previous_base = self.photo_view.zoom_base_percent;
                let title_view = cx.entity().downgrade();
                let title_source = path.clone();
                let title_generation = self.jpeg_browsing.generation();
                canvas(
                    move |b, window, app| {
                        let area = (
                            f32::from(b.size.width).max(1.),
                            f32::from(b.size.height).max(1.),
                        );
                        let one_to_one = exact_width / window.scale_factor().max(0.5);
                        let fit = area.0.min(area.1 * aspect);
                        let natural = if exact { one_to_one } else {
                            match scale_mode {
                                PhotoScale::Actual => one_to_one,
                                PhotoScale::Fit => fit,
                                PhotoScale::Fill => area.0.max(area.1 * aspect),
                                PhotoScale::Width => area.0,
                                PhotoScale::Height => area.1 * aspect,
                                PhotoScale::Auto => one_to_one.min(fit),
                            }
                        };
                        let base = (natural, natural / aspect);
                        let shown = size(px(base.0 * factor), px(base.1 * factor));
                        // The layout basis changes on resize, scale-mode switches or a new
                        // image, but not while the current zoom factor animates. Update it
                        // only when needed, and never apply a previous image's measurement.
                        let zoom_base = 100. * natural / one_to_one.max(0.01);
                        if zoom_base != previous_base {
                            let title_view = title_view.clone();
                            let title_source = title_source.clone();
                            window.defer(app, move |_, app| {
                                let _ = title_view.update(app, |view, cx| {
                                    if view.jpeg_browsing.generation() == title_generation
                                        && matches!(&view.photo, Some((path, Photo::Ready(_))) if path == &title_source)
                                        && view.photo_view.zoom_base_percent != zoom_base
                                    {
                                        view.photo_view.zoom_base_percent = zoom_base;
                                        rf_core::diagnostics::count("image.zoom_title_commits", 1);
                                        cx.notify();
                                    }
                                });
                            });
                        }
                        let bounds = Bounds::new(
                            b.origin + point((b.size.width-shown.width)/2., (b.size.height-shown.height)/2.) + pan,
                            shown,
                        );
                        measured.set(Some(PhotoLayout { viewport:b,image:bounds }));
                        let mut sampled = None;
                        if nearest && let Some(tile) = interpolation::Tile::for_view(&nearest_source, b, bounds, window) {
                            if let Some((_, image)) = nearest_cached.as_ref().filter(|(key,_)| *key == tile) {
                                sampled = image.clone().map(|img| (tile.bounds(window.scale_factor()), img));
                            } else if !nearest_pending {
                                window.defer(app, move |_, app| {
                                    let _ = nearest_view.update(app, |view, cx| view.request_photo_tile(tile, nearest_source, cx));
                                });
                            }
                        }
                        (bounds, sampled)
                    },
                    move |viewport, (bounds, sampled), window, _| {
                        if checker { tools::paint_checkerboard(viewport,bounds,window); }
                        if let Some((tile_bounds, tile)) = sampled {
                            let _ = window.paint_image(tile_bounds, tile_bounds, Corners::default(), tile, 0, false);
                        } else {
                            let visible=viewport.intersect(&bounds);
                            if visible.size.width>px(0.) && visible.size.height>px(0.) {
                                // Preserve the complete image texture while clipped. Passing
                                // viewport to paint_image truncates UVs at whole source texels
                                // and makes fine detail jump as the clipping boundary moves.
                                window.with_content_mask(Some(ContentMask { bounds: viewport }), |window| {
                                    let _ = window.paint_image(bounds, bounds, Corners::default(), picture, 0, false);
                                });
                            }
                        }
                        if let Some(crop) = crop { tools::paint_crop(crop,bounds,window); }
                    },
                )
                .size_full()
                .into_any_element()
            }
        }};

        if let Some(image)=displayed.as_ref() && let Some(projector)=&mut self.photo_view.projector {
            projector.sync(&path,image,cx);
        }
        let motion_button = self.photo_view.motion_candidate && !self.motion_photo_playing();
        let pinned_buttons = 4 + usize::from(motion_button);
        let native_fullscreen = window.is_fullscreen();
        let windowed = !focused && !native_fullscreen;
        let visible_tools = toolbar::visible_tools(width, pinned_buttons);
        let controls = (!frameless && !hide_toolbar && visible_tools > 0).then(|| {
            self.photo_controls(visible_tools,(i,count),strip,ready,
                path.is_absolute() && !crate::look::stream::is_network(&path),p,cx)
        });

        let selection_count=self.photo_gallery_selection_count();
        // When hidden, don't clone paths, build tiles or create a scroll/focus handle.
        rf_core::diagnostics::count("image.photo_panel_render", 1);
        let mut gallery_element = strip.then(|| {
            let visible = self.photo_view.gallery.range(i, count, strip_width);
            let strip_first = visible.start;
            let strip_paths = self.photo_view.siblings[visible.clone()].to_vec();
            rf_core::diagnostics::count("image.gallery_tiles_built", strip_paths.len() as u64);
            let pitch = prefs.gallery_size.pitch();
            let tile_width = if vertical { pitch - gallery::TILE_GAP }
                else { gallery::horizontal_tile_width(width, pitch, visible.len()) };
            let preview_height = prefs.gallery_size.preview_height();
            let strip_scroll = FilmstripScroll {
                position: self.photo_view.gallery.scrollbar_position(),
                initial: strip_first,
                limit: count - visible.len(),
                width: if vertical { side_height } else { width },
                pitch: if vertical { (preview_height + if prefs.filenames { 34. } else { 12. }) / columns as f32 } else { pitch },
                vertical,
            };
            let gallery_focus = self.photo_view.gallery_focus
                .get_or_insert_with(|| cx.focus_handle().tab_stop(true)).clone();
            let gallery_focused = gallery_focus.is_focused(window);
            let filmstrip = h_flex()
                .id("photo-gallery")
                .track_focus(&gallery_focus)
                .role(Role::ListBox)
                .aria_label("Photo gallery")
                .aria_description("Use the arrow keys to browse thumbnails, Enter to open, Shift to select a range, Control+Space to toggle, and Control+C or Control+X to copy or cut files.")
                .on_key_down(cx.listener(move |this, ev, window, cx| {
                    this.photo_gallery_key(ev, i, strip_width, columns, window, cx);
                }))
                .gap(px(gallery::TILE_GAP))
                .when(vertical, |strip| strip.flex_col().justify_start().h_full().px_1())
                .w_full()
                .justify_center()
                .min_w_0()
                .overflow_hidden()
                .flex_shrink_0()
                .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                    // Sideways swipes and a regular vertical wheel both pan the gallery,
                    // never the image canvas or the current selection.
                    let delta = event.delta.pixel_delta(px(pitch));
                    let x = f32::from(delta.x);
                    let y = f32::from(delta.y);
                    let axis = if x.abs() >= y.abs() { x } else { y };
                    if axis.is_finite() && axis != 0. {
                        if this.photo_view.gallery.scroll(i, count, strip_width, -axis / pitch * columns as f32) {
                            cx.notify();
                        }
                        cx.stop_propagation();
                    }
                }))
                .children({
                    let mut tiles = strip_paths.into_iter().enumerate().map(|(n, item)| {
                    let current = active_sibling == Some(strip_first + n) || item == path;
                    let marked = self.photo_view.gallery_selection.selected(&item, current);
                    let caret = gallery_focused && self.photo_view.gallery_selection.focused(&item, current);
                    let name = crate::look::viewers::file_name(&item);
                    let gallery_focus = gallery_focus.clone();
                    let tip: SharedString = name.clone().into();
                    div()
                        .id(("photo-filmstrip", strip_first + n))
                        .cursor_pointer()
                        .role(Role::Button)
                        .aria_label(format!("Open thumbnail: {name}"))
                        .aria_selected(marked)
                        .aria_position_in_set(strip_first + n + 1)
                        .aria_size_of_set(count)
                        .when(caret, |tile| tile.aria_active_descendant())
                        .block_mouse_except_scroll()
                        .w(px(tile_width))
                        .h(px(preview_height + if prefs.filenames { 32. } else { 10. }))
                        .tooltip(move |w,cx| {
                            let width = px((f32::from(w.viewport_size().width) - 48.).clamp(100., 420.));
                            let text = tip.clone();
                            gpui_kit::component::tooltip::Tooltip::element(move |_,_| div().max_w(width).whitespace_normal().child(text.clone())).build(w,cx)
                        })
                        .flex_shrink_0()
                        .px_1()
                        .py_1()
                        .rounded(crate::theme::RADIUS_SM)
                        .relative()
                        .border_1()
                        .border_color(if caret { p.selection_border } else { transparent_black() })
                        .bg(if marked { p.selection } else { p.tile_bg })
                        .hover(move |s| s.bg(if marked { p.pressed } else { p.tile_hover }))
                        .when(marked && !super::reference_style(), |tile| tile.child(crate::theme::selection_pill(&p)))
                        .on_click(cx.listener({
                            let item = item.clone();
                            move |this, event: &ClickEvent, window, cx| {
                                let modifiers = event.modifiers();
                                if modifiers.control || modifiers.shift {
                                    let photo = &mut this.photo_view;
                                    let files = &photo.siblings;
                                    let target = strip_first + n;
                                    if files.get(target) != Some(&item) { return; }
                                    gallery_focus.focus(window, cx);
                                    if modifiers.shift {
                                        photo.gallery_selection.select_range(files, i, target, modifiers.control);
                                    } else {
                                        photo.gallery_selection.toggle(files.get(i).map(PathBuf::as_path), &item);
                                    }
                                    cx.notify();
                                } else {
                                    this.focus.focus(window, cx);
                                    this.photo_view.gallery_selection.reset();
                                    if !current {
                                        this.open_photo(item.clone(), cx);
                                    } else {
                                        cx.notify();
                                    }
                                }
                            }
                        }))
                        .child(
                            div()
                                .flex()
                                .justify_center()
                                .items_center()
                                .h(px(preview_height))
                                .overflow_hidden()
                                .rounded(px(4.))
                                .child(if let Some(thumb) = self.photo.as_ref()
                                    .filter(|(path, _)| current && path == &item && rf_win::look::heif_native::supports(path))
                                    .and_then(|(_, photo)| match photo { Photo::Ready(image) => Some(image.clone()), _ => None })
                                    .or_else(|| self.thumbnails.get(&item).cloned()) {
                                    img(thumb).size_full().object_fit(ObjectFit::Contain).into_any_element()
                                } else { self.thumbnail(&item, 18., p) }),
                        )
                        .when(prefs.filenames, |tile| tile.child(div().truncate().text_xs().text_color(p.text_secondary).child(name)))
                        .into_any_element()
                    });
                    if vertical {
                        let mut rows = Vec::new();
                        while let Some(first) = tiles.next() {
                            rows.push(h_flex().w_full().flex_shrink_0().gap(px(2.)).child(first)
                                .children(tiles.by_ref().take(columns - 1)).into_any_element());
                        }
                        rows
                    } else {
                        tiles.collect::<Vec<_>>()
                    }
                });

            let filmstrip_bg = if p.toolbar_bg.a > 0.0 { p.toolbar_bg } else { p.bar_bg };
            v_flex().flex_shrink_0().bg(filmstrip_bg)
                .when(!vertical, |strip| strip.w_full())
                .when(vertical, |strip| strip.relative().w(px(pitch * columns as f32 + 8. + GALLERY_SCROLLBAR_HEIGHT))
                    .h(px(side_height)).pr(px(GALLERY_SCROLLBAR_HEIGHT)))
                .child(filmstrip)
                .when(strip_scroll.limit > 0, |strip| strip.child(
                    div()
                        .when(vertical, |bar| bar.absolute().right_0().top_0().bottom_0().w(px(GALLERY_SCROLLBAR_HEIGHT)))
                        .when(!vertical, |bar| bar.relative().w_full().h(px(GALLERY_SCROLLBAR_HEIGHT)))
                        .child((if vertical {Scrollbar::vertical(&strip_scroll)} else {Scrollbar::horizontal(&strip_scroll)})
                            .id("photo-gallery-scrollbar")
                            .viewport_from_layout()
                            .mode(ScrollbarMode::Always)
                            .styles(|styles| styles
                                .track(|t| t.bg(transparent_black()).border_color(transparent_black()).width(px(GALLERY_SCROLLBAR_HEIGHT)))
                                .track_hover(|t| t.bg(transparent_black()).border_color(transparent_black()))
                                .track_active(|t| t.bg(transparent_black()).border_color(transparent_black()))
                                .thumb(|t| t.bg(p.text_secondary.opacity(0.55)).width(px(5.)).inset(px(1.))
                                    .radius(px(2.)).min_length(px(30.)))
                                .thumb_hover(|t| t.bg(p.text_secondary.opacity(0.8)).width(px(5.)).inset(px(1.)))
                                .thumb_active(|t| t.bg(p.text_secondary).width(px(5.)).inset(px(1.))))))).into_any_element()
        });
        let right = h_flex()
            .justify_end()
            .items_center()
            .flex_shrink_0()
            .gap(px(toolbar::BUTTON_GAP))
            .when(motion_button,|right| right
                .child(photo_button("photo-play-motion",L::Play,"Play Motion Photo",self,p,cx)
                    .on_click(cx.listener(|this,_,window,cx|this.photo_action(PhotoAction::PlayMotionClip,window,cx)))))
            .child(photo_button("photo-focus",
                if focused { L::Minimize } else { L::Maximize },
                if focused { "Exit fullscreen" } else { "Enter fullscreen" }, self, p, cx)
                .toggled(focused)
                .on_click(cx.listener(|this, _, window, cx|
                    this.photo_action(PhotoAction::Fullscreen, window, cx))))
            .child(photo_button("photo-open-file", L::FolderOpen, "Open image file", self, p, cx)
                .on_click(cx.listener(|this, _, _, cx| this.pick_native_photo(cx))))
            .child(self.popup("photo-tools-menu", photo_button("photo-tools", L::Menu, "Image tools", self, p, cx),
                super::menus::Menu::PhotoTools(path.clone()), false, cx))
            .child(photo_button("close-photo", L::X, "Close image", self, p, cx)
                .on_click(cx.listener(|this, _, window, cx| this.close_photo_from_view(window, cx))));
        let (file_name, file_info) = self.photo_title(&path, i, count);
        let title_text: SharedString = format!("{file_name}  |  {file_info}").into();
        let title_tip = title_text.clone();
        let title = div()
            .id("photo-toolbar-info")
            .role(Role::Label)
            .aria_label(title_text.clone())
            .h(px(toolbar::TOP_HEIGHT))
            .min_w_0()
            .flex_1()
            .overflow_hidden()
            .flex()
            .items_center()
            .px_1()
            .text_xs()
            .when(windowed, |d| d.window_control_area(WindowControlArea::Drag))
            .when(native_fullscreen, |d| d.on_mouse_down(MouseButton::Left,
                cx.listener(|this, _, window, cx| this.arm_fullscreen_photo_drag(window,cx))))
            .tooltip(move |w, cx| {
                // Give the hover card a bounded width so even the longest filename and
                // metadata wrap inside the window rather than disappearing off its edge.
                let card_width = px((f32::from(w.viewport_size().width) - 64.).clamp(100., 480.));
                let text = title_tip.clone();
                gpui_kit::component::tooltip::Tooltip::element(move |_, _|
                    div().w(card_width).whitespace_normal().child(text.clone())).build(w, cx)
            })
            .child(v_flex().min_w_0().w_full()
                .child(div().truncate().line_height(px(16.)).child(file_name))
                .child(div().truncate().line_height(px(16.)).text_color(p.text_secondary).child(file_info)));
        let toolbar = h_flex()
            .relative()
            .w_full()
            .h(px(toolbar::TOP_HEIGHT))
            .flex_shrink_0()
            .items_center()
            .bg(if super::reference_style() { p.toolbar_bg } else { p.titlebar_bg })
            .when(!super::reference_style(), |row| row.child(div().absolute().bottom_0().left_0().right_0().h(px(1.)).bg(p.divider)))
            .px(px(toolbar::TOP_PADDING))
            .gap(px(toolbar::TOP_GAP))
            .child(title)
            .children(controls)
            .child(h_flex().min_w(px(toolbar::button_row_width(pinned_buttons)))
                .flex_1().items_center().justify_end()
                .when(windowed || native_fullscreen, |row| row.child(
                    div().id("fullscreen-photo-drag-space").h(px(toolbar::TOP_HEIGHT)).flex_1()
                        .when(windowed, |d| d.window_control_area(WindowControlArea::Drag))
                        .when(native_fullscreen, |d| d.on_mouse_down(MouseButton::Left,
                                cx.listener(|this, _, window, cx| this.arm_fullscreen_photo_drag(window,cx))))))
                .child(right));
        let tool_bar = self.photo_tool_bar(p,cx);
        let controls_settings = self.photo_bindings_panel(p,cx);
        let toolbar_editor=self.photo_toolbar_editor(p,cx);
        let click_layout=photo_layout.clone();
        let move_layout=photo_layout.clone();
        let pinch_layout=photo_layout.clone();
        let canvas_color=self.photo_background().map(|v|Hsla::from(rgb(v))).unwrap_or(p.content_bg);
        let side_before = (gallery_layout == GalleryLayout::Left).then(|| gallery_element.take()).flatten();
        let side_after = (gallery_layout == GalleryLayout::Right).then(|| gallery_element.take()).flatten();
        let above = (gallery_layout == GalleryLayout::Top).then(|| gallery_element.take()).flatten();
        v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .on_drop(cx.listener(|this, files: &ExternalPaths, _, cx| {
                if let Some(path)=files.0.iter().find(|p| super::file_kind(p)==super::FileKind::Image) { this.open_photo(path.clone(),cx); }
            }))
            .when(!frameless,|panel|panel.child(toolbar).children(toolbar_editor).children(tool_bar))
            .children(controls_settings)
            .children(above)
            .child(h_flex().flex_1().min_h_0().w_full().items_start().overflow_hidden().children(side_before).child(
                div()
                    .id("photo-canvas")
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .bg(canvas_color)
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_pinch(cx.listener(move |this,event:&PinchEvent,_,cx| {
                        if !event.delta.is_finite() || event.delta==0. { return; }
                        let Some(layout)=pinch_layout.get() else{return};
                        let center=layout.viewport.origin+point(layout.viewport.size.width/2.,layout.viewport.size.height/2.);
                        if this.photo_view.zoom_by((1.+event.delta).clamp(0.25,4.),event.position-center) { cx.notify(); }
                        cx.stop_propagation();
                    }))
                    .on_scroll(cx.listener(move |this, event: &ScrollEvent, window, cx| {
                        let mode=this.photo_view.bindings.wheel(event.modifiers);
                        let (x,y)=match event.delta {
                            ScrollDelta::Pixels(p)=>(f32::from(p.x)/36.,f32::from(p.y)/36.),
                            ScrollDelta::Lines(p)=>(p.x/3.,p.y/3.),
                        };
                        let y=if y.abs()>f32::EPSILON{y}else{x};
                        if !y.is_finite()||y==0. { return; }
                        match mode {
                            PhotoWheel::Images|PhotoWheel::Frames => {
                                let notches=match event.delta {
                                    ScrollDelta::Pixels(_)=>y,
                                    ScrollDelta::Lines(p)=>{
                                        let horizontal=p.y.abs()<=f32::EPSILON;
                                        let raw=if horizontal{p.x}else{p.y};
                                        raw/bindings::wheel_notch_lines(horizontal)
                                    }
                                };
                                if this.photo_view.bindings.wheel_step(mode,notches) {
                                    if mode==PhotoWheel::Images {this.step_photo(y<0.,cx);}
                                    else {this.photo_action(if y<0.{PhotoAction::NextFrame}else{PhotoAction::PreviousFrame},window,cx);}
                                }
                            }
                            PhotoWheel::Horizontal|PhotoWheel::Vertical => {
                                this.photo_view.zoom_motion=None;
                                let delta=px(y.clamp(-8.,8.)*84.);
                                let pan=&mut this.photo_view.pan;
                                if mode==PhotoWheel::Horizontal {pan.x+=delta;}else{pan.y+=delta;}
                                cx.notify();
                            }
                            PhotoWheel::Zoom => if let Some(layout)=photo_layout.get() {
                                let cursor=event.position-layout.viewport.origin
                                    -point(layout.viewport.size.width/2.,layout.viewport.size.height/2.);
                                if this.photo_view.zoom_by(1.20_f32.powf(y.clamp(-8., 8.)), cursor) { cx.notify(); }
                            },
                            PhotoWheel::Nothing=>(),
                        }
                        cx.stop_propagation();
                    }))
                    .on_mouse_down(MouseButton::Left,cx.listener(move |this,event:&MouseDownEvent,window,cx| {
                        this.photo_view.bindings.pending_click=None;
                        let t=&mut this.photo_view.tools;
                        if t.mode!=PhotoTool::None {
                            if let Some(point)=click_layout.get().and_then(|l|l.fraction(event.position,false)) {
                                match t.mode {
                                    PhotoTool::Color if this.jpeg_browsing.detail_pending()=>(),
                                    PhotoTool::Color=>t.rgba=displayed.as_ref().and_then(|image|tools::sample(image,point)),
                                    PhotoTool::Crop=>{t.crop=Some((point,point));t.selecting=true;}
                                    PhotoTool::None=>(),
                                }
                                cx.notify();
                            }
                            return;
                        }
                        if event.click_count==2 {
                            let action=this.photo_view.bindings.click(1);
                            this.photo_view.drag=None;
                            this.photo_configured_click(action,window,cx);
                        } else if this.photo_view.bindings.click(0)==PhotoClick::Pan {
                            this.photo_view.zoom_motion=None;
                            this.photo_view.drag=Some((event.position,this.photo_view.pan));
                        }
                    }))
                    .on_mouse_up(MouseButton::Left,cx.listener(|this,event:&MouseUpEvent,window,cx| {
                        let dragging=this.photo_view.drag.take().is_some();
                        this.photo_view.tools.selecting=false;
                        if this.photo_view.tools.mode==PhotoTool::None && event.click_count==1 {
                            let action=this.photo_view.bindings.click(0);
                            if !matches!(action,PhotoClick::Nothing|PhotoClick::Pan) {
                                if this.photo_view.bindings.click(1)==PhotoClick::Nothing {this.photo_configured_click(action,window,cx);}
                                else {this.photo_left_click_later(action,window,cx);}
                            }
                        }
                        if dragging && this.photo_view.sampling.mode==PhotoSampling::Nearest{cx.notify();}
                    }))
                    .on_mouse_up(MouseButton::Middle,cx.listener(|this,_,window,cx| {
                        if this.photo_view.tools.mode==PhotoTool::None {
                            let action=this.photo_view.bindings.click(2);
                            this.photo_configured_click(action,window,cx);
                        }
                    }))
                    .on_mouse_up(MouseButton::Right,cx.listener(|this,_,window,cx| {
                        if this.photo_view.tools.mode==PhotoTool::None {
                            let action=this.photo_view.bindings.click(3);
                            this.photo_configured_click(action,window,cx);
                        }
                    }))
                    .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                        let t=&mut this.photo_view.tools;
                        if t.mode == PhotoTool::Crop && t.selecting {
                            if event.pressed_button != Some(MouseButton::Left) { t.selecting=false; return; }
                            if let (Some((start,_)),Some(end))=(t.crop,move_layout.get().and_then(|l| l.fraction(event.position,true))) {
                                t.crop=Some((start,end));
                                cx.notify();
                            }
                            return;
                        }
                        if event.pressed_button != Some(MouseButton::Left) {
                            if this.photo_view.drag.take().is_some() && this.photo_view.sampling.mode == PhotoSampling::Nearest { cx.notify(); }
                        } else if let Some((start, from)) = this.photo_view.drag {
                            this.photo_view.pan = from + event.position - start;
                            cx.notify();
                        }
                    }))
                    .child(image),
            ).children(side_after))
            .when(strip && selection_count>0, |panel|panel.child(
                h_flex().w_full().flex_shrink_0().items_center().gap_2().px_2().py_1().bg(if super::reference_style() { p.toolbar_bg } else { p.bar_bg })
                    .child(div().flex_1().text_sm().child(format!("{selection_count} selected")))
                    .child(press_button("photo-gallery-copy-selected",self,cx).small().label("Copy selected")
                        .on_click(cx.listener(|this,_,window,cx| this.copy_photo_gallery_files(false,window,cx))))
                    .child(press_button("photo-gallery-cut-selected",self,cx).small().label("Cut selected")
                        .on_click(cx.listener(|this,_,window,cx| this.copy_photo_gallery_files(true,window,cx))))
                    .child(press_button("photo-gallery-clear-selected",self,cx).small().label("Clear selection")
                        .on_click(cx.listener(|this,_,_,cx| {
                            this.photo_view.gallery_selection.reset();
                            cx.notify();
                        })))
            ))
            .children(gallery_element)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zoom_keeps_source_coordinate_even_near_edges() {
        let cursor = 170.;
        let original = 48.;
        for scale in [0.15, 1.4, 2.1, 16.] {
            let next = anchored_pan(original, cursor, 1.4, scale);
            assert!(((cursor - original) / 1.4 - (cursor - next) / scale).abs() < 0.001);
        }
    }

    #[test]
    fn clockwise_and_horizontal_flip_preserve_all_pixels() {
        let o = Orientation {
            quarter: 1,
            ..Default::default()
        };
        assert_eq!(o.dimensions(3, 2), (2, 3));
        assert_eq!(o.source(0, 0, 3, 2), (0, 1));
        assert_eq!(o.source(1, 2, 3, 2), (2, 0));
        let f = Orientation {
            horizontal: true,
            ..o
        };
        assert_eq!(f.source(0, 0, 3, 2), (0, 0));
        let all: std::collections::BTreeSet<_> = (0..3)
            .flat_map(|y| (0..2).map(move |x| f.source(x, y, 3, 2)))
            .collect();
        assert_eq!(all.len(), 6);
    }
}

