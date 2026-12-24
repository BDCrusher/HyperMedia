use std::{path::Path,time::Instant};
fn hash(h:&mut u64,values:&[f32]){
    *h^=values.len() as u64;*h=h.wrapping_mul(0x100000001b3);
    for v in values{*h^=v.to_bits() as u64;*h=h.wrapping_mul(0x100000001b3)}
}
fn rand(s:&mut u64)->u64{*s=s.wrapping_mul(6364136223846793005).wrapping_add(1);*s>>32}
fn main()->anyhow::Result<()>{
 for file in std::env::args().skip(1){
  for rate in [32000u32,44100,48000,96000]{
   let m=rf_player::open(Path::new(&file))?;
   let end=(m.duration()*rate as f64).floor() as i64;
   let warm=end.min(rate as i64*92);
   let mut forward=0xcbf29ce484222325u64;
   for at in (0..warm).step_by(1024){hash(&mut forward,&m.audio(at,1024,rate)?);}
   let mut result=0xcbf29ce484222325u64;
   let mut times=Vec::new();let mut seed=0xfedcba9876543210u64;
   for k in 0..384{
    let base=(rand(&mut seed)%end.max(1) as u64) as i64;
    let frames=[17,479,960,1024,2001,4096][(rand(&mut seed)%6) as usize];
    let at=if k%17==0{-50}else if k%13==0{end-30}else {base};
    // Mix random jumps with small adjacent read runs and repeat one old window.
    for off in [0,frames as i64,frames as i64*2,0] {
      let t=Instant::now();let out=m.audio(at.saturating_add(off),frames,rate)?;
      times.push(t.elapsed().as_secs_f64()*1000.0);hash(&mut result,&out);
    }
   }
   times.sort_by(f64::total_cmp);
   println!("{},{},{:016x},{:016x},{},{:.3},{:.3},{:.3}",Path::new(&file).file_name().unwrap_or_default().to_string_lossy(),rate,forward,result,times.len(),times[times.len()/2],times[times.len()*95/100],times[times.len()-1]);
  }
 }
 Ok(())
}