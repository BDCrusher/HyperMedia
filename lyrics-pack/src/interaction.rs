use std::time::{Duration,Instant};
// RustyFiles' Windows wheel smooths a notch into a stream of decreasing
// Moved events, without a distinct momentum phase. A rapid Resume must not
// let the last few residual slices suspend follow again.
const WHEEL_QUIET:Duration=Duration::from_millis(180);
#[derive(Clone,Copy)]
struct WheelSample{at:Instant,pixels:f32}

#[derive(Default)]
pub(super) struct Follow{
 manual:Option<f32>,
 center:f32,
 min:f32,
 max:f32,
 last_wheel:Option<WheelSample>,
 suppress_tail:bool,
 rearm_pixels:f32,
}
impl Follow{
 pub fn select(&mut self,target:f32,min:f32,max:f32)->f32{
  self.min=min;self.max=max.max(min);
  if let Some(value)=self.manual.as_mut(){*value=value.clamp(self.min,self.max);}
  self.center=self.manual.unwrap_or(target).clamp(self.min,self.max);self.center
 }
 #[cfg(test)]
 fn wheel(&mut self,pixels:f32)->bool{self.wheel_at(pixels,false,Instant::now())}
 pub fn wheel_event(&mut self,pixels:f32,fresh:bool)->bool{self.wheel_at(pixels,fresh,Instant::now())}
 fn wheel_at(&mut self,pixels:f32,fresh:bool,now:Instant)->bool{
  if !pixels.is_finite()||pixels.abs()<0.01||self.max<=self.min{return false;}
  if self.suppress_tail&&!fresh{
   // A new direction, recognizably larger movement, or quiet gap re-arms
   // immediately. Allow modest variation in slice size as frame times vary.
   if let Some(last)=self.last_wheel.filter(|last|pixels.signum()==last.pixels.signum()){
    let quiet=now.saturating_duration_since(last.at)>WHEEL_QUIET;
    if self.rearm_pixels>0.0||quiet{
     // A late sub-pixel/small tail is not enough to start browsing again.
     // Accumulate deliberate precision scrolling after quiet; a few pixels
     // are enough, with no multi-second time lockout.
     self.rearm_pixels+=pixels.abs();
     if pixels.abs()<=3.0&&self.rearm_pixels<6.0{
      self.last_wheel=Some(WheelSample{at:now,pixels});return true;
     }
    }else if pixels.abs()<=last.pixels.abs()*2.0+3.0{
     self.last_wheel=Some(WheelSample{at:now,pixels});return true;
    }
   }
  }
  self.suppress_tail=false;self.rearm_pixels=0.;
  self.last_wheel=Some(WheelSample{at:now,pixels});
  self.center=(self.center-pixels).clamp(self.min,self.max);self.manual=Some(self.center);true
 }
 pub fn suspended(&self)->bool{self.manual.is_some()}
 pub fn resume(&mut self){self.manual=None;self.last_wheel=None;self.suppress_tail=false;self.rearm_pixels=0.;}
 pub fn resume_after_wheel(&mut self){self.resume_at(Instant::now());}
 fn resume_at(&mut self,now:Instant){
  self.suppress_tail=self.manual.is_some()&&self.last_wheel.is_some_and(|last|now.saturating_duration_since(last.at)<=WHEEL_QUIET);
  self.manual=None;self.rearm_pixels=0.;
 }

}
pub(super) fn fraction_at(ms:i64,duration:f64)->Option<f64>{
 if !duration.is_finite()||duration<=0.{return None;}
 Some((ms.max(0)as f64/1000./duration).clamp(0.,1.))
}
pub(super) fn plain_center(position:f64,duration:f64,first:f32,last:f32,auto:bool)->f32{
 if !auto||!position.is_finite()||!duration.is_finite()||duration<=0.{return first;}
 first+(last-first)*(position/duration).clamp(0.,1.)as f32
}
#[cfg(test)]
mod tests{
 use super::*;
 #[test]fn wheel_suspends_clamps_and_resumes(){
  let mut f=Follow::default();assert_eq!(f.select(40.,20.,400.),40.);
  assert!(f.wheel(-100.));assert!(f.suspended());assert_eq!(f.select(300.,20.,400.),140.);
  assert!(f.wheel(-1000.));assert_eq!(f.select(20.,20.,400.),400.);
  assert!(f.wheel(1000.));assert_eq!(f.select(200.,20.,400.),20.);
  f.resume();assert!(!f.suspended());assert_eq!(f.select(210.,20.,400.),210.);
 }
 #[test]fn fast_resume_drops_decaying_tail_but_rearms(){
  let start=Instant::now();let mut f=Follow::default();f.select(80.,20.,400.);
  assert!(f.wheel_at(-40.,true,start));assert!(f.suspended());
  f.wheel_at(-16.,false,start+Duration::from_millis(20));
  f.resume_at(start+Duration::from_millis(30));assert!(!f.suspended());
  f.wheel_at(-11.,false,start+Duration::from_millis(40));assert!(!f.suspended());
  f.wheel_at(-4.,false,start+Duration::from_millis(90));assert!(!f.suspended());
  // Intentional same-direction input is larger than the residual stream.
  f.wheel_at(-52.,false,start+Duration::from_millis(105));assert!(f.suspended());
  f.resume_at(start+Duration::from_millis(110));
  f.wheel_at(3.,false,start+Duration::from_millis(120));assert!(f.suspended());
  // A late tiny residual remains ignored. Real precision scrolling
  // accumulates only a few pixels before re-arming.
  f.resume_at(start+Duration::from_millis(130));
  f.wheel_at(0.5,false,start+Duration::from_millis(350));assert!(!f.suspended());
  f.wheel_at(0.5,false,start+Duration::from_millis(540));assert!(!f.suspended());
  f.wheel_at(2.5,false,start+Duration::from_millis(550));assert!(!f.suspended());
  f.wheel_at(3.,false,start+Duration::from_millis(560));assert!(f.suspended());
  f.resume_at(start+Duration::from_millis(570));
  // TouchStarted signals a genuine new gesture regardless of amount.
  f.wheel_at(0.5,true,start+Duration::from_millis(580));assert!(f.suspended());
 }
 #[test]fn clicked_line_raw_time(){
  assert_eq!(fraction_at(1250,5.),Some(0.25));assert_eq!(fraction_at(-100,5.),Some(0.));assert_eq!(fraction_at(6000,5.),Some(1.));
  assert_eq!(fraction_at(100,0.),None);assert_eq!(fraction_at(100,f64::NAN),None);
 }
 #[test]fn plain_passive_is_optional(){
  assert_eq!(plain_center(10.,100.,40.,440.,false),40.);
  assert_eq!(plain_center(50.,100.,40.,440.,true),240.);
  assert_eq!(plain_center(100.,100.,40.,440.,true),440.);
 }
}
