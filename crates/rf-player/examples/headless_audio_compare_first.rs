use std::{ffi::{c_void,c_char,CStr,CString,OsStr},os::windows::ffi::OsStrExt,path::Path,sync::atomic::{AtomicU64,Ordering},time::{Duration,Instant}};
type Ptr=*mut c_void;
#[repr(C)] struct Counters{cb:u32,fault:u32,peak:usize,ws:usize,pp:usize,p:usize,pnp:usize,np:usize,page:usize,peak_page:usize,private:usize,pws:usize,shared_commit:usize}
unsafe extern "system" {
 fn GetCurrentProcess()->Ptr;
 fn K32GetProcessMemoryInfo(h:Ptr,c:*mut Counters,cb:u32)->i32;
 fn QueryProcessCycleTime(h:Ptr,t:*mut u64)->i32;
 fn LoadLibraryExW(name:*const u16,file:Ptr,flags:u32)->Ptr;
 fn GetProcAddress(module:Ptr,name:*const c_char)->Ptr;
 fn FreeLibrary(module:Ptr)->i32;
}
fn mem()->anyhow::Result<(f64,f64,f64,u64)>{
 let mut c:Counters=unsafe{std::mem::zeroed()};
 c.cb=std::mem::size_of::<Counters>() as u32;
 let mut ticks=0;
 if unsafe {K32GetProcessMemoryInfo(GetCurrentProcess(),&mut c,std::mem::size_of::<Counters>() as u32)}==0 || unsafe {QueryProcessCycleTime(GetCurrentProcess(),&mut ticks)}==0 {anyhow::bail!("process counters unavailable")}
 Ok((c.pws as f64/1048576.,c.private as f64/1048576.,c.ws as f64/1048576.,ticks))
}
fn mid(v:&mut [f64])->f64 {v.sort_by(f64::total_cmp);v[v.len()/2]}
const RATE:u32=48000;
const CHANNELS:usize=2;
static FRAMES:AtomicU64=AtomicU64::new(0);
static CALLBACKS:AtomicU64=AtomicU64::new(0);
static CHECK:AtomicU64=AtomicU64::new(0);
unsafe extern "C" fn play(_:Ptr, samples:*const c_void,count:u32,_pts:i64){
 if count>0 && !samples.is_null(){
  // Touch output bytes, not audio payload persistence. The callback is the null output sink.
  let f=unsafe {*(samples as *const u32)};
  CHECK.fetch_xor(f as u64,Ordering::Relaxed);
  FRAMES.fetch_add(count as u64,Ordering::Relaxed);
  CALLBACKS.fetch_add(1,Ordering::Relaxed);
 }
}
unsafe extern "C" fn time_event(_:Ptr,_pts:i64){}
unsafe extern "C" fn drain(_:Ptr){}
fn report(mode:&str, path:&str, base:(f64,f64,f64,u64), start:u64, end:u64, frames:u64, seconds:f64, mut mems:Vec<(f64,f64,f64,u64)>)->anyhow::Result<()>{
 if mems.len()<3 || frames < (RATE as f64 * seconds * 0.8) as u64 || frames > (RATE as f64 * seconds * 1.2) as u64 {anyhow::bail!("audio progress invalid: {frames} frames / {seconds}s")}
 let mut p=mems.iter().map(|x|x.0).collect::<Vec<_>>();
 let mut c=mems.iter().map(|x|x.1).collect::<Vec<_>>();
 let mut w=mems.iter().map(|x|x.2).collect::<Vec<_>>();
 let p50=mid(&mut p);
 let c50=mid(&mut c);
 let w50=mid(&mut w);
 println!("{},{},{:.2},{:.2},{:.2},{:.2},{:.2},{},{:.3},{:.2},{}",
 mode,Path::new(path).file_name().unwrap_or_default().to_string_lossy(),base.0,p50,c50,w50,p50-base.0,frames,seconds,(end-start) as f64/seconds/1e6,mems.len());
 mems.clear();Ok(())
}
fn hm(path:&str,warm:f64,sample:f64)->anyhow::Result<()>{
 let base=mem()?;
 let media=rf_player::open(Path::new(path))?;
 if media.duration()<warm+sample+2.0 {anyhow::bail!("fixture too short")}
 let total=(RATE as f64*(warm+sample)) as usize;
 let mut frame=0usize;let begin=Instant::now();let mut start=None;let mut frames_start=0;let mut mems=Vec::new();let mut next=warm;
 let mut check=0u32;
 while frame<total{
  let elapsed=begin.elapsed().as_secs_f64();
  if elapsed>=warm && start.is_none(){start=Some((Instant::now(),mem()?.3));frames_start=frame}
  if elapsed>=next {if start.is_some(){mems.push(mem()?);}next+=0.5}
  let n=(total-frame).min(1024);let data=media.audio(frame as i64,n,RATE)?;
  if data.len()==0 {anyhow::bail!("no decoded output")}
  check^=data[0].to_bits();
  frame+=n;
  let deadline=begin+Duration::from_secs_f64(frame as f64/RATE as f64);
  if let Some(delay)=deadline.checked_duration_since(Instant::now()){std::thread::sleep(delay)}
 }
 std::hint::black_box(check);
 let (clock,cycles)=start.ok_or_else(||anyhow::anyhow!("no warm sample"))?;let end=mem()?.3;
 report("HyperMedia",path,base,cycles,end,(frame-frames_start) as u64,clock.elapsed().as_secs_f64(),mems)
}
fn vlc(path:&str,warm:f64,sample:f64)->anyhow::Result<()>{
 let base=mem()?;
 let dll:Vec<u16>=OsStr::new(r"C:\Program Files\VideoLAN\VLC\libvlc.dll").encode_wide().chain(Some(0)).collect();
 let h=unsafe {LoadLibraryExW(dll.as_ptr(),std::ptr::null_mut(),8)};
 if h.is_null(){anyhow::bail!("libvlc load failed")}
 macro_rules! sym {($name:literal,$ty:ty)=>{{let p=unsafe{GetProcAddress(h,concat!($name,"\0").as_ptr().cast())};if p.is_null(){anyhow::bail!("missing {}",$name)};unsafe{std::mem::transmute::<Ptr,$ty>(p)}}}}
 let new=sym!("libvlc_new",unsafe extern "C" fn(i32,*const *const c_char)->Ptr);
 let release=sym!("libvlc_release",unsafe extern "C" fn(Ptr));
 let m_new=sym!("libvlc_media_new_path",unsafe extern "C" fn(Ptr,*const c_char)->Ptr);
 let m_release=sym!("libvlc_media_release",unsafe extern "C" fn(Ptr));
 let p_new=sym!("libvlc_media_player_new_from_media",unsafe extern "C" fn(Ptr)->Ptr);
 let p_release=sym!("libvlc_media_player_release",unsafe extern "C" fn(Ptr));
 let p_play=sym!("libvlc_media_player_play",unsafe extern "C" fn(Ptr)->i32);
 let stop=sym!("libvlc_media_player_stop",unsafe extern "C" fn(Ptr));
 let set_cb=sym!("libvlc_audio_set_callbacks",unsafe extern "C" fn(Ptr,unsafe extern "C" fn(Ptr,*const c_void,u32,i64),unsafe extern "C" fn(Ptr,i64),unsafe extern "C" fn(Ptr,i64),unsafe extern "C" fn(Ptr,i64),unsafe extern "C" fn(Ptr),Ptr));
 let set_format=sym!("libvlc_audio_set_format",unsafe extern "C" fn(Ptr,*const c_char,u32,u32));
 let get_state=sym!("libvlc_media_player_get_state",unsafe extern "C" fn(Ptr)->i32);
 let args=["--ignore-config","--no-video","--no-metadata-network-access","--no-media-library","--no-osd"];
 let cargs=args.iter().map(|v|CString::new(*v).unwrap()).collect::<Vec<_>>();
 let ptrs=cargs.iter().map(|v|v.as_ptr()).collect::<Vec<_>>();
 let instance=unsafe{new(ptrs.len() as i32,ptrs.as_ptr())};
 if instance.is_null(){anyhow::bail!("libvlc init failed")}
 let cpath=CString::new(path)?;
 let media=unsafe {m_new(instance,cpath.as_ptr())};
 if media.is_null(){unsafe{release(instance)};anyhow::bail!("libvlc media failed")}
 let player=unsafe{p_new(media)};
 if player.is_null(){unsafe{m_release(media);release(instance)};anyhow::bail!("libvlc player failed")}
 unsafe{set_cb(player,play,time_event,time_event,time_event,drain,std::ptr::null_mut());set_format(player,c"FL32".as_ptr(),RATE,CHANNELS as u32);}
 let result=(||->anyhow::Result<()> {
  if unsafe{p_play(player)}!=0 {anyhow::bail!("libvlc playback failed")}
  let opening=Instant::now();while FRAMES.load(Ordering::Relaxed)==0{
    if opening.elapsed()>Duration::from_secs(10) || unsafe{get_state(player)}>=6 {anyhow::bail!("no VLC decoded PCM callbacks")}
    std::thread::sleep(Duration::from_millis(10));
  }
  let began=Instant::now();while began.elapsed().as_secs_f64()<warm {std::thread::sleep(Duration::from_millis(10));}
  let start_frames=FRAMES.load(Ordering::Relaxed);let start=mem()?.3;let clock=Instant::now();let mut mems=Vec::new();
  while clock.elapsed().as_secs_f64()<sample {
   if unsafe{get_state(player)}>=6{anyhow::bail!("VLC finished early")}
   mems.push(mem()?);std::thread::sleep(Duration::from_millis(500));
  }
  let end=mem()?.3;let end_frames=FRAMES.load(Ordering::Relaxed);
  report("VLC",path,base,start,end,end_frames-start_frames,clock.elapsed().as_secs_f64(),mems)
 })();
 unsafe{stop(player);p_release(player);m_release(media);release(instance);FreeLibrary(h);}
 result
}
fn main()->anyhow::Result<()>{
 let a=std::env::args().collect::<Vec<_>>();
 if a.len()!=5 {anyhow::bail!("usage: engine file warmSeconds sampleSeconds")}
 let warm=a[3].parse::<f64>()?;let sample=a[4].parse::<f64>()?;
 if a[1]=="vlc"{vlc(&a[2],warm,sample)}else if a[1]=="hm"{hm(&a[2],warm,sample)}else{anyhow::bail!("unknown engine")}
}
