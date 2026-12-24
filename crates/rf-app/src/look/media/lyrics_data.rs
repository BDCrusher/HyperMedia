use serde::{Deserialize,Serialize};
use std::path::Path;
#[derive(Debug,Default,Deserialize,Serialize)]
pub(super) struct Part {pub start:i32,pub dur:i32,pub text:String,pub bg:bool,#[serde(default)]pub background_group:Option<usize>}
#[derive(Debug,Default,Deserialize,Serialize)]
pub(super) struct Line {pub start:i32,pub dur:i32,pub text:String,pub parts:Vec<Part>,pub instrumental:bool,#[serde(default)]pub agent:Option<String>,
 #[serde(default)]pub translations:Vec<(String,String)>,
 #[serde(default)]pub romanization:Option<String>,
 #[serde(default)]pub timed_roman:Vec<Part>,
}
#[derive(Debug,Deserialize,Serialize)]
pub(super) struct Lyrics {pub lines:Vec<Line>,sync:String,#[serde(default)]pub language:Option<String>}
impl Lyrics{
 pub fn timed(&self)->bool{self.sync!="None"}
 pub fn rich(&self)->bool{self.sync=="Word"}
 pub fn active(&self,at:i64)->Option<usize>{self.lines.partition_point(|v|i64::from(v.start)<=at).checked_sub(1)}
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(super) enum LyricsStatus{None,Plain,Line,Word,Syllable,Synced,Unavailable}
#[cfg(windows)]
mod native {
 use super::*;use std::os::windows::ffi::OsStrExt;
 use windows::{core::{PCSTR,PCWSTR},Win32::{Foundation::{FreeLibrary,HMODULE},System::LibraryLoader::{GetProcAddress,LoadLibraryExW,LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,LOAD_LIBRARY_SEARCH_SYSTEM32}}};
 struct Module(HMODULE);
 impl Drop for Module{fn drop(&mut self){unsafe{let _=FreeLibrary(self.0);}}}
 impl Module{
 fn open()->Option<Self>{
 let path=super::super::lyrics_pack::verified_path()?;
 if !path.is_absolute(){return None;}
 let wide:Vec<u16>=path.as_os_str().encode_wide().chain(Some(0)).collect();
 let module=Self(unsafe{LoadLibraryExW(PCWSTR(wide.as_ptr()),None,LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR|LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?});
 let abi:unsafe extern "C" fn()->u32=unsafe{std::mem::transmute(GetProcAddress(module.0,PCSTR(b"hypermedia_lyrics_abi\0".as_ptr()))?)};
 (unsafe{abi()}==1).then_some(module)
 }}
 pub(super) fn read(path:&Path)->Option<Lyrics>{
 let module=Module::open()?;
 let read:unsafe extern "C" fn(*const u16,usize,*mut u8,usize)->isize=unsafe{std::mem::transmute(GetProcAddress(module.0,PCSTR(b"hypermedia_lyrics_read\0".as_ptr()))?)};
 let wide:Vec<u16>=path.as_os_str().encode_wide().collect();let mut out:Vec<u8>=Vec::with_capacity(4*1024*1024);
 let n=unsafe{read(wide.as_ptr(),wide.len(),out.as_mut_ptr(),out.capacity())};if n<=0||n as usize>out.capacity(){return None;}
 unsafe{out.set_len(n as usize);}
 serde_json::from_slice(&out[..n as usize]).ok()
 }
 pub(super) fn probe(path:&Path)->LyricsStatus{
 let get=||->Option<i32>{let module=Module::open()?;
 let probe:unsafe extern "C" fn(*const u16,usize)->i32=unsafe{std::mem::transmute(GetProcAddress(module.0,PCSTR(b"hypermedia_lyrics_probe\0".as_ptr()))?)};
 let wide:Vec<u16>=path.as_os_str().encode_wide().collect();Some(unsafe{probe(wide.as_ptr(),wide.len())})};
 match get(){Some(0)=>LyricsStatus::None,Some(1)=>LyricsStatus::Plain,Some(2)=>LyricsStatus::Line,Some(3)=>LyricsStatus::Word,Some(4)=>LyricsStatus::Syllable,Some(5)=>LyricsStatus::Synced,_=>LyricsStatus::Unavailable}
 }
}
pub(super) fn read(path:&Path)->Option<Lyrics>{#[cfg(windows)]{return native::read(path);}#[cfg(not(windows))]{let _=path;None}}
pub(super) fn probe(path:&Path)->LyricsStatus{#[cfg(windows)]{return native::probe(path);}#[cfg(not(windows))]{let _=path;LyricsStatus::Unavailable}}
