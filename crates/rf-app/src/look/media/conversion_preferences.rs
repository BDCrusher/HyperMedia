//! Persisted DirectLook conversion defaults, independent of the library.
use super::MediaApp;
use crate::theme::Palette;

use gpui_kit::component::v_flex;
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use std::{cell::Cell, collections::BTreeMap, path::{Path, PathBuf}, rc::Rc, sync::Mutex};
use crate::prompt::{self, Button, Choice, Kind, Range};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub(super) struct Profile {
    pub quality:Option<u8>,
    pub lossless:Option<bool>,
    pub effort:Option<u8>,
    pub bitrate:Option<u16>,
}
#[derive(Default,Deserialize,Serialize)]
#[serde(default)]
struct Preferences { allow_large:bool, formats:BTreeMap<String,Profile> }
static SAVE:Mutex<()>=Mutex::new(());

fn path()->Option<PathBuf>{crate::settings::app_dir().map(|p|p.join("directlook-conversion.json"))}
fn load()->Preferences {
    let Some(path)=path() else{return Preferences::default()};
    use std::io::Read;
    let mut contents=Vec::new();
    if std::fs::File::open(path).and_then(|f|f.take(65537).read_to_end(&mut contents)).is_err() || contents.len()>65536 {
        return Preferences::default();
    }
    serde_json::from_slice(&contents).unwrap_or_default()
}
fn change(apply:impl FnOnce(&mut Preferences))->anyhow::Result<()> {
    let _guard=SAVE.lock().map_err(|_|anyhow::anyhow!("Conversion settings are busy."))?;
    let path=path().ok_or_else(||anyhow::anyhow!("No DirectLook profile folder."))?;
    let mut prefs=load();
    apply(&mut prefs);
    if let Some(dir)=path.parent(){std::fs::create_dir_all(dir)?;}
    let stage=path.with_extension(format!("{}.tmp",std::process::id()));
    let data=serde_json::to_vec_pretty(&prefs)?;
    std::fs::write(&stage,data)?;
    if let Err(err)=std::fs::rename(&stage,&path) {
        let _=std::fs::remove_file(&stage);
        return Err(err.into());
    }
    Ok(())
}
pub(super) fn profile(ext:&str)->Profile {load().formats.get(ext).copied().unwrap_or_default()}
pub(super) fn large_default()->bool{load().allow_large}

#[derive(Clone, Copy)]
enum Spec { Png, Quality(u8), Compression { effort: bool, default_quality: u8, max_quality: u8, note: &'static str }, Bitrate(u16,u16,u16), Fixed(&'static str) }

fn spec(key:&str)->Spec {
    match key {
        "still-png"=>Spec::Png,
        "still-jpg"|"jpg"=>Spec::Quality(95),
        "still-avif"=>Spec::Compression {effort:true,default_quality:90,max_quality:100,
            note:"Exact 8-bit SDR AVIF needs the optional FFmpeg pack. Without it, Match source uses the built-in lossy encoder."},
        "mp4"|"mp4-av1"|"mp4-av1-software"|"webm"=>Spec::Quality(80),
        "jxl"|"jxl-still"|"jxl-progressive"=>Spec::Compression {
            effort:true, default_quality:90, max_quality:99,
            note:"High-precision sources may require the dedicated lossless export.",
        },
        "jxl-animation"=>Spec::Compression {
            effort:true, default_quality:85, max_quality:99,
            note:"10 gives JPEG XL the most effort. It can be much slower and use more CPU and memory.",
        },
        "webp"|"still-webp"|"animated-webp"=>Spec::Compression {
            effort:false, default_quality:85, max_quality:100,
            note:"WebP exports use SDR pixels.",
        },
        "mp3"=>Spec::Bitrate(128,32,320),
        "opus"=>Spec::Bitrate(128,24,256),
        "m4a"=>Spec::Bitrate(192,64,320),
        "still-bmp"|"still-tiff"|"still-ico"|"animated-apng"|"flac"|"wav"=>
            Spec::Fixed("DirectLook’s encoder for this option is lossless. Pick another format if you want lossy compression."),
        "still-gif"|"animated-gif"=>Spec::Fixed("GIF uses a limited color palette. This encoder does not have an adjustable quality setting."),
        _=>Spec::Fixed("This option copies existing streams or uses fixed encoder settings. There is no quality setting.")
    }
}
impl Profile {
    pub(super) fn prefers_lossless(self, source:&Path)->bool {
        self.lossless.or_else(||rf_win::look::source_compression::detect(source)).unwrap_or(true)
    }

