//! Controls scoped to the built-in image viewer; the media library and player keep their own bindings.
use super::{MediaApp, PhotoAction as A, PhotoScale as Z, press_button};
use crate::theme::Palette;
use gpui_kit::component::{h_flex,v_flex};
use gpui_kit::component::Sizable as _;
use gpui_kit::*;
use serde::{Serialize, Deserialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

macro_rules! keys {
    ($($id:ident => ($label:literal, $key:literal, $action:expr)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
        enum Key { $($id),+ }
        impl Key {
            const ALL: &'static [Self] = &[$(Self::$id),+];
            fn info(self) -> (&'static str, &'static str, A) {
                match self { $(Self::$id => ($label, $key, $action)),+ }
            }
        }
    };
}
keys! {
    Previous => ("Previous image", "left", A::Previous),
    Next => ("Next image", "right", A::Next),
    First => ("First image", "home", A::First),
    Last => ("Last image", "end", A::Last),
    GoTo => ("Go to image", "ctrl-f", A::GoTo),
    ZoomIn => ("Zoom in", "equal", A::ZoomIn),
    ZoomOut => ("Zoom out", "minus", A::ZoomOut),
    ZoomActual => ("Actual pixels", "0", A::Scale(Z::Actual)),
    ZoomCustom => ("Custom zoom", "z", A::CustomZoom),
    ZoomAuto => ("Auto zoom (fullscreen)", "1", A::Scale(Z::Auto)),
    ZoomLock => ("Lock zoom (fullscreen)", "2", A::LockZoom),
    ZoomWidth => ("Fit width (fullscreen)", "3", A::Scale(Z::Width)),
    ZoomHeight => ("Fit height (fullscreen)", "4", A::Scale(Z::Height)),
    ZoomFit => ("Fit image (fullscreen)", "5", A::Scale(Z::Fit)),
    ZoomFill => ("Fill view (fullscreen)", "6", A::Scale(Z::Fill)),
    Fullscreen => ("Toggle fullscreen", "f11", A::Fullscreen),
    WindowFit => ("Fit window / restore", "f9", A::WindowFit),
    Frameless => ("Toggle frameless", "f10", A::Frameless),
    Toolbar => ("Toggle toolbar", "t", A::ToggleToolbar),
    Gallery => ("Toggle gallery", "g", A::Gallery),
    FocusGallery => ("Focus gallery / return to viewer", "f6", A::FocusGallery),
    Checkerboard => ("Toggle checkerboard", "b", A::Checkerboard),
    Reload => ("Reload image", "f5", A::Reload),
    Crop => ("Crop", "c", A::Crop),
    Color => ("Color picker", "k", A::Color),
    Resize => ("Resize", "r", A::Resize),
    Optimize => ("Optimize PNG", "m", A::OptimizePng),
    Edit => ("Edit in Windows", "e", A::Edit),
    SaveCopy => ("Save PNG copy", "ctrl-s", A::SaveCopy),
    CopyImage => ("Copy image pixels", "ctrl-c", A::CopyImage),
    CopyFile => ("Copy original file", "ctrl-shift-c", A::CopyFile(false)),
    CutFile => ("Cut original file", "ctrl-x", A::CopyFile(true)),
    Print => ("Print original", "ctrl-p", A::Print),
    Projector => ("Toggle projector", "p", A::Projector),
    Recycle => ("Recycle original", "delete", A::Recycle),
    Slideshow => ("Start or stop slideshow", "f12", A::Slideshow),
    Animate => ("Pause or play frames", "ctrl-space", A::ToggleFrames),
    PreviousFrame => ("Previous frame", "ctrl-left", A::PreviousFrame),
    NextFrame => ("Next frame", "ctrl-right", A::NextFrame),
    FirstFrame => ("First frame", "ctrl-up", A::FirstFrame),
    LastFrame => ("Last frame", "ctrl-down", A::LastFrame),
    Motion => ("Open JPEG motion clip", "ctrl-shift-space", A::PlayMotionClip),
}

impl Key {
    fn enabled(self, fullscreen: bool) -> bool {
        fullscreen || !matches!(self, Self::ZoomAuto|Self::ZoomLock|Self::ZoomWidth|Self::ZoomHeight|Self::ZoomFit|Self::ZoomFill)
    }
    fn repeat(self) -> bool { matches!(self, Self::Previous|Self::Next|Self::ZoomIn|Self::ZoomOut|Self::PreviousFrame|Self::NextFrame) }
}

fn stroke_key(stroke: &Keystroke) -> Option<String> {
    let m = stroke.modifiers;
    if m.platform || m.alt { return None; }
    let k = match stroke.key.as_str() {
        "=" | "+" => "equal", "-" => "minus",
        ""|"shift"|"control"|"alt"|"platform"|"function" => return None,
        other => other,
    };
    Some(format!("{}{}{}", if m.control{"ctrl-"}else{""}, if m.shift && stroke.key!="+"{"shift-"}else{""}, k))
}

fn usable(chord: &str) -> bool {
    if matches!(chord,"ctrl-v"|"space"|"escape"|"tab"|"enter"|"shift-tab"|"ctrl-tab"|"ctrl-shift-tab") { return false; }
    let base=chord.strip_prefix("ctrl-").unwrap_or(chord);
    let k=base.strip_prefix("shift-").unwrap_or(base);
    if matches!(k,"escape"|"tab") { return false; }
    matches!(k,"space"|"enter"|"left"|"right"|"up"|"down"|"home"|"end"|"pageup"|"pagedown"|"insert"|"delete"|"minus"|"equal")
        || (k.len()==1 && k.as_bytes()[0].is_ascii_alphanumeric())
        || (k.strip_prefix('f').and_then(|n|n.parse::<u8>().ok()).is_some_and(|n|(1..=24).contains(&n)))
}

fn pretty(chord: &str) -> String {
    chord.split('-').map(|part|match part {
        "ctrl"=>"Ctrl".into(), "shift"=>"Shift".into(), "equal"=>"=".into(), "minus"=>"-".into(),
        "pageup"=>"Page Up".into(), "pagedown"=>"Page Down".into(), "space"=>"Space".into(),
        s if s.len()==1||s.starts_with('f')=>s.to_uppercase(),
        s=>{let mut chars=s.chars();chars.next().map_or(String::new(),|c|format!("{}{}",c.to_ascii_uppercase(),chars.as_str()))}
    }).collect::<Vec<_>>().join("+")
}

#[derive(Clone,Copy,Debug,Eq,PartialEq,Serialize,Deserialize)]
pub(super) enum Wheel { Zoom, Images, Vertical, Horizontal, Frames, Nothing }

impl Wheel {
    const ALL: &'static [Self] = &[Self::Zoom,Self::Images,Self::Vertical,Self::Horizontal,Self::Frames,Self::Nothing];
    fn label(self)->&'static str {match self {
        Self::Zoom=>"Zoom at cursor", Self::Images=>"Previous / next image", Self::Vertical=>"Pan vertically",
        Self::Horizontal=>"Pan horizontally", Self::Frames=>"Previous / next frame", Self::Nothing=>"Do nothing"
    }}
}

