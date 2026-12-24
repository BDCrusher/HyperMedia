const MAX_SCROLLS:usize=8;
#[derive(Clone,Copy)]
struct Transition{at:i64,delta:f32,active:usize,stage:bool}
#[derive(Default)]
pub(super) struct Scroll {
 target:Option<f32>,
 last:Option<(usize,i64,bool)>,
 transitions:Vec<Transition>,
}
fn curve(t:f32,a:f32,b:f32)->f32{
 let u=1.-t;3.*u*u*t*a+3.*u*t*t*b+t*t*t
}
pub(super) fn bezier(x:f32,x1:f32,y1:f32,x2:f32,y2:f32)->f32{
 let x=x.clamp(0.,1.);if x==0.||x==1.{return x;}
 let(mut lo,mut hi)=(0.,1.);
 for _ in 0..20{let t=(lo+hi)*0.5;if curve(t,x1,x2)<x{lo=t;}else{hi=t;}}
 curve((lo+hi)*0.5,y1,y2)
}
pub(super) fn ease(x:f32)->f32{bezier(x,0.25,0.1,0.25,1.)}
fn duration(rel:isize,delta:f32)->f32{
 let above=(rel<0&&delta>=0.)||(rel>0&&delta<0.);
 let i=rel.unsigned_abs()as f32;
 if above{(750.+i.min(6.)*20.)/1000.}else{(750.+(i+2.).ln()*80.+(i+1.)*20.)/1000.}
}
impl Scroll{
 pub fn reset(&mut self){*self=Self::default();}
 pub fn initialized(&self)->bool{self.target.is_some()}
 // Scroll transitions share the media clock, not an independent wall clock.
 // A paused view retains the exact in-flight stagger; deliberate paused
 // seeking and larger discontinuities snap to the new target.
 pub fn update(&mut self,active:usize,media:i64,target:f32,enabled:bool,playing:bool,stage:bool){
  let jump=self.last.is_none_or(|(index,last,was_playing)|
   media<last-60||media-last>750||active.abs_diff(index)>2||!playing&&!was_playing&&media!=last);
  let old=self.target.replace(target);self.last=Some((active,media,playing));
  if !enabled||jump{self.transitions.clear();return;}
  self.transitions.retain(|a|media.saturating_sub(a.at)<2000);
  if let Some(old)=old.filter(|v|(target-*v).abs()>0.5){
   if self.transitions.len()>=MAX_SCROLLS{self.transitions.remove(0);}
   self.transitions.push(Transition{at:media,delta:target-old,active,stage});
  }
 }
 pub fn offset(&self,index:usize,media:i64)->f32{
  self.transitions.iter().map(|a|{
   let rel=index as isize-a.active as isize;
   let elapsed=media.saturating_sub(a.at).max(0)as f32/1000.;
   let progress=if a.stage{bezier(elapsed/0.38,0.2,0.,0.,1.)}else{bezier(elapsed/duration(rel,a.delta),0.86,0.,0.2,1.)};
   a.delta*(1.-progress)
  }).sum()
 }
 pub fn moving(&self,index:usize,media:i64)->bool{
  self.transitions.iter().any(|a|media.saturating_sub(a.at).max(0)as f32/1000.<if a.stage{0.38}else{duration(index as isize-a.active as isize,a.delta)})
 }
 // Candidate rows include the outgoing viewport and any still-in-flight
 // displacement, then actual per-row bounds cull before rendering.
 pub fn extent(&self)->f32{self.transitions.iter().map(|a|a.delta.abs()).sum()}

}
#[cfg(test)]
mod tests{
 use super::*;
 #[test]fn reference_curve(){
  assert!((duration(-2,100.)-0.79).abs()<0.001);
  assert!((duration(0,100.)-(0.75+2_f32.ln()*0.08+0.02)).abs()<0.001);
  assert!(duration(2,100.)>duration(0,100.));
  assert_eq!(bezier(0.,0.86,0.,0.2,1.),0.);assert_eq!(bezier(1.,0.86,0.,0.2,1.),1.);
  let a=bezier(0.25,0.86,0.,0.2,1.);assert!(a<0.1);assert!(bezier(0.75,0.86,0.,0.2,1.)>0.9);
 }
 #[test]fn continuity_stagger_pause_seek(){
  let mut s=Scroll::default();
  s.update(0,950,100.,true,true,false);s.update(1,1000,180.,true,true,false);
  assert_eq!(s.offset(1,1000),80.);assert_eq!(s.extent(),80.);
  assert!(s.offset(2,1500)>s.offset(0,1500));
  s.update(1,1150,180.,true,false,false);let paused=s.offset(1,1150);
  assert!(paused>0.&&paused<80.);
  for _ in 0..5{s.update(1,1150,180.,true,false,false);assert_eq!(s.offset(1,1150),paused);}
  s.update(1,1150,180.,true,true,false);assert_eq!(s.offset(1,1150),paused);
  s.update(1,1350,180.,true,true,false);assert!(s.offset(1,1350)<paused);
  s.update(2,1400,300.,true,true,false);assert!(s.offset(2,1400)>120.);
  s.update(2,1400,300.,true,false,false);
  s.update(2,1500,300.,true,false,false);assert_eq!(s.offset(2,1500),0.);
  s.update(7,2000,800.,true,true,false);assert_eq!(s.offset(7,2000),0.);
  s.reset();s.update(8,2010,900.,true,true,false);assert_eq!(s.offset(8,2010),0.);
  s.update(9,2050,1000.,true,true,false);s.update(9,2100,1000.,false,true,false);assert_eq!(s.offset(9,2100),0.);
 }
 #[test]fn stage_scroll_finishes_in_380ms(){
  let mut s=Scroll::default();
  s.update(0,1000,100.,true,true,true);
  s.update(1,1100,200.,true,true,true);
  assert_eq!(s.offset(1,1100),100.);
  assert!(s.offset(1,1290)<100.);
  assert_eq!(s.offset(1,1480),0.);
  assert!(!s.moving(1,1480));
 }

}