    pub(super) fn quality(self, default:u8, limit:u8)->u8 {
        self.quality.unwrap_or(default).clamp(1,limit)
    }
}

fn control(label: &str, value: Rc<Cell<u16>>, min: u16, max: u16,
    display: impl Fn(u16) -> String + 'static) -> Range {
    value.set(value.get().clamp(min,max));
    Range { label: label.to_owned().into(), value, min, max, display: Rc::new(display),
        visible: None, shortcuts: Vec::new() }
}

#[derive(Default)]
struct Draft {
    mode: Option<Rc<Cell<usize>>>,
    quality: Option<Rc<Cell<u16>>>,
    effort: Option<Rc<Cell<u16>>>,
    bitrate: Option<Rc<Cell<u16>>>,
    zero_effort_is_auto: bool,
}

impl Draft {
    fn profile(&self) -> Profile {
        Profile {
            lossless: self.mode.as_ref().and_then(|c|match c.get() {1=>Some(false),2=>Some(true),_=>None}),
            quality: self.quality.as_ref().map(|v|v.get() as u8),
            effort: self.effort.as_ref().map(|v|v.get() as u8)
                .filter(|v|*v!=0 || !self.zero_effort_is_auto),
            bitrate: self.bitrate.as_ref().map(|v|v.get()),
        }
    }
}

fn edit_controls(key: &str, spec: Spec, saved: Profile) -> (Draft, Vec<Choice>, Vec<Range>, String) {
    let mut draft=Draft::default();
    let mut choices=Vec::new();
    let mut ranges=Vec::new();
    let note=match spec {
        Spec::Png => {
            let n=Rc::new(Cell::new(u16::from(saved.effort.unwrap_or(1))));
            ranges.push(control("Compression",n.clone(),0,9,|v|if v==0 {"None".into()} else {v.to_string()}));
            draft.effort=Some(n);
            "PNG is always lossless. Higher compression takes longer without changing the pixels."
        }
        Spec::Quality(default) => {
            let n=Rc::new(Cell::new(u16::from(saved.quality(default,100))));
            ranges.push(control("Quality",n.clone(),1,100,|v|format!("{v} / 100")));
            draft.quality=Some(n);
            "Higher quality usually means a larger file."
        }
        Spec::Bitrate(default,min,max) => {
            let n=Rc::new(Cell::new(saved.bitrate.unwrap_or(default)));
            let mut row=control("Bitrate",n.clone(),min,max,|v|format!("{v} kbps"));
            row.shortcuts=vec![("Default".into(),default),("Max".into(),max)];
            ranges.push(row);
            draft.bitrate=Some(n);
            "Higher bitrate usually means a larger file."
        }
        Spec::Compression {effort,default_quality,max_quality,note} => {
            let selected=Rc::new(Cell::new(match saved.lossless {Some(false)=>1,Some(true)=>2,None=>0}));
            choices.push(Choice {label:"Compression mode".into(),
                options:vec!["Match source".into(),"Lossy".into(),"Lossless".into()],selected:selected.clone()});
            draft.mode=Some(selected.clone());
            let n=Rc::new(Cell::new(u16::from(saved.quality(default_quality,max_quality))));
            let mut quality=control("Lossy quality",n.clone(),1,u16::from(max_quality),
                move |v|format!("{v} / {max_quality}"));
            let mode=selected.clone();
            quality.visible=Some(Rc::new(move ||mode.get()!=2));
            draft.quality=Some(n);
            ranges.push(quality);
            if effort {
                let max=if key=="jxl" {9} else {10};
                let n=Rc::new(Cell::new(u16::from(saved.effort.unwrap_or(0))));
                let mut row=control("Compression effort",n.clone(),0,max,
                    |v|if v==0 {"Auto".into()} else {v.to_string()});
                row.shortcuts=vec![("Auto".into(),0),("Max".into(),max)];
                if key=="still-avif" {
                    let mode=selected.clone();
                    row.visible=Some(Rc::new(move ||mode.get()!=2));
                }
                draft.effort=Some(n);
                draft.zero_effort_is_auto=true;
                ranges.push(row);
            }
            note
        }
        Spec::Fixed(text) => text,
    };
    (draft,choices,ranges,note.to_owned())
}
impl MediaApp {
    fn set_large_conversion_default(&mut self, allow: bool, cx: &mut Context<Self>) -> Result<(), String> {
        change(|p| p.allow_large = allow).map_err(|e| e.to_string())?;
        self.conversion_large_default = allow;
        cx.notify();
        Ok(())
    }

