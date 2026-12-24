use std::{path::Path,time::Instant};
fn hash(h:&mut u64,values:&[f32]){for x in values{*h^=u64::from(x.to_bits());*h=h.wrapping_mul(0x100000001b3)}}
fn mem()->(usize,usize){
    #[repr(C)] struct Counters{cb:u32,fault:u32,peak:usize,ws:usize,pp:usize,p:usize,pnp:usize,np:usize,page:usize,peak_page:usize,private:usize,pws:usize,shared_commit:usize}
    unsafe extern "system"{fn GetCurrentProcess()->*mut std::ffi::c_void;fn K32GetProcessMemoryInfo(h:*mut std::ffi::c_void,c:*mut Counters,cb:u32)->i32;}
    let mut c: Counters=unsafe{std::mem::zeroed()};c.cb=std::mem::size_of::<Counters>() as u32;
    if unsafe{K32GetProcessMemoryInfo(GetCurrentProcess(),&mut c,std::mem::size_of::<Counters>() as u32)}==0{(0,0)}else{(c.pws,c.private)}
}
fn main()->anyhow::Result<()>{
 let args:Vec<_>=std::env::args().skip(1).collect();
 for file in args {
  let m=rf_player::open(Path::new(&file))?;
  for rate in [48000,44100] {
   let last=(m.duration()*rate as f64).floor() as i64;
   let last=last.min(i64::from(rate)*120);
   let mut forward=0xcbf29ce484222325u64;let before=mem();let start=Instant::now();
   let mut frames=0;let mut selected=std::collections::HashMap::new();
   let mut seeks=Vec::new();
   for seconds in [1,5,12,30,40,55,70,85,92,100,110] {
    let pos=i64::from(rate)*seconds/1024*1024;
    if pos+1024<last{seeks.push(pos)}
   }
   for pos in (0..last).step_by(1024){
    let out=m.audio(pos,1024,rate)?;hash(&mut forward,&out);frames+=out.len();
    if seeks.contains(&pos){let mut h=0xcbf29ce484222325u64;hash(&mut h,&out);selected.insert(pos,h);}
   }
   let fw_ms=start.elapsed().as_secs_f64()*1000.0;let after=mem();
   let mut seek_hash=0xcbf29ce484222325u64;let mut mismatch=0;let mut time=Vec::new();
   for &pos in seeks.iter().rev().chain(seeks.iter()).chain(seeks.iter().rev()){
    let t=Instant::now();let out=m.audio(pos,1024,rate)?;time.push(t.elapsed().as_secs_f64()*1000.0);
    let mut h=0xcbf29ce484222325u64;hash(&mut h,&out);if selected.get(&pos)!=Some(&h){mismatch+=1;}
    hash(&mut seek_hash,&out);
   }
   let max=time.iter().cloned().fold(0.0,f64::max);let mean=time.iter().sum::<f64>()/time.len().max(1) as f64;
   println!("{},{},{:016x},{:016x},{},{},{:.3},{:.3},{:.3},{:.2},{:.2},{:.2},{:.2}",Path::new(&file).file_name().unwrap().to_string_lossy(),rate,forward,seek_hash,frames,mismatch,fw_ms,mean,max,before.0 as f64/1048576.,after.0 as f64/1048576.,before.1 as f64/1048576.,after.1 as f64/1048576.);
  }
 }
 Ok(())
}
