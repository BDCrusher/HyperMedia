use std::{path::Path,time::Instant};
use sha2::{Digest,Sha256};
fn main()->anyhow::Result<()>{
 let a:Vec<String>=std::env::args().collect();let kind=&a[1];let path=Path::new(&a[2]);let side:u32=a[3].parse()?;let count:usize=a[4].parse()?;let proof=a[5]=="proof";
 let mut total=0.;let mut result=String::new();
 for _ in 0..count{
  let start=Instant::now();
  if kind=="thumb" {
   let b=rf_win::look::decode::decode_thumbnail(path,side)?;
   total+=start.elapsed().as_secs_f64();
   result=if proof {format!("{}x{} {}",b.width,b.height,format!("{:x}",Sha256::digest(&b.data)))}else{format!("{}x{}",b.width,b.height)};
   std::hint::black_box(b);
  }else{
   let (mut stream,first)=rf_win::look::decode::GifApngStream::open(path,side)?.ok_or_else(||anyhow::anyhow!("not multi-frame GIF"))?;
   let n=stream.frame_count();let plays=stream.loop_plays();
   let mut hash=Sha256::new();
   let mut order:Vec<usize>=(0..n).collect();order.extend([n-1,0,n/2,n-1,1.min(n-1),0]);
   for idx in order{
    let (b,delay)=stream.frame(idx,||false)?.ok_or_else(||anyhow::anyhow!("missing frame"))?;
    if proof{hash.update(idx.to_le_bytes());hash.update(delay.to_le_bytes());hash.update(b.width.to_le_bytes());hash.update(b.height.to_le_bytes());hash.update(&b.data);}
    std::hint::black_box(b);
   }
   total+=start.elapsed().as_secs_f64();
   result=format!("frames={n} plays={plays:?} {}x{} {}",first.width,first.height,if proof{format!("{:x}",hash.finalize())}else{String::new()});
  }
 }
 println!("ok {result} ms={:.3}",total*1000.);Ok(())
}
