use std::{path::Path,time::Instant};
fn hash(h:&mut u64,v:&[f32]){for x in v{*h^=x.to_bits() as u64;*h=h.wrapping_mul(0x100000001b3)}}
fn main()->anyhow::Result<()> {
 for file in std::env::args().skip(1){
  for rate in [32000u32,44100,48000,96000] {
   for chunk in [1024usize,2048,4096,8192] {
    let m=rf_player::open(Path::new(&file))?;
    let end=(m.duration()*rate as f64).ceil() as i64;
    let mut h=0xcbf29ce484222325u64;let mut count=0usize;let t=Instant::now();
    for start in (0..end).step_by(chunk){let n=(end-start).min(chunk as i64) as usize;let a=m.audio(start,n,rate)?;hash(&mut h,&a);count+=a.len();}
    let fw=t.elapsed().as_secs_f64()*1000.0;
    let mut seek=0xcbf29ce484222325u64;let t=Instant::now();
    for start in [end/4,end/2,end/10,end*3/4,end/4,0] {
      let stop=(start+rate as i64).min(end);
      for at in (start..stop).step_by(chunk){let a=m.audio(at,(stop-at).min(chunk as i64)as usize,rate)?;hash(&mut seek,&a);}
    }
    println!("{},{},{},{:016x},{:016x},{},{:.3},{:.3}",Path::new(&file).file_name().unwrap_or_default().to_string_lossy(),rate,chunk,h,seek,count,fw,t.elapsed().as_secs_f64()*1000.0);
   }
  }
 }
 Ok(())
}