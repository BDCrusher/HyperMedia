#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(super) enum Align{Left,Center,Right}
#[derive(Default)]
pub(super) struct Voices(Vec<String>);
impl Voices{
 pub fn new<'a>(ids:impl Iterator<Item=&'a str>)->Self{
  let mut ids:Vec<String>=ids.filter(|id|!id.is_empty()&&*id!="v1000").map(str::to_owned).collect();
  // A provider's numeric voice labels carry stable ordering, regardless of
  // which singer enters first. Keep arbitrary explicit IDs deterministic.
  ids.sort_by(|a,b|{
   let numeric=|s:&str|s.strip_prefix('v').and_then(|v|v.parse::<u32>().ok());
   numeric(a).cmp(&numeric(b)).then_with(||a.cmp(b))
  });ids.dedup();Self(ids)
 }
 pub fn align(&self,id:Option<&str>)->Align{
  if self.0.len()<2{return Align::Center;}
  let Some(id)=id else{return Align::Center;};
  self.0.iter().position(|v|v==id).map_or(Align::Center,|i|if i%2==0{Align::Left}else{Align::Right})
 }
}
#[derive(Clone,Copy,Debug)]
pub(crate) struct Layout{pub x:f32,pub y:f32,pub w:f32,pub h:f32,pub cover:f32}
impl Layout{
 pub fn new(width:f32,height:f32,tunnel:bool,default_cover:f32)->Self{
  let inset=if width<600.{16.}else{32.};
  // Keep an exactly centered bounded lyric stage, reserving symmetrical
  // room when the existing bottom-left cover could otherwise collide.
  if !tunnel&&width>=740.{
   let cover=default_cover.min(((width-380.)*0.5-inset-20.).max(64.));
   let w=(width-2.*(inset+cover+20.)).min(900.).max(1.);
   Self{x:(width-w)*0.5,y:20.,w,h:(height-40.).max(1.),cover}
  }else{
   let cover=default_cover.min((height*0.23).clamp(42.,92.));
   let reserve=(cover+16.).min(height*0.33);
   let w=(width-2.*inset).min(900.).max(1.);
   Self{x:(width-w)*0.5,y:reserve,w,h:(height-2.*reserve).max(1.),cover}
  }
 }
}
#[cfg(test)]
mod tests{
 use super::*;
 #[test]fn voices(){
  let solo=Voices::new(["v1","v1","v1000"].into_iter());
  assert_eq!(solo.align(Some("v1")),Align::Center);
  let duet=Voices::new(["v2","v1","v1000","v3"].into_iter());
  assert_eq!(duet.align(Some("v1")),Align::Left);assert_eq!(duet.align(Some("v2")),Align::Right);
  assert_eq!(duet.align(Some("v3")),Align::Left);assert_eq!(duet.align(Some("v1000")),Align::Center);
  assert_eq!(duet.align(None),Align::Center);assert_eq!(duet.align(Some("absent")),Align::Center);
 }
 #[test]fn centered_no_cover_overlap(){
  for (w,h) in [(320.,220.),(650.,480.),(740.,450.),(1000.,700.),(1920.,1080.)]{
   for tunnel in [false,true]{
    let a=Layout::new(w,h,tunnel,300.);
    assert!((a.x+a.w*0.5-w*0.5).abs()<0.01);
    assert!((a.y+a.h*0.5-h*0.5).abs()<0.01);
    let inset=if w<600.{16.}else{32.};
    assert!(a.x>=inset+a.cover||a.y+a.h<=h-a.cover-16.);
    assert!(a.w>0.&&a.h>0.);
   }
  }
 }
}
