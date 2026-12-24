use super::motion;
pub(super) const SCROLL_LEAD:i64=500;
const LINE_FADE_MS:i64=330;
const EXIT_MS:i64=500;
const SCALE_MS:i64=166;
pub(super) fn clock(media_ms:i64,rich:bool,delay:i32)->i64{
 media_ms.saturating_add(if rich{150}else{115}).saturating_sub(i64::from(delay.clamp(-3000,3000)))
}
pub(super) fn exit_alpha(at:i64,end:i64)->f32{
 if at<end{1.}else{1.-motion::ease((at-end)as f32/EXIT_MS as f32)}
}
pub(super) fn scale(at:i64,start:i64,end:i64)->f32{
 if at<start{0.95}
 else if at<end{0.95+0.05*motion::ease((at-start)as f32/SCALE_MS as f32)}
 else{let reached=0.05*motion::ease((end-start).max(0)as f32/SCALE_MS as f32);0.95+reached*(1.-motion::ease((at-end)as f32/SCALE_MS as f32))}
}
// Match the stock 10%-wide soft swipe as a coverage average over each
// grapheme rather than a point sample. A uniform glyph alpha is still a native
// approximation to Braccato's full composited gradient mask; importantly, the
// final glyph keeps progressing through the actual ~10% tail without snapping.
pub(super) fn sweep_complete(at:i64,start:i64,dur:i64)->bool{
 if dur<=0{at>=start.saturating_add(LINE_FADE_MS)}
 else{at>=start.saturating_add(dur).saturating_add(dur.saturating_add(9)/10)}
}
// The same normalized endpoints as Braccato, painted spatially by the
// glyph rasterizer instead of converting the whole glyph to average alpha.
pub(super) fn sweep_edge(at:i64,start:i64,dur:i64)->(f32,f32){
 let d=dur.max(1) as f32;
 let elapsed=(at-start) as f32;
 let p=((elapsed+d*0.1)/(d*1.6)).clamp(0.,1.);
 let lo=-0.2+1.6*p;
 (lo,lo+0.1)
}
pub(super) fn sweep(at:i64,start:i64,dur:i64,ix:usize,count:usize,reduce:bool)->f32{
 if at<start{return 0.;}
 if reduce{return 1.;}
 if dur<=0{return motion::ease((at-start)as f32/LINE_FADE_MS as f32);}
 if sweep_complete(at,start,dur){return 1.;}
 let d=dur as f32;let elapsed=(at-start)as f32;
 let p=((elapsed+d*0.1)/(d*1.6)).clamp(0.,1.);
 let lo=-0.2+1.6*p;let hi=lo+0.1;
 let count=count.max(1)as f32;let a=ix as f32/count;let b=(ix+1)as f32/count;
 let full=(b.min(lo)-a).clamp(0.,b-a);
 let g0=a.max(lo);let g1=b.min(hi);
 let partial=if g1>g0{(g1-g0)*((hi-g0)+(hi-g1))/(2.*(hi-lo))}else{0.};
 ((full+partial)/(b-a)).clamp(0.,1.)
}
pub(super) fn moving(at:i64,start:i64,dur:i64)->bool{at>=start&&!sweep_complete(at,start,dur)}

// A 1200ms minimum glow, longer for sustained syllables, as in Braccato.
// Native halo uses opacity decay rather than a costly filter/blur animation.
pub(super) fn glow_moving(at:i64,start:i64,dur:i64)->bool{at>=start&&((at-start)as f32)<(dur.max(0)as f32*1.2).max(1200.)}
pub(super) fn glow_alpha(at:i64,start:i64,dur:i64)->f32{
 let duration=(dur.max(0)as f32*1.2).max(1200.);
 if at<start||((at-start)as f32)>=duration{0.}
 else{1.-motion::ease((at-start)as f32/duration)}
}

// Stage keeps the centered HyperMedia layout. The lead/handoff/overlap
// thresholds and entrance/exit timing follow Braccato's stage engine.
pub(super) fn stage_enter(start:i64,previous:Option<(i64,bool)>)->i64{
 let early=start-500;
 match previous{Some((end,false)) if start>=end-150=>early.max(end.min(start)-120),_=>early}
}
#[derive(Clone,Copy,Debug,PartialEq)]
pub(super) struct StagePose{pub alpha:f32,pub slide:f32,pub moving:bool}
pub(super) fn stage_pose(at:i64,enter:i64,exit:Option<i64>,reduce:bool)->StagePose{
 if at<enter{return StagePose{alpha:0.,slide:0.,moving:false};}
 if let Some(exit)=exit.filter(|&x|at>=x){
  if reduce||at>=exit+220{return StagePose{alpha:0.,slide:0.,moving:false};}
  let p=(at-exit)as f32/220.;
  let initial_alpha=motion::ease(((exit-enter)as f32-70.)/300.);
  let initial_slide=1.-motion::bezier((exit-enter)as f32/380.,0.2,0.,0.,1.);
  let gone=motion::ease(p);
  return StagePose{alpha:initial_alpha*(1.-gone),slide:initial_slide*(1.-gone)-gone,moving:true};
 }
 if reduce{return StagePose{alpha:1.,slide:0.,moving:false};}
 let elapsed=(at-enter)as f32;
 StagePose{alpha:motion::ease((elapsed-70.)/300.),
 slide:1.-motion::bezier(elapsed/380.,0.2,0.,0.,1.),moving:elapsed<380.}
}

