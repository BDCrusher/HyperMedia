use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::assets::IconName as L;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable, h_flex};
use gpui_kit::*;

use crate::fluent_menu::{self, ButtonAnchor, Item, MenuIcon};

use super::{icons, pages::SongSort};
use super::view::{icon_button, press_button};
use super::playback::LoopPoint;
use super::music::Visual;
use super::Repeat;
use crate::look::viewers::video::{VideoScale, clock};
use super::{FileKind, MediaApp, Page, file_kind};

#[derive(Clone)]
pub(super) enum Target {
    Recent(PathBuf),
    Queue(usize),
    Playlist(usize),
    PlaylistTrack(usize, usize),
    Unavailable,
}

#[derive(Clone)]
pub(super) enum Menu {
    Open { append: bool },
    Playlist { save_queue: bool },
    Sort { albums: bool },
    Genre,
    Item { target: Target, index: usize, scope: Page },
    Playback { compact: bool },
    Tracks,
    MusicThemes,
    QueuePlaylists(QueueSource),
    SelectedLibraryTracks(Page),
    HiddenHome,
    SelectedPlaylistTracks(usize),
    PhotoTools(PathBuf),
}

#[derive(Clone, Copy)]
pub(super) enum QueueSource {
    All,
    Selected,
    Row(usize),
}

#[derive(Clone)]
enum Command {
    Pick(bool),
    PickFolder(bool),
    PickUrl(bool),
    ShowCast,
    Play(Target),
    TogglePlay,
    Enqueue(PathBuf),
    QueuePlaylist(QueueSource, Option<usize>),
    SaveFilePlaylist(PathBuf, Option<usize>),
    SaveSelectedLibraryTracks(Page, Option<usize>),
    SaveSelectedPlaylistTracks(usize, Option<usize>),
    PlayNextFile(PathBuf),
    FileAction(FileAction, PathBuf),
    Properties(PathBuf),
    NativePhoto(PathBuf),
    PhotoFocus,
    ConversionLimits,
    PhotoAction(super::photo_view::PhotoAction),
    QueueRemove(usize),
    QueueNext(usize),
    QueueMove(usize, isize),
    PlaylistImport,
    PlaylistRename(usize),
    PlaylistDuplicate(usize),
    PlaylistExport(usize),
    PlaylistDelete(usize),
    PlaylistRemoveTrack(usize, usize),
    PlaylistMoveTrack(usize, usize, isize),
    Sort(SongSort),
    FilterGenre(Option<String>),
    MusicVisual(Visual),
    Select { scope: Page, index: usize },
    HideHome(PathBuf),
    RestoreHome(Option<PathBuf>),
    Fullscreen,
    CompactVideo,
    PickSubtitle,
    CaptionLanguage(Option<String>),
    Subtitle(Option<PathBuf>),
    EmbeddedSubtitle(usize),
    AudioTrack(usize),
    Chapter(usize),
    SkipChapter(bool),
    ShiftSync { captions: bool, delta: Option<i32> },
    SetLoop(LoopPoint),
    Repeat(Repeat),
    Scale(VideoScale),
    Speed(f64),
    CustomSpeed,
    CustomScale,
    SaveFrame,
    ExportStill(super::video_still_export::VideoStillFormat),
    ExportAnimation(super::video_animation_export::AnimationFormat),
    StepFrame(bool),
    Export(PathBuf, &'static str),
}

#[derive(Clone, Copy)]
enum FileAction { OpenWith, Reveal }

impl FileAction {
    fn execute(self, path: &std::path::Path) -> anyhow::Result<()> {
        match self {
            Self::OpenWith => rf_win::shell::open_with(path),
            Self::Reveal => rf_win::shell::reveal_in_explorer(path),
        }
    }

    fn failure(self) -> &'static str {
        match self {
            Self::OpenWith => "Windows couldn't show Open with for this file.",
            Self::Reveal => "Windows couldn't show this file in Explorer.",
        }
    }
}

type Glyph = Option<L>;

fn unavailable(label: &'static str, glyph: impl Into<Glyph>) -> Item {
    Item::action(label, menu_icon(glyph), |_, _| {}).enabled(false)
}

fn menu_icon(glyph: impl Into<Glyph>) -> MenuIcon {
    glyph.into().map_or(MenuIcon::None, |icon| {
        icons::system_code(icon).map_or(MenuIcon::Lucide(icon), MenuIcon::WindowsGlyph)
    })
}

fn item(label: impl Into<SharedString>, glyph: impl Into<Glyph>, action: Command, app: &Entity<MediaApp>) -> Item {
    use super::{formats::JxlExport as J,photo_view::PhotoAction as A};
    let label:SharedString=label.into();
    let key=match &action {
        Command::Export(_,ext)=>Some(*ext),
        Command::PhotoAction(A::Convert(format))=>Some(format.pref_key()),
        Command::PhotoAction(A::SaveCopy)=>Some("still-png"),
        Command::PhotoAction(A::SaveJxl(J::Lossless))=>Some("jxl-still"),
        Command::PhotoAction(A::SaveJxl(J::Progressive))=>Some("jxl-progressive"),
        Command::PhotoAction(A::SaveJxl(J::Timed))=>Some("jxl-animation"),
        Command::PhotoAction(A::SaveAnimatedGif)=>Some("animated-gif"),
        Command::PhotoAction(A::SaveAnimatedOther(rf_win::look::animation_save::Kind::Apng))=>Some("animated-apng"),
        Command::PhotoAction(A::SaveAnimatedOther(rf_win::look::animation_save::Kind::Webp))=>Some("animated-webp"),
        _=>None,
    };
    let app=app.downgrade();
    let normal=app.clone();
    let row=Item::action(label.clone(),menu_icon(glyph), move |window,cx|{
        let _=normal.update(cx,|app,cx|app.run_menu(action.clone(),window,cx));
    });
    if let Some(key)=key{
        row.hint("Shift+click").shift_action(move |window,cx|{
            let _=app.update(cx,|app,cx|app.conversion_defaults(key,label.as_ref(),window,cx));
        })
    }else{row}
}

fn file_actions(path: Option<&std::path::Path>, app: &Entity<MediaApp>) -> Vec<Item> {
    let path = path.filter(|path| !crate::look::stream::is_network(path));
    let mut items: Vec<_> = [
        (FileAction::OpenWith, "Open with", L::ExternalLink),
        (FileAction::Reveal, "Show in File Explorer", L::FolderOpen),
    ].into_iter().map(|(kind, label, icon)| match path {
        Some(path) => item(label, icon, Command::FileAction(kind, path.to_path_buf()), app),
        None => unavailable(label, icon),
    }).collect();
    items.push(match path {
        Some(path) => item("Properties", L::Info, Command::Properties(path.to_path_buf()), app),
        None => unavailable("Properties", L::Info),
    });
    items
}