#[derive(Clone,Copy,Debug,Eq,PartialEq,Serialize,Deserialize)]
pub(super) enum Click { Nothing, Pan, Auto, Actual, Fullscreen, Gallery, Previous, Next, ZoomIn, ZoomOut, Back, Forward }

impl Click {
    const ALL: &'static [Self] = &[Self::Nothing,Self::Pan,Self::Auto,Self::Actual,Self::Fullscreen,Self::Gallery,Self::Previous,Self::Next,Self::ZoomIn,Self::ZoomOut,Self::Back,Self::Forward];
    fn label(self)->&'static str {match self {
        Self::Nothing=>"Do nothing", Self::Pan=>"Drag to pan", Self::Auto=>"Reset zoom", Self::Actual=>"Actual pixels",
        Self::Fullscreen=>"Toggle fullscreen", Self::Gallery=>"Toggle gallery", Self::Previous=>"Previous image", Self::Next=>"Next image",
        Self::ZoomIn=>"Zoom in", Self::ZoomOut=>"Zoom out", Self::Back=>"Go back in history", Self::Forward=>"Go forward in history"
    }}
}

/// Reverse the Windows line/character-per-notch multiplier for discrete photo
/// navigation without changing the feel of ordinary canvas panning and zoom.
pub(super) fn wheel_notch_lines(horizontal:bool)->f32 {
    if !horizontal {return rf_win::appvolume::wheel_lines().max(1) as f32;}
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETWHEELSCROLLCHARS, SystemParametersInfoW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};
    let mut chars=3u32;
    let _=unsafe {SystemParametersInfoW(SPI_GETWHEELSCROLLCHARS,0,Some((&mut chars as *mut u32).cast()),SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS::default())};
    chars.max(1) as f32
}
const WHEEL_LABEL: [&str;4] = ["Wheel","Ctrl + wheel","Shift + wheel","Alt + wheel"];
const CLICK_LABEL: [&str;6] = ["Left click","Double click","Middle click","Right click","Back side button","Forward side button"];

