#[path="lyrics_engine_abi.rs"] mod abi;
pub(super) use abi::{Args,Out};
use std::{cell::RefCell,sync::Arc};
type PlanFn=unsafe extern "C" fn(*const u8,usize,*mut u8,usize)->isize;
type Call=unsafe extern "C" fn(*const Args,*mut Out)->i32;
pub(super) struct Runtime{
 #[cfg(windows)] module:usize,
 call:Call,
 plan:PlanFn,
}
#[cfg(windows)] impl Drop for Runtime{
 fn drop(&mut self){unsafe{let _=windows::Win32::Foundation::FreeLibrary(windows::Win32::Foundation::HMODULE(self.module as *mut _));}}
}
impl Runtime{
 pub fn open()->Option<Arc<Self>>{
  #[cfg(windows)]{
   use std::os::windows::ffi::OsStrExt;
   use windows::{core::{PCSTR,PCWSTR},Win32::{Foundation::FreeLibrary,System::LibraryLoader::{GetProcAddress,LoadLibraryExW,LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,LOAD_LIBRARY_SEARCH_SYSTEM32}}};
   let path=super::lyrics_pack::verified_path()?;
   if !path.is_absolute(){return None;}
   let wide:Vec<u16>=path.as_os_str().encode_wide().chain(Some(0)).collect();
   let dll=unsafe{LoadLibraryExW(PCWSTR(wide.as_ptr()),None,LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR|LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?};
   let pick=||->Option<(Call,PlanFn)>{
    let v:unsafe extern "C" fn()->u32=unsafe{std::mem::transmute(GetProcAddress(dll,PCSTR(b"hypermedia_lyrics_engine_abi\0".as_ptr()))?)};
    if unsafe{v()}!=1{return None;}
    Some((unsafe{std::mem::transmute(GetProcAddress(dll,PCSTR(b"hypermedia_lyrics_engine_call\0".as_ptr()))?)},unsafe{std::mem::transmute(GetProcAddress(dll,PCSTR(b"hypermedia_lyrics_engine_plan\0".as_ptr()))?)}))
   };
   match pick(){Some((call,plan))=>Some(Arc::new(Self{module:dll.0 as usize,call,plan})),None=>{unsafe{let _=FreeLibrary(dll);}None}}
  }
  #[cfg(not(windows))]{None}
 }
 pub fn plan<T:serde::de::DeserializeOwned>(&self,data:&impl serde::Serialize)->Option<T>{
  let input=serde_json::to_vec(data).ok()?;
  let mut buf=Vec::<u8>::with_capacity(16*1024*1024);
  let n=unsafe{(self.plan)(input.as_ptr(),input.len(),buf.as_mut_ptr(),buf.capacity())};
  if n<=0||n as usize>buf.capacity(){return None;}
  unsafe{buf.set_len(n as usize);}
  serde_json::from_slice(&buf).ok()
 }
 pub fn run(&self,a:Args)->Option<Out>{
  let mut o=Out::default();(unsafe{(self.call)(&a,&mut o)}==1).then_some(o)
 }
 pub fn scope<T>(self:&Arc<Self>,f:impl FnOnce()->T)->T{
  struct Restore(Option<Arc<Runtime>>);
  impl Drop for Restore{fn drop(&mut self){CURRENT.with(|c|{c.replace(self.0.take());});}}
  let _restore=Restore(CURRENT.with(|c|c.replace(Some(self.clone()))));f()
 }
}
thread_local!{static CURRENT:RefCell<Option<Arc<Runtime>>>=const{RefCell::new(None)};}
pub(super) fn call(a:Args)->Out{CURRENT.with(|v|v.borrow().as_ref().and_then(|r|r.run(a))).unwrap_or_default()}
struct State{runtime:Arc<Runtime>,handle:usize}
impl State{
 fn open(op:u32)->Option<Self>{
  let runtime=CURRENT.with(|c|c.borrow().clone())?;let handle=runtime.run(Args{op,..Default::default()})?.handle;
  (handle!=0).then_some(Self{runtime,handle})
 }
 fn call(&self,mut a:Args)->Out{a.handle=self.handle;self.runtime.run(a).unwrap_or_default()}
}
impl Drop for State{fn drop(&mut self){let _=self.runtime.run(Args{op:23,handle:self.handle,..Default::default()});}}
#[derive(Default)]pub(super) struct CellState(Option<State>);
impl CellState{
 pub fn apply(&mut self,kind:u32,a:Args)->Out{if self.0.is_none(){self.0=State::open(kind);}self.read(a)}
 pub fn read(&self,a:Args)->Out{self.0.as_ref().map(|s|s.call(a)).unwrap_or_default()}
 pub fn reset(&mut self){self.0=None;}
}
