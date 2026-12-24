//! In-app output confirmation for built-in conversion. The OS picker remains available to browse.
use std::{ffi::OsString,path::{Path,PathBuf}};
use gpui_kit::*;
use gpui_kit::component::{h_flex,v_flex};
use gpui_kit::component::input::{Input,InputEvent,InputState};
use super::{FileKind,MediaApp,file_kind,formats,native_export,view::press_button};

const FREE_DISK_RESERVE:u64=512*1024*1024;
pub(super) fn conversion_disk_budget(destination:&Path)->anyhow::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{core::PCWSTR,Win32::Storage::FileSystem::GetDiskFreeSpaceExW};
    let parent=destination.parent().ok_or_else(||anyhow::anyhow!("Invalid export destination"))?;
    let path=parent.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>();
    let mut free=0u64;
    unsafe {GetDiskFreeSpaceExW(PCWSTR(path.as_ptr()),Some(&mut free),None,None)}
        .map_err(|_|anyhow::anyhow!("Could not check free space for the export"))?;
    anyhow::ensure!(free>FREE_DISK_RESERVE,"Not enough free space; conversions leave at least 512 MiB available.");
    Ok(free-FREE_DISK_RESERVE)
}

pub(super) fn check_conversion_disk(destination:&Path)->anyhow::Result<()> {
    conversion_disk_budget(destination).map(|_|())
}

pub(super) struct ExportPrompt {
    large:bool,
    source:PathBuf,
    ext:&'static str,
    target:PathBuf,
    input:Entity<InputState>,
    _enter:Subscription,
}

pub(super) struct ExportRecovery {
    source: PathBuf,
    ext: &'static str,
    issue: formats::MkvIssue,
}

fn target_extension(token:&str)->&str {
    if matches!(token,"webm-copy"|"webm-opus") {"webm"}
    else if token=="aac-copy" {"m4a"}
    else if token=="opus-copy" {"opus"}
    else if matches!(token,"mp4-av1"|"mp4-av1-software") {"mp4"}
    else if matches!(token,"mkv-copy"|"mkv-text"|"mkv-text-nodata"|"mkv-av") {"mkv"}
    else if matches!(token,"mkv-subs"|"mkv-subs-copy") {"mks"} else {token}
}

fn opus_metadata(source:&Path)->Vec<(String,String)> {
    let tags=super::catalog::music_tags(vec![source.to_owned()],&std::sync::atomic::AtomicBool::new(false),None);
    let Some(info)=tags.tracks.get(source) else {return Vec::new();};
    let mut fields=vec![
        ("TITLE",info.title.clone()),("ALBUM",info.album.clone()),("ARTIST",info.artist.clone()),
        ("ALBUMARTIST",info.album_artist.clone()),("DATE",info.year.clone()),("GENRE",info.genre.clone()),
    ];
    if let Some(track)=info.track{fields.push(("TRACKNUMBER",track.to_string()));}
    if let Some(disc)=info.disc{fields.push(("DISCNUMBER",disc.to_string()));}
    fields.into_iter().map(|(k,v)|(k.to_owned(),v)).collect()
}

fn suggested_name(source:&Path,ext:&str)->OsString{
    let mut stem=source.file_stem().unwrap_or_else(||source.as_os_str()).to_os_string();
    stem.push(match ext {"aac-copy" => " - AAC copy.", "opus-copy" => " - Opus copy.", "mp4-av1" | "mp4-av1-software" => " - AV1 export.", "mkv-copy" => " - remux.", "mkv-text" => " - ASS subtitles.", "mkv-text-nodata" => " - without data tracks.", "mkv-av" => " - video and audio.", "mkv-subs" | "mkv-subs-copy" => " - captions.", _ => " - export."});
    stem.push(target_extension(ext));
    stem
}