fn exports(path: &std::path::Path, app: &Entity<MediaApp>) -> Vec<Item> {
    let formats: &[(&str, &str)] = match file_kind(path) {
        FileKind::Image => &[("PNG", "png"), ("JPEG", "jpg"), ("WebP", "webp"), ("JPEG XL (still)", "jxl")],
        FileKind::Music => &[("FLAC", "flac"), ("Opus", "opus"), ("MP3", "mp3"), ("WAV", "wav"), ("M4A (AAC)", "m4a")],
        FileKind::Video => &[("MP4 (H.264 + AAC, up to 1080p)", "mp4"), ("WebM (no re-encode)", "webm-copy"), ("WebM (AV1, FFmpeg)", "webm"), ("MP4 (AV1 + AAC, up to 1080p)", "mp4-av1")],
    };
    let mut actions: Vec<_>=formats.iter().map(|&(label, ext)| item(label, None, Command::Export(path.to_path_buf(), ext), app)).collect();
    let source_ext = super::Probe::ext_of(path);
    let aac_copy = matches!(source_ext.as_str(), "mp4" | "m4a" | "mov" | "m4v");
    let opus_copy = matches!(source_ext.as_str(), "mkv" | "webm" | "mka" | "mk3d");
    if file_kind(path) == FileKind::Video {
        let mut audio: Vec<_> = [
            ("M4A (AAC)", "m4a"), ("FLAC", "flac"), ("WAV", "wav"), ("MP3", "mp3"),
        ].into_iter().map(|(label, ext)| item(label, None, Command::Export(path.to_path_buf(), ext), app)).collect();
        if aac_copy {
            audio.insert(0,item("M4A (keep original AAC)",None,Command::Export(path.to_path_buf(),"aac-copy"),app));
        }
        if opus_copy {
            audio.insert(0,item("Opus (keep original audio)",None,Command::Export(path.to_path_buf(),"opus-copy"),app));
        }
        actions.push(Item::sub("Extract audio", menu_icon(L::AudioLines), audio));
        actions.push(item("MKV (copy all tracks, FFmpeg)",None,Command::Export(path.to_path_buf(),"mkv-copy"),app));
        actions.push(item("MKV (convert text subtitles, FFmpeg)",None,Command::Export(path.to_path_buf(),"mkv-text"),app));
        actions.push(item("MP4 (AV1 software, FFmpeg)",None,Command::Export(path.to_path_buf(),"mp4-av1-software"),app));
    } else if file_kind(path) == FileKind::Music && aac_copy {
        actions.push(item("M4A (keep original AAC)",None,Command::Export(path.to_path_buf(),"aac-copy"),app));
    }
    if file_kind(path)==FileKind::Music && opus_copy {
        actions.push(item("Opus (keep original audio)",None,Command::Export(path.to_path_buf(),"opus-copy"),app));
    }
    if file_kind(path)==FileKind::Music && matches!(source_ext.as_str(),"opus"|"ogg") {
        actions.push(item("WebM (keep Opus audio)",None,Command::Export(path.to_path_buf(),"webm-opus"),app));
    }
    actions
}

