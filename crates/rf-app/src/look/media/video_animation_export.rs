//! Export a local video range as a looping, silent image.
use std::{cell::Cell, path::PathBuf, process::Command, rc::Rc};

use anyhow::{Result, ensure};
use gpui_kit::*;

use super::{FileKind, MediaApp, file_kind, formats};
use crate::prompt::{self, Button, Choice, Kind, Range};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AnimationFormat { Webp, Gif, Apng, Jxl }

const FORMATS: [AnimationFormat; 4] =
    [AnimationFormat::Webp, AnimationFormat::Gif, AnimationFormat::Apng, AnimationFormat::Jxl];
const MAX_SECONDS: f64 = 120.0;

impl AnimationFormat {
    pub(super) fn extension(self) -> &'static str {
        match self { Self::Webp => "webp", Self::Gif => "gif", Self::Apng => "png", Self::Jxl => "jxl" }
    }
    fn max_fps(self) -> u16 {
        if self == Self::Gif { 30 } else { 60 }
    }
    fn label(self) -> &'static str {
        match self { Self::Webp => "WebP", Self::Gif => "GIF", Self::Apng => "APNG", Self::Jxl => "JPEG XL" }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Clip {
    pub format: AnimationFormat,
    pub start: f64,
    pub duration: f64,
    pub fps: u16,
    pub edge: u16,
}

impl Clip {
    pub(super) fn frame_count(self) -> u32 {
        (self.duration * f64::from(self.fps)).round() as u32
    }
    pub(super) fn validate(self) -> Result<()> {
        ensure!(self.start.is_finite() && self.start >= 0., "Invalid animation start");
        ensure!(self.duration.is_finite() && (0.1..=MAX_SECONDS + 0.000_001).contains(&self.duration),
            "Choose a range between 0.1 and 120 seconds");
        ensure!((6..=self.format.max_fps()).contains(&self.fps) && (240..=1920).contains(&self.edge), "Invalid animation dimensions or frame rate");
        ensure!(self.frame_count() >= 2, "The selected range is too short at this frame rate");
        Ok(())
    }

    pub(super) fn output_args(self, cmd: &mut Command) {
        let edge = self.edge;
        // Trim before sampling; generate each GIF palette as the frame arrives.
        // Do not upscale, and bake
        // sample aspect ratio into the image pixels for anamorphic source video.
        let filter = format!("trim=duration={:.6},fps={},scale=w=min({edge}\\,iw):h=min({edge}\\,ih):force_original_aspect_ratio=decrease:flags=bicubic:reset_sar=1",
            self.duration, self.fps);
        let filter = if self.format == AnimationFormat::Gif {
            format!("{filter},split[a][b];[a]palettegen=stats_mode=single[p];[b][p]paletteuse=new=1:dither=sierra2_4a")
        } else { filter };
        cmd.args(["-map", "0:V:0", "-an", "-xerror", "-vf", &filter,
            "-frames:v", &self.frame_count().to_string(), "-enc_time_base", &format!("1:{}", self.fps), "-threads", "2"]);
        match self.format {
            AnimationFormat::Gif => { cmd.args(["-c:v", "gif", "-loop", "0", "-f", "gif"]); }
            AnimationFormat::Webp => { cmd.args(["-c:v", "libwebp_anim", "-quality", "85", "-compression_level", "4", "-loop", "0", "-f", "webp"]); }
            AnimationFormat::Apng => { cmd.args(["-c:v", "apng", "-pix_fmt", "rgba", "-plays", "0", "-f", "apng"]); }
            AnimationFormat::Jxl => { cmd.args(["-c:v", "libjxl_anim", "-pix_fmt", "rgba", "-distance", "1.25", "-effort", "3", "-f", "image2pipe"]); }
        }
    }
}

fn choose_range(mode: usize, playhead: f64, total: f64, seconds: f64, loop_range: Option<(f64, f64)>) -> (f64, f64) {
    if mode == 2 && let Some((a, b)) = loop_range { return (a, b - a); }
    let start = if mode == 1 { 0. } else { playhead };
    (start, seconds.min(total - start))
}

