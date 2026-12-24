//! Native Windows taskbar thumbnail buttons. No polling, renderer changes or media copies.
use std::{cell::RefCell, collections::HashMap, time::{Duration, Instant}};
use futures::{StreamExt, channel::mpsc};
use gpui_kit::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::{
    core::w,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
        UI::{
            Shell::{DefSubclassProc, ITaskbarList3, RemoveWindowSubclass, SetWindowSubclass, TaskbarList,
                THUMBBUTTON, THBF_DISABLED, THBF_ENABLED, THBF_HIDDEN, THBN_CLICKED,
                THB_FLAGS, THB_ICON, THB_TOOLTIP},
            WindowsAndMessaging::{CreateIcon, DestroyIcon, HICON, RegisterWindowMessageW, WM_COMMAND, WM_NCDESTROY},
        },
    },
};
use super::{MediaApp, Repeat};

const SUBCLASS: usize = 0x48594d54; // HYMT; scoped to our own HWND.
const PREV: u32 = 0x6101;
const PLAY: u32 = 0x6102;
const PAUSE: u32 = 0x6104;
const NEXT: u32 = 0x6103;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Visual { active: bool, playing: bool, previous: bool, next: bool }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command { Previous, Play, Pause, Next, Refresh }

fn clicked(wparam: usize, state: Visual) -> Option<Command> {
    if !state.active || ((wparam >> 16) & 0xffff) != THBN_CLICKED as usize { return None; }
    match (wparam & 0xffff) as u32 {
        PREV if state.previous => Some(Command::Previous),
        PLAY if !state.playing => Some(Command::Play),
        PAUSE if state.playing => Some(Command::Pause),
        NEXT if state.next => Some(Command::Next),
        _ => None,
    }
}

struct Hook { sender: mpsc::Sender<Command>, state: Visual, recreate: bool, taskbar_message: u32 }
thread_local! { static HOOKS: RefCell<HashMap<usize, Hook>> = RefCell::new(HashMap::new()); }

unsafe extern "system" fn subclass(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    let key = hwnd.0 as usize;
    if msg == WM_NCDESTROY {
        HOOKS.with(|hooks| { hooks.borrow_mut().remove(&key); });
        unsafe { let _ = RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS); }
    } else {
        let handled = HOOKS.with(|hooks| {
            let mut hooks = hooks.borrow_mut();
            let Some(hook) = hooks.get_mut(&key) else { return false; };
            if msg == hook.taskbar_message {
                hook.recreate = true;
                let _ = hook.sender.try_send(Command::Refresh);
            } else if msg == WM_COMMAND && ((wp.0 >> 16) & 0xffff) == THBN_CLICKED as usize
                && matches!((wp.0 & 0xffff) as u32, PREV | PLAY | PAUSE | NEXT)
            {
                if let Some(command) = clicked(wp.0, hook.state) { let _ = hook.sender.try_send(command); }
                return true;
            }
            false
        });
        if handled { return LRESULT(0); }
    }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

// Solid white transport glyphs fill the Windows-provided icon area without an outline.
#[derive(Clone, Copy)]
enum Glyph { Previous, Play, Pause, Next }
fn in_glyph(glyph: Glyph, x: i32, y: i32) -> bool {
    let dy = (y - 15).abs();
    match glyph {
        Glyph::Play => (5..=27).contains(&x) && dy <= (27 - x) * 13 / 22,
        Glyph::Pause => (3..=28).contains(&y) && ((5..=12).contains(&x) || (19..=26).contains(&x)),
        Glyph::Next => ((3..=21).contains(&x) && dy <= (21-x)*13/18) || ((24..=28).contains(&x) && (3..=28).contains(&y)),
        Glyph::Previous => in_glyph(Glyph::Next, 31-x, y),
    }
}
fn icon_masks(glyph: Glyph) -> ([u8;128], [u8;128]) {
    let mut and = [255;128];
    let mut xor = [0;128];
    for y in 0..32i32 { for x in 0..32i32 {
        let pixel = in_glyph(glyph,x,y);
        if pixel {
            let i = (y*4 + x/8) as usize;
            let bit = 0x80 >> (x%8);
            and[i] &= !bit;
            xor[i] |= bit;
        }
    }}
    (and,xor)
}
struct Icons(Vec<HICON>);
impl Icons {
    fn new() -> anyhow::Result<Self> {
        let mut icons = Self(Vec::with_capacity(4));
        for glyph in [Glyph::Previous, Glyph::Play, Glyph::Pause, Glyph::Next] {
            let (and,xor) = icon_masks(glyph);
            icons.0.push(unsafe { CreateIcon(None, 32, 32, 1, 1, and.as_ptr(), xor.as_ptr())? });
        }
        Ok(icons)
    }
}
impl Drop for Icons { fn drop(&mut self) { for icon in self.0.drain(..) { unsafe { let _ = DestroyIcon(icon); } } } }

