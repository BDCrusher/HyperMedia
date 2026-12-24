use image::RgbaImage;
use rf_core::diagnostics as diag;
use rf_win::{look::decode::{Decoded, DecodedSource}, thumbs::Bgra};
use std::{path::Path, time::Instant};
mod before;
mod after;
fn fit(w:u32,h:u32,max:u32)->(u32,u32){
 let m=w.max(h); if m<=max||m==0{return(w,h)}
 let s=max as f64/m as f64;
 (((w as f64*s).round() as u32).max(1),((h as f64*s).round() as u32).max(1))
}
#[allow(dead_code)]
fn shrink(img:RgbaImage,max:u32)->RgbaImage{
 let (w,h)=img.dimensions(); let (nw,nh)=fit(w,h,max);
 if (w,h)==(nw,nh){img}else{image::imageops::resize(&img,nw,nh,image::imageops::FilterType::Triangle)}
}
fn to_bgra(img:RgbaImage)->Bgra{
 let (width,height)=img.dimensions(); let mut data=img.into_raw();
 for px in data.chunks_exact_mut(4){px.swap(0,2);}
 Bgra{width,height,data}
}
fn main()->anyhow::Result<()>{
 for arg in std::env::args().skip(1){
   let path=Path::new(&arg);
   let bytes=std::fs::read(path)?;
   let f=|new:bool, size:u32| -> anyhow::Result<Vec<(Bgra,u32)>> {
     if path.extension().and_then(|x| x.to_str())==Some("jxl"){
       Ok(if new {after::native_jxl(path,size)?} else {before::native_jxl(path,size)?}.frames)
     }else if new {after::apng_frames(&bytes,size)}else{before::apng_frames(&bytes,size)}
   };
   for size in [128,768,4096] {
     let first=f(false,size)?;let second=f(true,size)?;
     assert_eq!(first.len(), second.len());
     for ((a,at),(b,bt)) in first.iter().zip(&second){
       assert_eq!((a.width,a.height,at),(b.width,b.height,bt));
       assert_eq!(a.data,b.data);
     }
   }
   let mut old=Vec::new();let mut new=Vec::new();
   for i in 0..8{
     for fast in [i%2!=0,i%2==0]{
       let start=Instant::now();std::hint::black_box(f(fast,768)?);
       let elapsed=start.elapsed().as_secs_f64()*1000.;
       (if fast {&mut new}else{&mut old}).push(elapsed);
     }
   }
   old.sort_by(f64::total_cmp);new.sort_by(f64::total_cmp);
   println!("{}: all frame bytes and delays matched at three sizes; median {:.2} -> {:.2} ms",
       path.file_name().unwrap().to_string_lossy(),(old[3]+old[4])/2.,(new[3]+new[4])/2.);
 }
 Ok(())
}
