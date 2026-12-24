//! Original-source exports with an owned Windows save dialog.
use super::*;
#[derive(Clone, Copy)]
pub(super) enum OriginalExport {
    Float,
    ExactExr,
}

impl MediaApp {
    pub(in crate::look::media) fn can_export_float_exr(&self) -> bool {
        matches!(self.photo.as_ref(), Some((path, _)) if
            path.is_absolute() && !crate::look::stream::is_network(path) &&
            match super::super::Probe::ext_of(path).as_str() {
                "exr" => true,
                "jxl" => rf_win::look::hdr_viewer::float_jxl_hint(path),
                _ => false,
            })
            && !self.photo_view.tools.busy
    }

    pub(in crate::look::media) fn can_copy_exr_exactly(&self) -> bool {
        self.photo.as_ref().is_some_and(|(path, _)| path.is_absolute()
            && !crate::look::stream::is_network(path)
            && super::super::Probe::ext_of(path) == "exr")
            && !self.photo_view.tools.busy
    }

    pub(super) fn save_original_photo(&mut self, kind: OriginalExport, window: &Window, cx: &mut Context<Self>) {
        let allowed = match kind {
            OriginalExport::Float => self.can_export_float_exr(),
            OriginalExport::ExactExr => self.can_copy_exr_exactly(),
        };
        if !allowed { return; }
        let Some((path, _)) = &self.photo else { return; };
        let source = path.clone();
        let (title,label,suffix) = match kind {
            OriginalExport::Float => ("Export original pixels as Float32 OpenEXR","32-bit float OpenEXR","float32"),
            OriginalExport::ExactExr => ("Save exact OpenEXR copy","OpenEXR image","exact copy"),
        };
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let name = path.with_file_name(format!("{stem} - {suffix}.exr")).to_string_lossy().into_owned();
        self.photo_export_job(source, &name, title, label, "exr", window, cx, move |source,target| match kind {
            OriginalExport::Float => {
                rf_win::look::hdr_viewer::save_float_openexr(source,target)?;
                Ok("Flattened 32-bit float OpenEXR saved from the original. Preview adjustments were not applied.".into())
            }
            OriginalExport::ExactExr => {
                rf_win::look::hdr_viewer::save_original_openexr_copy(source,target)?;
                Ok("Exact OpenEXR copy saved. All original layers and channels preserved.".into())
            }
        });
    }

    pub(in crate::look::media) fn can_export_float_jxl_frame(&self) -> bool {
        self.photo_view.frames > 1 && !self.photo_view.tools.busy
            && matches!(self.photo.as_ref(), Some((path, Photo::Ready(_))) if
                path.is_absolute() && !crate::look::stream::is_network(path)
                && super::super::Probe::ext_of(path) == "jxl"
                && rf_win::look::hdr_viewer::float_jxl_animation_hint(path))
    }

    pub(super) fn save_float_jxl_frame(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.can_export_float_jxl_frame() { return; }
        let Some((path, _)) = &self.photo else { return; };
        let source = path.clone();
        // The index is captured before the save picker; the animation can keep playing.
        let index = self.photo_view.frame_index;
        let stem = source.file_stem().unwrap_or_default().to_string_lossy();
        let name = source.with_file_name(format!("{stem} - frame {} float32.exr", index + 1)).to_string_lossy().into_owned();
        self.photo_export_job(source, &name, "Export current JPEG XL frame as Float32 OpenEXR", "32-bit float OpenEXR", "exr", window, cx, move |source, target| {
            rf_win::look::hdr_viewer::save_float_jxl_animation_frame(source, index, target)?;
            Ok(format!("JPEG XL frame {} saved as Float32 OpenEXR. Preview adjustments were not applied.", index + 1))
        });
    }

    pub(in crate::look::media) fn can_use_jxl_plane_sidecar(&self) -> bool {
        !self.photo_view.tools.busy && self.photo_view.frames == 1
            && matches!(&self.photo, Some((path, Photo::Ready(_))) if path.is_absolute()
                && !crate::look::stream::is_network(path)
                && super::super::Probe::ext_of(path) == "jxl"
                && rf_win::look::jxl_plane_sidecar::hint(path))
    }