fn button(id: u32, icon: HICON, tip: &str, enabled: bool, active: bool) -> THUMBBUTTON {
    let mut result = THUMBBUTTON { dwMask: THB_ICON | THB_TOOLTIP | THB_FLAGS, iId: id, hIcon: icon,
        dwFlags: if !active { THBF_HIDDEN } else if enabled { THBF_ENABLED } else { THBF_DISABLED },
        ..Default::default() };
    for (dst,src) in result.szTip.iter_mut().take(259).zip(tip.encode_utf16()) { *dst = src; }
    result
}

pub(super) struct Session {
    hwnd: HWND,
    toolbar: Option<ITaskbarList3>,
    icons: Option<Icons>,
    _reception: Task<()>,
    added: bool,
    sent: Option<Visual>,
    desired: Option<Visual>,
    failures: u8,
    retry_pending: bool,
}

impl Session {
    fn start(window: &Window, cx: &mut Context<MediaApp>) -> anyhow::Result<Self> {
        let handle = HasWindowHandle::window_handle(window).map_err(|err| anyhow::anyhow!("window handle: {err:?}"))?;
        let RawWindowHandle::Win32(raw) = handle.as_raw() else { anyhow::bail!("not a Windows window") };
        let hwnd = HWND(raw.hwnd.get() as _);
        // Bind the message receiver even before Explorer creates the taskbar button.


        let taskbar_message = unsafe { RegisterWindowMessageW(w!("TaskbarButtonCreated")) };
        if taskbar_message == 0 { anyhow::bail!("taskbar message registration failed"); }
        let (sender,mut receiver) = mpsc::channel(16);
        let key = hwnd.0 as usize;
        HOOKS.with(|hooks| { hooks.borrow_mut().insert(key,Hook { sender,state:Visual::default(),recreate:false, taskbar_message }); });
        if !unsafe { SetWindowSubclass(hwnd,Some(subclass),SUBCLASS,0) }.as_bool() {
            HOOKS.with(|hooks| { hooks.borrow_mut().remove(&key); });
            anyhow::bail!("taskbar subclass registration failed");
        }
        let reception = cx.spawn(async move |this,cx| {
            while let Some(cmd) = receiver.next().await {
                if this.update(cx, |app,cx| {
                    let state = app.thumbnail_state(cx);
                    match cmd {
                        Command::Previous if state.active && state.previous => app.advance(-1,false,cx),
                        Command::Play if state.active && !state.playing => app.toggle_play(cx),
                        Command::Pause if state.active && state.playing => app.toggle_play(cx),
                        Command::Next if state.active && state.next => app.advance(1,false,cx),
                        _ => {}
                    }
                    app.refresh_thumbnail_transport(cx);
                    cx.notify();
                }).is_err() { break; }
            }
        });
        Ok(Self { hwnd,toolbar:None,icons:None,_reception:reception,added:false,sent:None,desired:None,failures:0,retry_pending:false })
    }

    fn values(icons: &Icons, state: Visual) -> [THUMBBUTTON;4] {
        // Separate Play/Pause slots: Explorer only ever shows one. Updating flags
        // avoids asking Explorer to repaint the cached image of an existing button.
        [
            button(PREV,icons.0[0],"Previous",state.previous,state.active),
            button(PLAY,icons.0[1],"Play",true,state.active && !state.playing),
            button(PAUSE,icons.0[2],"Pause",true,state.active && state.playing),
            button(NEXT,icons.0[3],"Next",state.next,state.active),
        ]
    }

