// Visual-only media-clock interpolation. Never replaces the authoritative
// transport snapshot, never estimates while stopped, and never drifts more
// than one bounded audio-worker sample interval into an unchanged clock.
#[derive(Default)]
pub(super) struct Clock { sample:Option<(f64,f64)>, frame:Option<(f64,f64)> }
impl Clock {
 pub fn reset(&mut self){*self=Self::default();}
 pub fn position(&mut self,raw:f64,now:f64,speed:f64,animate:bool)->f64{
  if !animate||!raw.is_finite(){self.reset();return raw.max(0.);}
  let speed=speed.clamp(0.1,8.);
  let Some((prior,seen))=self.sample else {self.sample=Some((raw,now));self.frame=Some((raw,now));return raw;};
  let Some((last,frame_at))=self.frame else {self.reset();return self.position(raw,now,speed,animate);};
  let dt=(now-frame_at).max(0.);
  if raw<prior-0.001 || (raw-prior)>((now-seen)*speed+0.12) || dt>0.25{
   self.reset();return self.position(raw,now,speed,animate);
  }
  let seen=if (raw-prior).abs()>0.00001{now}else{seen};
  self.sample=Some((raw,seen));
  let max_ahead=0.050*speed;
  let estimate=raw+((now-seen)*speed).clamp(0.,max_ahead);
  let predicted=last+dt*speed;
  // Small sample jitter is absorbed over subsequent frames, while a
  // genuine seek/discontinuity snaps immediately above.
  let correction=(estimate-predicted).clamp(-dt*speed*0.25,dt*speed*0.25);
  let value=(predicted+correction).max(last).min(raw+max_ahead);
  self.frame=Some((value,now));
  value
 }
}
#[cfg(test)]mod tests{
 use super::*;
 #[test]fn coarse_samples_advance_every_visual_frame(){
  let mut clock=Clock::default();let mut prior=clock.position(1.,0.,1.,true);
  for i in 1..30{
   let now=i as f64/60.;let raw=1.+(now/0.032).floor()*0.032;
   let pos=clock.position(raw,now,1.,true);
   assert!(pos>prior);assert!(pos-prior<0.024);assert!(pos<=raw+0.050001);
   prior=pos;
  }
 }
 #[test]fn pause_and_seek_are_exact_and_stall_bounded(){
  let mut clock=Clock::default();clock.position(5.,0.,1.,true);
  assert!(clock.position(5.,0.016,1.,true)>5.);
  assert_eq!(clock.position(5.01,0.02,1.,false),5.01);
  assert_eq!(clock.position(5.01,0.12,1.,false),5.01);
  assert_eq!(clock.position(8.,0.13,1.,true),8.);
  for i in 1..20{assert!(clock.position(8.,0.13+i as f64/60.,1.,true)<=8.050001);}
  assert_eq!(clock.position(2.,0.5,1.,true),2.);
 }
}