impl Menu {
    fn items(&self, window: &Window, cx: &App, app: &Entity<MediaApp>) -> Vec<Item> {
        let view = app.read(cx);
        let can_save = view.library_loaded && !view.order.is_empty();
        match self {
            Self::PhotoTools(path) => {
                use super::photo_view::{PhotoAction as A, PhotoScale as Z, PhotoChannels as C, PhotoFormat as F, PhotoSort as S, GallerySize as G, GalleryLayout as GL};
                let action = |label, glyph, which| item(label,glyph,Command::PhotoAction(which),app);
                let local=path.is_absolute() && !crate::look::stream::is_network(path);
                let gain_map=local && view.photo_view.color.as_ref().is_some_and(|c| c.has_jpeg_gain_map());
                let jxl_gain=local && view.photo_view.color.as_ref().is_some_and(|c| c.has_jxl_gain_map());
                let tagged_bmff=local && view.photo_view.color.as_ref().is_some_and(|c| c.has_tagged_bmff_hdr());
                let bmff_supported=tagged_bmff && (rf_win::look::hdr_avif::available()
                    || view.photo_view.color.as_ref().is_some_and(|c|c.native_hdr_avif()));
                let hdr_motion=local && view.photo_view.frames>1
                    && view.photo_view.color.as_ref().is_some_and(|c|c.has_jxl_animation_hdr());
                let reconstruct_hdr=local && view.is_reconstructed_hdr_source();
                let (channels,invert)=view.photo_filter();
                let (sort,descending)=view.photo_sort();
                let prefs=view.photo_preferences();
                let (hide_toolbar,frameless)=view.photo_chrome();

                let mut file=vec![
                    action("Print original",L::Monitor,A::Print).enabled(local),
                    action("Recycle image",L::Trash,A::Recycle).enabled(local),
                ];
                if local {
                    file.push(Item::Separator);
                    file.extend(file_actions(Some(path),app));
                }
                file.extend([Item::Separator,action("Exit DirectLook",L::X,A::Exit)]);

                let still=view.photo_view.frames==1;
                let multiple=view.photo_view.frames>1;
                let is_jxl=super::Probe::ext_of(path)=="jxl";
                let mut save=Vec::new();
                if still {
                    save.push(action("Save PNG copy",L::Download,A::SaveCopy));
                } else if multiple {
                    save.push(action(if view.photo_view.frame_pages {"Save current page as PNG"} else {"Save current frame as PNG"},L::Download,A::SaveFrame));
                }
                if view.can_save_photo_original() {
                    save.push(action("Save edits to original",L::Save,A::SaveOriginal));
                }
                let mut still_formats=Vec::new();
                if still {
                    still_formats.extend([
                        ("JPEG",F::Jpeg),("WebP",F::Webp),(if super::formats::installed().is_some() {"AVIF"} else {"AVIF (lossy without FFmpeg)"},F::Avif),("TIFF",F::Tiff),
                        ("Bitmap (BMP)",F::Bmp),("GIF (still image)",F::Gif),("Windows icon (ICO)",F::Ico),
                    ].into_iter().map(|(label,fmt)|action(label,L::Download,A::Convert(fmt))));
                }
                let mut animated_formats=Vec::new();
                if view.can_export_animated_gif() {
                    animated_formats.extend([
                        ("GIF", A::SaveAnimatedGif),
                        (if view.has_16bit_apng() { "Animated PNG (lossless 16-bit)" } else { "Animated PNG (lossless SDR)" }, A::SaveAnimatedOther(rf_win::look::animation_save::Kind::Apng)),
                        ("Animated WebP (SDR)", A::SaveAnimatedOther(rf_win::look::animation_save::Kind::Webp)),
                    ].into_iter().map(|(label,which)|action(label,L::Download,which)));
                }
                let mut advanced=Vec::new();
                if local && still && view.photo_view.color.as_ref().is_some_and(|c| c.png_16bit_copy_supported()) {
                    let hdr=view.photo_view.color.as_ref().is_some_and(|c|c.hdr_png_copy_supported());
                    advanced.push(action(if hdr {"16-bit HDR PNG copy"} else {"16-bit PNG copy"},L::Download,A::SaveHdrCopy));
                }
                if reconstruct_hdr && view.can_export_reconstructed_hdr_png() {
                    advanced.push(action("Reconstructed HDR PNG",L::Download,A::SaveGainMapHdr));
                }
                if view.can_export_float_exr() {
                    advanced.push(action("Flattened Float32 OpenEXR",L::Download,A::SaveFloatExr));
                }
                if view.can_copy_exr_exactly() {
                    advanced.push(action("Exact OpenEXR copy (all layers)",L::Copy,A::CopyExactExr));
                }
                if view.can_optimize_png() {
                    advanced.push(action("Losslessly optimize PNG",L::RefreshCw,A::OptimizePng));
                }
                let mut jpeg_xl_tools=Vec::new();
                if local {
                    use super::formats::JxlExport as J;
                    // The normal encodes belong with other formats; source-specific
                    // editing and extraction belong in the JPEG XL submenu.
                    if view.can_export_jxl(J::Lossless) {
                        still_formats.push(action("JPEG XL",L::Download,A::SaveJxl(J::Lossless)));
                    }
                    if view.can_export_jxl(J::Progressive) {
                        still_formats.push(action("JPEG XL (progressive if lossy)",L::Download,A::SaveJxl(J::Progressive)));
                    }
                    if view.can_export_jxl(J::Timed) {
                        animated_formats.push(action("JPEG XL (animated, from original)",L::Download,A::SaveJxl(J::Timed)));
                    }
                    if view.can_configure_jxl() {
                        if is_jxl {jpeg_xl_tools.push(action("Encoder settings…",L::Save,A::ConfigureJxl));}
                        else {still_formats.push(action("JPEG XL encoder settings…",L::Save,A::ConfigureJxl));}
                    }
                    if is_jxl {
                        for (label,mode) in [("Recover original JPEG exactly",J::RecoverJpeg),("Save exact JPEG XL copy",J::Exact)] {
                            if view.can_export_jxl(mode) {jpeg_xl_tools.push(action(label,L::Download,A::SaveJxl(mode)));}
                        }
                        let metadata=[
                            ("Embedded EXIF",J::Exif),("Embedded XMP",J::Xmp),("Embedded JUMBF",J::Jumbf),
                            ("Embedded color profile",J::Icc),("Embedded preview as PNG",J::Preview),
                            ("Embedded preview as Float32 TIFF",J::PreviewFloat),("Generate embedded preview",J::CreatePreview),
                        ].into_iter().filter(|(_,mode)|view.can_export_jxl(*mode))
                            .map(|(label,mode)|action(label,L::Download,A::SaveJxl(mode))).collect::<Vec<_>>();
                        if !metadata.is_empty() {jpeg_xl_tools.push(Item::sub("Metadata and embedded preview",menu_icon(L::Info),metadata));}
                        let mut layers=Vec::new();
                        if view.can_resize_jxl() {
                            layers.push(action("Resize a JPEG XL copy…",L::Download,A::ResizeJxl));
                        }
                        if view.can_use_jxl_plane_sidecar() {
                            layers.push(action("Export original data planes",L::Download,A::ExportJxlPlaneSidecar));
                            layers.push(action("Apply native plane sidecar…",L::FolderOpen,A::ApplyJxlPlaneSidecar));
                        }
                        if view.can_save_jxl_uint_tiff() {
                            layers.push(action(if view.jxl_uint_crop_active() {"Save crop as exact integer TIFF"} else {"Exact integer TIFF (25–31-bit)"},L::Download,A::SaveJxlUintTiff));
                        }
                        if view.can_save_jxl_wide() {
                            layers.push(action(if view.jxl_uint_crop_active() {"Save crop, preserving layers"} else {"Save exact copy, preserving layers"},L::Download,A::SaveJxlWide));
                        }
                        if view.can_save_jxl_viewport() {
                            layers.push(action("Rendered crop (flattens frames)",L::Download,A::SaveJxlRenderedCrop));
                            layers.push(action("Viewport crop (keeps outside pixels)",L::Download,A::SaveJxlViewport));
                        }
                        if view.can_save_composed_jxl() {
                            layers.push(action(if multiple {"Lossless copy from original frames"} else {"Lossless copy from original pixels"},L::Download,A::SaveComposedJxl));
                        }
                        if view.can_save_jxl_orientation_edit() {
                            layers.push(action("Save rotated/flipped copy, preserving layers",L::Download,A::SaveJxlOrientationEdit));
                        }
                        if view.can_export_float_jxl_frame() {
                            layers.push(action("Current frame as Float32 OpenEXR",L::Download,A::SaveFloatJxlAnimationFrame));
                            layers.push(action("Float32 OpenEXR sequence + timing",L::Download,A::SaveFloatJxlSequence));
                        }
                        if !layers.is_empty() {jpeg_xl_tools.push(Item::sub("Layers and precision",menu_icon(L::Layers),layers));}
                    }
                    // The generic FFmpeg image route is a still-image export. Never
                    // offer it as a conversion of an animated original.
                    if still && super::formats::installed().is_some() {
                        advanced.push(Item::sub("Convert original with FFmpeg",menu_icon(L::Download),exports(path,app)));
                    }
                }
                for (label,options) in [("Save an animated copy",animated_formats),("Convert and save a copy",still_formats),("JPEG XL tools",jpeg_xl_tools),("Advanced export",advanced)] {
                    if !options.is_empty() {save.push(Item::sub(label,menu_icon(L::Download),options));}
                }

                let mut inspection=vec![
                        action("Color picker",L::Crosshair,A::Color),
                        action("Invert colors",L::Image,A::Invert).checked(invert),
                        Item::sub("Visible color channels",menu_icon(L::Image),[
                            ("All (RGB)",C::All),("Red",C::Red),("Green",C::Green),("Blue",C::Blue),
                            ("Alpha",C::Alpha),("Red + green",C::RedGreen),("Red + blue",C::RedBlue),("Green + blue",C::GreenBlue),
                        ].into_iter().map(|(name,mode)|action(name,L::Image,A::Channels(mode)).checked(channels==mode)).collect()),
                        action(
                            if view.photo_view.color.as_ref().and_then(|c|c.jxl()).is_some() { "JPEG XL source metadata" }
                            else { "Image metadata (EXIF)" },
                            L::Info,A::Metadata
                        ),
                        action(
                            if hdr_motion { "HDR animation preview" }
                            else if gain_map { "HDR preview controls (JPEG gain map)" }
                            else if jxl_gain { "HDR preview controls (JPEG XL gain map)" }
                            else if bmff_supported { "HDR preview controls (AVIF / HEIF)" }
                            else if tagged_bmff { "HDR preview controls (FFmpeg required)" }
                            else { "HDR preview controls (PNG / OpenEXR / JXL)" },
                            L::Monitor,A::NativeHdr
                        ).enabled(local && (gain_map || bmff_supported || matches!(super::Probe::ext_of(path).as_str(), "png" | "exr" | "jxl"))),
                ];
                if let Some(jxl)=view.photo_view.color.as_ref().and_then(|c|c.jxl()) {
                    if !jxl.extras.is_empty() {
                        let mut planes=vec![action("Back to image",L::Image,A::JxlPlane(None))
                            .checked(view.photo_view.jxl_plane.is_none())];
                        planes.extend(jxl.extras.iter().enumerate().map(|(index,extra)|
                            item(extra.label.clone(),L::Image,Command::PhotoAction(A::JxlPlane(Some(index))),app)
                                .enabled(local && extra.preview_supported && view.photo_view.frame_index < 2048)
                                .checked(view.photo_view.jxl_plane.as_ref().is_some_and(|(i,_,_)|*i==index))));
                        if view.can_invert_jxl_plane() {
                            planes.push(Item::Separator);
                            planes.push(action("Invert selected native plane in a copy…", L::Save, A::InvertJxlPlane));
                        }
                        inspection.push(Item::sub(
                            "JPEG XL data planes",
                            menu_icon(L::Image),planes));
                    }
                }

                let mut menu=vec![
                    Item::sub("File",menu_icon(L::FolderOpen),file),
                    Item::sub("Clipboard",menu_icon(L::ClipboardPaste),vec![
                        action("Copy image pixels",L::Copy,A::CopyImage),
                        action("Copy image file",L::Copy,A::CopyFile(false)).enabled(local),
                        action("Cut image file",L::Scissors,A::CopyFile(true)).enabled(local),
                        action("Open image from clipboard",L::ClipboardPaste,A::PasteImage),
                    ]),
                    Item::sub("Edit image",menu_icon(L::Crop),vec![
                        action("Crop tool",L::Crop,A::Crop),
                        action("Resize and save PNG copy",L::Maximize2,A::Resize).enabled(view.photo_view.frames==1),
                        action("Rotate left",L::RotateCcw,A::RotateLeft),
                        action("Rotate right",L::RotateCw,A::RotateRight),
                        action("Flip horizontally",L::ArrowLeftRight,A::FlipH),
                        action("Flip vertically",L::ArrowUpDown,A::FlipV),
                        action("Edit in Windows image editor",L::Pencil,A::Edit).enabled(local),
                    ]),
                    Item::sub("Save and export",menu_icon(L::Save),save),
                    item("Conversion limits…",L::Settings,Command::ConversionLimits,app),
                    Item::Separator,
                    Item::sub("Color and inspection",menu_icon(L::Crosshair),inspection),
                    Item::sub("Gallery",menu_icon(L::Images),vec![
                        action("Toggle gallery",L::Images,A::Gallery),
                        action("Focus gallery / return to viewer",L::Images,A::FocusGallery),
                        Item::sub("Thumbnail size",menu_icon(L::Images),[
                            ("Compact",G::Compact),("Standard",G::Standard),("Large",G::Large),
                        ].into_iter().map(|(label,size)| action(label,L::Images,A::GallerySize(size)).checked(prefs.gallery_size==size)).collect()),
                        Item::sub("Gallery position",menu_icon(L::Images),[
                            ("Bottom",GL::Bottom),("Top",GL::Top),("Left",GL::Left),("Right",GL::Right),
                        ].into_iter().map(|(label,layout)| action(label,L::Images,A::GalleryLayout(layout)).checked(prefs.gallery_layout==layout)).collect()),
                        action("Show thumbnail filenames",L::Images,A::GalleryFilenames).checked(prefs.filenames),
                        action("Show gallery in fullscreen",L::Images,A::GalleryFullscreen).checked(prefs.fullscreen_gallery),
                        Item::sub("Sort folder gallery",menu_icon(L::Images),vec![
                            action("Name (Explorer order)",L::Image,A::Sort(S::Name,descending)).checked(sort==S::Name),
                            action("Date modified",L::Image,A::Sort(S::Modified,descending)).checked(sort==S::Modified),
                            action("File size",L::Image,A::Sort(S::Size,descending)).checked(sort==S::Size),
                            action("File type",L::Image,A::Sort(S::Type,descending)).checked(sort==S::Type),
                            action("Reverse order",L::ArrowUpDown,A::Sort(sort,!descending)).checked(descending),
                        ]),
                        action("Copy selected gallery files",L::Copy,A::CopyGallery(false)).enabled(view.photo_gallery_selection_count()>0),
                        action("Cut selected gallery files",L::Scissors,A::CopyGallery(true)).enabled(view.photo_gallery_selection_count()>0),
                    ]),
                    Item::sub("Browse and slideshow",menu_icon(L::Images),vec![
                        action("Previous image",L::ArrowLeft,A::Previous),
                        action("Next image",L::ArrowRight,A::Next),
                        action("First image",L::ArrowLeft,A::First),
                        action("Last image",L::ArrowRight,A::Last),
                        action("Go to image number",L::Search,A::GoTo),
                        action("Reload image",L::RefreshCw,A::Reload),
                        Item::Separator,
                        action(if view.photo_slideshow_active() {"Stop slideshow"} else {"Start slideshow"},L::Monitor,A::Slideshow),
                        action("Pause or resume slideshow",L::Pause,A::ToggleShowPause).enabled(view.photo_slideshow_active()),
                        Item::sub("Slideshow interval",menu_icon(L::Monitor),[
                            ("1 second",1),("3 seconds",3),("5 seconds",5),("10 seconds",10),("30 seconds",30),
                        ].into_iter().map(|(label,seconds)| action(label,L::Monitor,A::SlideshowInterval(seconds)).checked(prefs.slideshow_secs==seconds))
                            .chain([Item::Separator, action("Custom interval…",L::Monitor,A::SlideshowCustomInterval)]).collect()),
                        action("Loop slideshow",L::RefreshCw,A::SlideshowLoop).checked(prefs.slideshow_loop),
                        action("Show slideshow countdown",L::Monitor,A::SlideshowCountdown).checked(prefs.slideshow_countdown),
                    ]),
                    Item::sub("Zoom and fit",menu_icon(L::ZoomIn),vec![
                        action("Zoom in",L::ZoomIn,A::ZoomIn),
                        action("Zoom out",L::ZoomOut,A::ZoomOut),
                        action("Set zoom percentage",L::ZoomIn,A::CustomZoom),
                        action("Actual pixels",L::Square,A::Scale(Z::Actual)),
                        action("Toggle zoom lock",L::Square,A::LockZoom),
                        Item::sub("Fit modes",menu_icon(L::Maximize2),vec![
                            action("Auto fit (no upscaling)",L::Maximize2,A::Scale(Z::Auto)),
                            action("Fit to view",L::Maximize2,A::Scale(Z::Fit)),
                            action("Fill view",L::Maximize2,A::Scale(Z::Fill)),
                            action("Fit width",L::Maximize2,A::Scale(Z::Width)),
                            action("Fit height",L::Maximize2,A::Scale(Z::Height)),
                        ]),
                        Item::sub("Interpolation",menu_icon(L::ZoomIn),vec![
                            action("Smooth (default)",L::ZoomIn,A::PhotoSampling(super::photo_view::PhotoSampling::Smooth)).checked(view.photo_sampling()==super::photo_view::PhotoSampling::Smooth),
                            action("Nearest (pixel art)",L::ZoomIn,A::PhotoSampling(super::photo_view::PhotoSampling::Nearest)).checked(view.photo_sampling()==super::photo_view::PhotoSampling::Nearest),
                        ]),
                    ]),
                    Item::sub("Window and display",menu_icon(L::Monitor),vec![
                        item("Fullscreen / windowed", L::Maximize, Command::PhotoFocus, app),
                        action(if view.photo_projector_open() {"Close projector"} else {"Open projector"},L::Monitor,A::Projector),
                        action("Fit window to image / restore",L::Maximize,A::WindowFit),
                        action("Frameless view (F10 / Esc)",L::Square,A::Frameless).checked(frameless),
                        action("Hide toolbar buttons (T)",L::Settings,A::ToggleToolbar).checked(hide_toolbar),
                        action("Checkerboard",L::LayoutGrid,A::Checkerboard),
                        Item::sub("Canvas background",menu_icon(L::LayoutGrid),[
                            ("App theme",None),("Black",Some(0)),("Dark gray",Some(0x222222)),
                            ("Neutral gray",Some(0x808080)),("White",Some(0xffffff)),
                        ].into_iter().map(|(name,color)|action(name,L::Square,A::CanvasColor(color)).checked(view.photo_background()==color)).collect()),
                    ]),
                ];
                if view.photo_view.frames>1 {
                    menu.push(Item::sub("Frames and pages",menu_icon(L::Images),vec![
                        action(if view.photo_view.frames_paused { "Resume animation" } else { "Pause animation" },
                            if view.photo_view.frames_paused { L::Play } else { L::Pause }, A::ToggleFrames)
                            .enabled(!view.photo_view.frame_pages),
                        action(if view.photo_view.frame_pages { "Previous page" } else { "Previous frame" },L::ArrowLeft,A::PreviousFrame),
                        action(if view.photo_view.frame_pages { "Next page" } else { "Next frame" },L::ArrowRight,A::NextFrame),
                        action(if view.photo_view.frame_pages { "Save selected page as PNG" } else { "Save selected frame as PNG" },L::Save,A::SaveFrame),
                        action(if view.photo_view.frame_pages { "Export all pages as PNGs" } else { "Export animation frames" },L::Download,A::ExportFrames),
                    ]));
                }
                if view.photo_view.motion_candidate {
                    menu.push(Item::sub("Motion Photo",menu_icon(L::Play),vec![
                        action(if view.motion_photo_playing() {"Return to still image"} else {"Play Motion Photo"},L::Play,A::PlayMotionClip),
                        action("Save embedded motion clip",L::Download,A::MotionClip),
                    ]));
                }
                menu.extend([Item::Separator,Item::sub("Customize",menu_icon(L::Settings),vec![
                    action("Customize toolbar",L::Settings,A::ToolbarSettings),
                    action("Customize viewer controls",L::Settings,A::Controls),
                ])]);
                menu
            }

            Self::Open { append } => vec![
                item(if *append { "Add files" } else { "Open files" }, L::FolderOpen, Command::Pick(*append), app),
                item(if *append { "Add folder" } else { "Open folder" }, L::Folder, Command::PickFolder(*append), app),
                item(if *append { "Add URL" } else { "Open URL" }, L::Globe, Command::PickUrl(*append), app),
                Item::Separator,
                item("Conversion limits…",L::Settings,Command::ConversionLimits,app),
            ],
            Self::HiddenHome => {
                let mut out=vec![item("Show all hidden items",L::RefreshCw,Command::RestoreHome(None),app).enabled(view.library_loaded)];
                if !view.library.hidden_home.is_empty(){out.push(Item::Separator);}
                out.extend(view.library.hidden_home.iter().map(|path| {
                    let title=crate::look::viewers::file_name(path);
                    item(format!("Show {title}"),L::Plus,Command::RestoreHome(Some(path.clone())),app).enabled(view.library_loaded)
                }));
                out
            }
            Self::SelectedLibraryTracks(scope) => {
                let enabled = view.library_loaded && !view.selected_library_paths(*scope).is_empty();
                let mut out = vec![item("Create new playlist", L::Plus,
                    Command::SaveSelectedLibraryTracks(*scope, None), app).enabled(enabled)];
                if !view.library.playlists.is_empty() {
                    out.push(Item::Separator);
                    out.extend(view.library.playlists.iter().enumerate()
                        .map(|(i, playlist)| item(playlist.name.clone(), L::ListMusic,
                            Command::SaveSelectedLibraryTracks(*scope, Some(i)), app).enabled(enabled)));
                }
                out
            }
            Self::SelectedPlaylistTracks(source) => {
                let enabled = view.library_loaded && !view.selected_playlist_paths(*source).is_empty();
                let mut out = vec![item("Create new playlist", L::Plus,
                    Command::SaveSelectedPlaylistTracks(*source, None), app).enabled(enabled)];
                if view.library.playlists.len() > 1 {
                    out.push(Item::Separator);
                    out.extend(view.library.playlists.iter().enumerate().filter(|(i, _)| i != source)
                        .map(|(i, playlist)| item(playlist.name.clone(), L::ListMusic,
                            Command::SaveSelectedPlaylistTracks(*source, Some(i)), app).enabled(enabled)));
                }
                out
            }
            Self::Playlist { save_queue: false } => vec![item("Import playlist", L::FolderOpen, Command::PlaylistImport, app).enabled(view.library_loaded)],
            Self::Playlist { save_queue: true } => Self::queue_playlist_items(QueueSource::All, can_save, view, app),

            Self::Sort { albums } => {
                let options: &[SongSort] = if *albums {
                    &[SongSort::Track, SongSort::Title, SongSort::Artist, SongSort::Year, SongSort::Recent]
                } else {
                    &[SongSort::Title, SongSort::Album, SongSort::Artist, SongSort::Year, SongSort::Recent]
                };
                options.iter().map(|&choice| {
                    let label = choice.label();
                    item(label, None, Command::Sort(choice), app)
                        .checked(choice == view.music_sort())
                        .enabled(view.music_tags.is_some() || matches!(choice, SongSort::Title | SongSort::Recent))
                }).collect()
            }
            Self::Genre => {
                let filter = view.layout.genre_filter.as_deref();
                let mut entries = vec![
                    item("All genres", None, Command::FilterGenre(None), app).checked(filter.is_none()),
                    item("Unknown", None, Command::FilterGenre(Some(String::new())), app).checked(filter == Some("")),
                ];
                if let Some(tags) = &view.music_tags {
                    let make_item = |(key, name): (&String, &String)| item(name.clone(), None, Command::FilterGenre(Some(key.clone())), app)
                        .checked(filter == Some(key.as_str()));
                    if tags.genres.len() <= 18 {
                        entries.extend(tags.genres.iter().map(make_item));
                    } else {
                        let mut groups: std::collections::BTreeMap<String, Vec<Item>> = Default::default();
                        for entry in &tags.genres {
                            let first = entry.1.chars().next().map_or(String::from("#"), |c| c.to_uppercase().collect());
                            groups.entry(first).or_default().push(make_item(entry));
                        }
                        entries.extend(groups.into_iter().map(|(initial, choices)| Item::sub(initial, menu_icon(None), choices)));
                    }
                }
                entries
            },
            Self::Tracks => Self::subtitle_items(view, app, cx),
            Self::MusicThemes => [(Visual::Default, "Default", L::Image), (Visual::Tunnel, "Music Tunnel", L::AudioLines)]
                .into_iter().map(|(visual, name, icon)| item(name, icon, Command::MusicVisual(visual), app)
                    .checked(view.library.music_visual == visual)).collect(),
            Self::QueuePlaylists(source) => {
                let can_save = can_save && (!matches!(source, QueueSource::Selected) || !view.layout.selected.is_empty());
                Self::queue_playlist_items(*source, can_save, view, app)
            },
            Self::Item { target, index, scope } => self.context_items(target, *index, *scope, view, app, cx),
            Self::Playback { compact } => {
                let mut entries = vec![item("Open files", L::FolderOpen, Command::Pick(false), app).hint(view.shortcuts.keycap(super::shortcuts::Command::Open))];
                entries.push(item("Cast", L::Globe, Command::ShowCast, app)
                    .hint(view.shortcuts.keycap(super::shortcuts::Command::Cast)));
                if let Some(path) = view.current.as_deref().filter(|path| !crate::look::stream::is_network(path)) {
                    entries.push(Item::sub("Export", menu_icon(L::Download), exports(path, app)));
                    entries.push(Item::sub("Add to playlist", menu_icon(L::ListPlus),
                        Self::file_playlist_items(path, view, app)));
                } else {
                    entries.push(unavailable("Add to playlist", L::ListPlus));
                }
                entries.push(Item::Separator);
                entries.extend(file_actions(view.current.as_deref(), app));
                let ready = view.status(cx).duration > 0.;
                let backend = view.media.as_ref().map(|m| m.read(cx));
                let has_video = view.current.as_deref().is_some_and(|path| file_kind(path) == FileKind::Video);
                if ready {
                    let mut repeat: Vec<_> = [
                        ("Repeat off", Repeat::Off), ("Repeat queue", Repeat::All), ("Repeat current file", Repeat::One),
                    ].into_iter().map(|(name, value)| item(name, None, Command::Repeat(value), app).checked(view.repeat == value)).collect();
                    use super::shortcuts::Command::{LoopClear, LoopEnd, LoopStart};
                    let point = |name: &str, position: Option<f64>, kind, shortcut| {
                        let name = position.map_or_else(|| name.to_string(), |t| format!("{name} ({})", clock(t)));
                        item(name, None, Command::SetLoop(kind), app).hint(view.shortcuts.keycap(shortcut))
                    };
                    repeat.extend([
                        Item::Separator,
                        point("Set loop start (A)", view.playback.a, LoopPoint::Start, LoopStart),
                        point("Set loop end (B)", view.playback.b, LoopPoint::End, LoopEnd),
                        item("Clear A–B loop", L::X, Command::SetLoop(LoopPoint::Clear), app)
                            .hint(view.shortcuts.keycap(LoopClear)).enabled(view.playback.a.is_some()),
                    ]);
                    entries.push(Item::sub("Repeat and loop", menu_icon(L::Repeat), repeat));
                }
                if let Some((lo, hi)) = backend.and_then(|m| m.speed_limits()) {
                    let selected = backend.and_then(|m| m.reported_speed()).or(view.playback.speed).unwrap_or(1.);
                    let mut speed: Vec<_> = [0.25, 0.5, 0.75, 1., 1.25, 1.5, 1.75, 2., 4.].into_iter()
                        .map(|value| item(format!("{value}×"), None, Command::Speed(value), app)
                            .checked((value - selected).abs() < 0.001).enabled((lo..=hi).contains(&value))).collect();
                    speed.push(item("Custom speed…", None, Command::CustomSpeed, app));
                    entries.push(Item::sub("Playback speed", menu_icon(L::Gauge), speed));
                }
                if let Some(media) = backend && has_video {
                    let tracks = media.audio_tracks();
                    if tracks.len() > 1 {
                        let labels = &view.playback.streams.audio;
                        let audio = tracks.iter().enumerate().map(|(index, codec)| {
                            let label = if labels.len() == tracks.len() {
                                labels[index].as_deref().map(|name| format!("{name} ({codec})"))
                            } else { None };
                            item(label.unwrap_or_else(|| format!("Track {} ({codec})", index + 1)), None,
                                Command::AudioTrack(index), app).checked(view.playback.audio_selected == index)
                        }).collect();
                        entries.push(Item::sub("Audio track", menu_icon(None), audio));
                    }
                    if !tracks.is_empty() {
                        entries.push(Item::sub("Audio sync", menu_icon(None), Self::sync_items(false, view.playback.audio_delay, app, view)));
                    }
                }
                if !view.playback.streams.chapters.is_empty() {
                    let status = view.status(cx);
                    let current = view.playback.streams.chapters.partition_point(|c| c.start <= status.position).checked_sub(1);
                    use super::shortcuts::Command::{NextChapter, PrevChapter};
                    let mut chapters = vec![
                        item("Previous / restart chapter", L::ChevronLeft, Command::SkipChapter(false), app)
                            .hint(view.shortcuts.keycap(PrevChapter))
                            .enabled(view.relative_chapter_target(false, cx).is_some()),
                        item("Next chapter", L::ChevronRight, Command::SkipChapter(true), app)
                            .hint(view.shortcuts.keycap(NextChapter))
                            .enabled(view.relative_chapter_target(true, cx).is_some()),
                        Item::Separator,
                    ];
                    chapters.extend(view.playback.streams.chapters.iter().enumerate().map(|(i, chapter)|
                        item(format!("{}  {}", clock(chapter.start), chapter.title), None, Command::Chapter(i), app)
                            .enabled(status.duration > 0. && chapter.start < status.duration).checked(current == Some(i))
                    ));
                    entries.push(Item::sub("Chapters", menu_icon(None), chapters));
                }
                if has_video {
                    use super::shortcuts::Command::{NextFrame, PreviousFrame};
                    entries.push(Item::sub("Frame stepping", menu_icon(None), vec![
                        item("Previous frame", L::ChevronLeft, Command::StepFrame(false), app)
                            .hint(view.shortcuts.keycap(PreviousFrame))
                            .enabled(backend.is_some_and(|m| m.can_step_video_frame(false))),
                        item("Next frame", L::ChevronRight, Command::StepFrame(true), app)
                            .hint(view.shortcuts.keycap(NextFrame))
                            .enabled(backend.is_some_and(|m| m.can_step_video_frame(true))),
                    ]));
                    entries.push(Item::sub("Subtitles", menu_icon(L::Captions), Self::subtitle_items(view, app, cx)));
                    if backend.is_some_and(|m| m.can_scale()) {
                        let mut aspect: Vec<_> = [("Fit", VideoScale::Fit), ("Fill", VideoScale::Fill), ("16:9", VideoScale::Wide),
                            ("4:3", VideoScale::Classic), ("1:1", VideoScale::Square)].into_iter()
                            .map(|(name, value)| item(name, None, Command::Scale(value), app).checked(view.playback.scale == value)).collect();
                        aspect.push(item("Custom aspect ratio…", None, Command::CustomScale, app)
                            .checked(matches!(view.playback.scale, VideoScale::Custom(..))));
                        entries.push(Item::sub("Video size / aspect ratio", menu_icon(L::Ratio), aspect));
                    }
                    let capture = backend.is_some_and(|m| m.can_capture());
                    entries.push(item("Save current frame", L::Image, Command::SaveFrame, app)
                        .hint(view.shortcuts.keycap(super::shortcuts::Command::SaveFrame)).enabled(capture));
                    use super::video_still_export::VideoStillFormat as Still;
                    let local_video = view.current.as_ref().is_some_and(|p| p.is_absolute() && file_kind(p) == FileKind::Video);
                    use super::video_animation_export::AnimationFormat as Animated;
                    entries.push(Item::sub("Export as image", menu_icon(L::Image), vec![
                        item("Current frame as PNG", None, Command::ExportStill(Still::Png), app).enabled(capture),
                        item("Current frame as JPEG", None, Command::ExportStill(Still::Jpeg), app).enabled(capture),
                        item("Current frame as WebP", None, Command::ExportStill(Still::Webp), app).enabled(capture),
                        item("Current frame as JPEG XL (.jxl)", None, Command::ExportStill(Still::Jxl), app).enabled(capture),
                        Item::Separator,
                        Item::sub("Animated clip", menu_icon(None), [
                            ("Animated WebP", Animated::Webp), ("Animated GIF", Animated::Gif),
                            ("Animated PNG (APNG)", Animated::Apng), ("Animated JPEG XL (.jxl)", Animated::Jxl),
                        ].into_iter().map(|(label, format)| item(label, None, Command::ExportAnimation(format), app).enabled(local_video)).collect()),
                    ]));
                }
                if *compact {
                    entries.extend([
                        Item::Separator,
                        item("Compact video window", L::PictureInPicture2, Command::CompactVideo, app)
                            .hint(view.shortcuts.keycap(super::shortcuts::Command::PictureInPicture))
                            .checked(view.playback.compact_size.is_some()).enabled((has_video || view.playback.compact_size.is_some()) && !window.is_fullscreen()),
                        item(if window.is_fullscreen() { "Exit fullscreen" } else { "Fullscreen" }, L::Maximize, Command::Fullscreen, app)
                            .hint(view.shortcuts.keycap(super::shortcuts::Command::Fullscreen)).enabled(view.current.is_some()),
                    ]);
                }
                entries
            }
        }
    }