    pub(super) fn export_jxl_plane_sidecar(&mut self, plane: Option<usize>, window: &Window, cx: &mut Context<Self>) {
        if !self.can_use_jxl_plane_sidecar() { return; }
        let Some((source, _)) = &self.photo else { return; };
        let source = source.clone();
        let stem = source.file_stem().unwrap_or_default().to_string_lossy();
        let name = source.with_file_name(match plane {
            Some(index) => format!("{stem} - native plane {}.jxlplanes", index + 1),
            None => format!("{stem} - native planes.jxlplanes"),
        }).to_string_lossy().into_owned();
        self.photo_export_job(source, &name, "Export original JPEG XL data planes", "Native JPEG XL plane sidecar", "jxlplanes", window, cx, move |source, target| {
            let count = match plane {
                Some(index) => rf_win::look::jxl_plane_sidecar::export_plane(source, index, target)?,
                None => rf_win::look::jxl_plane_sidecar::export(source, target)?,
            };
            Ok(format!("Saved {count} native data plane(s) with original sample precision and grid. Original unchanged."))
        });
    }

    pub(in crate::look::media) fn can_invert_jxl_plane(&self) -> bool {
        if self.photo_view.jxl_plane_pending.is_some() || !self.can_use_jxl_plane_sidecar() {
            return false;
        }
        match (&self.photo, &self.photo_view.jxl_plane) {
            (Some((source,_)), Some((index,_,_))) => rf_win::look::jxl_plane_sidecar::can_invert_plane(source,*index),
            _ => false,
        }
    }

    pub(super) fn invert_jxl_plane(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.can_invert_jxl_plane() { return; }
        let (Some((source,_)), Some((index,_,_))) = (&self.photo, &self.photo_view.jxl_plane) else { return; };
        let (source, index) = (source.clone(), *index);
        let stem = source.file_stem().unwrap_or_default().to_string_lossy();
        let name = source.with_file_name(format!("{stem} - plane {} inverted.jxl", index + 1)).to_string_lossy().into_owned();
        self.photo_export_job(source, &name, "Save JPEG XL copy with inverted native samples", "JPEG XL image", "jxl", window, cx, move |source, target| {
            rf_win::look::jxl_plane_sidecar::invert_plane(source, index, target)?;
            Ok(format!("Inverted stored samples in data plane {}. RGB, other planes, and original unchanged.", index + 1))
        });
    }

    pub(super) fn apply_jxl_plane_sidecar(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.can_use_jxl_plane_sidecar() { return; }
        let Some((source, _)) = &self.photo else { return; };
        let source = source.clone();
        let stem = source.file_stem().unwrap_or_default().to_string_lossy();
        let name = source.with_file_name(format!("{stem} - edited planes.jxl")).to_string_lossy().into_owned();
        self.photo_export_job_with_input(
            source, &name, "Save JPEG XL copy with edited data planes", "JPEG XL image", "jxl",
            Some(("Choose a native JPEG XL plane sidecar", "Native JPEG XL plane sidecar", "*.jxlplanes")),
            window, cx, false, |source, target, sidecar, _| {
                let sidecar = sidecar.ok_or_else(|| anyhow::anyhow!("Choose a native plane sidecar first"))?;
                let count = rf_win::look::jxl_plane_sidecar::apply(source, sidecar, target)?;
                Ok(format!("Applied {count} data plane(s) to a new JPEG XL. Original unchanged."))
            },
        );
    }

    pub(super) fn confirm_jxl_data_plane_export(&mut self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        use crate::prompt::{self, Button, Kind};
        if self.photo_view.tools.busy || self.photo_view.jxl_plane_pending.is_some() { return; }
        let Some((source, Photo::Ready(_))) = self.photo.as_ref() else { return; };
        let Some((plane, _, _)) = &self.photo_view.jxl_plane else { return; };
        let (source, plane, frame) = (source.clone(), *plane, self.photo_view.frame_index);
        let stem = source.file_stem().unwrap_or_default().to_string_lossy();
        let target = source.with_file_name(if all {
            format!("{stem} - frame {} data planes.exr", frame + 1)
        } else {
            format!("{stem} - frame {} plane {}.exr", frame + 1, plane + 1)
        });
        let weak = cx.entity().downgrade();
        prompt::show(
            if all {"Export all supported data planes?"} else {"Export this JPEG XL data plane?"},
            Some(format!("Save {} beside the original as {}. Exports decoded data, not the grayscale preview. Existing files are never overwritten.",
                target.file_name().unwrap_or(target.as_os_str()).to_string_lossy(),
                if all {"named Float32 channels"} else {"a single Float32 channel"}).into()),
            None,
            vec![
                Button::new("Cancel", Kind::Normal, |_, _, _| Ok(())),
                Button::new(if all {"Export all planes"} else {"Export plane"}, Kind::Primary, move |_, _, cx| {
                    let (source, target) = (source.clone(), target.clone());
                    let _ = weak.update(cx, |this, cx| {
                        if this.photo_view.tools.busy || !this.photo.as_ref().is_some_and(|(path, _)| *path == source) {
                            return;
                        }
                        this.photo_view.tools.busy = true;
                        let job = cx.background_spawn(async move {
                            if all {
                                rf_win::look::hdr_viewer::save_all_jxl_data_planes(&source, frame, &target)?;
                            } else {
                                rf_win::look::hdr_viewer::save_jxl_data_plane(&source, plane, frame, &target)?;
                            }
                            Ok::<_, anyhow::Error>(target)
                        });
                        cx.spawn(async move |this, cx| {
                            let result = job.await;
                            let _ = this.update(cx, |this, cx| {
                                this.photo_view.tools.busy = false;
                                this.message = Some(match result {
                                    Ok(target) => format!("Saved {}.", target.file_name().unwrap_or(target.as_os_str()).to_string_lossy()).into(),
                                    Err(error) => format!("Could not export JPEG XL data plane: {error}").into(),
                                });
                                cx.notify();
                            });
                        }).detach();
                        cx.notify();
                    });
                    Ok(())
                }),
            ],
            window, cx,
        );
    }