    pub(super) fn conversion_settings(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let selected = self.conversion_large_default;
        let control=self.preference_switch("conversion-large-jobs","Allow large conversion jobs",selected,true,&p,cx,|this,cx| {
            let allow=!this.conversion_large_default;
            if let Err(err)=this.set_large_conversion_default(allow,cx) {
                this.message=Some(format!("Could not save conversion limits: {err}").into());cx.notify();
            }
        });
        v_flex().gap_2().child(crate::settings_view::section(&p,"Conversion limits"))
            .child(crate::settings_view::card(&p,gpui_kit::assets::IconName::Image,"Allow large conversion jobs",
                Some("Relaxes file and duration limits for supported conversions. RAM, disk space and format limits still apply. Off uses automatic limits."),control))
    }

    pub(super) fn take_large_conversion(&mut self)->bool {
        std::mem::take(&mut self.allow_conversion_once) || large_default()
    }
    pub(super) fn allow_large_conversion_once(&mut self){self.allow_conversion_once=true;}
    pub(super) fn conversion_limits(&mut self, window:&mut Window, cx:&mut Context<Self>) {
        let weak=cx.entity().downgrade();
        let automatic_app=weak.clone();
        let large_app=weak.clone();
        let selected=if large_default() {"Allow large jobs"} else {"Automatic"};
        let one=if self.allow_conversion_once {" A one-time override is ready."} else {""};
        prompt::show("Conversion limits",Some(format!(
            "Current default: {selected}.{one} Large jobs relax file, duration, and work limits only where the encoder can stream safely. RAM, free disk space, and format limits still apply."
        ).into()),None,vec![
            Button::new("Cancel",Kind::Normal,|_,_,_|Ok(())),
            Button::new("Allow next job",Kind::Normal,move |_,_,cx|{
                let _=weak.update(cx,|app,cx|{app.allow_large_conversion_once();app.message=Some("Large conversion enabled for the next job.".into());cx.notify();});
                Ok(())
            }),
            Button::new("Automatic",Kind::Normal,move |_,_,cx|
                automatic_app.update(cx, |app,cx|app.set_large_conversion_default(false,cx)).map_err(|e|e.to_string())?),
            Button::new("Allow large jobs",Kind::Primary,move |_,_,cx|
                large_app.update(cx, |app,cx|app.set_large_conversion_default(true,cx)).map_err(|e|e.to_string())?),
        ],window,cx);
    }
    pub(super) fn conversion_defaults(&mut self,key:&'static str,label:&str,window:&mut Window,cx:&mut Context<Self>) {
        let mode=spec(key);
        let saved=profile(key);
        let title=format!("{label} conversion defaults");
        let (draft,choices,ranges,note)=edit_controls(key,mode,saved);
        if ranges.is_empty() {
            prompt::show(title,Some(note),None,vec![Button::new("Close",Kind::Normal,|_,_,_|Ok(()))],window,cx);
            return;
        }
        prompt::show_controls(title,Some(note),choices,ranges,vec![
            Button::new("Cancel",Kind::Normal,|_,_,_|Ok(())),
            Button::new("Reset defaults",Kind::Normal,move |_,_,_|change(|p|{p.formats.remove(key);}).map_err(|e|e.to_string())),
            Button::new("Save defaults",Kind::Primary,move|_,_,_|{
                let value=draft.profile();
                change(|p|{p.formats.insert(key.to_string(),value);}).map_err(|e|e.to_string())
            }),
        ],window,cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{edit_controls, spec, Profile};

    #[test]
    fn sliders_preserve_ranges_and_automatic_effort() {
        let (draft,_,rows,_)=edit_controls("jxl-animation",spec("jxl-animation"),Profile::default());
        assert_eq!(draft.profile().quality,Some(85));
        assert_eq!(draft.profile().effort,None);
        assert_eq!((rows[0].min,rows[0].max),(1,99));
        rows[1].value.set(10);
        draft.mode.as_ref().unwrap().set(2);
        assert_eq!(draft.profile().lossless,Some(true));
        assert_eq!(draft.profile().effort,Some(10));
        assert!(!(rows[0].visible.as_ref().unwrap())());
    }

    #[test]
    fn png_zero_and_full_bitrate_are_not_lost() {
        let (draft,_,rows,_)=edit_controls("still-png",spec("still-png"),Profile::default());
        rows[0].value.set(0);
        assert_eq!(draft.profile().effort,Some(0));
        let (draft,_,rows,_)=edit_controls("m4a",spec("m4a"),Profile::default());
        rows[0].value.set(320);
        assert_eq!(draft.profile().bitrate,Some(320));
    }
}