    fn sync_items(captions: bool, delay: i32, app: &Entity<MediaApp>, view: &MediaApp) -> Vec<Item> {
        let current = format!("Current: {delay:+} ms");
        let mut items = vec![Item::action(current, MenuIcon::None, |_, _| {}).enabled(false)];
        for (label, delta) in [("Earlier by 500 ms", Some(-500)), ("Earlier by 100 ms", Some(-100)),
            ("Later by 100 ms", Some(100)), ("Later by 500 ms", Some(500)), ("Reset sync", None)]
        {
            let row = item(label, None, Command::ShiftSync { captions, delta }, app);
            items.push(match (captions, delta) {
                (true, Some(-100)) => row.hint(view.shortcuts.keycap(super::shortcuts::Command::CaptionsEarlier)),
                (true, Some(100)) => row.hint(view.shortcuts.keycap(super::shortcuts::Command::CaptionsLater)),
                _ => row,
            });
        }
        items
    }

    fn subtitle_items(view: &MediaApp, app: &Entity<MediaApp>, _cx: &App) -> Vec<Item> {
        let enabled = view.current.as_deref().is_some_and(|path| file_kind(path) == FileKind::Video);
        let mut entries = vec![
            item("Subtitles off", L::Captions, Command::Subtitle(None), app)
                .hint(view.shortcuts.keycap(super::shortcuts::Command::ToggleCaptions))
                .checked(!view.playback.captions_on()).enabled(enabled),
        ];
        entries.extend(view.playback.tracks.iter().map(|path| {
            item(crate::look::viewers::file_name(path), L::Captions, Command::Subtitle(Some(path.clone())), app)
                .checked(view.playback.selected.as_ref() == Some(path)).enabled(enabled)
        }));
        entries.extend(view.playback.embedded_tracks.iter().map(|track| {
            let mut details = Vec::new();
            if let Some(title) = track.title.as_deref() { details.push(title); }
            if let Some(language) = track.language.as_deref().filter(|v| *v != "und" && Some(*v) != track.title.as_deref()) { details.push(language); }
            if details.is_empty() { details.push(&track.codec); }
            if track.forced { details.push("Forced"); } else if track.default { details.push("Default"); }
            let detail = details.join(" · ");
            item(format!("Embedded {} · {detail}", track.index + 1), L::Captions, Command::EmbeddedSubtitle(track.index), app)
                .checked(view.playback.embedded_selected == Some(track.index)).enabled(enabled)
        }));
        entries.push(Item::Separator);
        entries.push(item("Add subtitle file", L::FolderOpen, Command::PickSubtitle, app).enabled(enabled));
        if let Some(language) = view.current.as_deref().and_then(|path| view.playback.selected_language(path)) {
            let checked = view.player_settings.caption_language() == Some(language.as_str());
            entries.push(item(format!("Prefer this language ({language})"), L::Captions,
                Command::CaptionLanguage(Some(language)), app).checked(checked).enabled(!checked));
        }
        if view.player_settings.caption_language().is_some() {
            entries.push(item("Clear preferred subtitle language", L::Captions, Command::CaptionLanguage(None), app));
        }
        if view.playback.captions_on() {
            entries.push(Item::sub("Subtitle sync", menu_icon(None), Self::sync_items(true, view.playback.subtitle_delay, app, view)));
        }
        entries
    }