// Keep all overlapping vocal blocks visible when they fit. For an extremely
// tall overlap, prefer the newest sung block over averaging it offscreen.
pub(super) fn center_group(average:f32,first_top:f32,last_bottom:f32,anchor_top:f32,anchor_bottom:f32,height:f32)->f32{
 let half=height.max(1.)*0.5;
 if last_bottom-first_top<=height{average.clamp(last_bottom-half,first_top+half)}
 else if anchor_bottom-anchor_top<=height{average.clamp(anchor_bottom-half,anchor_top+half)}
 else{(anchor_top+anchor_bottom)*0.5}
}
// Braccato's letter-wave timing: 900ms minimum duration, crest at 40%,
// raised by 0.06em then settled at 0.05em. The swipe has 10% lead and
// 160% duration. Only the media clock is used, so pausing or seeking does
// not advance a separate animation clock.
fn wave_window(dur:i64,ix:usize,count:usize)->(f32,f32){
 let d=dur.max(1) as f32;let count=count.max(1) as f32;
 let swipe=d*1.6;
 let begin=(swipe*((ix as f32/count)+0.1)/1.6).clamp(0.,swipe);
 let end=(swipe*(((ix+1)as f32/count)+0.2)/1.6).clamp(0.,swipe);
 let light=(end-begin).max(1.);
 let touched=begin-d*0.1;
 if light>360.{(touched,light/0.4)}else{(touched+light-360.,900.)}
}
pub(super) fn wave_offset(at:i64,start:i64,dur:i64,ix:usize,count:usize)->f32{
 if dur<=0||at<start{return 0.;}
 let (delay,length)=wave_window(dur,ix,count);
 let elapsed=(at-start)as f32;
 // The native highlight never paints before the provider cue starts. If the
 // reference's rise would start early, compress that rise into the visible
 // interval rather than jumping upward at cue onset.
 let begin=delay.max(0.);
 let crest=(delay+length*0.4).max(begin+1.);
 let end=(delay+length).max(crest+1.);
 let ease=|p|motion::bezier(p,0.42,0.,0.58,1.);
 if elapsed<=begin{0.}
 else if elapsed<crest{0.05*ease((elapsed-begin)/(crest-begin))}
 else{0.05-0.03*motion::bezier((elapsed-crest)/(end-crest),0.,0.,0.58,1.)}
}
// At all positive-duration segments the last grapheme finishes no later than
// the swipe end plus the minimum wave's settle tail, or 2.5x duration for a
// very long single glyph. The exact bound below avoids waking once settled.
pub(super) fn wave_end(dur:i64,count:usize)->f32{
 if dur<=0{return 0.;}
 let mut end=0_f32;
 for ix in 0..count.max(1){let (delay,length)=wave_window(dur,ix,count);end=end.max(delay+length);}
 end
}
#[cfg(test)]
mod tests{
 use super::*;
 #[test]fn offsets_are_visual_only(){
  assert_eq!(clock(1000,true,0),1150);assert_eq!(clock(1000,false,0),1115);
  assert_eq!(clock(1000,true,300),850);assert_eq!(clock(1000,true,-300),1450);
 }
 #[test]fn boundaries_and_gaps(){
  assert_eq!(sweep(999,1000,400,0,4,false),0.);
  assert_eq!(sweep(1000,1000,400,0,4,false),0.);
  assert!(sweep(1200,1000,400,0,4,false)>sweep(1200,1000,400,3,4,false));
  assert!(sweep(1400,1000,400,3,4,false)>0.75);
  assert_eq!(sweep(1440,1000,400,3,4,false),1.);
  assert_eq!(sweep(1600,1000,400,3,4,false),1.);
  assert_eq!(sweep(1600,1700,300,0,4,false),0.);
  assert_eq!(sweep(1200,1000,400,2,4,false),sweep(1200,1000,400,2,4,false));
  assert!(moving(1400,1000,400));assert!(!moving(1440,1000,400));assert!(!moving(1600,1700,300));
  assert_eq!(sweep(1000,1000,0,0,1,false),0.);assert_eq!(sweep(1330,1000,0,0,1,false),1.);
 }
 #[test]fn wave_follows_graphemes_and_song_clock(){
  let start=1000;let dur=800;let count=4;
  assert_eq!(wave_offset(999,start,dur,0,count),0.);assert_eq!(wave_offset(1000,start,dur,0,count),0.);
  let early=wave_offset(1100,start,dur,0,count);
  assert!(early>0.);assert_eq!(wave_offset(1100,start,dur,3,count),0.);
  let paused=wave_offset(1400,start,dur,2,count);
  assert!(paused>0.&&paused<0.061);
  for _ in 0..10{assert_eq!(wave_offset(1400,start,dur,2,count),paused);}
  assert_ne!(wave_offset(1500,start,dur,2,count),paused);
  assert_eq!(wave_offset(900,start,dur,2,count),0.);
  let end=start+wave_end(dur,count).ceil()as i64;
  for i in 0..count{assert!((wave_offset(end,start,dur,i,count)-0.02).abs()<0.00001);}
  assert_eq!(wave_offset(1450,1000,0,0,1),0.);
 }
 #[test]fn long_note_wave_uses_extended_duration(){
  let (_,length)=wave_window(4000,0,1);assert!(length>900.);
  let (delay,length)=wave_window(4000,0,1);
  let peak=1000+(delay+length*0.4).round()as i64;
  assert!((wave_offset(peak,1000,4000,0,1)-0.05).abs()<0.001);
 }
 #[test]fn spatial_edge_progresses_inside_one_glyph(){
  let (a,b)=sweep_edge(1200,1000,400);
  let (c,d)=sweep_edge(1216,1000,400);
  assert!(a>0.&&b<1.);assert!(c>a&&d>b);
  assert!((b-a-0.1).abs()<1e-5);
 }
 #[test]fn soft_edge_has_no_note_end_jump(){
  let mut previous=0.;
  for t in 1000..1441{
   let v=sweep(t,1000,400,7,8,false);
   assert!(v>=previous-0.00001);assert!(v-previous<0.03);previous=v;
  }
  assert_eq!(previous,1.);
  assert!(sweep(1400,1000,400,7,8,false)<1.);
  assert_eq!(sweep(1000,1000,400,0,2,true),1.);
 }
 #[test]fn stage_handoff_overlap_and_pause(){
  assert_eq!(stage_enter(2000,None),1500);
  assert_eq!(stage_enter(2000,Some((1900,false))),1780);
  assert_eq!(stage_enter(2000,Some((2300,false))),1500);
  assert_eq!(stage_enter(2000,Some((1900,true))),1500);
  assert_eq!(stage_pose(1499,1500,None,false).alpha,0.);
  let mid=stage_pose(1700,1500,None,false);
  assert!(mid.alpha>0.&&mid.alpha<1.&&mid.slide>0.&&mid.moving);
  assert_eq!(mid,stage_pose(1700,1500,None,false));
  assert_eq!(stage_pose(1900,1500,None,false).slide,0.);
  assert!(!stage_pose(1900,1500,None,false).moving);
  assert!(stage_pose(2110,1500,Some(2000),false).alpha>0.);
  assert_eq!(stage_pose(2220,1500,Some(2000),false).alpha,0.);
  assert_eq!(stage_pose(1500,1500,None,true).alpha,1.);
 }
 #[test]fn overlap_visible_band_and_glow(){
  assert_eq!(center_group(100.,0.,200.,160.,200.,300.),100.);
  assert_eq!(center_group(80.,0.,200.,160.,200.,100.),150.);
  assert_eq!(glow_alpha(999,1000,300),0.);
  assert_eq!(glow_alpha(1000,1000,300),1.);
  assert!(glow_alpha(1600,1000,300)>0.);
  assert_eq!(glow_alpha(2200,1000,300),0.);
  assert!(glow_alpha(2600,1000,2000)>0.);
  assert!((scale(1050,1000,1050)-scale(1049,1000,1050)).abs()<0.001);
 }
 #[test]fn independent_backing_and_exit(){
  assert_eq!(sweep(1600,1000,400,3,4,false),1.);
  assert_eq!(sweep(1600,1650,400,0,4,false),0.);
  assert!(sweep(1900,1650,400,0,4,false)>0.);
  assert_eq!(exit_alpha(1999,2000),1.);assert_eq!(exit_alpha(2500,2000),0.);
  assert!((scale(1000,1000,2000)-0.95).abs()<0.001);
  assert!((scale(1166,1000,2000)-1.).abs()<0.001);
 }
}
