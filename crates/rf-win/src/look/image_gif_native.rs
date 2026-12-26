//! Optional streaming GIF canvas; existing GIF metadata, timing and seek worker retained.
use std::{fs::File,io::{Read,Seek},ffi::c_void,ptr::NonNull};
use anyhow::{Context,bail,ensure};
use image::{ImageBuffer,Rgba,RgbaImage};
use crate::thumbs::Bgra;
pub(super) fn enabled()->bool {
    #[cfg(all(windows,target_arch="x86_64"))]
    { std::env::var_os("HYPERMEDIA_TEST_WUFFS_GIF").as_deref()!=Some(std::ffi::OsStr::new("0")) }
    #[cfg(not(all(windows,target_arch="x86_64")))]
    {false}
}
#[cfg(all(windows,target_arch="x86_64"))]
unsafe extern "C"{
 fn hm_gif_new(user:*mut c_void,read:unsafe extern "C" fn(*mut c_void,*mut u8,usize)->isize,w:u32,h:u32)->*mut c_void;
 fn hm_gif_next(state:*mut c_void,pixels:*mut *const u8,len:*mut usize,delay:*mut u32)->i32;
 fn hm_gif_first_thumb(state:*mut c_void,pixels:*mut *const u8,len:*mut usize,delay:*mut u32)->i32;
 fn hm_gif_free(state:*mut c_void);
}
#[cfg(all(windows,target_arch="x86_64"))]
unsafe extern "C" fn read_file(user:*mut c_void,out:*mut u8,len:usize)->isize {
    // State owns a pinned Box<File>; callback is exclusively invoked synchronously.
    if user.is_null()||out.is_null()||len>65536{return -1}
    let f=unsafe{&mut *user.cast::<File>()};let bytes=unsafe{std::slice::from_raw_parts_mut(out,len)};
    match f.read(bytes){Ok(n)=>n as isize,Err(_)=>-1}
}
pub(super) struct WuffsGif {
    #[cfg(all(windows,target_arch="x86_64"))]
    state:NonNull<c_void>,
    _file:Box<File>,
    w:u32,h:u32,
}
impl WuffsGif {
    pub(super) fn open(file:&File,w:u32,h:u32)->anyhow::Result<Self>{
        #[cfg(all(windows,target_arch="x86_64"))]{
          let mut f=Box::new(file.try_clone()?);f.rewind()?;
          let state=NonNull::new(unsafe{hm_gif_new((&mut *f as *mut File).cast(),read_file,w,h)}).context("Wuffs GIF open failed")?;
          if std::env::var_os("HYPERMEDIA_TEST_CODEC_TRACE").is_some(){eprintln!("codec-route: wuffs-gif");}
          Ok(Self{state,_file:f,w,h})
        }
        #[cfg(not(all(windows,target_arch="x86_64")))]{let _=(file,w,h);bail!("Native GIF unavailable")}
    }
    pub(super) fn first_thumbnail(file:&File,w:u32,h:u32,max_side:u32)->anyhow::Result<Bgra>{
        #[cfg(all(windows,target_arch="x86_64"))]{
            let native=Self::open(file,w,h)?;
            let mut pixels=std::ptr::null();let mut len=0;let mut delay=0;
            let got=unsafe{hm_gif_first_thumb(native.state.as_ptr(),&mut pixels,&mut len,&mut delay)};
            ensure!(got==1&&!pixels.is_null()&&len==w as usize*h as usize*4,"Wuffs GIF first frame failed");
            let bytes=unsafe{std::slice::from_raw_parts(pixels,len)};
            super::finish_borrowed_gif_thumbnail(bytes,w,h,max_side)
        }
        #[cfg(not(all(windows,target_arch="x86_64")))]{let _=(file,w,h,max_side);bail!("Native GIF unavailable")}
    }
    /// Advance, skipping output allocation for frames decoded only for seek.
    pub(super) fn next(&mut self,show:bool,max_side:u32)->anyhow::Result<Option<Option<(Bgra,u32)>>>{
        #[cfg(all(windows,target_arch="x86_64"))]{
            let mut pixels=std::ptr::null();let mut len=0;let mut delay=0;
            let got=unsafe{hm_gif_next(self.state.as_ptr(),&mut pixels,&mut len,&mut delay)};
            if got==0{return Ok(None)}
            ensure!(got==1&&!pixels.is_null()&&len==self.w as usize*self.h as usize*4,"Wuffs GIF frame failed");
            if !show{return Ok(Some(None))}
            let bytes=unsafe{std::slice::from_raw_parts(pixels,len)};
            let (nw,nh)=super::fit(self.w,self.h,max_side);
            // Resize directly from borrowed canvas. Only allocate the displayed image.
            let rgba=if (nw,nh)==(self.w,self.h){RgbaImage::from_raw(self.w,self.h,bytes.to_vec()).context("GIF layout")?}
            else{let view=ImageBuffer::<Rgba<u8>,&[u8]>::from_raw(self.w,self.h,bytes).context("GIF layout")?;
                image::imageops::resize(&view,nw,nh,image::imageops::FilterType::Triangle)};
            Ok(Some(Some((super::to_bgra(rgba),delay.max(20)))))
        }
        #[cfg(not(all(windows,target_arch="x86_64")))]{let _=(show,max_side,self.w,self.h);bail!("Native GIF unavailable")}
    }
}
impl Drop for WuffsGif{
 fn drop(&mut self){#[cfg(all(windows,target_arch="x86_64"))]unsafe{hm_gif_free(self.state.as_ptr())}}
}

