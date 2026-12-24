use super::super::lyrics_engine::{call,Args,CellState};
fn a(op:u32,i:[i64;6],f:[f64;6],flags:u32)->Args{Args{op,i,f,flags,..Default::default()}}
fn ints(op:u32,i:[i64;6],flags:u32)->Args{a(op,i,[0.;6],flags)}
fn floats(op:u32,f:[f64;6],flags:u32)->Args{a(op,[0;6],f,flags)}
pub(super) mod karaoke{
 use super::*;
 pub const SCROLL_LEAD:i64=500;
 pub fn clock(at:i64,rich:bool,delay:i32)->i64{call(ints(1,[at,delay as i64,0,0,0,0],rich as u32)).i[0]}
 pub fn exit_alpha(at:i64,end:i64)->f32{call(ints(2,[at,end,0,0,0,0],0)).f[0]as f32}
 pub fn scale(at:i64,start:i64,end:i64)->f32{call(ints(3,[at,start,end,0,0,0],0)).f[0]as f32}
 pub fn sweep_complete(at:i64,start:i64,dur:i64)->bool{call(ints(4,[at,start,dur,0,0,0],0)).i[0]!=0}
 pub fn sweep_edge(at:i64,start:i64,dur:i64)->(f32,f32){let o=call(ints(5,[at,start,dur,0,0,0],0));(o.f[0]as f32,o.f[1]as f32)}
 pub fn sweep(at:i64,start:i64,dur:i64,ix:usize,count:usize,reduce:bool)->f32{call(ints(6,[at,start,dur,ix as i64,count as i64,0],reduce as u32)).f[0]as f32}
 pub fn moving(at:i64,start:i64,dur:i64)->bool{call(ints(7,[at,start,dur,0,0,0],0)).i[0]!=0}
 pub fn glow_moving(at:i64,start:i64,dur:i64)->bool{call(ints(8,[at,start,dur,0,0,0],0)).i[0]!=0}
 pub fn glow_alpha(at:i64,start:i64,dur:i64)->f32{call(ints(9,[at,start,dur,0,0,0],0)).f[0]as f32}
 pub fn stage_enter(start:i64,prev:Option<(i64,bool)>)->i64{let (e,b)=prev.unwrap_or_default();call(ints(10,[start,e,0,0,0,0],prev.is_some()as u32|((b as u32)<<1))).i[0]}
 #[derive(Clone,Copy)]pub struct StagePose{pub alpha:f32,pub slide:f32,pub moving:bool}
 pub fn stage_pose(at:i64,enter:i64,exit:Option<i64>,reduce:bool)->StagePose{let o=call(ints(11,[at,enter,exit.unwrap_or_default(),0,0,0],exit.is_some()as u32|((reduce as u32)<<1)));StagePose{alpha:o.f[0]as f32,slide:o.f[1]as f32,moving:o.i[0]!=0}}
 pub fn center_group(a:f32,b:f32,c:f32,d:f32,e:f32,f:f32)->f32{call(floats(12,[a as f64,b as f64,c as f64,d as f64,e as f64,f as f64],0)).f[0]as f32}
 pub fn wave_offset(at:i64,start:i64,dur:i64,ix:usize,count:usize)->f32{call(ints(13,[at,start,dur,ix as i64,count as i64,0],0)).f[0]as f32}
 pub fn wave_end(dur:i64,count:usize)->f32{call(ints(14,[dur,count as i64,0,0,0,0],0)).f[0]as f32}
}
pub(super) mod motion{
 use super::*;
 pub fn ease(x:f32)->f32{call(floats(15,[x as f64,0.,0.,0.,0.,0.],0)).f[0]as f32}
 #[derive(Default)]pub struct Scroll(CellState);
 impl Scroll{
  pub fn reset(&mut self){self.0.reset()}
  pub fn initialized(&self)->bool{self.0.read(ints(41,[0;6],0)).i[0]!=0}
  pub fn update(&mut self,active:usize,media:i64,target:f32,enabled:bool,playing:bool,stage:bool){self.0.apply(21,a(42,[active as i64,media,0,0,0,0],[target as f64,0.,0.,0.,0.,0.],enabled as u32|((playing as u32)<<1)|((stage as u32)<<2)));}
  pub fn offset(&self,index:usize,media:i64)->f32{self.0.read(ints(43,[index as i64,media,0,0,0,0],0)).f[0]as f32}
  pub fn moving(&self,index:usize,media:i64)->bool{self.0.read(ints(44,[index as i64,media,0,0,0,0],0)).i[0]!=0}
  pub fn extent(&self)->f32{self.0.read(ints(45,[0;6],0)).f[0]as f32}
 }
}
pub(super) mod clock{
 use super::*;
 #[derive(Default)]pub struct Clock(CellState);
 impl Clock{
  pub fn reset(&mut self){self.0.reset()}
  pub fn position(&mut self,raw:f64,now:f64,speed:f64,animate:bool)->f64{self.0.apply(20,floats(31,[raw,now,speed,0.,0.,0.],animate as u32)).f[0]}
 }
}
pub(super) mod interaction{
 use super::*;
 #[derive(Default)]pub struct Follow(CellState);
 impl Follow{
  pub fn select(&mut self,target:f32,min:f32,max:f32)->f32{self.0.apply(22,floats(50,[target as f64,min as f64,max as f64,0.,0.,0.],0)).f[0]as f32}
  pub fn wheel_event(&mut self,pixels:f32,fresh:bool)->bool{self.0.read(floats(51,[pixels as f64,0.,0.,0.,0.,0.],fresh as u32)).i[0]!=0}
  pub fn suspended(&self)->bool{self.0.read(ints(52,[0;6],0)).i[0]!=0}
  pub fn resume(&mut self){self.0.read(ints(53,[0;6],0));}
  pub fn resume_after_wheel(&mut self){self.0.read(ints(54,[0;6],0));}
 }
 pub fn plain_center(position:f64,duration:f64,first:f32,last:f32,auto:bool)->f32{call(floats(17,[position,duration,first as f64,last as f64,0.,0.],auto as u32)).f[0]as f32}
 // The playhead seek fraction is basic playback integration, not a renderer.
 pub fn fraction_at(ms:i64,duration:f64)->Option<f64>{if !duration.is_finite()||duration<=0.{None}else{Some((ms.max(0)as f64/1000./duration).clamp(0.,1.))}}
}
pub(super) mod layout{
 use super::*;
 #[derive(Clone,Copy,Debug,Default)]pub(crate) struct Layout{pub x:f32,pub y:f32,pub w:f32,pub h:f32,pub cover:f32}
 impl Layout{pub fn new(width:f32,height:f32,tunnel:bool,cover:f32)->Self{let o=call(floats(16,[width as f64,height as f64,cover as f64,0.,0.,0.],tunnel as u32));Self{x:o.f[0]as f32,y:o.f[1]as f32,w:o.f[2]as f32,h:o.f[3]as f32,cover:o.f[4]as f32}}}
}