    fn queue_playlist_items(source: QueueSource, can_save: bool, view: &MediaApp, app: &Entity<MediaApp>) -> Vec<Item> {
        let mut entries = vec![item("Create new playlist", L::Plus, Command::QueuePlaylist(source, None), app).enabled(can_save)];
        if !view.library.playlists.is_empty() {
            entries.push(Item::Separator);
            entries.extend(view.library.playlists.iter().enumerate().map(|(i, playlist)| {
                let title = playlist.name.clone();
                item(title, L::ListMusic, Command::QueuePlaylist(source, Some(i)), app).enabled(can_save)
            }));
        }
        entries
    }

    fn file_playlist_items(path: &std::path::Path, view: &MediaApp, app: &Entity<MediaApp>) -> Vec<Item> {
        let mut entries = vec![item("Create new playlist", L::Plus,
            Command::SaveFilePlaylist(path.to_path_buf(), None), app).enabled(view.library_loaded)];
        if !view.library.playlists.is_empty() {
            entries.push(Item::Separator);
            entries.extend(view.library.playlists.iter().enumerate().map(|(i, playlist)| {
                let title = playlist.name.clone();
                item(title, L::ListMusic, Command::SaveFilePlaylist(path.to_path_buf(), Some(i)), app).enabled(view.library_loaded)
            }));
        }
        entries
    }

