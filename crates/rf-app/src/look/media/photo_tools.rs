use super::*;
#[path = "photo_original.rs"]
mod original;
#[path = "photo_motion.rs"]
mod motion;
#[path = "photo_hdr_copy.rs"]
mod hdr_copy;
#[path = "photo_export.rs"]
mod export;
#[path = "photo_gif_export.rs"]
mod gif_export;
pub(in crate::look::media) use export::PhotoFormat;
use export::PhotoMetadata;

pub(in crate::look::media) fn motion_photo_candidate(path:&Path)->bool {
    matches!(super::super::Probe::ext_of(path).as_str(),"jpg"|"jpeg") && motion::MotionClip::open(path).is_ok()
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum PhotoTool {
    #[default]
    None,
    Crop,
    Color,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::look::media) enum PhotoScale {
    #[default]
    Auto,
    Actual,
    Fit,
    Fill,
    Width,
    Height,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::look::media) enum PhotoChannels {
    #[default]
    All,
    Red,
    Green,
    Blue,
    Alpha,
    RedGreen,
    RedBlue,
    GreenBlue,
}

impl PhotoChannels {
    // Inspection only: keep file pixels and exports independent of this display filter.
    pub(super) fn display(self, [b,g,r,a]: [u8;4], invert: bool) -> [u8;4] {
        let inv = |n: u8| if invert { 255-n } else { n };
        let (b,g,r) = (inv(b),inv(g),inv(r));
        match self {
            Self::All => [b,g,r,a],
            Self::Red => [0,0,r,a],
            Self::Green => [0,g,0,a],
            Self::Blue => [b,0,0,a],
            Self::RedGreen => [0,g,r,a],
            Self::RedBlue => [b,0,r,a],
            Self::GreenBlue => [b,g,0,a],
            Self::Alpha => [inv(a),inv(a),inv(a),255],
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::look::media) enum PhotoAction {
    GallerySize(super::GallerySize), GalleryLayout(super::GalleryLayout), GalleryFilenames, GalleryFullscreen, SlideshowInterval(u64), SlideshowCustomInterval, SlideshowLoop, SlideshowCountdown,
    Crop, Color, Checkerboard, Gallery, Slideshow, Recycle, ToggleToolbar, Frameless, GoTo, CustomZoom, ToggleShowPause, FirstFrame, LastFrame, CanvasColor(Option<u32>),
    Channels(PhotoChannels), JxlPlane(Option<usize>), Invert, CopyImage, PasteImage, CopyFile(bool), Sort(super::PhotoSort, bool),
    First, Last, ZoomIn, ZoomOut, LockZoom, Scale(PhotoScale), SaveCopy, SaveHdrCopy, SaveGainMapHdr,
    Resize, OptimizePng, Metadata, Convert(PhotoFormat), MotionClip, PlayMotionClip, ToggleMotionPlayback, NativeHdr, SaveFloatExr, CopyExactExr, SaveAnimatedGif, PhotoSampling(super::PhotoSampling),
    SaveJxl(crate::look::media::formats::JxlExport),
    SaveComposedJxl,
    SaveJxlOrientationEdit,
    SaveJxlUintTiff,
    SaveJxlWide,
    ConfigureJxl,
    ResizeJxl,
    SaveJxlViewport,
    SaveJxlRenderedCrop,
    ExportJxlPlaneSidecar,
    ApplyJxlPlaneSidecar,
    InvertJxlPlane,
    SaveFloatJxlAnimationFrame,
    SaveFloatJxlSequence,
    SaveAnimatedOther(rf_win::look::animation_save::Kind),
    ToggleFrames, PreviousFrame, NextFrame, SaveFrame,
    Print, Edit, ExportFrames, WindowFit, Exit, SaveOriginal, ToolbarSettings, Controls, Projector, FocusGallery, CopyGallery(bool),
    Previous, Next, RotateLeft, RotateRight, FlipH, FlipV, Reload, Fullscreen,
}

type Pair = ((f32, f32), (f32, f32));

#[derive(Default)]
pub(super) struct PhotoTools {
    pub(super) mode: PhotoTool,
    pub(super) crop: Option<Pair>,
    pub(super) selecting: bool,
    pub(super) rgba: Option<[u8; 4]>,
    pub(super) checkerboard: bool,
    pub(super) channels: PhotoChannels,
    pub(super) invert: bool,
    pub(super) slideshow_until: Option<std::time::Instant>,
    pub(super) slideshow_paused: bool,
    pub(super) hide_toolbar: bool,
    pub(super) frameless: bool,
    pub(super) canvas_color: Option<u32>,
    pub(super) slideshow: Option<Task<()>>,
    pub(super) scale: PhotoScale,
    pub(super) locked_zoom: bool,
    pub(super) busy: bool,
    pub(super) close_pending: bool,
    window_restore: Option<Size<Pixels>>,
    pub(super) toolbar: super::toolbar::PhotoToolbar,
    pub(super) motion_video: Option<Entity<crate::look::viewers::video::MediaView>>,
    pub(super) motion_loading: Option<Task<()>>,
    pub(super) motion_muted: bool,
}

impl PhotoTools {
    pub(super) fn stop_motion(&mut self) -> bool {
        let playing=self.motion_video.take().is_some();
        let loading=self.motion_loading.take().is_some();
        playing || loading
    }

    pub(super) fn reset_selection(&mut self) {
        self.crop = None;
        self.selecting = false;
        self.rgba = None;
    }
    pub(super) fn close(&mut self) -> bool {
        if self.mode == PhotoTool::None { return false; }
        self.mode = PhotoTool::None;
        self.reset_selection();
        true
    }
}

impl PhotoLayout {
    pub(super) fn fraction(self, pointer: Point<Pixels>, clamp: bool) -> Option<(f32, f32)> {
        let rel = pointer - self.image.origin;
        let x = f32::from(rel.x) / f32::from(self.image.size.width);
        let y = f32::from(rel.y) / f32::from(self.image.size.height);
        if !x.is_finite() || !y.is_finite() { return None; }
        if !clamp && (!(0. ..1.).contains(&x) || !(0. ..1.).contains(&y)) { return None; }
        Some((x.clamp(0.,1.), y.clamp(0.,1.)))
    }
}

pub(super) fn crop_pixels(selection: Option<Pair>, w: usize, h: usize) -> Option<[usize; 4]> {
    if w == 0 || h == 0 { return None; }
    let Some(((a,b),(c,d))) = selection else { return Some([0,0,w,h]); };
    if ![a,b,c,d].iter().all(|v| (0. ..=1.).contains(v))
        || (a-c).abs() * (w as f32) < 1. || (b-d).abs() * (h as f32) < 1.
    { return None; }
    let x = (a.min(c) * w as f32).floor() as usize;
    let y = (b.min(d) * h as f32).floor() as usize;
    let right = (a.max(c) * w as f32).ceil() as usize;
    let bottom = (b.max(d) * h as f32).ceil() as usize;
    Some([x,y,right.min(w),bottom.min(h)])
}

pub(super) fn sample(image: &Arc<RenderImage>, (x,y): (f32,f32)) -> Option<[u8; 4]> {
    let size = image.size(0);
    let (w,h) = (size.width.0 as usize, size.height.0 as usize);
    if w == 0 || h == 0 { return None; }
    let ix = ((x * w as f32) as usize).min(w-1);
    let iy = ((y * h as f32) as usize).min(h-1);
    let bytes = image.as_bytes(0)?;
    let i = (iy*w+ix)*4;
    let [b,g,r,a] = *<&[u8; 4]>::try_from(bytes.get(i..i+4)?).ok()?;
    Some([r,g,b,a])
}

fn hex([r,g,b,a]: [u8; 4]) -> String {
    if a == 255 { format!("#{r:02X}{g:02X}{b:02X}") } else { format!("#{r:02X}{g:02X}{b:02X}{a:02X}") }
}

pub(super) fn paint_checkerboard(view: Bounds<Pixels>, image: Bounds<Pixels>, window: &mut Window) {
    let x0 = f32::from(image.origin.x).max(f32::from(view.origin.x));
    let y0 = f32::from(image.origin.y).max(f32::from(view.origin.y));
    let x1 = f32::from(image.origin.x + image.size.width).min(f32::from(view.origin.x + view.size.width));
    let y1 = f32::from(image.origin.y + image.size.height).min(f32::from(view.origin.y + view.size.height));
    if x1 <= x0 || y1 <= y0 { return; }
    let s = 16_f32.max((x1-x0).max(y1-y0) / 150.);
    let left = f32::from(image.origin.x);
    let top = f32::from(image.origin.y);
    let start_x = ((x0-left)/s).floor() as i32;
    let start_y = ((y0-top)/s).floor() as i32;
    let end_x = ((x1-left)/s).ceil() as i32;
    let end_y = ((y1-top)/s).ceil() as i32;
    for iy in start_y..end_y {
        for ix in start_x..end_x {
            let l = (left+ix as f32*s).max(x0);
            let t = (top+iy as f32*s).max(y0);
            let r = (left+(ix+1) as f32*s).min(x1);
            let b = (top+(iy+1) as f32*s).min(y1);
            if r > l && b > t {
                let tile = Bounds::new(point(px(l),px(t)), size(px(r-l),px(b-t)));
                window.paint_quad(fill(tile, rgb(if (ix + iy) % 2 == 0 { 0xc8c8c8 } else { 0x888888 })));
            }
        }
    }
}

pub(super) fn paint_crop(selection: Pair, image: Bounds<Pixels>, window: &mut Window) {
    let ((a,b),(c,d)) = selection;
    let at = |x,y| image.origin + point(image.size.width*x, image.size.height*y);
    let tl = at(a.min(c),b.min(d));
    let tr = at(a.max(c),b.min(d));
    let br = at(a.max(c),b.max(d));
    let bl = at(a.min(c),b.max(d));
    for (width,color) in [(3.,rgb(0x1c252a)),(1.4,rgb(0xffffff))] {
        let mut path = PathBuilder::stroke(px(width));
        path.move_to(tl);
        for pt in [tr,br,bl,tl] { path.line_to(pt); }
        if let Ok(path) = path.build() { window.paint_path(path,color); }
    }
}

fn write_png(path: &Path, bytes: &[u8], shape: (usize,usize), orientation: Orientation, selection: Option<Pair>) -> anyhow::Result<()> {
    write_png_scaled(path,bytes,shape,orientation,selection,None,None)
}

fn write_png_scaled(path: &Path, bytes: &[u8], shape: (usize,usize), orientation: Orientation, selection: Option<Pair>,
    resize:Option<(u32,u32)>, metadata:Option<&PhotoMetadata>) -> anyhow::Result<()> {
    let (rgba,ow,oh)=copy_rgba(bytes,shape,orientation,selection)?;
    let (rgba,ow,oh)=if let Some((w,h))=resize {
        let original=image::RgbaImage::from_raw(ow,oh,rgba).ok_or_else(||anyhow::anyhow!("Invalid RGBA layout"))?;
        (image::imageops::resize(&original,w,h,image::imageops::FilterType::Lanczos3).into_raw(),w,h)
    }else{(rgba,ow,oh)};
    let prefs=crate::look::media::conversion_preferences::profile("still-png");
    let png = PhotoFormat::Png.encode_with(rgba,ow,oh,metadata,prefs.quality,prefs.effort,None)?;
    export::write_new(path,&png)
}

fn copy_rgba(bytes:&[u8],shape:(usize,usize),orientation:Orientation,selection:Option<Pair>) -> anyhow::Result<(Vec<u8>,u32,u32)> {
    let (w,h) = shape;
    let (dw,dh) = orientation.dimensions(w,h);
    let [left,top,right,bottom] = crop_pixels(selection,dw,dh).ok_or_else(|| anyhow::anyhow!("Empty crop"))?;
    let (ow,oh) = (right-left,bottom-top);
    anyhow::ensure!(bytes.len() == w*h*4 && ow > 0 && oh > 0, "Invalid pixels");
    let mut rgba = Vec::with_capacity(ow*oh*4);
    for y in top..bottom {
        for x in left..right {
            let (sx,sy) = orientation.source(x,y,w,h);
            let i = (sy*w+sx)*4;
            rgba.extend_from_slice(&[bytes[i+2],bytes[i+1],bytes[i],bytes[i+3]]);
        }
    }
    Ok((rgba,ow as u32,oh as u32))
}

fn crop_rgba16(rgba: &[u16], w: u32, h: u32, orientation: Orientation, selection: Option<Pair>)
    -> anyhow::Result<(Vec<u16>, u32, u32)>
{
    let (w,h) = (w as usize,h as usize);
    let (dw,dh) = orientation.dimensions(w,h);
    let [left,top,right,bottom] = crop_pixels(selection,dw,dh).ok_or_else(|| anyhow::anyhow!("Empty crop"))?;
    let (ow,oh) = (right-left,bottom-top);
    anyhow::ensure!(rgba.len() == w*h*4 && ow > 0 && oh > 0, "Invalid 16-bit animation pixels");
    let mut data = Vec::with_capacity(ow*oh*4);
    for y in top..bottom {
        for x in left..right {
            let (sx,sy) = orientation.source(x,y,w,h);
            let i = (sy*w+sx)*4;
            data.extend_from_slice(&rgba[i..i+4]);
        }
    }
    Ok((data,ow as u32,oh as u32))
}

fn encode_png(rgba:&[u8],w:u32,h:u32) -> anyhow::Result<Vec<u8>> {
    use image::ImageEncoder as _;
    let mut png=Vec::new();
    image::codecs::png::PngEncoder::new(&mut png).write_image(rgba,w,h,image::ExtendedColorType::Rgba8)?;
    Ok(png)
}

impl MediaApp {
    pub(in crate::look::media) fn photo_action(&mut self, action: PhotoAction, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(action, PhotoAction::PasteImage) { self.paste_photo(window, cx); return; }
        if self.photo.is_none() { return; }
        match action {
            PhotoAction::Crop | PhotoAction::Color => {
                self.photo_view.clear_jxl_plane(cx);
                if !matches!(self.photo, Some((_,Photo::Ready(_)))) { return; }
                if self.photo_view.tools.slideshow.is_some() { self.photo_view.tools.slideshow = None; }
                let mode = if matches!(action,PhotoAction::Crop) { PhotoTool::Crop } else { PhotoTool::Color };
                if self.photo_view.tools.mode == mode { self.photo_view.tools.close(); }
                else {
                    self.photo_view.tools.reset_selection();
                    self.photo_view.tools.mode = mode;
                }
            }
            PhotoAction::CanvasColor(color) => self.photo_view.tools.canvas_color=color,
            PhotoAction::Channels(value) => {
                self.photo_view.clear_jxl_plane(cx);
                self.photo_view.tools.channels = value;
            }
            PhotoAction::JxlPlane(index) => self.view_jxl_plane(index, cx),
            PhotoAction::Sort(sort, descending) => self.set_photo_sort(sort, descending, cx),
            PhotoAction::Invert => {
                self.photo_view.clear_jxl_plane(cx);
                self.photo_view.tools.invert ^= true;
            }
            PhotoAction::CopyImage => self.copy_photo(window,cx),
            PhotoAction::PasteImage => unreachable!(),
            PhotoAction::CopyFile(cut) => self.copy_photo_file(cut,window,cx),
            PhotoAction::Checkerboard => self.photo_view.tools.checkerboard ^= true,
            PhotoAction::ToggleToolbar => self.photo_view.tools.hide_toolbar ^= true,
            PhotoAction::Frameless => self.photo_view.tools.frameless ^= true,
            PhotoAction::GoTo => self.photo_go_to(window,cx),
            PhotoAction::CustomZoom => self.photo_custom_zoom(window,cx),
            PhotoAction::GallerySize(size) => self.update_photo_preferences(|p| p.gallery_size = size, cx),
            PhotoAction::GalleryLayout(layout) => self.update_photo_preferences(|p| p.gallery_layout = layout,cx),
            PhotoAction::GalleryFilenames => self.update_photo_preferences(|p| p.filenames ^= true, cx),
            PhotoAction::GalleryFullscreen => self.update_photo_preferences(|p| p.fullscreen_gallery ^= true, cx),
            PhotoAction::SlideshowInterval(seconds) => self.set_slideshow_interval(seconds, cx),
            PhotoAction::SlideshowCustomInterval => self.custom_slideshow_interval(window,cx),
            PhotoAction::SlideshowLoop => self.update_photo_preferences(|p| p.slideshow_loop ^= true, cx),
            PhotoAction::SlideshowCountdown => self.update_photo_preferences(|p| p.slideshow_countdown ^= true, cx),
            PhotoAction::ToggleShowPause => if self.photo_view.tools.slideshow.is_some() {
                let seconds = self.photo_preferences().slideshow_secs;
                let t=&mut self.photo_view.tools;
                t.slideshow_paused ^= true;
                if !t.slideshow_paused { t.slideshow_until=Some(std::time::Instant::now()+std::time::Duration::from_secs(seconds)); }
            },
            PhotoAction::Gallery => self.photo_view.strip = Some(!self.photo_view.strip_visible()),
            PhotoAction::Slideshow => self.photo_slideshow(cx),
            PhotoAction::Recycle => self.confirm_recycle_photo(window,cx),
            PhotoAction::ZoomIn => self.nudge_photo_zoom(true,cx),
            PhotoAction::ZoomOut => self.nudge_photo_zoom(false,cx),
            PhotoAction::LockZoom => self.photo_view.tools.locked_zoom ^= true,
            PhotoAction::Scale(mode) => {
                self.photo_view.tools.scale = mode;
                self.photo_view.exact = mode == PhotoScale::Actual;
                self.photo_view.scale = 1.;
                self.photo_view.zoom_motion = None;
                self.photo_view.pan = Point::default();
            }
            PhotoAction::First | PhotoAction::Last => {
                let source = if matches!(action,PhotoAction::First) { self.photo_view.siblings.first() } else { self.photo_view.siblings.last() };
                if let Some(path) = source.cloned()
                    && self.photo.as_ref().is_some_and(|(current,_)| current != &path)
                { self.open_photo(path,cx); }
            }
            PhotoAction::SaveCopy => self.save_photo_copy_with_owner(Some(crate::look::window::hwnd_of(window)),cx),
            PhotoAction::SaveHdrCopy => self.save_hdr_png_copy(window,false,cx),
            PhotoAction::SaveGainMapHdr => self.save_hdr_png_copy(window,true,cx),
            PhotoAction::SaveOriginal => self.confirm_save_original(false,window,cx),
            PhotoAction::OptimizePng => self.confirm_save_original(true,window,cx),
            PhotoAction::Resize => self.resize_photo(window,cx),
            PhotoAction::Convert(format) => self.convert_photo(format,cx),
            PhotoAction::MotionClip => self.save_motion_clip(window,cx),
            PhotoAction::PlayMotionClip => self.play_motion_photo(cx),
            PhotoAction::ToggleMotionPlayback => if let Some(video)=&self.photo_view.tools.motion_video {video.update(cx,|video,cx|video.toggle_play(cx));},
            PhotoAction::NativeHdr => self.open_native_hdr(window,cx),
            PhotoAction::SaveFloatExr => self.save_original_photo(super::float_export::OriginalExport::Float,window,cx),
            PhotoAction::SaveAnimatedOther(kind) => self.save_animated_other(kind, window, cx),
            PhotoAction::SaveFloatJxlAnimationFrame => self.save_float_jxl_frame(window, cx),
            PhotoAction::SaveFloatJxlSequence => self.confirm_float_jxl_sequence(window, cx),
            PhotoAction::SaveJxlOrientationEdit => self.save_jxl_orientation_edit(window,cx),
            PhotoAction::SaveJxlUintTiff => self.save_jxl_uint(window,cx,false),
            PhotoAction::SaveJxlWide => self.save_jxl_uint(window,cx,true),
            PhotoAction::ConfigureJxl => self.configure_jxl(window,cx),
            PhotoAction::ResizeJxl => self.resize_jxl(window,cx),
            PhotoAction::SaveJxlViewport => self.save_jxl_viewport(window,cx),
            PhotoAction::SaveJxlRenderedCrop => self.save_jxl_rendered_crop(window,cx),
            PhotoAction::ExportJxlPlaneSidecar => self.export_jxl_plane_sidecar(None,window,cx),
            PhotoAction::ApplyJxlPlaneSidecar => self.apply_jxl_plane_sidecar(window,cx),
            PhotoAction::InvertJxlPlane => self.invert_jxl_plane(window,cx),
            PhotoAction::SaveComposedJxl => self.save_composed_jxl(window,cx),
            PhotoAction::SaveJxl(mode) => self.save_jxl_photo(mode,window,cx),
            PhotoAction::CopyExactExr => self.save_original_photo(super::float_export::OriginalExport::ExactExr,window,cx),
            PhotoAction::SaveAnimatedGif => self.save_animated_gif(window,cx),
            PhotoAction::Metadata => self.photo_view.show_exif ^= true,
            PhotoAction::PhotoSampling(mode) => self.set_photo_sampling(mode,cx),
            PhotoAction::ToolbarSettings => self.photo_view.tools.toolbar.editor_open ^= true,
            PhotoAction::Controls => self.set_photo_bindings_open(cx),
            PhotoAction::Projector => self.toggle_photo_projector(window,cx),
            PhotoAction::FocusGallery => self.focus_photo_gallery(window,cx),
            PhotoAction::CopyGallery(cut) => self.copy_photo_gallery_files(cut,window,cx),
            PhotoAction::Previous|PhotoAction::Next => self.step_photo(matches!(action,PhotoAction::Next),cx),
            PhotoAction::RotateLeft|PhotoAction::RotateRight => {
                let o=&mut self.photo_view.orient;
                o.quarter=(o.quarter+if matches!(action,PhotoAction::RotateLeft){3}else{1})%4;
                std::mem::swap(&mut o.horizontal,&mut o.vertical);
                self.photo_view.tools.reset_selection();
            }
            PhotoAction::FlipH => { self.photo_view.orient.horizontal ^= true; self.photo_view.tools.reset_selection(); }
            PhotoAction::FlipV => { self.photo_view.orient.vertical ^= true; self.photo_view.tools.reset_selection(); }
            PhotoAction::Reload => if let Some((path,_))=&self.photo && path.is_absolute() {self.reload_photo_file(path.clone(),cx);},
            PhotoAction::Fullscreen => self.toggle_photo_focus(window,cx),
            PhotoAction::Print => self.confirm_print_picture(window,cx),
            PhotoAction::Edit => self.open_picture_editor(window,cx),
            PhotoAction::ToggleFrames => self.set_frame_playback(self.photo_view.frames_paused, cx),
            PhotoAction::PreviousFrame | PhotoAction::NextFrame => self.step_photo_frame(matches!(action, PhotoAction::NextFrame), cx),
            PhotoAction::FirstFrame | PhotoAction::LastFrame => if self.photo_view.frames>1 {
                self.set_frame_playback(false,cx);
                let index=if matches!(action,PhotoAction::FirstFrame) {0} else {self.photo_view.frames-1};
                self.show_photo_frame(index,cx);
            },
            PhotoAction::SaveFrame => self.save_selected_photo_frame(window, cx),
            PhotoAction::ExportFrames => self.export_picture_frames(window,cx),
            PhotoAction::WindowFit => {
                if !window.is_fullscreen() {
                    if let Some(restore)=self.photo_view.tools.window_restore.take() { window.resize(restore); }
                    else if let Some((w,h,_))=self.photo_view.metadata {
                        let (w,h)=self.photo_view.orient.dimensions(w as usize,h as usize);
                        let min=size(px(570.),px(380.));
                        let viewport=window.viewport_size();
                        let display=window.display(cx).map(|d| d.bounds().size).unwrap_or(viewport);
                        let dpi=window.scale_factor().max(0.5);
                        let next=size(px(w as f32/dpi).max(min.width).min(display.width*0.94),
                            (px(h as f32/dpi)+px(118.)).max(min.height).min(display.height*0.91));
                        self.photo_view.tools.window_restore=Some(viewport);
                        window.resize(next);
                    }
                }
            }
            PhotoAction::Exit => { self.close_photo_projector(cx); window.remove_window(); }
        }
        cx.notify();
    }

    fn copy_photo_file(&mut self, cut: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path,_)) = &self.photo else { return; };
        if !path.is_absolute() || crate::look::stream::is_network(path) { return; }
        let path = path.clone();
        let owner = crate::look::window::hwnd_of(window);
        let job = cx.background_spawn(async move {
            let hwnd = windows::Win32::Foundation::HWND(owner as *mut _);
            use rf_win::fileops::Transfer;
            rf_win::clipboard::set_files(hwnd,&[path],if cut { Transfer::Move } else { Transfer::Copy })
        });
        cx.spawn(async move |this,cx| {
            let result = job.await;
            let _=this.update(cx,|this,cx| {
                this.message=Some(match result {
                    Ok(()) if cut => "Image file marked for moving.".into(),
                    Ok(()) => "Image file copied.".into(),
                    Err(error) => format!("Could not copy the image file: {error}").into(),
                });
                cx.notify();
            });
        }).detach();
    }

    fn copy_photo(&mut self, window:&mut Window, cx: &mut Context<Self>) {
        let Some((path, Photo::Ready(source))) = &self.photo else { return; };
        if self.photo_view.tools.busy { return; }
        let (path, source, orientation) = (path.clone(),source.clone(),self.photo_view.orient);
        let size = source.size(0);
        let shape = (size.width.0 as usize, size.height.0 as usize);
        let original = self.photo_view.metadata.map(|(w,h,_)| (w,h));
        let frame = (self.photo_view.frames > 1).then_some(self.photo_view.frame_index);
        let owner=crate::look::window::hwnd_of(window);
        self.photo_view.tools.busy = true;
        let job = cx.background_spawn(async move {
            let encode = |data:&[u8], shape| -> anyhow::Result<()> {
                let (rgba,w,h)=copy_rgba(data,shape,orientation,None)?;
                let png=encode_png(&rgba,w,h)?;
                let hwnd=windows::Win32::Foundation::HWND(owner as *mut _);
                rf_win::clipboard::set_image(hwnd,w,h,&rgba,&png)
            };
            if let Some(index)=frame {
                let mut png=None;
                rf_win::look::decode::visit_original_frames(&path,Some(index),|_,frame|{
                    png=Some(encode(&frame.data,(frame.width as usize,frame.height as usize))?);
                    Ok(())
                })?;
                return png.ok_or_else(|| anyhow::anyhow!("No frame"));
            }
            if let Some((w,h))=original && shape != (w as usize,h as usize) {
                anyhow::ensure!(u64::from(w)*u64::from(h) <= 64_000_000,"Image exceeds the copy limit");
                let decoded=rf_win::look::decode::decode_picture(&path,w.max(h))?;
                let frame=&decoded.frames.first().ok_or_else(|| anyhow::anyhow!("No frame"))?.0;
                anyhow::ensure!((frame.width,frame.height)==(w,h),"Could not read original pixels");
                return encode(&frame.data,(w as usize,h as usize));
            }
            encode(source.as_bytes(0).ok_or_else(|| anyhow::anyhow!("Missing pixels"))?,shape)
        });
        cx.spawn(async move |this,cx| {
            let result=job.await;
            let _=this.update(cx,|this,cx| {
                this.photo_view.tools.busy=false;
                this.message=Some(match result {
                    Ok(()) => "Image copied to clipboard.".into(),
                    Err(error) => format!("Could not copy image pixels: {error}").into(),
                });
                cx.notify();
            });
        }).detach();
    }

    pub(in crate::look::media) fn paste_photo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner=crate::look::window::hwnd_of(window);
        let hwnd=windows::Win32::Foundation::HWND(owner as *mut _);
        let item=cx.read_from_clipboard();
        let files=if rf_win::clipboard::has_files(){rf_win::clipboard::get_files(hwnd).ok().flatten()}else{None};
        let paths=files.into_iter().flat_map(|(files,_)|files).chain(
            item.as_ref().and_then(|i|i.text()).into_iter()
                .map(|text|PathBuf::from(text.trim().trim_matches('"'))));
        // Local files only. Never interpret pasted text as a URL or UNC path.
        if let Some(path)=paths.into_iter().find(|p|{
            matches!(p.components().next(),Some(std::path::Component::Prefix(prefix))
                if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
                && p.is_absolute() && super::super::file_kind(p)==super::super::FileKind::Image && p.is_file()
        }) {
            self.open_photo(path,cx);
            return;
        }
        let Some(data)=item.into_iter().flat_map(|i|i.into_entries()).find_map(|e| match e {
            ClipboardEntry::Image(image) => Some(image.bytes),
            _ => None,
        }) else {
            self.message=Some("Clipboard does not contain a local image or image path.".into());
            cx.notify();
            return;
        };
        self.photo_animation=None;
        self.reset_photo_tools();
        let before = self.navigation_location();
        self.prepare_page_sidebar(super::super::Page::Images); self.page=super::super::Page::Images; self.release_inactive_music_rows(); self.record_location_change(before);
        self.expanded=false;
        self.photo_view.clear_siblings();
        self.photo_view.reset_picture(cx);
        let pending = PathBuf::from("Clipboard image");
        if let Some((_,Photo::Ready(old) | Photo::Loading(Some(old))))=self.photo.replace((pending.clone(),Photo::Loading(None))) { cx.drop_image(old,None); }
        let job=cx.background_spawn(async move {
            anyhow::ensure!(data.len() <= 64*1024*1024,"Clipboard image exceeds 64 MiB");
            let mut reader=image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format()?;
            let mut limits=image::Limits::default();
            limits.max_image_width=Some(8192);
            limits.max_image_height=Some(8192);
            limits.max_alloc=Some(128*1024*1024);
            reader.limits(limits);
            let decoded=reader.decode()?.into_rgba8();
            let (width,height)=decoded.dimensions();
            let mut data=decoded.into_raw();
            for pixel in data.chunks_exact_mut(4) { pixel.swap(0,2); }
            Ok::<_,anyhow::Error>(rf_win::thumbs::Bgra { width,height,data })
        });
        self.photo_open=Some(cx.spawn(async move |this,cx| {
            let result=job.await;
            let _=this.update(cx,|this,cx| {
                if !this.photo.as_ref().is_some_and(|(path,_)|*path==pending) { return; }
                match result.and_then(|pixels| {
                    let size=(pixels.width,pixels.height,None);
                    let img=crate::image_cache::into_render_image(pixels).ok_or_else(||anyhow::anyhow!("Invalid pixels"))?;
                    Ok((size,img))
                }) {
                    Ok((size,img)) => {
                        this.photo_view.frames=1;
                        this.photo_view.metadata=Some(size);
                        this.photo=Some((pending,Photo::Ready(img)));
                    }
                    Err(error) => {
                        this.photo=Some((pending,Photo::Failed));
                        this.message=Some(format!("Could not paste image: {error}").into());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(in crate::look::media) fn photo_filter(&self) -> (PhotoChannels, bool) {
        (self.photo_view.tools.channels, self.photo_view.tools.invert)
    }

    pub(in crate::look::media) fn motion_photo_playing(&self)->bool {
        self.photo_view.tools.motion_video.is_some()
    }

    fn jxl_plane_neighbor(&self, current: usize, next: bool) -> Option<usize> {
        let extras = &self.photo_view.color.as_ref()?.jxl()?.extras;
        if next {
            extras.iter().enumerate().skip(current.saturating_add(1))
                .find(|(_, e)| e.preview_supported).map(|(i, _)| i)
        } else {
            extras.iter().enumerate().rev()
                .find(|(i, e)| *i < current && e.preview_supported).map(|(i, _)| i)
        }
    }

    fn view_jxl_plane(&mut self, index:Option<usize>,cx:&mut Context<Self>){
        let Some(index)=index else {
            self.photo_view.clear_jxl_plane(cx);
            cx.notify();
            return;
        };
        if self.photo_view.jxl_plane_pending == Some(index)
            || (self.photo_view.jxl_plane_pending.is_none()
                && self.photo_view.jxl_plane.as_ref().is_some_and(|(i,_,_)| *i == index))
        {
            return;
        }
        let Some((path,Photo::Ready(_)))=&self.photo else{return};
        if !path.is_absolute() || crate::look::stream::is_network(path){return}
        let Some(extra)=self.photo_view.color.as_ref().and_then(|c|c.jxl())
            .and_then(|j|j.extras.get(index)).filter(|e|e.preview_supported) else{return};
        let frame=self.photo_view.frame_index;
        let animated=self.photo_view.frames>1;
        let label=if animated {format!("{} · Frame {}",extra.label,frame+1)}else{extra.label.clone()};
        let path=path.clone();
        if animated {self.set_frame_playback(false,cx);}
        let input=path.clone();
        let job=cx.background_spawn(async move{
            let preview = rf_win::look::jxl_inspect::extra_preview_frame(&input,index,frame,2048)?;
            let sidecar = !animated && rf_win::look::jxl_plane_sidecar::hint(&input);
            Ok::<_,anyhow::Error>((preview, sidecar))
        });
        self.photo_view.tools.close();
        self.photo_view.tools.slideshow=None;
        self.photo_view.tools.channels=PhotoChannels::All;
        self.photo_view.tools.invert=false;
        self.photo_view.jxl_plane_pending=Some(index);
        self.photo_view.jxl_plane_task=Some(cx.spawn(async move|this,cx|{
            let result=job.await;
            let _=this.update(cx,|this,cx|{
                if this.photo.as_ref().is_none_or(|(current,_)|*current!=path)
                    || this.photo_view.frame_index!=frame
                    || this.photo_view.jxl_plane_pending!=Some(index) {return}
                this.photo_view.jxl_plane_pending=None;
                match result.and_then(|(pixels,sidecar)|crate::image_cache::into_render_image(pixels)
                    .map(|plane|(plane,sidecar)).ok_or_else(||anyhow::anyhow!("Invalid JPEG XL plane image"))){
                    Ok((plane,sidecar))=>{
                        this.photo_view.reset_presentation(cx);
                        this.photo_view.jxl_plane_sidecar=sidecar;
                        if let Some((_,_,old))=this.photo_view.jxl_plane.replace((index,label,plane)) {
                            cx.drop_image(old,None);
                        }
                    }
                    Err(error)=>this.message=Some(format!("Could not inspect JPEG XL plane: {error}").into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn photo_tool_bar(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(bar)=self.motion_photo_bar(p,cx) { return Some(bar); }
        if self.photo_view.show_exif {
            let jxl=self.photo_view.color.as_ref().and_then(|c|c.jxl());
            let fields = self.photo_view.exif.iter().chain(jxl.into_iter().flat_map(|j|j.fields.iter()));
            let empty = jxl.is_none() && self.photo_view.exif.is_empty();
            let contents = div().id("photo-exif-fields").max_h(px(155.)).overflow_y_scroll()
                .children(fields.take(80).map(|(name,value)| h_flex().gap_2().px_2().py_0p5()
                    .child(div().w(px(182.)).flex_shrink_0().text_color(p.text_secondary).child(name.clone()))
                    .child(div().flex_1().min_w_0().child(value.chars().take(500).collect::<String>()))));
            return Some(v_flex().w_full().flex_shrink_0().bg(p.toolbar_bg).px_2().py_1().text_sm()
                .child(h_flex().justify_between().child(if jxl.is_some(){"JPEG XL source metadata"}else{"Image metadata (EXIF)"})
                    .child(press_button("photo-exif-close",self,cx).small().label("Done")
                        .on_click(cx.listener(|this,_,_,cx|{this.photo_view.show_exif=false;cx.notify();}))))
                .when(empty,|node|node.child(div().text_color(p.text_secondary).child("No EXIF metadata was found.")))
                .child(contents).into_any_element());
        }
        if self.photo_view.jxl_plane_pending.is_some() || self.photo_view.jxl_plane.is_some() {
            let busy = self.photo_view.jxl_plane_pending.is_some();
            let current = self.photo_view.jxl_plane.as_ref().map(|(i, label, _)| (*i, label.as_str()));
            let selected_index = current.map(|(i,_)|i);
            let previous = selected_index.and_then(|i|self.jxl_plane_neighbor(i,false));
            let next = current.and_then(|(i,_)|self.jxl_plane_neighbor(i,true));
            let label = if busy { "Loading JPEG XL data plane…".into() }
                else if let Some((_,text)) = current { format!("JPEG XL plane: {text} (grayscale preview)") }
                else { String::new() };
            return Some(h_flex().w_full().flex_shrink_0().justify_between().gap_2().bg(p.toolbar_bg).px_2().py_1().text_sm()
                .child(div().flex_1().min_w_0().truncate().child(label))
                .child(h_flex().flex_shrink_0().gap_2()
                    .when(previous.is_some() || next.is_some(),|row|row
                        .child(press_button("photo-jxl-prev-plane",self,cx).small().label("Prev plane")
                            .disabled(busy || previous.is_none())
                            .on_click(cx.listener(move |this,_,_,cx|if let Some(i)=previous { this.view_jxl_plane(Some(i),cx); })))
                        .child(press_button("photo-jxl-next-plane",self,cx).small().label("Next plane")
                            .disabled(busy || next.is_none())
                            .on_click(cx.listener(move |this,_,_,cx|if let Some(i)=next { this.view_jxl_plane(Some(i),cx); }))))
                    .child(press_button("photo-jxl-export",self,cx).small().label("Float32 EXR")
                        .disabled(busy || current.is_none() || self.photo_view.tools.busy)
                        .on_click(cx.listener(|this,_,window,cx|this.confirm_jxl_data_plane_export(false,window,cx))))
                    .when(previous.is_some() || next.is_some(),|row|row.child(press_button("photo-jxl-export-all",self,cx).small().label("All to EXR")
                        .disabled(busy || self.photo_view.tools.busy)
                        .on_click(cx.listener(|this,_,window,cx|this.confirm_jxl_data_plane_export(true,window,cx)))))
                    .when(self.photo_view.jxl_plane_sidecar,|row| row
                        .child(press_button("photo-jxl-export-native",self,cx).small().label("Native samples")
                            .disabled(busy || current.is_none() || self.photo_view.tools.busy)
                            .on_click(cx.listener(move |this,_,window,cx|if let Some(index)=selected_index {
                                this.export_jxl_plane_sidecar(Some(index),window,cx);
                            }))))
                    .child(press_button("photo-jxl-rgb",self,cx).small().label("Back to image")
                        .on_click(cx.listener(|this,_,_,cx|this.view_jxl_plane(None,cx)))))
                .into_any_element());
        }
        let tools = &self.photo_view.tools;
        let tool = tools.mode;
        if tool == PhotoTool::None {
            if tools.slideshow.is_some() && let Some(until) = tools.slideshow_until {
                let remaining = until.saturating_duration_since(std::time::Instant::now()).as_secs_f32().ceil();
                return Some(h_flex().w_full().flex_shrink_0().justify_between().bg(if super::super::reference_style() { p.toolbar_bg } else { p.bar_bg }).px_2().py_1()
                    .child(if tools.slideshow_paused {"Slideshow paused".into()} else if self.photo_preferences().slideshow_countdown {format!("Slideshow · next image in {:.0}s", remaining.ceil())} else {"Slideshow".into()})
                    .child(press_button("photo-stop-slideshow",self,cx).small().label("Stop")
                        .on_click(cx.listener(|this,_,_,cx|{this.photo_view.tools.slideshow=None;cx.notify();}))).into_any_element());
            }
            return None;
        }
        let bar = h_flex().w_full().flex_shrink_0().gap_2().px_2().py_1().bg(if super::super::reference_style() { p.toolbar_bg } else { p.bar_bg })
            .items_center().child(div().flex_1().min_w_0().text_sm().truncate().child(match tool {
                PhotoTool::Crop => "Crop: drag a rectangle, then save a PNG copy.".to_owned(),
                PhotoTool::Color if self.jpeg_browsing.detail_pending() => "Loading original pixels...".to_owned(),
                PhotoTool::Color => tools.rgba.map_or_else(|| "Color picker: click a pixel.".into(), |rgba| {
                    format!("{}    R {}   G {}   B {}   A {}",hex(rgba),rgba[0],rgba[1],rgba[2],rgba[3])
                }),
                PhotoTool::None => String::new(),
            }));
        let bar = if tool == PhotoTool::Crop {
            bar.child(press_button("photo-save-crop",self,cx).small().label("Save crop as PNG")
                .disabled(tools.busy || tools.crop.is_none())
                .on_click(cx.listener(|this,_,_,cx| this.save_photo_copy(cx))))
        } else {
            bar.when_some(tools.rgba, |bar, data| {
                bar.child(div().size(px(19.)).rounded(px(3.)).bg(rgb(u32::from_be_bytes([0,data[0],data[1],data[2]]))))
                    .child(press_button("photo-copy-rgba",self,cx).small().label("Copy RGBA")
                        .on_click(move |_,_,cx| cx.write_to_clipboard(ClipboardItem::new_string(
                            format!("rgba({}, {}, {}, {:.3})",data[0],data[1],data[2],f32::from(data[3])/255.)))))
                    .child(press_button("photo-copy-color",self,cx).small().label("Copy hex")
                        .on_click(move |_,_,cx| cx.write_to_clipboard(ClipboardItem::new_string(hex(data)))))
            })
        };
        Some(bar.child(press_button("photo-tool-done",self,cx).small().label("Done")
            .on_click(cx.listener(|this,_,_,cx| { this.photo_view.tools.close(); cx.notify(); }))).into_any_element())
    }

    pub(in crate::look::media) fn photo_slideshow_active(&self) -> bool {
        self.photo_view.tools.slideshow.is_some()
    }

    pub(in crate::look::media) fn photo_background(&self) -> Option<u32> { self.photo_view.tools.canvas_color }

    pub(in crate::look::media) fn photo_chrome(&self) -> (bool,bool) {
        (self.photo_view.tools.hide_toolbar,self.photo_view.tools.frameless)
    }

    fn photo_go_to(&mut self,window:&mut Window,cx:&mut Context<Self>) {
        use crate::prompt::{self,Button,Kind};
        if self.photo_view.siblings.is_empty() {return;}
        let count=self.photo_view.siblings.len();
        let weak=cx.entity().downgrade();
        prompt::show("Go to image",Some(format!("Enter an image number from 1 to {count}.").into()),
            Some((String::new(),"Image number".into())),
            vec![Button::new("Cancel",Kind::Normal,|_,_,_|Ok(())),
                 Button::new("Go",Kind::Primary,move |value,_,cx|{
                    let number=value.unwrap_or_default().trim().parse::<usize>().ok().filter(|n| *n>0 && *n<=count)
                        .ok_or_else(||format!("Enter a number from 1 to {count}."))?;
                    let _=weak.update(cx,|this,cx| {
                        if let Some(path)=this.photo_view.siblings.get(number-1).cloned(){this.open_photo(path,cx);}
                    });
                    Ok(())
                })],window,cx);
    }

    fn photo_custom_zoom(&mut self,window:&mut Window,cx:&mut Context<Self>) {
        use crate::prompt::{self,Button,Kind};
        let weak=cx.entity().downgrade();
        prompt::show("Set zoom",Some("Enter 15% to 1600%, relative to original pixels.".into()),
            Some(("100".into(),"Zoom percentage".into())),
            vec![Button::new("Cancel",Kind::Normal,|_,_,_|Ok(())),
                 Button::new("Zoom",Kind::Primary,move |value,_,cx|{
                    let percent=value.unwrap_or_default().trim().trim_end_matches('%').parse::<f32>().ok()
                        .filter(|v|(15. ..=1600.).contains(v)).ok_or_else(||"Enter 15 to 1600.".to_string())?;
                    let _=weak.update(cx,|this,cx| {
                        let view=&mut this.photo_view;
                        view.exact=true;
                        view.tools.scale=PhotoScale::Actual;
                        view.zoom_motion=None;
                        view.scale=percent/100.;
                        view.pan=Point::default();
                        cx.notify();
                    });
                    Ok(())
                })],window,cx);
    }

    fn set_slideshow_interval(&mut self, seconds: u64, cx: &mut Context<Self>) {
        self.update_photo_preferences(|p| p.slideshow_secs = seconds.clamp(1, 120), cx);
        if self.photo_slideshow_active() {
            self.photo_view.tools.slideshow_until = Some(std::time::Instant::now()
                + std::time::Duration::from_secs(self.photo_preferences().slideshow_secs));
        }
    }

    fn custom_slideshow_interval(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::prompt::{self, Button, Kind};
        let weak = cx.entity().downgrade();
        prompt::show("Slideshow interval", Some("Enter 1 to 120 seconds per image.".into()),
            Some((self.photo_preferences().slideshow_secs.to_string().into(), "Seconds per image".into())),
            vec![Button::new("Cancel", Kind::Normal, |_,_,_| Ok(())),
                Button::new("Apply", Kind::Primary, move |value,_,cx| {
                    let seconds = value.unwrap_or_default().trim().parse::<u64>().ok()
                        .filter(|value| (1..=120).contains(value))
                        .ok_or_else(|| "Enter a whole number from 1 to 120.".to_string())?;
                    let _ = weak.update(cx, |this,cx| this.set_slideshow_interval(seconds,cx));
                    Ok(())
                })],window,cx);
    }

    fn photo_slideshow(&mut self, cx: &mut Context<Self>) {
        if self.photo_view.tools.slideshow.take().is_some() || self.photo_view.siblings.len() < 2 { return; }
        self.photo_view.tools.close();
        self.photo_view.tools.slideshow_paused=false;
        let interval = std::time::Duration::from_secs(self.photo_preferences().slideshow_secs);
        self.photo_view.tools.slideshow_until = Some(std::time::Instant::now() + interval);
        self.photo_view.tools.slideshow = Some(cx.spawn(async move |this,cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                if !this.update(cx,|this,cx| {
                    if this.page != super::super::Page::Images || this.expanded { this.photo_view.tools.slideshow = None; return false; }
                    let now = std::time::Instant::now();
                    cx.notify();
                    if this.photo_view.tools.slideshow_paused || this.photo_view.tools.slideshow_until.is_some_and(|until| now < until) { return true; }
                    let Some((path,photo)) = &this.photo else { return false; };
                    if matches!(photo,Photo::Loading(_)) { return true; }
                    let prefs = this.photo_preferences();
                    let next = this.adjacent_photo(path,true).or_else(|| prefs.slideshow_loop.then(|| this.photo_view.siblings.first().cloned()).flatten());
                    if let Some(next) = next.filter(|next| next != path) {
                        this.photo_view.tools.slideshow_until = Some(now + std::time::Duration::from_secs(prefs.slideshow_secs));
                        this.open_photo(next,cx); return true;
                    }
                    this.photo_view.tools.slideshow = None;
                    cx.notify();
                    false
                }).unwrap_or(false) { break; }
            }
        }));
    }

    pub(in crate::look::media) fn can_save_photo_original(&self)->bool {
        let t=&self.photo_view.tools;
        !t.busy && self.photo_view.frames == 1
            && self.photo_view.modified.is_some()
            && self.photo_view.metadata.and_then(|(_,_,length)|length).is_some()
            && (self.photo_view.orient != Orientation::default() || (t.mode==PhotoTool::Crop && t.crop.is_some()))
            && self.photo.as_ref().is_some_and(|(path,photo)| matches!(photo,Photo::Ready(_))
                && matches!(path.components().next(),Some(std::path::Component::Prefix(p))
                    if matches!(p.kind(),std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
                && original::supports_original(path))
    }

    pub(in crate::look::media) fn can_optimize_png(&self)->bool {
        !self.photo_view.tools.busy && self.photo_view.frames==1 && self.photo_view.modified.is_some()
            && self.photo_view.metadata.and_then(|(_,_,length)|length).is_some()
            && self.photo.as_ref().is_some_and(|(path,photo)|matches!(photo,Photo::Ready(_)) && path.is_absolute()
                && !crate::look::stream::is_network(path)
                && path.extension().and_then(|e|e.to_str()).is_some_and(|e|e.eq_ignore_ascii_case("png")))
    }

    fn confirm_save_original(&mut self,optimize:bool,window:&mut Window,cx:&mut Context<Self>){
        use crate::prompt::{self,Button,Kind};
        if (optimize && !self.can_optimize_png()) || (!optimize && !self.can_save_photo_original()){return;}
        let Some((path,Photo::Ready(_)))=&self.photo else{return;};
        let (Some((_,_,Some(length))),Some(modified))=(self.photo_view.metadata,self.photo_view.modified) else{return;};
        let edit=Rc::new(Cell::new(Some(original::OriginalEdit {
            path:path.clone(),length,modified,orientation:if optimize {Orientation::default()}else{self.photo_view.orient},
            crop:if !optimize && self.photo_view.tools.mode==PhotoTool::Crop {self.photo_view.tools.crop}else{None},
        })));
        let weak=cx.entity().downgrade();
        self.photo_view.tools.slideshow=None;
        let ext=path.extension().and_then(|e|e.to_str()).unwrap_or("").to_ascii_uppercase();
        let (title,body)=if optimize {
            ("Losslessly optimize PNG?".into(),"Recompress the original pixels, ignoring preview edits. Replaces only if smaller. Keeps a byte-for-byte backup.".to_string())
        } else {
            let mut body="Keeps a byte-for-byte backup next to the original. Files with unsupported metadata or animation must be saved as copies.".to_string();
            if matches!(ext.as_str(),"JPEG"|"JPG"){body.push_str(" JPEG output is recompressed at quality 95.");}
            if ext=="JXL" {body="Keeps a byte-for-byte .bak next to the original. Rotates or mirrors without re-encoding; crops require the exact layer-preserving path. Unsupported auxiliary metadata can be left out of the edited file.".into();}
            (format!("Save edits to the original {ext}?"),body)
        };
        prompt::show(title,Some(body),None,
            vec![Button::new("Cancel",Kind::Primary,|_,_,_|Ok(())),
                 Button::new(if optimize {"Optimize PNG"}else{"Save original"},Kind::Danger,move |_,_,cx|{
                    if let Some(edit)=edit.take(){let _=weak.update(cx,|this,cx|this.save_photo_original(edit,optimize,cx));}
                    Ok(())
                 })],window,cx);
    }

    fn save_photo_original(&mut self,edit:original::OriginalEdit,optimize:bool,cx:&mut Context<Self>){
        if self.photo_view.tools.busy{return;}
        let path=edit.path.clone();
        self.photo_view.tools.busy=true;
        let jpeg_xl=path.extension().is_some_and(|ext|ext.eq_ignore_ascii_case("jxl"));
        let job=cx.background_spawn(async move{
            if optimize {original::optimize_png(edit)}
            else if jpeg_xl {original::save_jxl(edit).map(Some)}
            else {original::save(edit).map(Some)}
        });
        cx.spawn(async move|this,cx|{
            let result=job.await;
            let _=this.update(cx,|this,cx|{
                this.photo_view.tools.busy=false;
                this.message=Some(match result {
                    Ok(Some(backup))=>{
                        if this.photo.as_ref().is_some_and(|(current,_)|current==&path){
                            this.photo_view.tools.close();
                            this.reload_photo_file(path,cx);
                        }
                        format!("Saved original. Backup: {}",backup.file_name().unwrap_or_default().to_string_lossy()).into()
                    }
                    Ok(None)=>"The original PNG was already as small or smaller.".into(),
                    Err(e)=>format!("Could not save the original: {e}").into(),
                });
                cx.notify();
            });
        }).detach();
    }

    fn resize_photo(&mut self,window:&mut Window,cx:&mut Context<Self>) {
        use crate::prompt::{self,Button,Kind};
        if self.photo_view.frames != 1 || self.photo_view.tools.busy {return;}
        let Some((w,h,_))=self.photo_view.metadata else {return;};
        let orient=self.photo_view.orient;
        let (dw,dh)=orient.dimensions(w as usize,h as usize);
        let crop=if self.photo_view.tools.mode==PhotoTool::Crop {self.photo_view.tools.crop}else{None};
        let Some([l,t,r,b])=crop_pixels(crop,dw,dh) else {return;};
        let weak=cx.entity().downgrade();
        let owner=crate::look::window::hwnd_of(window);
        prompt::show("Resize image",Some("Enter width × height in pixels. Saves a separate PNG.".into()),
            Some((format!("{}x{}",r-l,b-t),"Width x height".to_string())),
            vec![Button::new("Cancel",Kind::Normal,|_,_,_|Ok(())),
                 Button::new("Save resized copy",Kind::Primary,move |value,_,cx|{
                    let value=value.unwrap_or_default().replace(['X','×'],"x");
                    let (w,h)=value.split_once('x').and_then(|(a,b)|Some((a.trim().parse::<u32>().ok()?,b.trim().parse::<u32>().ok()?)))
                        .filter(|&(w,h)|w>0&&h>0&&w<=16384&&h<=16384&&u64::from(w)*u64::from(h)<=32_000_000)
                        .ok_or_else(||"Enter width x height, up to 16384 pixels and 32 megapixels.".to_string())?;
                    let _=weak.update(cx,|this,cx|this.save_photo_copy_sized(Some(owner),Some((w,h)),cx));Ok(())
                })],window,cx);
    }

    fn save_photo_copy(&mut self, cx: &mut Context<Self>) {
        self.save_photo_copy_with_owner(None,cx);
    }

    fn save_photo_copy_with_owner(&mut self, owner:Option<isize>, cx: &mut Context<Self>) {
        self.save_photo_copy_sized(owner,None,cx);
    }

    fn save_photo_copy_sized(&mut self, owner:Option<isize>, resize:Option<(u32,u32)>, cx: &mut Context<Self>) {
        let Some((path,Photo::Ready(source))) = &self.photo else { return; };
        let path = path.clone();
        let source = source.clone();
        let tool = &mut self.photo_view.tools;
        if tool.busy { return; }
        let selection = if tool.mode == PhotoTool::Crop {
            let Some(crop) = tool.crop else { return; }; Some(crop)
        } else { None };
        let size = source.size(0);
        let shape = (size.width.0 as usize,size.height.0 as usize);
        let orientation = self.photo_view.orient;
        let original = self.photo_view.metadata.map(|(w,h,_)| (w,h));
        let still = self.photo_view.frames <= 1;
        let tail=if let Some((w,h))=resize {format!(" - {w}x{h}.png")} else if selection.is_some() {" - crop.png".into()} else {" - copy.png".into()};
        let name = format!("{}{}",path.file_stem().unwrap_or_default().to_string_lossy(),tail);
        let folder = path.parent().unwrap_or(Path::new("."));
        let answer = crate::look::media::dialogs::save(cx, "Save PNG copy", folder, &name, ("PNG image", "*.png"), owner);
        tool.busy = true;
        cx.spawn(async move |this,cx| {
            let accepted = answer.await;
            let result = if let Ok(Ok(Some(mut target))) = accepted {
                target.set_extension("png");
                let _large = this.update(cx,|app,_|app.take_large_conversion()).unwrap_or(false);
                Some(cx.background_spawn(async move {
                    crate::look::media::conversion_ui::check_conversion_disk(&target)?;
                    let metadata=PhotoMetadata::read(&path);
                    // Avoid silently exporting a downsampled image when original-resolution pixels are available.
                    if still && let Some((w,h)) = original && (w as usize,h as usize) != shape {
                        anyhow::ensure!(u64::from(w)*u64::from(h) <= 64_000_000, "Original exceeds safe crop size");
                        let decoded = rf_win::look::decode::decode_picture(&path,w.max(h))?;
                        let frame = &decoded.frames.first().ok_or_else(|| anyhow::anyhow!("No frame"))?.0;
                        anyhow::ensure!((frame.width,frame.height)==(w,h), "Cannot export at original size");
                        return write_png_scaled(&target,&frame.data,(w as usize,h as usize),orientation,selection,resize,metadata.as_ref());
                    }
                    let bytes = source.as_bytes(0).ok_or_else(|| anyhow::anyhow!("Missing pixels"))?;
                    write_png_scaled(&target,bytes,shape,orientation,selection,resize,metadata.as_ref())
                }).await)
            } else { None };
            let _ = this.update(cx,|this,cx| {
                this.photo_view.tools.busy = false;
                if let Some(result) = result {
                    this.message = Some(match result {
                        Ok(()) => "PNG copy saved. Original unchanged.".into(),
                        Err(error) => format!("Could not save the PNG copy: {error}").into(),
                    });
                }
                cx.notify();
            });
        }).detach();
    }


    pub(in crate::look::media) fn is_reconstructed_hdr_source(&self) -> bool {
        self.photo.as_ref().is_some_and(|(path, _)| {
            self.photo_view.color.as_ref().is_some_and(|c| c.has_jpeg_gain_map())
                || matches!(super::super::Probe::ext_of(path).as_str(), "jxl" | "exr")
                || (self.photo_view.color.as_ref().is_some_and(|c| c.has_tagged_bmff_hdr())
                    && (rf_win::look::hdr_avif::available()
                        || self.photo_view.color.as_ref().is_some_and(|c| c.native_hdr_avif())))
        })
    }

    pub(in crate::look::media) fn can_export_reconstructed_hdr_png(&self) -> bool {
        matches!(&self.photo, Some((path, Photo::Ready(_)))
            if path.is_absolute() && !crate::look::stream::is_network(path))
            && self.is_reconstructed_hdr_source()
            && self.photo_view.frames == 1
            && !self.photo_view.tools.busy
            && self.photo_view.orient == Orientation::default()
            && self.photo_view.tools.mode != PhotoTool::Crop
    }

    fn save_hdr_png_copy(&mut self, window: &Window, reconstructed: bool, cx: &mut Context<Self>) {
        let Some((path, Photo::Ready(_))) = &self.photo else { return; };
        if self.photo_view.tools.busy || self.photo_view.frames != 1
            || !path.is_absolute() || crate::look::stream::is_network(path)
            || if reconstructed { !self.can_export_reconstructed_hdr_png() } else { super::super::Probe::ext_of(path) != "png" }
        { return; }
        let path = path.clone();
        let orientation = self.photo_view.orient;
        let crop = if self.photo_view.tools.mode == PhotoTool::Crop {
            let Some(crop) = self.photo_view.tools.crop else {
                self.message = Some("Select a crop rectangle first, or exit the crop tool.".into());
                cx.notify();
                return;
            };
            Some(crop)
        } else { None };
        let hdr = reconstructed || self.photo_view.color.as_ref().is_some_and(|c| c.hdr_png_copy_supported());
        let title = if reconstructed { "Export reconstructed HDR PNG" }
            else if hdr { "Save 16-bit HDR PNG copy" } else { "Save 16-bit PNG copy" };
        let name = path.with_file_name(format!(
            "{} - {}.png", path.file_stem().unwrap_or_default().to_string_lossy(), if hdr { "HDR" } else { "16-bit" }
        )).to_string_lossy().into_owned();
        let owner = crate::look::window::hwnd_of(window);
        let answer = crate::look::media::dialogs::save_suggested(
            cx, title, Path::new(&name), ("16-bit PNG image", "*.png"), owner,
        );
        self.photo_view.tools.busy = true;
        cx.spawn(async move |this,cx| {
            let result = if let Ok(Ok(Some(mut target))) = answer.await {
                target.set_extension("png");
                Some(cx.background_spawn(async move {
                    if reconstructed {
                        rf_win::look::hdr_viewer::save_reconstructed_hdr_png(&path, &target)
                    } else {
                        hdr_copy::save(&path, &target, orientation, crop)
                    }
                }).await)
            } else { None };
            let _ = this.update(cx, |this,cx| {
                this.photo_view.tools.busy = false;
                if let Some(result) = result {
                    this.message = Some(match result {
                        Ok(()) if reconstructed => "Reconstructed 16-bit HDR PNG saved. Original unchanged.".into(),
                        Ok(()) => "16-bit PNG copy saved without reducing bit depth. Original unchanged.".into(),
                        Err(error) => format!("Could not save 16-bit PNG copy: {error}").into(),
                    });
                }
                cx.notify();
            });
        }).detach();
    }

    pub(in crate::look::media) fn can_export_animated_gif(&self) -> bool {
        self.photo_view.frames > 1 && !self.photo_view.frame_pages && !self.photo_view.tools.busy
            && matches!(&self.photo, Some((path,Photo::Ready(_))) if
                path.is_absolute() && !crate::look::stream::is_network(path) && gif_export::supported(path))
    }

    pub(in crate::look::media) fn has_16bit_apng(&self) -> bool {
        self.photo_view.frames > 1
            && self.photo_view.color.as_ref().is_some_and(|c| c.png_16bit_copy_supported())
            && matches!(&self.photo, Some((path,_)) if matches!(super::super::Probe::ext_of(path).as_str(),"png"|"apng"))
    }

    fn save_animated_other(&mut self, kind: rf_win::look::animation_save::Kind, window: &Window, cx: &mut Context<Self>) {
        if !self.can_export_animated_gif() { return; }
        let Some((path, _)) = &self.photo else { return; };
        let source = path.clone();
        let orientation = self.photo_view.orient;
        let crop = if self.photo_view.tools.mode == PhotoTool::Crop {
            let Some(crop) = self.photo_view.tools.crop else {
                self.message = Some("Select a crop rectangle first, or exit the crop tool.".into());
                cx.notify();
                return;
            };
            Some(crop)
        } else { None };
        use rf_win::look::animation_save::Kind;
        let native_16 = matches!(kind,Kind::Apng) && self.has_16bit_apng();
        let (title, label, ext) = match kind {
            Kind::Apng if native_16 => ("Save 16-bit animated PNG copy", "Animated PNG", "apng"),
            Kind::Apng => ("Save animated PNG copy (SDR)", "Animated PNG", "apng"),
            Kind::Webp => ("Save animated WebP copy (SDR)", "Animated WebP", "webp"),
        };
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let name = path.with_file_name(format!("{stem} - animated copy.{ext}")).to_string_lossy().into_owned();
        self.photo_conversion_job(source, &name, title, label, ext, window,cx, move |source,target,large| {
            if native_16 {
                let frames = rf_win::look::animation_save::save_apng16(source,target, |rgba,w,h| crop_rgba16(rgba,w,h,orientation,crop))?;
                return Ok(format!("16-bit animated PNG saved ({frames} frames). Original unchanged."));
            }
            use rf_win::look::animation_save::{WebpCompression, save_with_webp_compression};
            let prefs=crate::look::media::conversion_preferences::profile("animated-webp");
            let quality=prefs.quality(85,100);
            let compression=match prefs.lossless {
                Some(true)=>WebpCompression::Lossless,
                Some(false)=>WebpCompression::Lossy{quality},
                None=>WebpCompression::MatchSource{quality},
            };
            let frames = save_with_webp_compression(source, target, kind, large, compression, |frame| {
                copy_rgba(&frame.data, (frame.width as usize, frame.height as usize), orientation, crop)
            })?;
            Ok(format!("{label} saved ({frames} frames, SDR). Original unchanged."))
        });
    }

    fn save_animated_gif(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.can_export_animated_gif() { return; }
        let Some((path,_)) = &self.photo else { return; };
        let source = path.clone();
        let orientation = self.photo_view.orient;
        let crop = if self.photo_view.tools.mode == PhotoTool::Crop {
            let Some(crop) = self.photo_view.tools.crop else {
                self.message = Some("Select a crop rectangle first, or exit the crop tool.".into());
                cx.notify();
                return;
            };
            Some(crop)
        } else { None };
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let name = path.with_file_name(format!("{stem} - animated copy.gif")).to_string_lossy().into_owned();
        self.photo_export_job(source, &name, "Save animated GIF copy", "Animated GIF", "gif", window,cx,
            move |source,target| {
                let frames = gif_export::save(source,target,orientation,crop)?;
                Ok(format!("Animated GIF saved ({frames} frames). Original unchanged."))
            });
    }

    fn convert_photo(&mut self, format:PhotoFormat, cx:&mut Context<Self>) {
        let Some((path,Photo::Ready(source)))=&self.photo else{return;};
        if self.photo_view.tools.busy || self.photo_view.frames!=1{return;}
        let (path,source,orientation)=(path.clone(),source.clone(),self.photo_view.orient);
        let size=source.size(0);
        let shape=(size.width.0 as usize,size.height.0 as usize);
        let original=self.photo_view.metadata.map(|(w,h,_)|(w,h));
        let selection=if self.photo_view.tools.mode==PhotoTool::Crop {self.photo_view.tools.crop}else{None};
        let name=format!("{} - copy.{}",path.file_stem().unwrap_or_default().to_string_lossy(),format.ext());
        let answer=crate::look::media::dialogs::save(cx, "Save image copy", path.parent().filter(|p| p.is_absolute()).unwrap_or(Path::new(".")), &name, ("Image copy", &format!("*.{}", format.ext())), None);
        self.photo_view.tools.busy=true;
        cx.spawn(async move |this,cx| {
            let result=if let Ok(Ok(Some(mut target)))=answer.await {
                target.set_extension(format.ext());
                let _large = this.update(cx,|app,_|app.take_large_conversion()).unwrap_or(false);
                Some(cx.background_spawn(async move {
                    crate::look::media::conversion_ui::check_conversion_disk(&target)?;
                    let metadata=PhotoMetadata::read(&path);
                    let encode=|data,shape|{
                        let (rgba,w,h)=copy_rgba(data,shape,orientation,selection)?;
                        let prefs=crate::look::media::conversion_preferences::profile(format.pref_key());
                        let lossless=match format {
                            PhotoFormat::Webp=>Some(prefs.prefers_lossless(&path)),
                            PhotoFormat::Avif=>Some(prefs.lossless.unwrap_or_else(||
                                crate::look::media::formats::installed().is_some() && prefs.prefers_lossless(&path))),
                            _=>None,
                        };
                        format.encode_with(rgba,w,h,metadata.as_ref(),prefs.quality,prefs.effort,lossless)
                    };
                    let output=if let Some((w,h))=original && (w as usize,h as usize)!=shape {
                        anyhow::ensure!(u64::from(w)*u64::from(h)<=64_000_000,"Original exceeds safe export size");
                        let decoded=rf_win::look::decode::decode_picture(&path,w.max(h))?;
                        let frame=&decoded.frames.first().ok_or_else(||anyhow::anyhow!("No image pixels"))?.0;
                        anyhow::ensure!((frame.width,frame.height)==(w,h),"Could not read original pixels");
                        encode(&frame.data,(w as usize,h as usize))?
                    }else{
                        encode(source.as_bytes(0).ok_or_else(||anyhow::anyhow!("Missing pixels"))?,shape)?
                    };
                    export::write_new(&target,&output)
                }).await)
            }else{None};
            let _=this.update(cx,|this,cx| {
                this.photo_view.tools.busy=false;
                if let Some(result)=result {
                    this.message=Some(match result {
                        Ok(())=>"Converted copy saved. Original unchanged.".into(),
                        Err(error)=>format!("Could not convert image: {error}").into(),
                    });
                }
                cx.notify();
            });
        }).detach();
    }

    fn save_motion_clip(&mut self,window:&mut Window,cx:&mut Context<Self>) {
        let owner=crate::look::window::hwnd_of(window);
        let Some((path,_))=&self.photo else{return;};
        if self.photo_view.tools.busy || !path.is_absolute() || crate::look::stream::is_network(path){return;}
        let path=path.clone();
        self.photo_view.tools.busy=true;
        let source=path.clone();
        let job=cx.background_spawn(async move { motion::MotionClip::open(&source)?.bytes() });
        cx.spawn(async move |this,cx| {
            let result=match job.await {
                Ok(clip) => {
                    let name=path.with_file_name(format!("{} - motion.mp4",path.file_stem().unwrap_or_default().to_string_lossy())).to_string_lossy().into_owned();
                    let answer = cx.update(|cx| crate::look::media::dialogs::save_suggested(
                        cx, "Save embedded motion clip", Path::new(&name), ("MP4 video", "*.mp4"), owner,
                    ));
                    if let Ok(Ok(Some(mut path))) = answer.await{
                        path.set_extension("mp4");
                        Some(cx.background_spawn(async move {
                            use std::io::Write as _;
                            std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?.write_all(&clip)?;
                            Ok::<PathBuf,anyhow::Error>(path)
                        }).await)
                    }else{None}
                }
                Err(error)=>Some(Err(error)),
            };
            let _=this.update(cx,|this,cx| {
                this.photo_view.tools.busy=false;
                if let Some(result)=result {
                    this.message=Some(match result {
                        Ok(path)=>format!("Motion clip saved: {}",path.display()).into(),
                        Err(error)=>format!("Could not save motion clip: {error}").into(),
                    });
                }
                cx.notify();
            });
        }).detach();
    }

    fn open_native_hdr(&mut self,window:&Window,cx:&mut Context<Self>) {
        let Some((path,_))=&self.photo else {return;};
        if !path.is_absolute() || crate::look::stream::is_network(path) {return;}
        let path=path.clone();
        let owner = crate::look::window::hwnd_of(window);
        let job=cx.background_spawn(async move { rf_win::look::hdr_viewer::open(&path, owner as usize) });
        cx.spawn(async move |this,cx| {
            if let Err(error)=job.await {
                let _=this.update(cx,|this,cx| {
                    this.message=Some(format!("HDR: {error}").into());
                    cx.notify();
                });
            }
        }).detach();
    }

    fn confirm_print_picture(&mut self,window:&mut Window,cx:&mut Context<Self>) {
        use crate::prompt::{self,Button,Kind};
        let Some((path,_))=&self.photo else {return;};
        if !path.is_absolute() || crate::look::stream::is_network(path) {return;}
        let path=path.clone();
        let weak=cx.entity().downgrade();
        prompt::show("Print this image?",Some("Windows will print the original file, not the preview edits.".into()),None,
            vec![Button::new("Cancel",Kind::Normal,|_,_,_|Ok(())),
                 Button::new("Print",Kind::Normal,move |_,_,cx|{
                    let path=path.clone();
                    let _=weak.update(cx,|this,cx| this.print_picture(path,cx));
                    Ok(())
                 })],window,cx);
    }

    fn open_picture_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path,_)) = &self.photo else { return; };
        if !path.is_absolute() || crate::look::stream::is_network(path) { return; }
        let path = path.clone();
        let viewer = crate::look::window::hwnd_of(window);
        let (tx, answer) = futures::channel::oneshot::channel();
        rf_win::sta::run(move |fallback| {
            let owner = if viewer == 0 { fallback } else { windows::Win32::Foundation::HWND(viewer as *mut _) };
            let _ = tx.send(rf_win::shell::edit_picture_once(&path, owner));
        });
        cx.spawn(async move |this,cx| {
            if !matches!(answer.await, Ok(Ok(()))) {
                let _ = this.update(cx,|this,cx|{
                    this.message = Some("Windows could not open an image editor.".into());
                    cx.notify();
                });
            }
        }).detach();
    }

    fn print_picture(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let job = cx.background_spawn(async move { rf_win::shell::print_picture(&path) });
        cx.spawn(async move |this,cx| {
            if job.await.is_err() {
                let _ = this.update(cx,|this,cx|{
                    this.message = Some("Windows has no working Print action for this file type.".into());
                    cx.notify();
                });
            }
        }).detach();
    }

    fn save_selected_photo_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.photo_view.tools.busy || self.photo_view.frames < 2 { return; }
        let Some((path, Photo::Ready(_))) = &self.photo else { return; };
        let path = path.clone();
        let index = self.photo_view.frame_index;
        let orientation = self.photo_view.orient;
        let item = if self.photo_view.frame_pages { "page" } else { "frame" };
        let name = format!("{} - {item} {:05}.png", path.file_stem().unwrap_or_default().to_string_lossy(), index + 1);
        let name = path.with_file_name(name).to_string_lossy().into_owned();
        let viewer = crate::look::window::hwnd_of(window);
        let picked = crate::look::media::dialogs::save_suggested(
            cx, "Save selected frame or page", Path::new(&name), ("PNG image", "*.png"), viewer,
        );
        self.photo_view.tools.busy = true;
        cx.spawn(async move |this, cx| {
            let result = if let Ok(Ok(Some(mut target))) = picked.await {
                target.set_extension("png");
                Some(cx.background_spawn(async move {
                    if rf_win::look::animation_save::apng16_hint(&path) {
                        return rf_win::look::animation_save::save_apng16_png_frames(
                            &path, Some(index), |_| target.clone(),
                            |rgba,w,h| crop_rgba16(rgba,w,h,orientation,None),
                        ).map(|_| ());
                    }
                    rf_win::look::decode::visit_original_frames(&path, Some(index), |_, frame| {
                        write_png(&target, &frame.data, (frame.width as usize, frame.height as usize), orientation, None)
                    }).map(|_| ())
                }).await)
            } else { None };
            let _ = this.update(cx, |this, cx| {
                this.photo_view.tools.busy = false;
                if let Some(result) = result {
                    this.message = Some(match result {
                        Ok(()) => format!("Saved selected {item} as original-resolution PNG.").into(),
                        Err(error) => format!("Could not save selected {item}: {error}").into(),
                    });
                }
                cx.notify();
            });
        }).detach();
    }

    fn export_picture_frames(&mut self,window:&mut Window,cx:&mut Context<Self>) {
        if self.photo_view.tools.busy || self.photo_view.frames < 2 {return;}
        let Some((path,Photo::Ready(_)))=&self.photo else {return;};
        let path=path.clone();
        let orientation=self.photo_view.orient;
        // The Tools popup is still deactivating here. Anchor the modal picker directly to
        // the real viewer instead of letting GPUI infer its owner from the active HWND.
        let viewer = crate::look::window::hwnd_of(window);
        let selected = crate::look::media::dialogs::select_one(
            cx, "Choose where to export PNG frames", None, path.parent(), viewer,
        );
        self.photo_view.tools.busy=true;
        cx.spawn(async move |this,cx| {
            let result=if let Ok(Ok(Some(base))) = selected.await {
                Some(cx.background_spawn(async move {
                    let stem=path.file_stem().unwrap_or_default().to_string_lossy();
                    let mut chosen=None;
                    for index in 1..=200 {
                        let dir=base.join(if index==1 {format!("{stem} - frames")} else {format!("{stem} - frames {index}")});
                        match std::fs::create_dir(&dir) {
                            Ok(())=>{chosen=Some(dir);break;},
                            Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>(),
                            Err(e)=>return Err(e.into()),
                        }
                    }
                    let dir=chosen.ok_or_else(||anyhow::anyhow!("Could not reserve a new destination folder"))?;
                    if rf_win::look::animation_save::apng16_hint(&path) {
                        let result = rf_win::look::animation_save::save_apng16_png_frames(
                            &path, None, |index| dir.join(format!("frame-{:05}.png", index + 1)),
                            |rgba,w,h| crop_rgba16(rgba,w,h,orientation,None),
                        );
                        if result.is_err() { let _ = std::fs::remove_dir(&dir); }
                        return result;
                    }
                    let mut written = Vec::new();
                    let result = rf_win::look::decode::visit_original_frames(&path, None, |index, image| {
                        let destination = dir.join(format!("frame-{:05}.png", index + 1));
                        write_png(&destination, &image.data, (image.width as usize, image.height as usize), orientation, None)?;
                        written.push(destination);
                        Ok(())
                    });
                    if result.is_err() {
                        for path in written { let _ = std::fs::remove_file(path); }
                        let _ = std::fs::remove_dir(dir);
                    }
                    result
                }).await)
            } else {None};
            let _=this.update(cx,|this,cx|{
                this.photo_view.tools.busy=false;
                if let Some(result)=result {
                    this.message=Some(match result {
                        Ok(count)=>format!("Exported {count} PNG frames into a new folder.").into(),
                        Err(error)=>format!("Could not finish exporting frames: {error}").into(),
                    });
                }
                cx.notify();
            });
        }).detach();
    }

    fn confirm_recycle_photo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::prompt::{self, Button, Kind};
        let Some((path,_)) = &self.photo else { return; };
        if !path.is_absolute() || crate::look::stream::is_network(path) { return; }
        let target = path.clone();
        let name = crate::look::viewers::file_name(path);
        self.photo_view.tools.slideshow = None;
        let weak = cx.entity().downgrade();
        prompt::show("Move image to Recycle Bin?",Some(format!("{name} can be restored from the Recycle Bin.").into()),None,
            vec![Button::new("Cancel",Kind::Normal,|_,_,_| Ok(())),
                 Button::new("Move to Recycle Bin",Kind::Danger,move |_,_,cx| {
                     let target=target.clone();
                     let _=weak.update(cx,|this,cx| this.recycle_photo(target,cx));
                     Ok(())
                 })],window,cx);
    }

    fn recycle_photo(&mut self, target: PathBuf, cx: &mut Context<Self>) {
        let path = target.clone();
        let next = self.adjacent_photo(&target,true).or_else(|| self.adjacent_photo(&target,false));
        let job = cx.background_spawn(async move { rf_win::fileops::delete(&[path], false) });
        cx.spawn(async move |this,cx| {
            let result = job.await;
            let _ = this.update(cx,|this,cx| {
                if matches!(result,Ok(true)) && !target.exists() {
                    this.library.recent.retain(|path| path != &target);
                    this.sync_home_rows();
                    this.save_library();
                    if this.photo.as_ref().is_some_and(|(path,_)| path == &target) {
                        this.photo_view.clear_siblings();
                        if let Some(next)=next { this.open_photo(next,cx); }
                        else { this.photo_view.tools.close_pending = true; }
                    }
                } else { this.message=Some("Image was not moved to the Recycle Bin.".into()); }
                cx.notify();
            });
        }).detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::motion::{motion_video_length,valid_motion_mp4};

    #[test]
    fn crop_coordinates_are_order_independent() {
        assert_eq!(crop_pixels(Some(((0.75,0.5),(0.25,0.25))),400,200),Some([100,50,300,100]));
        assert!(crop_pixels(Some(((0.5,0.5),(0.5,0.5))),400,200).is_none());
    }
    #[test]
    fn inspection_colors_do_not_change_alpha_except_for_alpha_view() {
        assert_eq!(PhotoChannels::RedGreen.display([10,30,80,120],false),[0,30,80,120]);
        assert_eq!(PhotoChannels::All.display([10,30,80,120],true),[245,225,175,120]);
        assert_eq!(PhotoChannels::Alpha.display([10,30,80,120],false),[120,120,120,255]);
    }

    #[test]
    fn native_exports_round_trip() {
        for format in [PhotoFormat::Png,PhotoFormat::Jpeg,PhotoFormat::Webp,PhotoFormat::Tiff,PhotoFormat::Bmp] {
            let output=format.encode(vec![200,35,75,255,255,0,0,128],2,1,None).unwrap();
            let decoded=image::load_from_memory(&output).unwrap().into_rgba8();
            assert_eq!(decoded.dimensions(),(2,1));
            if !matches!(format,PhotoFormat::Jpeg|PhotoFormat::Bmp) {
                assert_eq!(decoded.get_pixel(1,0).0,[255,0,0,128]);
            }
        }
    }

    #[test]
    fn motion_metadata_requires_video_and_box_boundaries() {
        assert_eq!(motion_video_length("<rdf:Description GCamera:MicroVideoOffset='35'/>"), Some(35));
        assert_eq!(motion_video_length("<Container:Item Item:Mime=\"video/mp4\" Item:Length='1234'/>"), Some(1234));
        assert_eq!(motion_video_length("<Container:Item Item:Mime=\"image/jpeg\" Item:Length='1234'/>"), None);
        let mut clip=Vec::new();
        for tag in [b"ftyp", b"moov", b"mdat"] {
            clip.extend_from_slice(&12u32.to_be_bytes());
            clip.extend_from_slice(tag);
            clip.extend_from_slice(&[0;4]);
        }
        assert!(valid_motion_mp4(&clip));
        clip.pop();
        assert!(!valid_motion_mp4(&clip));
    }

    #[test]
    fn picker_formats_alpha_only_when_needed() {
        assert_eq!(hex([255,4,0,255]),"#FF0400");
        assert_eq!(hex([255,4,0,128]),"#FF040080");
    }
}