impl MediaApp {
    pub(super) fn show_export_prompt(&mut self, source:PathBuf, ext:&'static str,window:&mut Window,cx:&mut Context<Self>){
        self.export_recovery=None;
        let target=source.with_file_name(suggested_name(&source,ext));
        let input=cx.new(|cx|InputState::new(window,cx).default_value(target.to_string_lossy().into_owned()));
        let _enter=cx.subscribe_in(&input,window,|this,_,event:&InputEvent,window,cx|{
            if matches!(event,InputEvent::PressEnter{..}){this.submit_export_prompt(window,cx);}
        });
        self.export_prompt=Some(ExportPrompt{large:false,source,ext,target,input:input.clone(),_enter});
        self.message=None;
        window.focus(&input.read(cx).focus_handle(cx),cx);
        cx.notify();
    }

    pub(super) fn close_export_prompt(&mut self,window:&mut Window,cx:&mut Context<Self>){
        self.export_prompt=None;
        window.focus(&self.focus,cx);
        cx.notify();
    }

    fn submit_export_prompt(&mut self,window:&mut Window,cx:&mut Context<Self>){
        if self.format_export.is_some(){return;}
        let Some(prompt)=&self.export_prompt else{return;};
        let value=prompt.input.read(cx).value();
        let parsed=if value.as_ref()==prompt.target.to_string_lossy() {
            prompt.target.clone()
        } else {PathBuf::from(value.trim().trim_matches('"'))};
        if !parsed.is_absolute() || parsed.file_name().is_none() {
            self.message=Some("Enter a full destination path, including the file name.".into());
            cx.notify();
            return;
        }
        let (source,ext,large)=(prompt.source.clone(),prompt.ext,prompt.large);
        self.close_export_prompt(window,cx);
        self.start_format_export(source,parsed,ext,large,cx);
    }