    fn context_items(&self, target: &Target, index: usize, scope: Page, view: &MediaApp, app: &Entity<MediaApp>, cx: &App) -> Vec<Item> {
        let playlist = matches!(target, Target::Playlist(_));
        let folder = matches!(target, Target::Unavailable);
        let image = matches!(target, Target::Recent(path) if file_kind(path) == FileKind::Image);
        let current = match target {
            Target::Recent(path) => view.current.as_ref() == Some(path),
            Target::Queue(index) => view.current.is_some() && *index == view.cursor,
            _ => false,
        };
        let playing = current && view.status(cx).playing;
        let mut entries = vec![item(
            if image { "Open" } else if playing { "Pause" } else { "Play" },
            if playing { L::Pause } else { L::Play },
            if current { Command::TogglePlay } else { Command::Play(target.clone()) }, app,
        ).enabled(!folder)];
        if let Target::Recent(path) = target && image {
            entries.push(item("Open in DirectLook viewer", L::Images, Command::NativePhoto(path.clone()), app));
        }
        if !image {
            match target {
                Target::Queue(position) => entries.push(
                    item("Play next", L::SkipForward, Command::QueueNext(*position), app).enabled(!current)),
                Target::Recent(_) | Target::PlaylistTrack(_, _) => {
                    let path = match target {
                        Target::Recent(path) => Some(path),
                        Target::PlaylistTrack(list, row) => view.library.playlists.get(*list).and_then(|p| p.tracks.get(*row)),
                        _ => None,
                    };
                    if let Some(path) = path {
                        entries.push(item("Play next", L::SkipForward, Command::PlayNextFile(path.clone()), app).enabled(!current));
                        entries.push(item("Add to play queue", L::ListPlus, Command::Enqueue(path.clone()), app));
                    }
                }
                _ => {}
            }
        }
        entries.push(Item::Separator);
        if !image && !folder && !playlist {
            let choices = match target {
                Target::Queue(row) => Self::queue_playlist_items(QueueSource::Row(*row), view.library_loaded, view, app),
                Target::Recent(path) => Self::file_playlist_items(path, view, app),
                Target::PlaylistTrack(list, row) => view.library.playlists.get(*list).and_then(|p| p.tracks.get(*row))
                    .map(|path| Self::file_playlist_items(path, view, app)).unwrap_or_default(),
                _ => Vec::new(),
            };
            if !choices.is_empty() {
                entries.push(Item::sub("Add to playlist", menu_icon(L::ListPlus), choices));
            }
        }
        if let Target::Queue(row) = target {
            entries.push(item("Remove", L::X, Command::QueueRemove(*row), app));
        } else if scope==Page::Home && let Target::Recent(path)=target {
            entries.push(item("Hide from Home",L::X,Command::HideHome(path.clone()),app).enabled(view.library_loaded));
        } else if scope==Page::Search {
            entries.push(unavailable("Remove",L::X));
        }
        let path = match target {
            Target::Queue(position) => view.order.get(*position).and_then(|&i| view.paths.get(i)),
            Target::Recent(path) => Some(path),
            Target::PlaylistTrack(list, row) => view.library.playlists.get(*list).and_then(|p| p.tracks.get(*row)),
            _ => None,
        };
        if let Some(path) = path {
            entries.extend(file_actions(Some(path), app));
        }
        if let Target::Queue(row) = *target {
            entries.extend([
                item("Move up", L::ArrowUp, Command::QueueMove(row, -1), app).enabled(row > 0),
                item("Move down", L::ArrowDown, Command::QueueMove(row, 1), app).enabled(row + 1 < view.order.len()),
            ]);
        }
        if let Target::Playlist(index) = *target {
            entries.extend([
                item("Rename", L::Pencil, Command::PlaylistRename(index), app),
                item("Duplicate playlist", L::Copy, Command::PlaylistDuplicate(index), app),
                item("Export", L::Download, Command::PlaylistExport(index), app),
                Item::Separator, item("Delete", L::Trash, Command::PlaylistDelete(index), app),
            ]);
        } else if let Target::PlaylistTrack(list, row) = *target {
            let count = view.library.playlists.get(list).map_or(0, |p| p.tracks.len());
            entries.extend([
                item("Move up", L::ArrowUp, Command::PlaylistMoveTrack(list, row, -1), app).enabled(row > 0),
                item("Move down", L::ArrowDown, Command::PlaylistMoveTrack(list, row, 1), app).enabled(row + 1 < count),
                item("Remove from playlist", L::X, Command::PlaylistRemoveTrack(list, row), app),
                item("Select", L::ListChecks, Command::Select { scope, index }, app),
            ]);
        } else {
            entries.extend([Item::Separator, item("Select", L::ListChecks, Command::Select { scope, index }, app)]);
        }
        entries
    }

