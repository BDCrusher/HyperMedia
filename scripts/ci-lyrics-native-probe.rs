use std::{ffi::{c_void, OsStr},mem::{size_of,transmute},os::windows::ffi::OsStrExt};
#[repr(C)]
#[derive(Clone,Copy,Default)]
struct Args {op:u32,flags:u32,handle:usize,i:[i64;6],f:[f64;6]}
#[repr(C)]
#[derive(Clone,Copy,Default)]
struct Out {handle:usize,i:[i64;2],f:[f64;6]}
#[link(name="kernel32")]
unsafe extern "system" {
 fn LoadLibraryExW(name:*const u16,file:*mut c_void,flags:u32)->*mut c_void;
 fn GetProcAddress(module:*mut c_void,name:*const u8)->*mut c_void;
 fn FreeLibrary(module:*mut c_void)->i32;
}
fn main(){
 let path=std::env::args_os().nth(1).expect("absolute DLL path");
 let path=std::fs::canonicalize(path).expect("DLL exists");
 let wide:Vec<u16>=OsStr::new(&path).encode_wide().chain(Some(0)).collect();
 assert_eq!(size_of::<Args>(),112);
 assert_eq!(size_of::<Out>(),72);
 unsafe{
  let m=LoadLibraryExW(wide.as_ptr(),std::ptr::null_mut(),0x100|0x800);
  assert!(!m.is_null(),"native DLL load failed: {}",std::io::Error::last_os_error());
  let mut resolve=|name:&[u8]|{let f=GetProcAddress(m,name.as_ptr());assert!(!f.is_null());f};
  let abi:unsafe extern "C" fn()->u32=transmute(resolve(b"hypermedia_lyrics_abi\0"));
  let engine:unsafe extern "C" fn()->u32=transmute(resolve(b"hypermedia_lyrics_engine_abi\0"));
  assert_eq!(abi(),1);assert_eq!(engine(),1);
  let call:unsafe extern "C" fn(*const Args,*mut Out)->i32=transmute(resolve(b"hypermedia_lyrics_engine_call\0"));
  let mut out=Out::default();
  assert_eq!(call(&Args{op:20,..Default::default()},&mut out),1);
  let handle=out.handle;assert_ne!(handle,0);
  let mut args=Args{op:31,flags:1,handle,..Default::default()};
  args.f=[5.,0.,1.,0.,0.,0.];
  assert_eq!(call(&args,&mut out),1);assert_eq!(out.f[0],5.);
  args.flags=0;args.f=[5.01,0.02,1.,0.,0.,0.];
  assert_eq!(call(&args,&mut out),1);assert_eq!(out.f[0],5.01);
  assert_eq!(call(&Args{op:23,handle,..Default::default()},&mut out),1);
  assert_ne!(FreeLibrary(m),0);
 }
 println!("Native lyrics DLL ABI, state allocation/free, clock and pause PASS");
}