    fn update(&mut self, state: Visual) -> bool {
        let recreate = HOOKS.with(|hooks| {
            let mut hooks = hooks.borrow_mut();
            if let Some(hook) = hooks.get_mut(&(self.hwnd.0 as usize)) {
                hook.state = state;
                std::mem::take(&mut hook.recreate)
            } else { false }
        });
        if recreate { self.added=false; self.sent=None; self.failures=0; self.toolbar=None; }
        if self.desired != Some(state) { self.desired=Some(state); self.failures=0; }
        if self.sent == Some(state) { return false; }
        // Do not create a thumbnail toolbar for a blank Home window.
        if !state.active && !self.added { return false; }
        if self.retry_pending || self.failures >= 3 { return false; }
        let result = (|| -> anyhow::Result<()> {
            if self.toolbar.is_none() {
                let toolbar: ITaskbarList3 = unsafe { CoCreateInstance(&TaskbarList,None,CLSCTX_INPROC_SERVER)? };
                unsafe { toolbar.HrInit()?; }
                self.toolbar=Some(toolbar);
            }
            if self.icons.is_none() { self.icons=Some(Icons::new()?); }
            let buttons=Self::values(self.icons.as_ref().unwrap(),state);
            let toolbar=self.toolbar.as_ref().unwrap();
            unsafe {
                // A delayed TaskbarButtonCreated may follow a successful Add.
                // Update first, and only Add if the shell hasn't got our slots.
                // Only update flags/tooltip: the four icons never change handles.
                let mut flags=buttons;
                for btn in &mut flags { btn.dwMask=THB_FLAGS|THB_TOOLTIP; }
                if self.added {
                    if toolbar.ThumbBarUpdateButtons(self.hwnd,&flags).is_err(){toolbar.ThumbBarAddButtons(self.hwnd,&buttons)?;}
                } else if toolbar.ThumbBarAddButtons(self.hwnd,&buttons).is_err(){
                    toolbar.ThumbBarUpdateButtons(self.hwnd,&flags)?;
                }
            }
            Ok(())
        })();
        match result {
            Ok(()) => { self.added=true; self.sent=Some(state); self.failures=0; false }
            Err(err) => { self.failures+=1; self.toolbar=None; log::debug!("HyperMedia taskbar toolbar unavailable: {err:?}"); self.failures<3 }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.added && let (Some(toolbar),Some(icons))=(&self.toolbar,&self.icons) {
            let hidden=Self::values(icons,Visual::default());
            unsafe { let _=toolbar.ThumbBarUpdateButtons(self.hwnd,&hidden); }
        }
        HOOKS.with(|hooks| { hooks.borrow_mut().remove(&(self.hwnd.0 as usize)); });
        unsafe { let _ = RemoveWindowSubclass(self.hwnd,Some(subclass),SUBCLASS); }
    }
}

impl MediaApp {
    fn thumbnail_state(&self,cx: &App) -> Visual {
        let status=self.status(cx);
        let active=self.current.is_some() && status.duration>0.0 && self.media.as_ref().is_some_and(|media| !media.read(cx).failed());
        let repeat_all=self.repeat==Repeat::All && self.order.len()>1;
        Visual { active, playing:active&&status.playing, previous:active&&(self.cursor>0||repeat_all), next:active&&(self.cursor+1<self.order.len()||repeat_all) }
    }

    pub(super) fn update_thumbnail_transport(&mut self,window:&Window,cx:&mut Context<Self>) {
        let state=self.thumbnail_state(cx);
        if state.active && self.thumbnail_transport.is_none() && self.thumbnail_attempt.is_none_or(|at|at.elapsed()>=Duration::from_secs(8)) {
            self.thumbnail_attempt=Some(Instant::now());
            match Session::start(window,cx) {
                Ok(session)=>self.thumbnail_transport=Some(session),
                Err(err)=>log::debug!("HyperMedia taskbar transport unavailable: {err:#}"),
            }
        }
        self.refresh_thumbnail_transport(cx);
    }

    pub(super) fn refresh_thumbnail_transport(&mut self,cx:&mut Context<Self>) {
        if self.thumbnail_transport.is_none() {return;}
        let state=self.thumbnail_state(cx);
        if let Some(session)=&mut self.thumbnail_transport && session.update(state) {
            session.retry_pending=true;
            cx.spawn(async move |this,cx| {
                cx.background_executor().timer(Duration::from_millis(350)).await;
                let _=this.update(cx,|app,cx| {
                    if let Some(session)=&mut app.thumbnail_transport {session.retry_pending=false;}
                    app.refresh_thumbnail_transport(cx);
                });
            }).detach();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn command_requires_thumb_notification_and_enabled_button() {
        let state=Visual{active:true,playing:true,previous:false,next:true};
        let wp=|id:u32| ((THBN_CLICKED as usize)<<16)|id as usize;
        assert_eq!(clicked(wp(PAUSE),state),Some(Command::Pause));
        assert_eq!(clicked(wp(PLAY),state),None);
        assert_eq!(clicked(wp(PLAY),Visual{playing:false,..state}),Some(Command::Play));
        assert_eq!(clicked(wp(NEXT),state),Some(Command::Next));
        assert_eq!(clicked(wp(PREV),state),None);
        assert_eq!(clicked(NEXT as usize,state),None);
        assert_eq!(clicked(wp(NEXT),Visual::default()),None);
    }
    #[test]
    fn glyph_masks_have_transparency_and_ink() {
        for glyph in [Glyph::Previous,Glyph::Play,Glyph::Pause,Glyph::Next] {
            let (and,xor)=icon_masks(glyph);
            assert_eq!(and[0],255);
            assert!(and.iter().any(|b|*b!=255));
            assert!(xor.iter().any(|b|*b!=0));
            assert!(and.iter().zip(xor).all(|(a,x)| *a==!x),"glyph contains no opaque black pixels");
        }
    }
}