    pub(super) fn confirm_float_jxl_sequence(&mut self,window:&mut Window,cx:&mut Context<Self>){
        use crate::prompt::{self,Button,Kind};
        if !self.can_export_float_jxl_frame(){return;}
        let Some((source,_))=&self.photo else{return;};
        let source=source.clone();
        let weak=cx.entity().downgrade();
        prompt::show(
            "Export Float32 OpenEXR sequence?",
            Some("Save all frames and a timing.json file in a new folder next to the original. This keeps scene-linear RGB and primary alpha, without preview edits or auxiliary planes.".into()),
            None,
            vec![
                Button::new("Cancel",Kind::Normal,|_,_,_|Ok(())),
                Button::new("Export Float32 frames",Kind::Primary,move |_,_,cx|{
                    let source=source.clone();
                    let _=weak.update(cx,|this,cx|this.run_float_jxl_sequence(source,cx));
                    Ok(())
                })
            ],
            window,cx,
        );
    }

    fn run_float_jxl_sequence(&mut self,source:PathBuf,cx:&mut Context<Self>){
        if self.photo_view.tools.busy || !self.photo.as_ref().is_some_and(|(p,_)|*p==source){return;}
        self.photo_view.tools.busy=true;
        self.message=Some("Exporting Float32 frames in the background.".into());
        let job=cx.background_spawn(async move{
            rf_win::look::hdr_viewer::save_float_jxl_animation_sequence(&source)
        });
        cx.spawn(async move |this,cx|{
            let result=job.await;
            let _=this.update(cx,|this,cx|{
                this.photo_view.tools.busy=false;
                this.message=Some(match result{
                    Ok((frames,path))=>format!("Exported {frames} Float32 frames and timing.json to {}.",path.file_name().unwrap_or(path.as_os_str()).to_string_lossy()).into(),
                    Err(e)=>format!("Could not export Float32 frames: {e}").into(),
                });
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    fn jxl_auxiliary_note(source: &Path, target: &Path) -> &'static str {
        if rf_win::look::hdr_viewer::jxl_gain_map_hint(source)
            && !rf_win::look::hdr_viewer::jxl_gain_map_hint(target)
        {
            " The original HDR gain map was not carried into this edited copy."
        } else {
            ""
        }
    }

    pub(in crate::look::media) fn can_save_jxl_uint_tiff(&self) -> bool {
        !self.photo_view.tools.busy && matches!(&self.photo, Some((path, _)) if
            path.is_absolute() && !crate::look::stream::is_network(path)
            && super::super::Probe::ext_of(path)=="jxl"
            && rf_win::look::jxl_uint_tiff::hint(path))
    }

    pub(in crate::look::media) fn can_save_jxl_wide(&self) -> bool {
        !self.photo_view.tools.busy && matches!(&self.photo, Some((path, _)) if
            path.is_absolute() && !crate::look::stream::is_network(path)
            && super::super::Probe::ext_of(path) == "jxl"
            && rf_win::look::jxl_uint_tiff::hint_jxl(path))
    }

    pub(super) fn save_jxl_uint(&mut self, window: &Window, cx: &mut Context<Self>, jxl:bool) {
        if !(if jxl { self.can_save_jxl_wide() } else { self.can_save_jxl_uint_tiff() }) { return; }
        let Some((source, _))=self.photo.as_ref() else {return;};
        let source=source.clone();
        let stem=source.file_stem().unwrap_or_default().to_string_lossy();
        let crop=if self.jxl_uint_crop_active() {
            let Some(((x0,y0),(x1,y1)))=self.photo_view.tools.crop else {
                self.message=Some("Select a crop rectangle first, or exit the crop tool.".into());
                cx.notify();
                return;
            };
            Some([x0,y0,x1,y1])
        } else {None};
        let suffix = match (jxl, crop.is_some()) { (true, true) => "exact layered crop", (true, false) => "exact layers", (false, true) => "exact integer crop", (false, false) => "exact integer samples", };
        let (ext,title,filter)=if jxl {("jxl","Save exact JPEG XL (preserve layers)","JPEG XL image")}
            else {("tiff","Save exact integer TIFF","32-bit unsigned TIFF")};
        let name=source.with_file_name(format!("{stem} - {suffix}.{ext}")).to_string_lossy().into_owned();
        let view=self.photo_view.orient;
        let edits=rf_win::look::jxl_animation_export::JxlAnimationTransform {
            crop:None, clockwise_turns:view.quarter, flip_horizontal:view.horizontal, flip_vertical:view.vertical,
        };
        self.photo_export_job(source, &name,title,filter,ext,window,cx,move |source,target|{
            if jxl {
                rf_win::look::jxl_uint_tiff::save_jxl(source,target,crop.map(|crop|(crop,edits)))?;
                Ok(format!("Saved JPEG XL with original sample precision and supported layers.{}", Self::jxl_auxiliary_note(source, target)))
            } else if let Some(crop)=crop {
                rf_win::look::jxl_uint_tiff::save_crop(source,target,crop,edits)?;
                Ok("Saved the crop to TIFF without rounding or rescaling the original samples.".into())
            } else {
                rf_win::look::jxl_uint_tiff::save(source,target)?;
                Ok("Saved the original unsigned integer samples to TIFF. Preview edits were not applied.".into())
            }
        });
    }

    pub(in crate::look::media) fn can_save_jxl_viewport(&self) -> bool {
        !self.photo_view.tools.busy && self.jxl_uint_crop_active()
            && matches!(&self.photo, Some((path, Photo::Ready(_))) if path.is_absolute()
                && !crate::look::stream::is_network(path)
                && super::super::Probe::ext_of(path) == "jxl")
    }

    pub(super) fn save_jxl_viewport(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.can_save_jxl_viewport() { return; }
        let Some((source, _)) = self.photo.as_ref() else { return; };
        let Some(((x0,y0),(x1,y1))) = self.photo_view.tools.crop else {
            self.message = Some("Select a viewport rectangle first.".into());
            cx.notify();
            return;
        };
        let source = source.clone();
        let name = source.with_file_name(format!("{} - viewport crop.jxl",
            source.file_stem().unwrap_or_default().to_string_lossy()));
        let view = self.photo_view.orient;
        let edits = rf_win::look::jxl_animation_export::JxlAnimationTransform {
            crop: None, clockwise_turns: view.quarter, flip_horizontal: view.horizontal, flip_vertical: view.vertical,
        };
        self.photo_export_job(source, &name.to_string_lossy(), "Save JPEG XL viewport (keeps outside pixels)",
            "JPEG XL image", "jxl", window, cx, move |source, target| {
                rf_win::look::jxl_uint_tiff::save_jxl_viewport(source, target, [x0,y0,x1,y1], edits)?;
                Ok(format!("Saved the viewport without re-encoding. Pixels outside it are still stored in the file.{}", Self::jxl_auxiliary_note(source, target)))
            });
    }

    pub(super) fn save_jxl_rendered_crop(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.can_save_jxl_viewport() { return; }
        let Some((source, _)) = self.photo.as_ref() else { return; };
        let Some(((x0,y0),(x1,y1))) = self.photo_view.tools.crop else {
            self.message = Some("Select a crop rectangle first.".into());
            cx.notify();
            return;
        };
        let source = source.clone();
        let name = source.with_file_name(format!("{} - rendered crop.jxl",
            source.file_stem().unwrap_or_default().to_string_lossy()));
        let view = self.photo_view.orient;
        let edits = rf_win::look::jxl_animation_export::JxlAnimationTransform {
            crop: None, clockwise_turns: view.quarter, flip_horizontal: view.horizontal, flip_vertical: view.vertical,
        };
        let jxl = self.jxl_pack.clone();
        self.photo_export_job(source, &name.to_string_lossy(), "Save JPEG XL rendered crop (flattens frames)",
            "JPEG XL image", "jxl", window, cx, move |source, target| {
                let frames = rf_win::look::jxl_uint_tiff::save_jxl_rendered_crop_with_reference(source, target, [x0,y0,x1,y1], edits, || {
                    let exe = jxl.as_deref().ok_or_else(|| anyhow::anyhow!("Bundled JPEG XL color decoder unavailable"))?;
                    crate::look::media::formats::prepare(exe, crate::look::media::formats::Pack::Jxl)?;
                    exe.parent().map(Path::to_owned).ok_or_else(|| anyhow::anyhow!("Bundled JPEG XL directory unavailable"))
                })?;
                Ok(format!("Saved {frames} rendered JPEG XL frame(s). Outside pixels and hidden layers were not kept. Original unchanged.{}", Self::jxl_auxiliary_note(source, target)))
            });
    }

    pub(in crate::look::media) fn jxl_uint_crop_active(&self) -> bool {
        self.photo_view.tools.mode==super::tools::PhotoTool::Crop
    }

    pub(in crate::look::media) fn can_save_jxl_orientation_edit(&self) -> bool {
        !self.photo_view.tools.busy
            && self.photo_view.tools.mode != super::tools::PhotoTool::Crop
            && self.photo_view.orient != super::Orientation::default()
            && matches!(&self.photo, Some((path, Photo::Ready(_))) if path.is_absolute()
                && !crate::look::stream::is_network(path)
                && super::super::Probe::ext_of(path) == "jxl")
    }

    pub(super) fn save_jxl_orientation_edit(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.can_save_jxl_orientation_edit() { return; }
        let Some((path, _)) = self.photo.as_ref() else { return; };
        let source = path.clone();
        let orientation = self.photo_view.orient;
        let edits = rf_win::look::jxl_animation_export::JxlAnimationTransform {
            crop: None,
            clockwise_turns: orientation.quarter,
            flip_horizontal: orientation.horizontal,
            flip_vertical: orientation.vertical,
        };
        let stem = source.file_stem().unwrap_or_default().to_string_lossy();
        let name = source.with_file_name(format!("{stem} - reoriented.jxl")).to_string_lossy().into_owned();
        self.photo_export_job(source, &name, "Save rotated/flipped JPEG XL (preserve layers)",
            "JPEG XL image", "jxl", window, cx, move |source, target| {
                rf_win::look::jxl_animation_export::save_jxl_orientation_edit(source, target, edits)?;
                Ok("Saved rotation/flip without re-encoding. All layers and data planes preserved; other preview edits were not applied.".into())
            });
    }

    pub(in crate::look::media) fn can_save_composed_jxl(&self) -> bool {
        self.photo_view.frames>0 && !self.photo_view.tools.busy && self.jxl_pack.is_some()
            && matches!(&self.photo,Some((path,Photo::Ready(_))) if path.is_absolute()
                && !crate::look::stream::is_network(path) && super::super::Probe::ext_of(path)=="jxl")
    }

    pub(super) fn save_composed_jxl(&mut self,window:&Window,cx:&mut Context<Self>) {
        if !self.can_save_composed_jxl(){return;}
        let (Some((path,_)),Some(exe))=(&self.photo,self.jxl_pack.clone())else{return;};
        let source=path.clone();
        let Some(transform)=self.jxl_transform() else {
            self.message=Some("Select a crop rectangle first, or exit the crop tool.".into());cx.notify();return;
        };
        let animated=self.photo_view.frames>1;
        let stem=path.file_stem().unwrap_or_default().to_string_lossy();
        let suffix=if animated {"composed animation"}else{"lossless edited copy"};
        let name=path.with_file_name(format!("{stem} - {suffix}.jxl")).to_string_lossy().into_owned();
        let (title,label)=if animated {("Save lossless JPEG XL animation from original frames","JPEG XL animation")}
            else {("Save lossless JPEG XL still from original pixels","JPEG XL image")};
        self.photo_export_job(source,&name,title,label,"jxl",window,cx,move |source,target|{
            let frames=crate::look::media::formats::export_composed_jxl(&exe,source,target,transform,animated)?;
            Ok(if animated {format!("Saved {frames} JPEG XL frames at original precision with original timing and loops. Original unchanged.")}
                else {"Saved a lossless JPEG XL copy at the original color precision. Original unchanged.".into()})
        });
    }


    fn jxl_transform(&self)->Option<rf_win::look::jxl_animation_export::JxlAnimationTransform> {
        let orientation=self.photo_view.orient;
        let crop=if self.photo_view.tools.mode==super::tools::PhotoTool::Crop {
            let selected=(||{
                let selection=self.photo_view.tools.crop?;
                let (width,height,_)=self.photo_view.metadata?;
                let (w,h)=(width as usize,height as usize);
                let (dw,dh)=orientation.dimensions(w,h);
                let [l,t,r,b]=super::tools::crop_pixels(Some(selection),dw,dh)?;
                let corners=[(l,t),(r-1,t),(l,b-1),(r-1,b-1)].map(|(x,y)|orientation.source(x,y,w,h));
                let x_min=corners.iter().map(|p|p.0).min()?;
                let y_min=corners.iter().map(|p|p.1).min()?;
                let x_max=corners.iter().map(|p|p.0).max()?+1;
                let y_max=corners.iter().map(|p|p.1).max()?+1;
                Some([x_min as u32,y_min as u32,x_max as u32,y_max as u32])
            })();
            Some(selected?)
        }else{None};
        Some(rf_win::look::jxl_animation_export::JxlAnimationTransform{
            crop,clockwise_turns:orientation.quarter,flip_horizontal:orientation.horizontal,flip_vertical:orientation.vertical,
        })
    }

    pub(in crate::look::media) fn can_resize_jxl(&self)->bool {
        self.photo_view.frames==1 && self.can_save_composed_jxl()
    }

    pub(super) fn resize_jxl(&mut self, window:&mut Window, cx:&mut Context<Self>) {
        use crate::prompt::{self,Button,Kind};
        if !self.can_resize_jxl() {return;}
        let Some((path,_))=&self.photo else{return;};
        let Some(transform)=self.jxl_transform() else {
            self.message=Some("Select a crop rectangle first, or exit the crop tool.".into());cx.notify();return;
        };
        let source=path.clone();
        let (w,h,_)=self.photo_view.metadata.unwrap_or((1,1,None));
        let [l,t,r,b]=transform.crop.unwrap_or([0,0,w,h]);
        let (w,h)=self.photo_view.orient.dimensions((r-l) as usize,(b-t) as usize);
        let weak=cx.entity().downgrade();
        prompt::show("Resize and save JPEG XL",Some(
            "Enter width × height. Resamples the original at its native precision. Requires an original-profile still with optional straight alpha. Not for gain-map or auxiliary-plane images.".into()),
            Some((format!("{w}x{h}"),"Width x height".into())),
            vec![Button::new("Cancel",Kind::Normal,|_,_,_|Ok(())),
            Button::new("Save resized copy",Kind::Primary,move |text,window,cx|{
                let text=text.unwrap_or_default().replace(['X','×'],"x");
                let size=text.split_once('x').and_then(|(a,b)|Some((a.trim().parse::<u32>().ok()?,b.trim().parse::<u32>().ok()?)))
                    .filter(|&(w,h)| (1..=8192).contains(&w) && (1..=8192).contains(&h)
                        && u64::from(w)*u64::from(h)<=8_388_608)
                    .ok_or_else(||"Enter width x height, up to 8192 pixels per side and 8,388,608 total pixels.".to_string())?;
                let _=weak.update(cx,|this,cx|{
                    if this.photo.as_ref().is_none_or(|(p,_)|p!=&source) {return;}
                    let Some(exe)=this.jxl_pack.clone() else{return;};
                    let stem=source.file_stem().unwrap_or_default().to_string_lossy();
                    let name=source.with_file_name(format!("{stem} - {}x{}.jxl",size.0,size.1)).to_string_lossy().into_owned();
                    this.photo_export_job(source.clone(),&name,"Save resized JPEG XL copy","JPEG XL image","jxl",window,cx,
                        move |source,target|{
                            crate::look::media::formats::export_resized_jxl(&exe,source,target,transform,size)?;
                            Ok("Saved a resized JPEG XL copy with its original precision and color profile. Original unchanged.".into())
                        });
                });
                Ok(())
            })],window,cx);
    }

    pub(in crate::look::media) fn can_configure_jxl(&self) -> bool {
        use crate::look::media::formats::{JxlEncode,JxlExport};
        self.can_export_jxl(JxlExport::Custom(JxlEncode::parse("1,5",false).expect("valid settings seed")))
    }

    pub(super) fn configure_jxl(&mut self, window:&mut Window, cx:&mut Context<Self>) {
        use crate::prompt::{self,Button,Kind};
        use crate::look::media::formats::{JxlEncode,JxlExport};
        if !self.can_configure_jxl() { return; }
        let Some((path,_))=&self.photo else {return;};
        let source=path.clone();
        let weak=cx.entity().downgrade();
        let make=|label:&'static str, kind:Kind, progressive:bool| {
            let weak=weak.clone();
            let source=source.clone();
            Button::new(label,kind,move |input,window,cx|{
                let settings=JxlEncode::parse(&input.unwrap_or_default(),progressive).map_err(|e|e.to_string())?;
                let _=weak.update(cx,|this,cx|{
                    if this.photo.as_ref().is_some_and(|(p,_)|p==&source) {
                        this.save_jxl_photo(JxlExport::Custom(settings),window,cx);
                    }
                });
                Ok(())
            })
        };
        prompt::show("JPEG XL encoder settings",Some(
            "Enter distance and effort, separated by a comma. Distance: 0 is lossless, 1 is near-lossless, higher means smaller files. Or use q0–q100. Effort: 1–10; higher takes longer. Preview edits aren’t applied.".into()),
            Some(("1.00, 5".into(),"Distance or quality, effort".into())),
            vec![Button::new("Cancel",Kind::Normal,|_,_,_|Ok(())),
            make("Save progressive copy",Kind::Normal,true),make("Save copy",Kind::Primary,false)],window,cx);
    }

    pub(in crate::look::media) fn can_export_jxl(&self, mode: crate::look::media::formats::JxlExport) -> bool {
        use crate::look::media::formats::JxlExport::{CreatePreview, Exact, Exif, Icc, Jumbf, Xmp};
        matches!(&self.photo, Some((path, _)) if path.is_absolute()
            && !crate::look::stream::is_network(path) && mode.source_supported(path))
            && !self.photo_view.tools.busy
            && (matches!(mode, Exact | Exif | Icc | Jumbf | Xmp | CreatePreview) || self.jxl_pack.is_some())
            && match mode {
                CreatePreview => self.photo_view.frames == 1,
                crate::look::media::formats::JxlExport::Timed => self.photo_view.frames > 1,
                crate::look::media::formats::JxlExport::Preview | crate::look::media::formats::JxlExport::PreviewFloat => self.photo_view.color.as_ref()
                    .and_then(|c|c.jxl()).is_some_and(|jxl| jxl.fields.iter().any(|(key, _)| key == "Embedded preview")),
                crate::look::media::formats::JxlExport::Icc => self.photo_view.color.as_ref()
                    .and_then(|c|c.jxl()).is_some_and(|jxl|jxl.profile.starts_with("Embedded ICC")),
                crate::look::media::formats::JxlExport::Lossless | crate::look::media::formats::JxlExport::Progressive | crate::look::media::formats::JxlExport::Custom(_) => self.photo_view.frames == 1,
                _ => true,
            }
    }

    pub(super) fn save_jxl_photo(&mut self, mode: crate::look::media::formats::JxlExport, window: &Window, cx: &mut Context<Self>) {
        use crate::look::media::formats::JxlExport::*;
        if !self.can_export_jxl(mode) { return; }
        // Source compression is inspected on the worker, not while opening the save dialog.
        let Some((source, _)) = self.photo.as_ref() else { return; };
        let source = source.clone();
        let exe = self.jxl_pack.clone().unwrap_or_default();
        let (title, label, suffix, extension, message) = match mode {
            Lossless => ("Encode original as JPEG XL", "JPEG XL image", "converted", "jxl",
                "JPEG XL saved from the original. Preview edits were not applied."),
            Timed => ("Encode animation as JPEG XL", "JPEG XL animation", "converted animation", "jxl",
                "JPEG XL animation saved with original timing and loop count. Preview edits were not applied."),
            Progressive => ("Encode original as JPEG XL", "JPEG XL image", "converted", "jxl",
                "JPEG XL saved. Progressive encoding applies only to lossy copies."),
            Custom(settings) => ("Save JPEG XL with custom settings","JPEG XL image","custom encode","jxl",settings.notice()),
            RecoverJpeg => ("Recover original JPEG exactly", "JPEG image", "reconstructed", "jpg",
                "Original JPEG reconstructed byte for byte. No JPEG re-encoding was done."),
            Exif => ("Extract embedded EXIF", "EXIF metadata", "metadata", "exif", "Embedded EXIF saved. It may include location and camera data."),
            Icc => ("Extract embedded color profile", "ICC color profile", "embedded color", "icc", "Embedded source ICC profile saved."),
            CreatePreview => ("Generate embedded JPEG XL preview", "JPEG XL image", "authored preview", "jxl", "Embedded preview generated in the copy. Primary image samples were not re-encoded."),
            PreviewFloat => ("Save embedded JPEG XL preview as Float32 TIFF", "Float32 TIFF", "embedded preview", "tiff", "Embedded source preview saved as Float32 with its output ICC profile. Original unchanged."),
            Preview => ("Save embedded JPEG XL preview as PNG", "PNG preview", "embedded preview", "png", "Embedded source preview saved. Original unchanged."),
            Xmp => ("Extract embedded XMP", "XMP metadata", "metadata", "xmp", "Embedded XMP saved."),
            Jumbf => ("Extract embedded JUMBF", "JUMBF metadata", "metadata", "jumbf", "Embedded JUMBF saved."),
            Exact => ("Save exact JPEG XL copy", "JPEG XL image", "exact copy", "jxl",
                "Exact JPEG XL copy saved, including all frames, extra channels, and metadata."),
        };
        let stem = source.file_stem().unwrap_or_default().to_string_lossy();
        let name = source.with_file_name(format!("{stem} - {suffix}.{extension}")).to_string_lossy().into_owned();
        self.photo_export_job_with_input(source,&name,title,label,extension,None,window,cx,
            matches!(mode,Lossless|Progressive|Custom(_)|Timed),move|source,target,_,large| {
            crate::look::media::formats::export_jxl(&exe,source,target,mode,large)?;
            Ok(message.into())
        });
    }

    pub(super) fn photo_export_job(
        &mut self, source: PathBuf, name: &str, title: &'static str, label: &'static str, extension: &'static str,
        window: &Window, cx: &mut Context<Self>,
        job: impl FnOnce(&Path,&Path) -> anyhow::Result<String> + Send + 'static,
    ) {
        self.photo_export_job_with_input(source, name, title, label, extension, None,
            window, cx, false, move |source, target, _, _| job(source, target));
    }

    pub(super) fn photo_conversion_job(
        &mut self, source:PathBuf, name:&str, title:&'static str, label:&'static str, extension:&'static str,
        window:&Window, cx:&mut Context<Self>, job:impl FnOnce(&Path,&Path,bool)->anyhow::Result<String>+Send+'static,
    ){
        self.photo_export_job_with_input(source,name,title,label,extension,None,window,cx,true,
            move |source,target,_,large|job(source,target,large));
    }

    fn photo_export_job_with_input(
        &mut self, source: PathBuf, name: &str, title: &'static str, label: &'static str,
        extension: &'static str, input: Option<(&'static str, &'static str, &'static str)>,
        window: &Window, cx: &mut Context<Self>, conversion:bool,
        job: impl FnOnce(&Path, &Path, Option<&Path>, bool) -> anyhow::Result<String> + Send + 'static,
    ) {
        if self.photo_view.tools.busy { return; }
        let name = name.to_owned();
        let owner = crate::look::window::hwnd_of(window);
        let input_picker = input.map(|(title, label, spec)| crate::look::media::dialogs::select_one(
            cx, title, Some((label, spec)), source.parent(), owner,
        ));
        self.photo_view.tools.busy = true;
        cx.spawn(async move |this,cx| {
            let input_path = match input_picker {
                Some(reply) => reply.await.ok().and_then(Result::ok).flatten(),
                None => None,
            };
            let result = if (input.is_none() || input_path.is_some()) && this.upgrade().is_some() {
                let answer = cx.update(|cx| crate::look::media::dialogs::save_suggested(
                    cx, title, Path::new(&name), (label, &format!("*.{extension}")), owner,
                ));
                if let Ok(Ok(Some(mut target))) = answer.await {
                    target.set_extension(extension);
                    let large=conversion && this.update(cx,|app,_|app.take_large_conversion()).unwrap_or(false);
                    Some(cx.background_spawn(async move {
                        crate::look::media::conversion_ui::check_conversion_disk(&target)?;
                        job(&source, &target, input_path.as_deref(), large)
                    }).await)
                } else { None }
            } else { None };
            let _ = this.update(cx, |this,cx| {
                this.photo_view.tools.busy = false;
                if let Some(result) = result {
                    this.message = Some(match result {
                        Ok(message) => message.into(),
                        Err(error) => {
                            log::warn!("DirectLook photo export failed: {error:#}");
                            format!("Could not export photo: {error}").into()
                        },
                    });
                }
                cx.notify();
            });
        }).detach();
    }
}