impl MediaApp {
    pub(super) fn show_video_animation_export(&mut self, preferred: AnimationFormat, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.current.clone().filter(|p| p.is_absolute() && file_kind(p) == FileKind::Video) else { return; };
        if self.format_export.is_some() { return; }
        let status = self.status(cx);
        let total = status.duration;
        if !total.is_finite() || total < 0.1 {
            self.message = Some("Wait for the video's duration to load before exporting.".into());
            cx.notify();
            return;
        }
        let playhead = if status.position.is_finite() { status.position.clamp(0., total) } else { 0. };
        let loop_range = self.playback.a.zip(self.playback.b).filter(|(a,b)| a.is_finite() && b.is_finite()
            && *a >= 0. && *b <= total && (0.1..=MAX_SECONDS).contains(&(b-a)));
        let fmt = Rc::new(Cell::new(FORMATS.iter().position(|f| *f == preferred).unwrap_or(0)));
        let mode = Rc::new(Cell::new(if loop_range.is_some() {2} else if total-playhead < 0.25 {1} else {0}));
        let duration = Rc::new(Cell::new(5u16));
        let fps = Rc::new(Cell::new(15u16));
        let edge = Rc::new(Cell::new(960u16));
        let fmt_choice = Choice { label: "Format".into(), options: FORMATS.map(AnimationFormat::label).map(SharedString::from).to_vec(), selected: fmt.clone() };
        let mut modes = vec!["Playhead".into(), "Beginning".into()];
        if loop_range.is_some() { modes.push("A–B loop".into()); }
        let start_choice = Choice { label: "Start from".into(), options: modes, selected: mode.clone() };
        let duration_mode = mode.clone();
        let max_seconds = (total.ceil() as u16).clamp(1, MAX_SECONDS as u16);
        duration.set(5.min(max_seconds));
        let gif_format = fmt.clone();
        let smooth_format = fmt.clone();
        let sliders = vec![
            Range { label: "Duration".into(), value: duration.clone(), min: 1, max: max_seconds,
                display: Rc::new(|n| format!("{n} s")), visible: Some(Rc::new(move || max_seconds > 1 && duration_mode.get() != 2)),
                shortcuts: [("5 s",5),("10 s",10),("Full clip",max_seconds)].into_iter()
                    .filter(|(label,n)| *n <= max_seconds && (*label != "Full clip" || total <= MAX_SECONDS))
                    .map(|(label,n)| (label.into(),n)).collect() },
            Range { label: "Frame rate".into(), value: fps.clone(), min: 6, max: 30,
                display: Rc::new(|n| format!("{n} fps")), visible: Some(Rc::new(move || FORMATS[gif_format.get()] == AnimationFormat::Gif)),
                shortcuts: vec![("10 fps".into(),10),("15 fps".into(),15),("30 fps".into(),30)] },
            Range { label: "Frame rate".into(), value: fps.clone(), min: 6, max: 60,
                display: Rc::new(|n| format!("{n} fps")), visible: Some(Rc::new(move || FORMATS[smooth_format.get()] != AnimationFormat::Gif)),
                shortcuts: vec![("15 fps".into(),15),("30 fps".into(),30),("60 fps".into(),60)] },
            Range { label: "Maximum side".into(), value: edge.clone(), min: 240, max: 1920,
                display: Rc::new(|n| format!("{n} px")), visible: None, shortcuts: vec![("480 px".into(),480),("960 px".into(),960),("1920 px".into(),1920)] },
        ];
        let weak = cx.entity().downgrade();
        let make_clip = move || {
            let (start, secs) = choose_range(mode.get(), playhead, total, f64::from(duration.get()), loop_range);
            let format = FORMATS[fmt.get().min(FORMATS.len()-1)];
            Clip { format, start, duration: secs, fps: fps.get().min(format.max_fps()), edge: edge.get() }
        };
        let preview = make_clip.clone();
        let summary = Rc::new(move || {
            let clip = preview();
            let count = clip.frame_count();
            if count < 2 {
                return "Choose a longer range or a higher frame rate.".into();
            }
            let duration = f64::from(count) / f64::from(clip.fps);
            format!("{count} frames · {duration:.2} s · {} fps · up to {} px", clip.fps, clip.edge)
        });
        let Some(folder)=source.parent().map(|path| path.to_path_buf()) else { return; };
        let stem=format!("{} - animated", source.file_stem().unwrap_or_default().to_string_lossy());
        let message=format!("Default folder: {}",folder.display());
        let buttons = vec![
            Button::new("Cancel", Kind::Normal, |_,_,_| Ok(())),
            Button::new("Save animation", Kind::Primary, move |value,_,cx| {
                let clip = make_clip();
                clip.validate().map_err(|e| e.to_string())?;
                let target=super::video_still_export::video_image_target(
                    &folder,&stem,clip.format.extension(),value.as_deref())?;
                weak.update(cx, |this,cx| this.write_video_animation(source.clone(), target, clip, cx))
                    .map_err(|e| e.to_string())?
            }),
        ];
        prompt::show_controls_inline("Export animated image", Some(message),
            Some((String::new(),"Optional file name or full path".into())),
            vec![fmt_choice, start_choice], sliders, Some(summary), buttons, window,cx);
    }

    fn write_video_animation(&mut self, source: PathBuf, target: PathBuf, clip: Clip, cx: &mut Context<Self>)
        -> Result<(),String>
    {
        if self.format_export.is_some() { return Err("Another export is already running.".into()); }
        let pack = self.format_pack.clone();
        let large = self.take_large_conversion();
        let progress = self.begin_video_image_progress(cx);
        let work = cx.background_spawn(async move {
            formats::export_video_animation(pack.as_deref(), &source, &target, clip, large, &progress)?;
            Ok::<_,anyhow::Error>(target)
        });
        self.format_export = Some(cx.spawn(async move |this,cx| {
            let result = work.await;
            let _ = this.update(cx, |app,cx| {
                app.format_export = None;
                app.end_video_image_progress();
                app.message = Some(match result {
                    Ok(path) => format!("Saved {}. Original unchanged.", crate::look::viewers::file_name(&path)),
                    Err(e) => format!("Could not export animated image: {e}"),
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
    fn ranges_trim_at_eof_and_keep_ab_exact() {
        assert_eq!(choose_range(0, 18., 20., 5., None), (18., 2.));
        assert_eq!(choose_range(1, 18., 20., 5., None), (0., 5.));
        assert_eq!(choose_range(2, 18., 20., 5., Some((2.25,7.5))), (2.25, 5.25));
        let base = Clip { format: AnimationFormat::Webp, start: 0., duration: 1., fps: 15, edge: 960 };
        assert!(base.validate().is_ok());
        assert_eq!(base.frame_count(), 15);
        assert_eq!(Clip { duration: 16.683333, fps:30, ..base }.frame_count(), 500);
        assert!(Clip { duration: 121., ..base }.validate().is_err());
        assert!(Clip { start: f64::NAN, ..base }.validate().is_err());
        assert!(Clip { duration: 0.1, fps: 6, ..base }.validate().is_err());
    }
}
