use std::{io, path::{Path, PathBuf}};

use gpui_kit::*;
use image::{ExtendedColorType, ImageEncoder};

use super::MediaApp;
use crate::look::viewers::file_name;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VideoStillFormat { Png, Jpeg, Webp, Jxl }

impl VideoStillFormat {
    const fn suffix(self) -> &'static str {
        match self { Self::Png => "png", Self::Jpeg => "jpg", Self::Webp => "webp", Self::Jxl => "jxl" }
    }

    fn accepts(self, path: &Path) -> bool {
        path.extension().is_some_and(|ext| {
            ext.eq_ignore_ascii_case(self.suffix())
                || (self == Self::Jpeg && ext.eq_ignore_ascii_case("jpeg"))
        })
    }
}

pub(super) fn encode_frame(frame: &rf_player::Frame, format: VideoStillFormat) -> io::Result<Vec<u8>> {
    let mut pixels = rf_player::to_bgra(frame, frame.width, frame.height);
    for pixel in pixels.chunks_exact_mut(4) { pixel.swap(0, 2); }
    encode_rgba(&pixels, frame.width, frame.height, format)
}

fn encode_rgba(pixels: &[u8], w: u32, h: u32, format: VideoStillFormat) -> io::Result<Vec<u8>> {
    let mut encoded = Vec::new();
    match format {
        VideoStillFormat::Png => image::codecs::png::PngEncoder::new(&mut encoded)
            .write_image(pixels, w, h, ExtendedColorType::Rgba8),
        VideoStillFormat::Jpeg => {
            let rgb: Vec<u8> = pixels.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 95)
                .write_image(&rgb, w, h, ExtendedColorType::Rgb8)
        }
        VideoStillFormat::Webp => image::codecs::webp::WebPEncoder::new_lossless(&mut encoded)
            .write_image(pixels, w, h, ExtendedColorType::Rgba8),
        VideoStillFormat::Jxl => return Err(io::Error::other("Use the bundled encoder for JPEG XL.")),
    }.map_err(io::Error::other)?;
    Ok(encoded)
}