#[derive(Serialize,Deserialize)]
#[serde(default)]
struct Prefs {
    keys: BTreeMap<Key,String>,
    wheel: [Wheel;4],
    clicks: [Click;6],
}

impl Default for Prefs {
    fn default()->Self {Self {
        keys:BTreeMap::new(), wheel:[Wheel::Zoom,Wheel::Vertical,Wheel::Horizontal,Wheel::Images],
        clicks:[Click::Pan,Click::Auto,Click::Nothing,Click::Nothing,Click::Back,Click::Forward]
    }}
}

pub(super) struct Bindings {
    prefs: Prefs,
    recording: Option<Key>,
    message: Option<String>,
    pub(super) open: bool,
    pub(super) pending_click: Option<Task<()>>,
    wheel_accumulator: Option<(Wheel,f32)>,
}

fn path() -> Option<PathBuf> {
    super::super::library_path().map(|p| p.with_file_name("directlook-photo-controls.json"))
}

fn write_prefs(path:&std::path::Path,prefs:&Prefs)->anyhow::Result<()> {
    if let Some(p)=path.parent(){std::fs::create_dir_all(p)?;}
    let ns=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let tmp=path.with_extension(format!("{}.{}.tmp",std::process::id(),ns));
    if let Err(e)=std::fs::write(&tmp,serde_json::to_vec_pretty(prefs)?).and_then(|()|std::fs::rename(&tmp,path)) {
        let _=std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

impl Default for Bindings {
    fn default() -> Self {
        let saved=path().and_then(|p|std::fs::read(p).ok()).filter(|b|b.len()<32_768)
            .and_then(|b|serde_json::from_slice::<Prefs>(&b).ok());
        let mut bindings=Self { prefs:Prefs::default(),recording:None,message:None,open:false,pending_click:None,wheel_accumulator:None };
        if let Some(Prefs {keys,wheel,clicks})=saved {
            bindings.prefs.wheel=wheel;
            bindings.prefs.clicks=clicks;
            for (key,value) in keys { let _=bindings.bind(key,value); }
        }
        bindings
    }
}

impl Bindings {
    fn chord(&self, key: Key) -> &str { self.prefs.keys.get(&key).map_or(key.info().1,String::as_str) }

    fn bind(&mut self, key: Key, chord: String) -> Result<(),String> {
        if !usable(&chord) { return Err("That key is reserved. Try a letter, function key, or Ctrl/Shift combination.".into()); }
        if let Some(other)=Key::ALL.iter().copied().find(|&k|k!=key&&(k.info().1==chord||self.chord(k)==chord)) {
            return Err(format!("{} is already used by {}.",pretty(&chord),other.info().0));
        }
        if chord==key.info().1 { self.prefs.keys.remove(&key); }
        else { self.prefs.keys.insert(key,chord); }
        Ok(())
    }

    fn save(&mut self) {
        let res=path().ok_or_else(||anyhow::anyhow!("No settings directory"))
            .and_then(|p|write_prefs(&p,&self.prefs));
        if let Err(e)=res { log::warn!("DirectLook could not save photo controls: {e}"); self.message=Some("These changes work now, but couldn't be saved.".into()); }
    }

    pub(super) fn wheel(&self,m:Modifiers)->Wheel {
        self.prefs.wheel[if m.alt {3} else if m.shift {2} else if m.control {1} else {0}]
    }

    pub(super) fn wheel_step(&mut self, mode:Wheel, y:f32)->bool {
        let a=self.wheel_accumulator.map_or(0.,|(old,total)|if old==mode&&total.signum()==y.signum(){total}else{0.});
        let total=(a+y).clamp(-1.,1.);
        let fires=total.abs()>=0.999;
        self.wheel_accumulator=Some((mode,if fires{0.}else{total}));
        fires
    }

    pub(super) fn click(&self,index:usize)->Click { self.prefs.clicks[index] }

    pub(super) fn reset_pointer(&mut self) { self.pending_click=None; self.wheel_accumulator=None; }
}

impl MediaApp {
    pub(in crate::look::media) fn set_photo_bindings_open(&mut self, cx:&mut Context<Self>) {
        let bindings=&mut self.photo_view.bindings;
        bindings.open=!bindings.open;
        bindings.recording=None;
        bindings.message=None;
        cx.notify();
    }

    /// True means this keystroke belongs to the viewer and must not fall through to the player.
    pub(in crate::look::media) fn photo_bound_key(&mut self,event:&KeyDownEvent,window:&mut Window,cx:&mut Context<Self>)->bool {
        let k=&event.keystroke;
        let bindings=&mut self.photo_view.bindings;
        if let Some(recording)=bindings.recording {
            if !self.focus.is_focused(window) {
                bindings.recording=None;bindings.message=None;
                cx.notify();
                return false;
            }
            if !event.is_held {
                if k.key=="escape" && !k.modifiers.modified() {
                    bindings.recording=None;
                    bindings.message=None;
                } else if let Some(chord)=stroke_key(k) {
                    bindings.message=bindings.bind(recording,chord).err();
                    if bindings.message.is_none() { bindings.recording=None;bindings.save(); }
                }
                cx.notify();
            }
            return true;
        }
        let Some(chord)=stroke_key(k) else {return false};
        if chord=="escape" && bindings.open && !event.is_held { self.set_photo_bindings_open(cx);return true; }
        let fullscreen=self.photo_view.focused;
        let action=Key::ALL.iter().copied().find(|&key| key.enabled(fullscreen)&&bindings.chord(key)==chord);
        if let Some(key)=action {
            if !event.is_held||key.repeat() {
                let action=if key==Key::Motion && !self.photo_view.motion_candidate {A::ToggleFrames}else{key.info().2};
                self.photo_action(action,window,cx);
            }
            return true;
        }
        // Retired image shortcuts cannot accidentally invoke a media command such as Shuffle.
        Key::ALL.iter().any(|&key|key.enabled(fullscreen)&&key.info().1==chord)
    }

    pub(in crate::look::media) fn photo_side_click(&mut self, forward:bool,window:&mut Window,cx:&mut Context<Self>) {
        let action=self.photo_view.bindings.click(if forward{5}else{4});
        self.photo_configured_click(action,window,cx);
    }

    pub(super) fn photo_configured_click(&mut self,click:Click,window:&mut Window,cx:&mut Context<Self>) {
        let action=match click {
            Click::Nothing|Click::Pan=>return,
            Click::Auto=>A::Scale(Z::Auto), Click::Actual=>A::Scale(Z::Actual), Click::Fullscreen=>A::Fullscreen,
            Click::Gallery=>A::Gallery, Click::Previous=>A::Previous, Click::Next=>A::Next, Click::ZoomIn=>A::ZoomIn, Click::ZoomOut=>A::ZoomOut,
            Click::Back|Click::Forward=>{self.navigate_history(click==Click::Forward,window,cx);return;}
        };
        self.photo_action(action,window,cx);
    }

    pub(super) fn photo_left_click_later(&mut self,action:Click,window:&mut Window,cx:&mut Context<Self>) {
        let delay=unsafe{windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime()};
        self.photo_view.bindings.pending_click=Some(cx.spawn_in(window,async move |this,cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(u64::from(delay)+24)).await;
            let _=this.update_in(cx,|view,window,cx|{
                if view.photo.is_some() && view.page==super::super::Page::Images && !view.expanded {
                    view.photo_configured_click(action,window,cx);
                }
            });
        }));
    }

    pub(super) fn photo_bindings_panel(&self,p:Palette,cx:&mut Context<Self>)->Option<AnyElement> {
        let b=&self.photo_view.bindings;
        if !b.open{return None;}
        let mut rows=v_flex().gap_1().w_full()
            .child(div().text_xs().text_color(p.text_secondary).child("Mouse actions (click to cycle)"));
        for (index,label) in WHEEL_LABEL.into_iter().enumerate() {
            let current=b.prefs.wheel[index];
            rows=rows.child(h_flex().justify_between().items_center()
                .child(div().text_sm().child(label))
                .child(press_button(("photo-wheel-binding",index),self,cx).small().label(current.label())
                    .accessibility_label(format!("{label}: {}",current.label()))
                    .on_click(cx.listener(move |view,_,_,cx|{
                        let b=&mut view.photo_view.bindings;
                        let i=Wheel::ALL.iter().position(|&mode|mode==current).unwrap_or(0);
                        b.prefs.wheel[index]=Wheel::ALL[(i+1)%Wheel::ALL.len()];
                        b.reset_pointer();
                        b.save();cx.notify();
                    }))));
        }
        for (index,label) in CLICK_LABEL.into_iter().enumerate() {
            let current=b.prefs.clicks[index];
            rows=rows.child(h_flex().justify_between().items_center()
                .child(div().text_sm().child(label))
                .child(press_button(("photo-click-binding",index),self,cx).small().label(current.label())
                    .accessibility_label(format!("{label}: {}",current.label()))
                    .on_click(cx.listener(move |view,_,_,cx|{
                        let b=&mut view.photo_view.bindings;
                        let i=Click::ALL.iter().position(|&mode|mode==current).unwrap_or(0);
                        for n in 1..=Click::ALL.len() {
                            let next=Click::ALL[(i+n)%Click::ALL.len()];
                            if index==0||next!=Click::Pan { b.prefs.clicks[index]=next;break; }
                        }
                        b.reset_pointer();
                        b.save();cx.notify();
                    }))));
        }
        rows=rows.child(div().pt_2().text_xs().text_color(p.text_secondary).child("Keyboard (click to record; Esc cancels)"));
        for &key in Key::ALL {
            let label=key.info().0;
            let text=if b.recording==Some(key){"Press keys…".into()}else{pretty(b.chord(key))};
            rows=rows.child(h_flex().justify_between().items_center()
                .child(div().text_sm().child(label))
                .child(press_button(("photo-key-binding",key as usize),self,cx).small().label(text.clone())
                    .accessibility_label(format!("{label}: {text}"))
                    .on_click(cx.listener(move |view,_,window,cx|{
                        let b=&mut view.photo_view.bindings;
                        b.recording=Some(key);b.message=None;
                        window.focus(&view.focus,cx);cx.notify();
                    }))));
        }
        Some(v_flex().id("photo-controls-settings").w_full().flex_shrink_0().bg(if super::super::reference_style() { p.toolbar_bg } else { p.bar_bg }).px_3().gap_1()
            .child(h_flex().items_center().gap_2().py_1()
                .child(div().flex_1().text_sm().child("Customize viewer controls"))
                .child(press_button("photo-bindings-reset",self,cx).small().label("Reset controls")
                    .on_click(cx.listener(|view,_,_,cx|{
                        let b=&mut view.photo_view.bindings;
                        b.prefs=Prefs::default();b.recording=None;b.message=None;b.reset_pointer();b.save();cx.notify();
                    })))
                .child(press_button("photo-bindings-done",self,cx).small().label("Done")
                    .on_click(cx.listener(|view,_,window,cx|{
                        view.set_photo_bindings_open(cx);
                        window.focus(&view.focus,cx);
                    }))))
            .children(b.message.clone().map(|message|div().text_xs().text_color(p.text_secondary).child(message)))
            .child(div().id("photo-bindings-list").max_h(px(245.)).overflow_y_scroll().child(rows))
            .into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reserved_keys_and_conflicts_are_rejected() {
        let mut b=Bindings {prefs:Prefs::default(),recording:None,message:None,open:false,pending_click:None,wheel_accumulator:None};
        assert!(b.bind(Key::Next,"ctrl-v".into()).is_err());
        assert!(b.bind(Key::Next,"left".into()).is_err());
        assert!(b.bind(Key::Next,"n".into()).is_ok());
        assert_eq!(b.chord(Key::Next),"n");
        assert!(!Key::ZoomFit.enabled(false) && Key::ZoomFit.enabled(true));
        let round=serde_json::from_slice::<Prefs>(&serde_json::to_vec(&b.prefs).unwrap()).unwrap();
        assert_eq!(round.keys[&Key::Next],"n");
        assert_eq!(round.clicks[1],Click::Auto);
        let unique=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path=std::env::temp_dir().join(format!("directlook-controls-test-{unique}.json"));
        write_prefs(&path,&round).unwrap();
        let mut replaced=round;
        replaced.wheel[0]=Wheel::Frames;
        write_prefs(&path,&replaced).unwrap();
        let read=serde_json::from_slice::<Prefs>(&std::fs::read(&path).unwrap()).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(read.keys[&Key::Next],"n");
        assert_eq!(read.wheel[0],Wheel::Frames);
    }

    #[test]
    fn precision_wheel_accumulates_without_carrying_directions_or_modes() {
        let mut b=Bindings {prefs:Prefs::default(),recording:None,message:None,open:false,pending_click:None,wheel_accumulator:None};
        assert!(!b.wheel_step(Wheel::Images,0.6));
        assert!(!b.wheel_step(Wheel::Images,-0.6));
        assert!(b.wheel_step(Wheel::Images,-0.4));
        assert!(!b.wheel_step(Wheel::Images,-0.5));
        assert!(!b.wheel_step(Wheel::Frames,-0.5));
        assert!(b.wheel_step(Wheel::Frames,-0.5));
    }
}

