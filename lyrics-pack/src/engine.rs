#[path="engine_abi.rs"] mod abi;
#[path="motion.rs"] mod motion;
#[path="clock.rs"] mod clock;
#[path="karaoke.rs"] mod karaoke;
#[path="layout.rs"] mod layout;
#[path="interaction.rs"] mod interaction;
#[path="plan.rs"] mod plan;
use abi::{Args,Out};
enum State{Clock(clock::Clock),Scroll(motion::Scroll),Follow(interaction::Follow)}
#[unsafe(no_mangle)] pub extern "C" fn hypermedia_lyrics_engine_abi()->u32{1}
#[unsafe(no_mangle)] pub unsafe extern "C" fn hypermedia_lyrics_engine_call(args:*const Args,out:*mut Out)->i32{
 if args.is_null()||out.is_null(){return 0}
 let r=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||{
  let a=unsafe{*args};let i=a.i;let f=a.f;let q=|bit:u32|a.flags&(1u32<<bit)!=0;let mut o=Out::default();
  match a.op{
   1=>o.i[0]=karaoke::clock(i[0],q(0),i[1]as i32),
   2=>o.f[0]=karaoke::exit_alpha(i[0],i[1])as f64,
   3=>o.f[0]=karaoke::scale(i[0],i[1],i[2])as f64,
   4=>o.i[0]=karaoke::sweep_complete(i[0],i[1],i[2])as i64,
   5=>{let (lo,hi)=karaoke::sweep_edge(i[0],i[1],i[2]);o.f[0]=lo as f64;o.f[1]=hi as f64;},
   6=>o.f[0]=karaoke::sweep(i[0],i[1],i[2],i[3]as usize,i[4]as usize,q(0))as f64,
   7=>o.i[0]=karaoke::moving(i[0],i[1],i[2])as i64,
   8=>o.i[0]=karaoke::glow_moving(i[0],i[1],i[2])as i64,
   9=>o.f[0]=karaoke::glow_alpha(i[0],i[1],i[2])as f64,
   10=>o.i[0]=karaoke::stage_enter(i[0],q(0).then_some((i[1],q(1)))),
   11=>{let p=karaoke::stage_pose(i[0],i[1],q(0).then_some(i[2]),q(1));o.f[0]=p.alpha as f64;o.f[1]=p.slide as f64;o.i[0]=p.moving as i64;},
   12=>o.f[0]=karaoke::center_group(f[0]as f32,f[1]as f32,f[2]as f32,f[3]as f32,f[4]as f32,f[5]as f32)as f64,
   13=>o.f[0]=karaoke::wave_offset(i[0],i[1],i[2],i[3]as usize,i[4]as usize)as f64,
   14=>o.f[0]=karaoke::wave_end(i[0],i[1]as usize)as f64,
   15=>o.f[0]=motion::ease(f[0]as f32)as f64,
   16=>{let l=layout::Layout::new(f[0]as f32,f[1]as f32,q(0),f[2]as f32);o.f=[l.x as f64,l.y as f64,l.w as f64,l.h as f64,l.cover as f64,0.];},
   17=>o.f[0]=interaction::plain_center(f[0],f[1],f[2]as f32,f[3]as f32,q(0))as f64,
   18=>if let Some(v)=interaction::fraction_at(i[0],f[0]){o.i[0]=1;o.f[0]=v;},
   20=>o.handle=Box::into_raw(Box::new(State::Clock(clock::Clock::default())))as usize,
   21=>o.handle=Box::into_raw(Box::new(State::Scroll(motion::Scroll::default())))as usize,
   22=>o.handle=Box::into_raw(Box::new(State::Follow(interaction::Follow::default())))as usize,
   23=>{if a.handle!=0{drop(unsafe{Box::from_raw(a.handle as *mut State)});}},
   30..=31=>{let Some(State::Clock(s))=(unsafe{(a.handle as *mut State).as_mut()})else{return None;};
    if a.op==30{s.reset();}else{o.f[0]=s.position(f[0],f[1],f[2],q(0));}},
   40..=45=>{let Some(State::Scroll(s))=(unsafe{(a.handle as *mut State).as_mut()})else{return None;};
    match a.op{40=>s.reset(),41=>o.i[0]=s.initialized()as i64,42=>s.update(i[0]as usize,i[1],f[0]as f32,q(0),q(1),q(2)),43=>o.f[0]=s.offset(i[0]as usize,i[1])as f64,44=>o.i[0]=s.moving(i[0]as usize,i[1])as i64,45=>o.f[0]=s.extent()as f64,_=>unreachable!()}},
   50..=54=>{let Some(State::Follow(s))=(unsafe{(a.handle as *mut State).as_mut()})else{return None;};
    match a.op{50=>o.f[0]=s.select(f[0]as f32,f[1]as f32,f[2]as f32)as f64,51=>o.i[0]=s.wheel_event(f[0]as f32,q(0))as i64,52=>o.i[0]=s.suspended()as i64,53=>s.resume(),54=>s.resume_after_wheel(),_=>unreachable!()}},
   _=>return None
  } Some(o)
 }));
 match r{Ok(Some(o))=>{unsafe{*out=o};1},_=>0}
}