    pub(super) fn open(&self, pos: Point<Pixels>, anchor: Option<ButtonAnchor>, window: &mut Window, cx: &mut App, app: &Entity<MediaApp>) {
        let items = self.items(window, cx, app);
        let menu=fluent_menu::Menu { items, quick: Vec::new() };
        if matches!(self,Self::PhotoTools(_)) {
            fluent_menu::show_photo_corner(menu, px(42.), anchor, window, cx);
        } else {
            fluent_menu::show_anchored(menu, pos, anchor, super::reference_style(), window, cx);
        }
    }
}

impl MediaApp {
    fn menu_button(
        &self,
        id: &'static str,
        button: Button,
        primary: Option<Button>,
        menu: Menu,
        above: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity().downgrade();
        let measured = Rc::new(Cell::new(Bounds::default()));
        let pos = measured.clone();
        let trigger = Rc::new(Cell::new(Bounds::default()));
        let hitbox = trigger.clone();
        let button = button.on_click(move |_, window, cx| {
            if fluent_menu::toggle_trigger(id, window, cx) { return; }
            if let Some(app) = entity.upgrade() {
                menu.open(window.mouse_position(), Some(ButtonAnchor {
                    id, bounds: pos.get(), trigger: hitbox.get(), above, right_aligned: true,
                }), window, cx, &app);
            }
        });
        let button = div().relative().child(button)
            .child(canvas(move |bounds, _, _| trigger.set(bounds), |_, _, _, _| {}).absolute().inset_0());
        let group = h_flex().id(id).relative().items_center().flex_shrink_0();
        let group = if let Some(primary) = primary {
            let border = cx.theme().border;
            group.h(px(32.)).rounded(px(5.)).border_1().border_color(border)
                .px(px(2.))
                .child(primary.ghost().small())
                .child(div().w(px(1.)).h(px(14.)).bg(border))
                .child(button)
        } else {
            group.child(button)
        };
        group
            .child(canvas(move |bounds, _, _| measured.set(bounds), |_, _, _, _| {}).absolute().inset_0())
            .into_any_element()
    }

    pub(super) fn file_split(&self, id: &'static str, append: bool, cx: &mut Context<Self>) -> AnyElement {
        let label = if append { "Add file(s)" } else { "Open file(s)" };
        let primary = press_button((id, 0usize), self, cx)
            .accessibility_label(label)
            .child(icons::labelled(L::FolderOpen, label))
            .tooltip(if append { SharedString::from("Add files to the queue") } else { self.shortcuts.hint("Open files", super::shortcuts::Command::Open) })
            .on_click(cx.listener(move |this, _, w, cx| this.pick_files(append, w, cx)));
        self.menu_button(id, icon_button("file-menu-caret", L::ChevronDown, if append { "Add options" } else { "Open options" }, self, cx),
            Some(primary), Menu::Open { append }, false, cx)
    }

    pub(super) fn playlist_split(&self, id: &'static str, save_queue: bool, cx: &mut Context<Self>) -> AnyElement {
        let label = if save_queue { "Add to playlist" } else { "New playlist" };
        let primary = press_button((id, 0usize), self, cx)
            .accessibility_label(label)
            .child(icons::labelled(if save_queue { L::ListPlus } else { L::Plus }, label))
            .disabled(!self.library_loaded || (save_queue && self.order.is_empty()))
            .on_click(cx.listener(move |this, _, window, cx| {
                if save_queue { this.save_queue(window, cx); } else { this.new_playlist(Vec::new(), window, cx); }
            }));
        self.menu_button(id, icon_button("playlist-menu-caret", L::ChevronDown, "Playlist options", self, cx),
            Some(primary), Menu::Playlist { save_queue }, false, cx)
    }