fn save_still(frame: &rf_player::Frame, path: &Path, format: VideoStillFormat) -> io::Result<()> {
    if format != VideoStillFormat::Jxl {
        use std::io::Write as _;
        let data = encode_frame(frame, format)?;
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
        let result = file.write_all(&data);
        drop(file);
        if result.is_err() { let _ = std::fs::remove_file(path); }
        return result;
    }
    use std::{fs::OpenOptions, io::Write as _, sync::atomic::{AtomicU64, Ordering}};
    use super::formats::{JxlExport, export_jxl, installed_jxl};
    let tool = installed_jxl().ok_or_else(|| io::Error::other("Bundled JPEG XL encoder is unavailable."))?;
    let png = encode_frame(frame, VideoStillFormat::Png)?;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct TempPng(PathBuf);
    impl Drop for TempPng {
        fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
    }
    for _ in 0..32 {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let temp = std::env::temp_dir().join(format!("directlook-video-frame-{}-{id}.png", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(mut handle) => {
                let temp = TempPng(temp);
                let result = handle.write_all(&png);
                drop(handle);
                result?;
                return export_jxl(&tool, &temp.0, path, JxlExport::Lossless, false).map_err(io::Error::other);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => (),
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::other("Could not create a temporary frame file."))
}

/// Video exports default to a collision-free copy and never need to spawn a
/// detached picker. An optional name is relative to the suggested folder;
/// a full path saves elsewhere.
pub(super) fn video_image_target(folder: &Path, stem: &str, suffix: &str, raw: Option<&str>)
    -> Result<PathBuf, String>
{
    let name = raw.unwrap_or_default().trim().trim_matches('"').trim();
    if name.is_empty() {
        for i in 0..=9999 {
            let name = if i == 0 { format!("{stem}.{suffix}") } else { format!("{stem} ({i}).{suffix}") };
            let path = folder.join(name);
            match path.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(path),
                Err(e) => return Err(e.to_string()),
                Ok(_) => (),
            }
        }
        return Err("Too many copies with this name. Enter a different file name.".into());
    }
    let requested = PathBuf::from(name);
    let mut path = if requested.is_absolute() {
        requested
    } else if requested.components().count() == 1 && requested.file_name().is_some() {
        folder.join(requested)
    } else {
        return Err("Enter a file name or a full path, including the file name.".into());
    };
    if path.file_name().is_none() || !path.parent().is_some_and(Path::is_dir) {
        return Err("Choose an existing folder and enter a file name.".into());
    }
    if path.extension().is_none() { path.set_extension(suffix); }
    if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case(suffix) ||
        (suffix == "jpg" && ext.eq_ignore_ascii_case("jpeg"))) {
        return Err(format!("Use a .{suffix} file name for this format."));
    }
    match path.symlink_metadata() {
        Ok(_) => Err("This destination already exists. Choose a different name.".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(path),
        Err(e) => Err(e.to_string()),
    }
}

impl MediaApp {
    pub(super) fn export_current_video_still(&mut self, format: VideoStillFormat, window: &mut Window, cx: &mut Context<Self>) {
        if self.format_export.is_some() { return; }
        let Some(frame) = self.media.as_ref().and_then(|media| media.read(cx).capture_frame()) else {
            self.message = Some("No video frame is ready to export.".into());
            cx.notify();
            return;
        };
        let Some(source) = &self.current else { return; };
        let local = !crate::look::stream::is_network(source);
        let stem = if local { source.file_stem().unwrap_or_default().to_string_lossy().into_owned() }
            else { "Video".to_owned() };
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
        let pictures = home.as_ref().map(|dir| dir.join("Pictures")).filter(|dir| dir.is_dir());
        let folder = self.player_settings.capture_folder()
            .or_else(|| local.then(|| source.parent()).flatten())
            .or(pictures.as_deref()).or(home.as_deref());
        let Some(folder) = folder else {
            self.message = Some("Choose a frame save folder in Settings.".into());
            cx.notify();
            return;
        };
        use crate::prompt::{self, Button, Kind};
        let folder=folder.to_path_buf();
        let stem=format!("{stem} - frame");
        let label=format!("Default folder: {}",folder.display());
        let weak=cx.entity().downgrade();
        prompt::show_controls_inline(format!("Export {} frame",format.suffix().to_ascii_uppercase()),
            Some(label), Some((String::new(),format!("{stem}.{} or a full path",format.suffix()))),
            Vec::new(), Vec::new(), None,
            vec![
                Button::new("Cancel", Kind::Normal, |_,_,_| Ok(())),
                Button::new("Save frame", Kind::Primary, move |value,_,cx| {
                    let target=video_image_target(&folder,&stem,format.suffix(),value.as_deref())?;
                    if !format.accepts(&target) { return Err("File extension does not match the output format.".into()); }
                    weak.update(cx,|app,cx|app.write_exported_video_frame(frame.clone(),target,format,cx))
                        .map_err(|e|e.to_string())?
                }),
            ], window,cx);
    }

    fn write_exported_video_frame(
        &mut self, frame: rf_player::FrameCapture, path: PathBuf, format: VideoStillFormat,
        cx: &mut Context<Self>,
    ) -> Result<(),String> {
        if self.format_export.is_some() { return Err("Another export is already running.".into()); }
        super::conversion_ui::check_conversion_disk(&path).map_err(|e|e.to_string())?;
        self.begin_video_image_progress(cx).store(101,std::sync::atomic::Ordering::Relaxed);
        let work=cx.background_spawn(async move {
            let frame=frame.resolve()?;
            save_still(&frame,&path,format).map(|()|path)
        });
        self.format_export=Some(cx.spawn(async move |this,cx| {
            let result=work.await;
            let _=this.update(cx,|app,cx| {
                app.format_export=None;
                app.end_video_image_progress();
                app.message=Some(match result {
                    Ok(path)=>format!("Saved {}.",file_name(&path)),
                    Err(err)=>format!("Could not export the video frame: {err}"),
                });
                cx.notify();
            });
        }));
        cx.notify();
        Ok(())
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_three_formats_reopen_at_the_original_size() {
        let pixel = [181u8, 62, 90, 255];
        let pixels = pixel.repeat(8 * 8);
        for format in [VideoStillFormat::Png, VideoStillFormat::Jpeg, VideoStillFormat::Webp] {
            let encoded = encode_rgba(&pixels, 8, 8, format).unwrap();
            let decoded = image::load_from_memory(&encoded).unwrap().into_rgba8();
            assert_eq!(decoded.dimensions(), (8, 8));
            if format == VideoStillFormat::Jpeg {
                for (got, want) in decoded.get_pixel(0, 0).0.into_iter().zip(pixel) {
                    assert!(got.abs_diff(want) <= 4);
                }
            } else {
                assert_eq!(decoded.into_raw(), pixels);
            }
        }
    }

    #[test]
    fn rejects_wrong_extension_and_accepts_jpeg_alias() {
        assert!(VideoStillFormat::Jpeg.accepts(Path::new("frame.JPEG")));
        assert!(!VideoStillFormat::Webp.accepts(Path::new("frame.jpg")));
    }
}
