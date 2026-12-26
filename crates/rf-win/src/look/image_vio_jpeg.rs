//! Vio's validated 1/8 IDCT route; all other JPEG profiles use the existing engine.
use image::RgbaImage;
#[cfg(all(windows,target_arch="x86_64"))]
unsafe extern "C" {
 fn hm_vio_scaled_jpeg(data:*const u8,len:usize,w:u32,h:u32,out:*mut u8,bytes:usize)->i32;
}
pub(super) fn scaled(bytes:&[u8],w:u32,h:u32,denominator:u64)->Option<RgbaImage>{
 if denominator!=8 || std::env::var_os("HYPERMEDIA_TEST_VIO_JPEG").as_deref()==Some(std::ffi::OsStr::new("0")){return None}
 #[cfg(all(windows,target_arch="x86_64"))] {
   let(w,h)=(w.div_ceil(8),h.div_ceil(8));
   let len=(w as usize).checked_mul(h as usize)?.checked_mul(4)?;
   let mut data=vec![0u8;len];
   if unsafe { hm_vio_scaled_jpeg(bytes.as_ptr(),bytes.len(),w,h,data.as_mut_ptr(),len) }!=1{return None}
   if std::env::var_os("HYPERMEDIA_TEST_CODEC_TRACE").is_some(){eprintln!("codec-route: vio-jpeg-1/8");}
   RgbaImage::from_raw(w,h,data)
 }
 #[cfg(not(all(windows,target_arch="x86_64")))] {let _=(bytes,w,h);None}
}