    pub(super) fn popup(&self, id: &'static str, button: Button, menu: Menu, above: bool, cx: &mut Context<Self>) -> AnyElement {
        self.menu_button(id, button, None, menu, above, cx)
    }

    pub(super) fn playback_popup(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        self.popup("player-more-anchor", icon_button("player-more", L::Ellipsis, "Playback options", self, cx), Menu::Playback { compact }, true, cx)
    }

    fn run_menu(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::NativePhoto(path) => self.open_photo(path, cx),
            Command::PhotoFocus => self.toggle_photo_focus(window, cx),
            Command::PhotoAction(action) => self.photo_action(action,window,cx),
            Command::Pick(append) => self.pick_files(append, window, cx),
            Command::PickFolder(append) => self.pick_playback_folders(append, cx),
            Command::PickUrl(append) => self.pick_network_url(append, window, cx),
            Command::ShowCast => self.show_cast_devices(window, cx),
            Command::MusicVisual(visual) => self.set_music_visual(visual, cx),
            Command::Play(Target::Recent(path)) => {
                if !self.play_music_library_path(&path, cx) { self.open_paths(vec![path], cx); }
            },
            Command::Play(Target::Queue(index)) => self.play_queue_row(index, cx),
            Command::Play(Target::Playlist(index)) => self.play_playlist_start(index, false, cx),
            Command::Play(Target::PlaylistTrack(index, row)) => self.play_playlist(index, row, cx),
            Command::Play(Target::Unavailable) => (),
            Command::TogglePlay => self.toggle_play(cx),
            Command::Enqueue(path) => self.append(vec![path], cx),
            Command::PlayNextFile(path) => self.play_next_file(path, cx),
            Command::SaveSelectedLibraryTracks(scope, index) => {
                let tracks = self.selected_library_paths(scope);
                if !tracks.is_empty() {
                    self.save_playlist_tracks(tracks, index, window, cx);
                }
            }
            Command::SaveSelectedPlaylistTracks(source, index) => {
                let tracks = self.selected_playlist_paths(source);
                if !tracks.is_empty() && index != Some(source) {
                    self.save_playlist_tracks(tracks, index, window, cx);
                }
            }
            Command::SaveFilePlaylist(path, index) => self.save_playlist_tracks(vec![path], index, window, cx),
            Command::Properties(path) => {
                let images = crate::look::LookManager::images(cx);
                crate::properties_view::open(vec![path], images, cx);
            }
            Command::FileAction(action, path) => {
                let (tx, result) = futures::channel::oneshot::channel();
                rf_win::sta::run(move |_| { let _ = tx.send(action.execute(&path)); });
                cx.spawn(async move |this, cx| {
                    if let Ok(Err(error)) = result.await {
                        log::warn!("DirectLook file action failed: {error:#}");
                        let _ = this.update(cx, |this, cx| {
                            this.message = Some(action.failure().into());
                            cx.notify();
                        });
                    }
                }).detach();
            }
            Command::QueuePlaylist(source, index) => self.save_queue_paths(source, index, window, cx),
            Command::QueueRemove(index) => self.remove_queue_positions(std::collections::HashSet::from([index]), window, cx),
            Command::QueueNext(index) => self.queue_play_next(index, cx),
            Command::QueueMove(row, step) => self.move_queue_row(row, step, cx),
            Command::PlaylistImport => self.import_playlists(cx),
            Command::PlaylistDuplicate(index) => self.duplicate_playlist(index, cx),
            Command::PlaylistRename(index) => self.rename_playlist(index, window, cx),
            Command::PlaylistExport(index) => self.export_playlist(index, cx),
            Command::PlaylistDelete(index) => self.request_playlist_delete(index, cx),
            Command::PlaylistRemoveTrack(index, row) => self.remove_playlist_track(index, row, cx),
            Command::PlaylistMoveTrack(index, row, step) => self.move_playlist_track(index, row, step, cx),
            Command::Sort(sort) => self.set_music_sort(sort),
            Command::FilterGenre(genre) => {
                self.layout.genre_filter = genre;
                self.reset_catalog_page();
            }
            Command::Select { scope, index } => self.layout.select_item(scope, index),
            Command::HideHome(path) => self.hide_home_paths(vec![path],cx),
            Command::RestoreHome(path) => self.restore_home_path(path,cx),
            Command::Fullscreen => self.fullscreen(window, cx),
            Command::CompactVideo => self.compact_video(window, cx),
            Command::CaptionLanguage(language) => self.set_caption_language(language, cx),
            Command::PickSubtitle => self.pick_subtitle(cx),
            Command::Subtitle(path) => self.choose_subtitle(path, cx),
            Command::EmbeddedSubtitle(index) => self.choose_embedded(index, cx),
            Command::AudioTrack(track) => self.choose_audio_track(track, cx),
            Command::Chapter(index) => self.jump_chapter(index, cx),
            Command::SkipChapter(forward) => { self.skip_chapter(forward, cx); },
            Command::ShiftSync { captions, delta } => self.shift_sync(captions, delta, cx),
            Command::SetLoop(point) => self.set_loop_point(point, cx),
            Command::Repeat(mode) => self.set_queue_repeat(mode, cx),
            Command::Scale(mode) => self.set_video_scale(mode, cx),
            Command::Speed(speed) => self.set_play_speed(speed, cx),
            Command::CustomSpeed => self.custom_playback_value(false, window, cx),
            Command::CustomScale => self.custom_playback_value(true, window, cx),
            Command::SaveFrame => self.save_video_frame(window, cx),
            Command::ExportStill(format) => self.export_current_video_still(format, window, cx),
            Command::ExportAnimation(format) => self.show_video_animation_export(format, window, cx),
            Command::StepFrame(forward) => { self.step_video_frame(forward, cx); }
            Command::Export(path, ext) => self.export_format(path, ext, window, cx),
            Command::ConversionLimits => self.conversion_limits(window,cx),
        }
        cx.notify();
    }

    pub(super) fn save_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_queue_paths(QueueSource::All, None, window, cx);
    }

    pub(super) fn save_queue_paths(&mut self, source: QueueSource, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.library_loaded { return; }
        let tracks: Vec<_> = self.order.iter().enumerate().filter(|(position, _)| match source {
            QueueSource::All => true,
            QueueSource::Selected => self.layout.selection == Some(Page::Queue) && self.layout.selected.contains(position),
            QueueSource::Row(row) => row == *position,
        }).map(|(_, &file)| self.paths[file].clone()).collect();
        self.save_playlist_tracks(tracks, index, window, cx);
    }

    fn save_playlist_tracks(&mut self, mut tracks: Vec<PathBuf>, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.library_loaded { return; }
        tracks.retain(|path| super::playlists::media_entry(path));
        if tracks.is_empty() {
            self.message = Some("Only local or mapped audio and video files can be saved to playlists.".into());
            cx.notify();
            return;
        }
        if let Some(index) = index {
            let Some(playlist) = self.library.playlists.get_mut(index) else { return; };
            playlist.tracks.extend(tracks);
        } else {
            self.new_playlist(tracks, window, cx);
            return;
        }
        self.save_library();
        cx.notify();
    }

    pub(super) fn play_queue_row(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.order.len() {
            return;
        }
        let video = self.order.get(index).is_some_and(|&i| file_kind(&self.paths[i]) == FileKind::Video);
        if video { self.expanded = true; }
        if self.cursor == index && self.current.is_some() {
            if !self.status(cx).playing { self.toggle_play(cx); }
            cx.notify();
        } else {
            if self.cursor != index { self.queue_recovery.resume = None; }
            self.cursor = index;
            self.open_current(cx);
        }
    }

    pub(super) fn select_button(&self, page: Page, id: &'static str, enabled: bool, cx: &mut Context<Self>) -> Button {
        let label = if self.layout.selection == Some(page) { "Cancel selection" } else { "Select multiple" };
        press_button(id, self, cx)
            .small()
            .ghost()
            .accessibility_label(label)
            .tooltip(label)
            .child(icons::labelled(L::ListChecks, label))
            .disabled(!enabled)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.layout.toggle_selection(page);
                cx.notify();
            }))
    }
}