    pub(super) fn render_export_prompt(&self,cx:&mut Context<Self>)->Option<AnyElement>{
        let prompt=self.export_prompt.as_ref()?;
        let source=prompt.source.clone();
        let ext=prompt.ext;
        let title=format!("Export {} copy",target_extension(ext).to_ascii_uppercase());
        let description=if ext=="mp4"{
            "H.264 video up to 1080p, with AAC audio when present. The original stays unchanged."
        } else if ext=="webm-copy" {
            "Copies compatible video and audio without quality loss. The original stays unchanged."
        } else if ext=="mp4-av1" {
            "Encodes AV1 up to 1080p with AAC audio when present. Tries Windows first, then installed FFmpeg."
        } else if ext=="mp4-av1-software" {
            "Encodes AV1 up to 1080p with installed FFmpeg, without depending on Windows AV1 encoding."
        } else if ext=="mkv-copy" {
            "Copies all compatible tracks and chapters into MKV without re-encoding. Fails if a track cannot be copied."
        } else if ext=="mkv-text" {
            "Copies video and audio. Converts text to ASS and keeps supported MKV bitmap and ASS/SSA tracks unchanged. Styling can change for converted text."
        } else if ext=="mkv-text-nodata" {
            "Drops only data streams. Keeps chapter markers and compatible media; converts text captions to ASS where needed."
        } else if ext=="mkv-av" {
            "Copies video and audio and keeps chapter markers. Leaves subtitles, attachments, and data streams out of this copy."
        } else if matches!(ext,"mkv-subs"|"mkv-subs-copy") {
            "Saves captions separately in MKS. Video and audio are not included. The source stays unchanged."
        } else if ext=="opus-copy" {
            "Copies one compatible Opus track to Ogg without re-encoding. Video and other streams are not included."
        } else if ext=="aac-copy" {
            "Copies one compatible AAC track without re-encoding. Video and other streams are not included."
        } else if ext=="m4a" {
            "Saves the audio as AAC in an M4A file. The source stays unchanged."
        } else if ext=="webm-opus" {
            "Copies the original Opus audio into a WebM file without re-encoding."
        } else {"Choose where to save the converted copy. The original stays unchanged."};
        Some(v_flex().id("directlook-export-prompt").px_4().py_3().gap_2().w_full()
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(title))
            .child(div().text_xs().child(description))
            .child(press_button("allow-large-conversion",self,cx).label(if prompt.large{"Large job allowed"}else{"Allow large job"})
                .on_click(cx.listener(|this,_,_,cx|{if let Some(prompt)=&mut this.export_prompt{prompt.large=!prompt.large;cx.notify();}})))
            .child(h_flex().w_full().gap_2().items_center()
                .child(div().flex_1().min_w_0().child(Input::new(&prompt.input).w_full()))
                .child(press_button("browse-conversion",self,cx).label("Browse…").accessibility_label("Browse export destination")
                    .on_click(cx.listener(move |this,_,window,cx|this.browse_export_path(source.clone(),ext,window,cx))))
                .child(press_button("save-conversion",self,cx).label("Save").accessibility_label("Save conversion")
                    .on_click(cx.listener(|this,_,window,cx|this.submit_export_prompt(window,cx))))
                .child(press_button("cancel-conversion",self,cx).label("Cancel").accessibility_label("Cancel conversion")
                    .on_click(cx.listener(|this,_,window,cx|this.close_export_prompt(window,cx)))))
            .into_any_element())
    }

    pub(super) fn render_export_recovery(&self,cx:&mut Context<Self>)->Option<AnyElement>{
        let recovery=self.export_recovery.as_ref()?;
        use formats::MkvIssue::*;
        let primary=match (recovery.issue,recovery.ext) {
            (SubtitleCodec,"mkv-copy")=>Some(("Convert text subtitles to ASS","mkv-text")),
            (DataTrack,"mkv-copy"|"mkv-text")=>Some(("Keep chapters, omit data tracks","mkv-text-nodata")),
            (BitmapSubtitle,"mkv-text"|"mkv-text-nodata")=>Some(("Copy original subtitles in MKV","mkv-copy")),
            _=>None,
        };
        let source=recovery.source.clone();
        let mut buttons=Vec::new();
        if let Some(action)=primary {buttons.push(action);}
        if !matches!(recovery.ext,"mkv-subs"|"mkv-subs-copy") {
            buttons.push(("Save subtitles separately",if recovery.issue==BitmapSubtitle{"mkv-subs-copy"}else{"mkv-subs"}));
        }
        if recovery.ext!="mkv-av" {buttons.push(("Save video and audio only","mkv-av"));}
        let children=buttons.into_iter().enumerate().map(|(i,(label,ext))|{
            let source=source.clone();
            press_button(("export-recovery",i),self,cx).label(label).accessibility_label(label)
                .on_click(cx.listener(move |this,_,window,cx|this.show_export_prompt(source.clone(),ext,window,cx)))
        });
        Some(v_flex().id("directlook-export-recovery").w_full().gap_2().px_4().py_3()
            .child(div().text_sm().child("Choose what to save. The original has not changed."))
            .child(v_flex().gap_1().children(children)
                .child(press_button("close-export-recovery",self,cx).label("Dismiss export options")
                    .on_click(cx.listener(|this,_,_,cx|{this.export_recovery=None;cx.notify();}))))
            .into_any_element())
    }

    pub(super) fn browse_export_path(&mut self,source:PathBuf,ext:&'static str,_window:&mut Window,cx:&mut Context<Self>){
        if self.format_export.is_some(){return;}
        let folder=source.parent().unwrap_or_else(||Path::new("")).to_path_buf();
        let name=suggested_name(&source,ext);
        let picked=super::dialogs::save(cx, "Export media", &folder, &name.to_string_lossy(), ("Export file", &format!("*.{}", target_extension(ext))), None);
        self.format_export=Some(cx.spawn(async move |this,cx|{
            let answer=picked.await;
            let _=this.update(cx,|this,cx|{
                this.format_export=None;
                match answer {
                    Ok(Ok(Some(target)))=>{
                        let large=this.export_prompt.take().is_some_and(|p|p.large);
                        this.start_format_export(source,target,ext,large,cx);
                    }
                    Ok(Ok(None))=>(),
                    _=>this.message=Some(
                        if this.export_prompt.is_some() {"Couldn't open Browse. Enter a destination above instead."}
                        else {"Could not open the export destination picker."}.into()),
                }
                cx.notify();
            });
        }));
    }

    fn start_format_export(&mut self,source:PathBuf,mut target:PathBuf,ext:&'static str,allow_large:bool,cx:&mut Context<Self>){
        if self.format_export.is_some(){return;}
        let suffix=target_extension(ext);
        if !target.extension().is_some_and(|e|e.eq_ignore_ascii_case(suffix)){target.set_extension(suffix);}
        let kind=file_kind(&source);
        let native=native_export::Format::select(kind==FileKind::Video,kind==FileKind::Music,ext);
        let pack=self.format_pack.clone();
        let large=self.take_large_conversion() || allow_large;
        let profile=super::conversion_preferences::profile(ext);
        let recovery_source=source.clone();
        self.export_recovery=None;
        self.message=Some("Exporting in the background.".into());
        let work=cx.background_spawn(async move{
            check_conversion_disk(&target)?;
            if ext=="opus-copy" {
                return match native_export::export_custom(&source,&target,"opus",|out|super::opus_ogg_copy::export(&source,out)) {
                    Ok(())=>Ok("Opus saved without re-encoding."),
                    Err(native_export::Failure::Failed(e))=>Err(e),
                    Err(native_export::Failure::Unsupported(e))=>Err(e.context("This Opus track cannot be copied without re-encoding")),
                };
            }
            if ext=="aac-copy" {
                return match native_export::export_custom(&source,&target,"m4a",|out|super::aac_m4a_copy::export(&source,out)) {
                    Ok(())=>Ok("AAC saved in M4A without re-encoding."),
                    Err(native_export::Failure::Failed(e))=>Err(e),
                    Err(native_export::Failure::Unsupported(e))=>Err(e.context("This AAC track cannot be copied without re-encoding")),
                };
            }
            if matches!(ext,"webm-copy"|"webm-opus") {
                return match native_export::export_custom(&source,&target,"webm",|out|if ext=="webm-opus" {
                    super::opus_webm_export::export(&source,out)
                } else {
                    super::webm_export::export(&source,out)
                }) {
                    Ok(())=>Ok("WebM copy saved without re-encoding."),
                    Err(native_export::Failure::Failed(e))=>Err(e),
                    Err(native_export::Failure::Unsupported(e))=>Err(e.context("This file cannot be copied to WebM without re-encoding")),
                };
            }
            let builtin=if let Some(format)=native {
                Some(native_export::export(&source,&target,format,large,&profile))
            } else if kind==FileKind::Music && ext=="opus" {
                Some(native_export::export_custom_with_limit(&source,&target,"opus",large,|out|super::opus_export::export(&source,out,&opus_metadata(&source),large,profile.bitrate)))
            } else {None};
            if let Some(result)=builtin {
                match result {
                    Ok(())=>return Ok("Export saved."),
                    Err(native_export::Failure::Failed(e))=>return Err(e),
                    Err(native_export::Failure::Unsupported(e))=>{
                        log::info!("Built-in conversion unavailable for {ext}: {e:#}");
                        if ext=="mp4-av1" && pack.is_none() {
                            anyhow::bail!("Windows couldn't encode this file as AV1: {e}. Install optional FFmpeg in DirectLook's Format support and try again.")
                        }
                        if pack.is_none(){
                            anyhow::bail!("Built-in conversion couldn't read this file. Optional FFmpeg may be able to convert it.")
                        }
                    }
                }
            }
            let exe=pack.as_deref().ok_or_else(||anyhow::anyhow!("This export needs optional FFmpeg"))?;
            let output_kind=if kind==FileKind::Video && matches!(ext,"m4a"|"flac"|"wav"|"mp3") {
                FileKind::Music
            } else {kind};
            let token=if ext=="mp4-av1-software" {"mp4-av1"}else{ext};
            formats::export(exe,&source,&target,output_kind,token,large,&profile)?;
            Ok("Export saved using FFmpeg.")
        });
        self.format_export=Some(cx.spawn(async move|this,cx|{
            let result=work.await;
            let _=this.update(cx,|this,cx|{
                this.format_export=None;
                this.message=Some(match result {
                    Ok(s)=>s.into(),
                    Err(e)=>{
                        if let Some(&issue)=e.downcast_ref::<formats::MkvIssue>() {
                            this.export_recovery=Some(ExportRecovery {source:recovery_source,ext,issue});
                        }
                        format!("Export failed: {e}")
                    }
                });
                cx.notify();
            });
        }));
        cx.notify();
    }
}


