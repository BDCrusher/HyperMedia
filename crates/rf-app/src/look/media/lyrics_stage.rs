use super::{MediaApp,lyrics_data::{self,Lyrics,Line,Part}};
use gpui_kit::*;
use gpui_kit::component::{button::Button,Sizable};
use std::{ops::Range,path::PathBuf,sync::atomic::{AtomicBool,Ordering},time::{Duration,Instant}};
use unicode_segmentation::UnicodeSegmentation as _;
#[cfg(test)] #[path="lyrics_motion.rs"] mod motion;
#[cfg(test)] #[path="lyrics_clock.rs"] mod clock;
#[cfg(test)] #[path="lyrics_layout.rs"] mod layout;
#[cfg(test)] #[path="lyrics_karaoke.rs"] mod karaoke;
#[cfg(test)] #[path="lyrics_interaction.rs"] mod interaction;
#[cfg(not(test))] #[path="lyrics_engine_bridge.rs"] mod bridge;
#[cfg(not(test))] use bridge::{motion,clock,layout,karaoke,interaction};
#[cfg(not(test))] #[path="lyrics_voice_alignment.rs"] mod voice;
use super::lyrics_engine::Runtime;
use std::sync::Arc;
#[derive(Clone,Copy,PartialEq)]
pub(super) struct Presentation{
 stage:bool,passive:bool,translations:bool,romanization:bool,font_scale:f32,spacing:f32,intensity:f32,lift:bool,glow:bool,click_seek:bool,manual_scroll:bool,reduce:bool,delay:i32
}
impl Presentation{
 pub fn from_settings(s:&super::player_settings::PlayerSettings)->Self{
 Self{stage:s.lyrics_stage_mode(),passive:s.lyrics_auto_scroll_plain(),translations:s.lyrics_translations(),
 romanization:s.lyrics_romanization(),font_scale:s.lyrics_font_scale(),spacing:s.lyrics_spacing(),intensity:s.lyrics_intensity(),
 lift:s.lyrics_word_lift(),glow:s.lyrics_glow(),click_seek:s.lyrics_click_seek(),manual_scroll:s.lyrics_manual_scroll(),
 reduce:s.lyrics_reduce_motion(),delay:s.lyrics_delay_ms()}
 }
 fn dim(self,value:f32)->f32{(value/self.intensity.clamp(0.5,1.5)).clamp(0.05,0.9)}
}

static LYRIC_EPOCH:std::sync::OnceLock<Instant>=std::sync::OnceLock::new();
// Audio's ordinary transport repaint is coarse (100ms). Begin requesting
// display frames before the next timed boundary, even during a silent gap.
// This avoids waking continuously over long instrumental sections.
fn cue_soon(at:i64,until:i64,cue:i64)->bool{at<=cue&&cue<=until}
#[cfg(test)]
mod cue_clock_tests {
 use super::cue_soon;
 #[test]
 fn cue_lookahead_repaints_first_word_after_idle() {
  // Simulate worst ordinary audio notification of 150ms and 60Hz
  // rendering once the cue is close. Alignment must not wait for the
  // first 100ms transport bucket after a word starts.
  for speed in [0.5,1.0,1.5,2.0] {
   for cue in [1000i64,1037,1234,2222,3719] {
    let mut wall=0.;
    let mut first=None;
    let mut frames=0;
    while wall<=(cue as f64/speed)+500. {
     let at=(wall*speed).round()as i64;
     let until=at+((180.0*speed).ceil()as i64);
     if at>=cue{first=Some(at);break;}
     let near=cue_soon(at,until,cue);
     if near{frames+=1;}
     wall+=if near{1000.0/60.0}else{150.0};
    }
    assert!(frames>0, "no advance repaint at {cue} {speed}");
    let late=first.unwrap()-cue;
    assert!(late as f64 <= (1000.0*speed/60.0)+1.0, "late={late} speed={speed}");
   }
  }
 }
 #[test]
 fn silence_and_exact_boundaries_are_not_animated_unnecessarily() {
  assert!(!cue_soon(0,180,1000));
  assert!(cue_soon(820,1000,1000));
  assert!(cue_soon(1000,1180,1000));
  assert!(!cue_soon(1001,1181,1000));
 }
}


pub(super) use layout::Layout;
#[cfg(test)] use layout::Align;
#[cfg(not(test))] use voice::Align;

// Keep original native shaping (including wrap, kerning, bidi and ligatures).
// Only the paint position of timed glyphs changes, and only when the opt-in
// effect is visible; normal StyledText uses its unchanged fast path.
struct LiftedText{inner:StyledText,offsets:Vec<(Range<usize>,Pixels)>,sweeps:Vec<(Range<usize>,f32,f32,Hsla)>}
impl IntoElement for LiftedText{type Element=Self;fn into_element(self)->Self{self}}
impl Element for LiftedText{
 type RequestLayoutState=();type PrepaintState=();
 fn id(&self)->Option<ElementId>{None}
 fn source_location(&self)->Option<&'static core::panic::Location<'static>>{None}
 fn request_layout(&mut self,id:Option<&GlobalElementId>,inspector:Option<&InspectorElementId>,window:&mut Window,cx:&mut App)->(LayoutId,()){
  self.inner.request_layout(id,inspector,window,cx)
 }
 fn prepaint(&mut self,id:Option<&GlobalElementId>,inspector:Option<&InspectorElementId>,bounds:Bounds<Pixels>,state:&mut (),window:&mut Window,cx:&mut App){
  self.inner.prepaint(id,inspector,bounds,state,window,cx);
 }
 fn paint(&mut self,_id:Option<&GlobalElementId>,_inspector:Option<&InspectorElementId>,_bounds:Bounds<Pixels>,_:&mut (),_:&mut (),window:&mut Window,cx:&mut App){
  let _=self.inner.layout().paint_background(window,cx);
  let _=self.inner.layout().paint_foreground_with_glyph_sweeps(&self.offsets,&self.sweeps,window,cx);
 }
}

#[derive(Default,serde::Deserialize)]
struct Run {text:String,segments:Vec<Segment>}
#[derive(serde::Deserialize)]
struct Segment {range:Range<usize>,start:i64,dur:i64,graphemes:usize,wave_end:i64}
impl Run {
 // Match Braccato's whitespace tokenization: provider duration is distributed
 // only among non-space graphemes, no invented timing for the spaces.
 #[cfg(test)] fn chunks(text:&str)->Vec<(Range<usize>,bool,usize)>{
  let mut result:Vec<(Range<usize>,bool,usize)>=Vec::new();
  for (i,g) in text.grapheme_indices(true){
   let space=g.chars().all(char::is_whitespace);
   if let Some((range,_,count))=result.last_mut().filter(|(_,s,_)|*s==space){range.end=i+g.len();*count+=1;}
   else{result.push((i..i+g.len(),space,1));}
  }result
 }
 #[cfg(test)] fn add(&mut self,part:&Part){
  let base=self.text.len();self.text.push_str(&part.text);
  let chunks=Self::chunks(&part.text);let total=chunks.iter().filter(|(_,s,_)|!*s).map(|(_,_,n)|*n).sum::<usize>().max(1);
  let mut at=0;
  for (span,space,n) in chunks{
   if space{continue;}let begin=(i64::from(part.dur)as f64*at as f64/total as f64).round()as i64;
   at+=n;let end=(i64::from(part.dur)as f64*at as f64/total as f64).round()as i64;
   self.segments.push(Segment{range:base+span.start..base+span.end,start:i64::from(part.start)+begin,dur:end-begin,graphemes:n,wave_end:karaoke::wave_end(end-begin,n).ceil()as i64});
  }
 }
 #[cfg(test)] fn line(text:&str,start:i64)->Self{
  let mut s=Self{text:text.to_owned(),..Default::default()};let mut i=0_i64;
  for (range,space,n) in Self::chunks(text){if !space{s.segments.push(Segment{range,start:start+i*50,dur:0,graphemes:n,wave_end:0});i+=1;}}
  s
 }
 fn upcoming(&self,at:i64,until:i64)->bool{self.segments.iter().any(|s|cue_soon(at,until,s.start))}
 fn moving(&self,at:i64,lift:bool)->bool{self.segments.iter().any(|s|karaoke::moving(at,s.start,s.dur)
  || lift&&s.dur>0&&at>=s.start&&at-s.start<s.wave_end)}
 fn lift_offsets(&self,at:i64,font:f32,fade:f32)->Vec<(Range<usize>,Pixels)>{
  let mut offsets=Vec::new();
  if fade<=0.{return offsets;}
  for seg in &self.segments{
   if seg.dur<=0||at<seg.start{continue;}
   let text=&self.text[seg.range.clone()];
   let count=seg.graphemes;
   let height=font*fade;
   if at-seg.start>=seg.wave_end{
    offsets.push((seg.range.clone(),px(-height*0.02)));continue;
   }
   for (i,(off,g)) in text.grapheme_indices(true).enumerate(){
    let dy=karaoke::wave_offset(at,seg.start,seg.dur,i,count)*height;
    if dy>0.{offsets.push((seg.range.start+off..seg.range.start+off+g.len(),px(-dy)));}
   }
  }
  offsets
 }
 fn glow_active(&self,at:i64)->bool{self.segments.iter().any(|s|karaoke::glow_moving(at,s.start,s.dur))}
 fn styled(&self,at:i64,foreground:Hsla,dim:f32,fade:f32,reduce:bool,lift_font:Option<(f32,f32)>,glow:bool)->AnyElement{
  let mut highlights=Vec::new(); let mut sweeps=Vec::new();
  // Whole past/future runs never need grapheme work; the active sweep alone
  // gets partial alpha. Adjacent alike opacity ranges use one highlight.
  for s in &self.segments{
   let text=&self.text[s.range.clone()];
   let cue_fade=if glow{fade*karaoke::glow_alpha(at,s.start,s.dur)}else{fade};
   let alpha=|v:f32|dim+(1.-dim)*v*cue_fade;
   if at<s.start||cue_fade<=0.{continue;}
   if reduce||karaoke::sweep_complete(at,s.start,s.dur){
    highlights.push((s.range.clone(),HighlightStyle{color:Some(foreground.opacity(alpha(1.))),..Default::default()}));continue;
   }
   if s.dur<=0 || glow{
    let level=karaoke::sweep(at,s.start,s.dur,0,1,reduce);
    highlights.push((s.range.clone(),HighlightStyle{color:Some(foreground.opacity(alpha(level))),..Default::default()}));
    continue;
   }
   let count=s.graphemes.max(1) as f32;
   let (lo,hi)=karaoke::sweep_edge(at,s.start,s.dur);
   for(i,(off,g))in text.grapheme_indices(true).enumerate(){
    let range=s.range.start+off..s.range.start+off+g.len();
    let left=lo*count-i as f32;let right=hi*count-i as f32;
    if left>=1.{highlights.push((range,HighlightStyle{color:Some(foreground.opacity(alpha(1.))),..Default::default()}));}
    else if right>0.{sweeps.push((range,left,right,foreground.opacity(alpha(1.))));}
   }
  }
  let inner=StyledText::new(SharedString::from(self.text.clone())).with_highlights(highlights);
  let offsets=lift_font.filter(|_|!reduce).map(|(font,fade)|self.lift_offsets(at,font,fade)).unwrap_or_default();
  if !offsets.is_empty()||!sweeps.is_empty(){return LiftedText{inner,offsets,sweeps}.into_any_element();}
  inner.into_any_element()
 }
}
#[derive(serde::Deserialize)]
struct Plan {#[serde(default)]align:u8,main:Run,backing:Vec<Run>,roman:Option<Run>,translations:Vec<(String,String)>,start:i64,end:i64,hold_end:i64}
impl Plan {
 #[cfg(test)] fn new(line:&Line,next:Option<&Line>)->Self {
  let start=i64::from(line.start);
  let mut main=Run::default();let mut backing=std::collections::BTreeMap::<Option<usize>,Run>::new();
  let mut end=start+i64::from(line.dur).max(1);
  for part in &line.parts{
   end=end.max(i64::from(part.start)+i64::from(part.dur));
   if part.bg{backing.entry(part.background_group).or_default().add(part);}else{main.add(part);}
  }
  if main.text.trim().is_empty(){main=Run::line(&line.text,start);}
  let backing=backing.into_values().filter(|r|!r.text.trim().is_empty()).collect();
  let hold_end=next.map_or(end+50,|n|i64::from(n.start).max(end+50));
  let mut roman=Run::default();
  for part in &line.timed_roman{roman.add(part);}
  if roman.text.trim().is_empty(){roman.text=line.romanization.clone().unwrap_or_default();}
  let roman=(!roman.text.trim().is_empty()).then_some(roman);
  let translations=line.translations.iter().filter(|(_,v)|!v.trim().is_empty()).cloned().collect();
  Self{align:1,main,backing,roman,translations,start,end,hold_end}
 }
 fn translation(&self,language:Option<&str>)->Option<&(String,String)>{let language=language?;let base=|s:&str|s.split(['-','_']).next().unwrap_or_default().to_ascii_lowercase();self.translations.iter().find(|(lang,_)|lang==language).or_else(||self.translations.iter().find(|(lang,_)|base(lang)==base(language)))}
}
#[derive(Clone,Copy)]
struct Block{top:f32,height:f32,font:f32}
impl Block{fn center(self)->f32{self.top+self.height*0.5}}
struct Geometry{width:f32,height:f32,settings:Presentation,timed:bool,language:Option<String>,blocks:Vec<Block>,prefix_end:Vec<i64>,stage_enters:Vec<i64>}
impl Geometry{
 fn new(lines:&[Line],plans:&[Plan],width:f32,height:f32,settings:Presentation,timed:bool,language:Option<&str>)->Self{
  let font=(width*0.052).clamp(16.,32.)*settings.font_scale.clamp(0.75,1.5)*if timed{1.}else{0.75};
  let available=(width.min(860.)-32.).max(40.);
  let mut top=0.;
  let mut blocks=Vec::with_capacity(lines.len());
  let units=|text:&str|text.graphemes(true).map(|g|if g.is_ascii(){if g.trim().is_empty(){0.35}else{0.60}}else{1.}).sum::<f32>();
  for (line,plan) in lines.iter().zip(plans){
   // Reserve backing boxes even when silent; no line-height pop as a cue starts.
   // Keep unusually long lines readable by adding wrapped rows, rather than clipping their text.
   let main_units=units(&plan.main.text).max(1.);
   let fit=(available*2./main_units).clamp(12.,font);
   let rows=|text:&str,em:f32|(units(text)*em/available).ceil().max(1.);
   let mut content=if line.instrumental{fit*1.3}else{rows(&plan.main.text,fit)*fit*1.42};
   for run in &plan.backing{content+=fit*0.1+rows(&run.text,fit*0.75)*fit*1.12;}
   if settings.romanization{if let Some(roman)=&plan.roman{content+=fit*0.12+rows(&roman.text,fit*0.65)*fit*1.0;}}
   if settings.translations{if let Some((lang,text))=plan.translation(language){content+=fit*0.12+rows(&format!("{lang}  {text}"),fit*0.60)*fit*0.95;}}
   let h=content+font*0.60*settings.spacing.clamp(0.75,1.5);
   blocks.push(Block{top,height:h,font:fit});top+=h;
  }
  let mut max_end=i64::MIN;let mut prefix_end=Vec::with_capacity(plans.len());let mut stage_enters=Vec::with_capacity(plans.len());
  for (i,p) in plans.iter().enumerate(){
   max_end=max_end.max(p.end);prefix_end.push(max_end);
   stage_enters.push(karaoke::stage_enter(p.start,i.checked_sub(1).map(|j|(plans[j].end,lines[j].instrumental))));
  }
  Self{width,height,settings,timed,language:language.map(str::to_owned),blocks,prefix_end,stage_enters}
 }
 fn overlap_center(&self,plans:&[Plan],focus:usize,at:i64,threshold:i64)->f32{
  let lead=self.blocks[focus];
  let earliest=self.prefix_end[..focus].partition_point(|&end|end<=at+threshold);
  let mut first=lead;let mut sum=lead.center();let mut count=1.;
  for i in earliest..focus{
   if plans[i].end>at+threshold&&plans[i].start<=at{
    if count==1.{first=self.blocks[i];}sum+=self.blocks[i].center();count+=1.;
   }
  }
  karaoke::center_group(sum/count,first.top,lead.top+lead.height,lead.top,lead.top+lead.height,self.height)
 }
 fn stage_focus(&self,data:&Lyrics,at:i64)->Option<usize>{
  // No whole-list scan: no stage line enters more than 500ms early.
  let latest=data.active(at+500)?;
  (0..=latest).rev().find(|&i|self.stage_enters[i]<=at)
 }
}

#[derive(Default)]
pub(super) struct LyricsStage{
 runtime:Option<Arc<Runtime>>,path:Option<PathBuf>,selected_path:Option<PathBuf>,loaded:Option<Lyrics>,plans:Vec<Plan>,geometry:Option<Geometry>,pending:Option<Task<()>>,pub shown:bool,scroll:motion::Scroll,visual_clock:clock::Clock,tick:Option<Task<()>>,scroll_lead:i64,follow:interaction::Follow,languages:Vec<String>,language_index:usize,language_task:Option<Task<()>>,language_cancel:Option<std::sync::Arc<AtomicBool>>,language_attempt:Option<(bool,bool)>,language_notice:Option<&'static str>
}
impl LyricsStage{
 pub fn clear(&mut self){self.cancel_language();if self.path.is_some()||self.pending.is_some()||self.runtime.is_some(){let shown=self.shown;let selected_path=self.selected_path.take();*self=Self{shown,selected_path,..Default::default()};}}
 pub fn available(&self)->bool{self.loaded.is_some()}
 pub fn visible(&self)->bool{self.shown&&self.available()}
 pub fn layout(&mut self,width:f32,height:f32,tunnel:bool,cover:f32)->Option<Layout>{
  if self.runtime.is_none()&&self.loaded.is_some(){self.runtime=Runtime::open();}
  self.runtime.as_ref().map(|r|r.scope(||Layout::new(width,height,tunnel,cover)))
 }
 pub fn reset_motion(&mut self){self.scroll.reset();self.visual_clock.reset();self.tick=None;self.scroll_lead=0;self.follow.resume();}
 pub fn unload_motion(&mut self){self.reset_motion();self.follow=interaction::Follow::default();self.runtime=None;}
 pub fn resume_follow(&mut self){self.follow.resume_after_wheel();self.scroll.reset();self.scroll_lead=0;}
 fn wheel(&mut self,pixels:f32,fresh:bool)->bool{if self.follow.wheel_event(pixels,fresh){if self.follow.suspended(){self.scroll.reset();}true}else{false}}
 pub fn wake(app:&mut MediaApp,cx:&mut Context<MediaApp>){
 if app.lyrics_stage.tick.is_some(){return;}
 app.lyrics_stage.tick=Some(cx.spawn(async move|this,cx|{
 cx.background_executor().timer(Duration::from_millis(16)).await;
 let _=this.update(cx,|app,cx|{app.lyrics_stage.tick=None;if app.expanded&&app.lyrics_stage.visible(){cx.notify();}});
 }));
 }

 fn cancel_language(&mut self){
  if let Some(cancel)=self.language_cancel.take(){cancel.store(true,Ordering::Release);}
  if self.language_task.take().is_some(){self.language_attempt=None;}
  self.language_notice=None;
 }
 fn maybe_language(app:&mut MediaApp,cx:&mut Context<MediaApp>){
  // Only run while the lyrics are actually on screen and the user opted in.
  let settings=&app.player_settings;
  let flags=(settings.lyrics_translations(),settings.lyrics_romanization());
  if !app.expanded||!app.lyrics_stage.visible()||!settings.lyrics_generate_missing_language()||(!flags.0&&!flags.1)||!super::lyrics_local_language::available(){
   if app.lyrics_stage.language_task.is_some(){app.lyrics_stage.cancel_language();}
   return;
  }
  let stage=&mut app.lyrics_stage;
  if stage.language_task.is_some()||stage.language_attempt==Some(flags){return;}
  stage.language_attempt=Some(flags);
  let Some(req)=stage.loaded.as_ref().and_then(|data|super::lyrics_local_language::request(data,flags.0,flags.1)) else{return;};
  let Some(path)=stage.path.clone() else{return;};
  let cancel=std::sync::Arc::new(AtomicBool::new(false));stage.language_cancel=Some(cancel.clone());
  stage.language_notice=Some("Generating local language tracks...");
  let worker_req=req.clone();let worker_cancel=cancel.clone();
  let background=cx.background_spawn(async move{super::lyrics_local_language::generate(&worker_req,&worker_cancel)});
  stage.language_task=Some(cx.spawn(async move|this,cx|{
   let output=background.await;
   let _=this.update(cx,|app,cx|{
    if cancel.load(Ordering::Acquire)||app.lyrics_stage.path.as_ref()!=Some(&path){return;}
    let stage=&mut app.lyrics_stage;
    if !stage.language_cancel.as_ref().is_some_and(|c|std::sync::Arc::ptr_eq(c,&cancel)){return;}
    stage.language_task=None;stage.language_cancel=None;
    match output{
     Ok(out)=>{
      let notice=match out.translation_status.as_str(){
       "missing_model"=>Some("Local translation supports Japanese to English only."),
       "failed"=>Some("Local translation unavailable."),_=>None};
      stage.language_notice=notice;
      if let Some(data)=stage.loaded.as_mut(){
       if super::lyrics_local_language::apply(data,&req,out){
        let selected=stage.languages.get(stage.language_index).cloned();
        if let Some(plans)=stage.runtime.clone().or_else(Runtime::open).and_then(|r|r.plan::<Vec<Plan>>(data)).filter(|p|p.len()==data.lines.len()){stage.plans=plans;}else{stage.language_notice=Some("Local render plan unavailable; existing display retained.");}
        stage.languages.clear();
        for plan in &stage.plans{for (lang,_) in &plan.translations{if !stage.languages.contains(lang){stage.languages.push(lang.clone());}}}
        stage.language_index=selected.and_then(|s|stage.languages.iter().position(|v|v==&s)).unwrap_or(0);
        stage.geometry=None;
       }
      }
     }
     Err(_)=>stage.language_notice=Some("Local language generation unavailable. Existing lyrics are unchanged."),
    }
    cx.notify();
   });
  }));
 }
 pub fn sync(app:&mut MediaApp,cx:&mut Context<MediaApp>){
 if !app.lyrics_pack_available(){app.lyrics_stage.clear();return;}
 let path=app.current.clone();if app.lyrics_stage.path==path{Self::maybe_language(app,cx);return;}
 app.lyrics_stage.clear();
 if app.lyrics_stage.selected_path!=path{
  app.lyrics_stage.shown=app.player_settings.lyrics_show_default();
  app.lyrics_stage.selected_path=path.clone();
 }
 app.lyrics_stage.path=path.clone();let Some(path)=path else{return;};
 if super::super::stream::is_network(&path){return;}
 let source=path.clone();let job=cx.background_spawn(async move{
  let lyrics=lyrics_data::read(&source);
  let runtime=lyrics.as_ref().and_then(|_|Runtime::open());
  let plans=runtime.as_ref().zip(lyrics.as_ref()).and_then(|(r,v)|r.plan::<Vec<Plan>>(v)).filter(|p|lyrics.as_ref().is_some_and(|l|l.lines.len()==p.len()));
  let (lyrics,plans,runtime)=match plans{Some(p)=>(lyrics,p,runtime),None=>(None,Vec::new(),None)};
  (lyrics,plans,runtime)
 });
 app.lyrics_stage.pending=Some(cx.spawn(async move|this,cx|{let (lyrics,plans,runtime)=job.await;
 let _=this.update(cx,|app,cx|{if app.lyrics_stage.path.as_ref()==Some(&path){
  app.lyrics_stage.languages.clear();
  for plan in &plans{for (lang,_) in &plan.translations{if !app.lyrics_stage.languages.contains(lang){app.lyrics_stage.languages.push(lang.clone());}}}
  app.lyrics_stage.language_index=0;
  app.lyrics_stage.loaded=lyrics;app.lyrics_stage.plans=plans;app.lyrics_stage.runtime=runtime;app.lyrics_stage.pending=None;cx.notify();
 }});}));
 }
 pub fn pane(&mut self,position:f64,audio_clock:Option<f64>,duration:f64,width:f32,height:f32,playing:bool,animate:bool,cue_frames:bool,speed:f64,settings:Presentation,foreground:Hsla,cx:&mut Context<MediaApp>)->Option<(AnyElement,bool)>{
 let runtime=self.runtime.as_ref()?.clone();
 runtime.scope(||self.pane_inner(position,audio_clock,duration,width,height,playing,animate,cue_frames,speed,settings,foreground,cx))
 }
 fn pane_inner(&mut self,position:f64,audio_clock:Option<f64>,duration:f64,width:f32,height:f32,playing:bool,animate:bool,cue_frames:bool,speed:f64,settings:Presentation,foreground:Hsla,cx:&mut Context<MediaApp>)->Option<(AnyElement,bool)>{
 let data=self.loaded.as_ref().filter(|_|self.shown)?;
 let timed=data.timed();
 let now=LYRIC_EPOCH.get_or_init(Instant::now).elapsed().as_secs_f64();
 let visual=audio_clock.filter(|_|timed).unwrap_or_else(||self.visual_clock.position(position,now,speed,timed&&playing&&cue_frames)).min(duration.max(position));
 let media=(visual.max(0.)*1000.).round()as i64;
 let language=self.languages.get(self.language_index).map(String::as_str);
 let at=karaoke::clock(media,data.rich(),settings.delay);
 if timed&&!settings.manual_scroll{self.follow.resume();}
 if self.geometry.as_ref().is_none_or(|g|(g.width-width).abs()>0.5||(g.height-height).abs()>0.5||g.settings!=settings||g.timed!=timed||g.language.as_deref()!=language){
  self.geometry=Some(Geometry::new(&data.lines,&self.plans,width,height,settings,timed,language));self.scroll.reset();self.follow.resume();
 }
 let g=self.geometry.as_ref()?;let first=g.blocks.first()?.center();let last=g.blocks.last()?.center();
 let stage_focus=if timed&&settings.stage{g.stage_focus(data,at)}else{None};
 let (focus,target,lo,hi)=if timed{
  if settings.stage||!self.scroll.initialized()&&!playing{self.scroll_lead=0;}
  else if playing{self.scroll_lead=karaoke::SCROLL_LEAD;}
  let st=at+self.scroll_lead;
  let focus=if settings.stage{stage_focus.unwrap_or(0)}else{data.active(st).unwrap_or(0)};
  let center=g.overlap_center(&self.plans,focus,st,if settings.stage{0}else{500});
  (focus,center,first,last)
 }else{
  let total=g.blocks.last()?.top+g.blocks.last()?.height;
  let lo=(height*0.5).min(total*0.5);let hi=(total-height*0.5).max(lo);
  (0,interaction::plain_center(position,duration,lo,hi,settings.passive),lo,hi)
 };
 let center=self.follow.select(target,lo,hi);
 let manual=self.follow.suspended();
 let stage_only=timed&&settings.stage&&!manual;
 // Manual input suspends scroll animation, not actual cue highlighting.
 self.scroll.update(focus,media,center,timed&&!settings.reduce&&!manual,playing,stage_only);
 let mut viewport=div().id("lyrics-viewport").size_full().relative().overflow_hidden().occlude();
 if !timed||settings.manual_scroll{
  viewport=viewport.on_scroll(cx.listener(|this:&mut MediaApp,event:&ScrollEvent,window,cx|{
   let delta=f32::from(event.delta.pixel_delta(px(52.)).y);
   if this.lyrics_stage.wheel(delta,event.touch_phase==TouchPhase::Started){window.prevent_default();cx.stop_propagation();cx.notify();}
  }));
 }
 let mut moving=false;
 // Include 100ms bucket plus poll/render jitter in lookahead; scale
 // in media time, not wall time, at non-unit playback speed.
 let until=at.saturating_add((180.*speed.clamp(0.1,8.)).ceil()as i64);
 let extent=self.scroll.extent();
 let low=(center-height*0.5-extent-32.).max(0.);
 let start=g.blocks.partition_point(|b|b.top+b.height<low).saturating_sub(1);
 let end=g.blocks.partition_point(|b|b.top<center+height*0.5+extent+32.).saturating_add(1).min(g.blocks.len());
 for i in start..end{
  let line=&data.lines[i];let plan=&self.plans[i];let block=g.blocks[i];
  let active=at>=plan.start&&at<plan.end;
  if cue_frames&&timed {
   let next=|run:&Run|run.upcoming(at,until);
   moving|=cue_soon(at,until,plan.start)||cue_soon(at,until,plan.end)||cue_soon(at,until,plan.hold_end)
    || plan.main.upcoming(at,until)||plan.backing.iter().any(next)
    || settings.romanization&&plan.roman.as_ref().is_some_and(next)
    || (stage_only&&cue_soon(at,until,g.stage_enters[i]));
  }
  let pose=if stage_only{
   let Some(current)=stage_focus else{continue;};
   if i>current{continue;}
   let entry=g.stage_enters[i];
   let exit=if i==current{None}else{
    let handoff=g.stage_enters[i+1];
    Some(if !line.instrumental&&self.plans[i+1].start<plan.end-150{handoff.max(plan.end)}else{handoff})
   };
   karaoke::stage_pose(at,entry,exit,settings.reduce)
  }else{karaoke::StagePose{alpha:1.,slide:0.,moving:false}};
  if pose.alpha<=0.{moving|=animate&&timed&&pose.moving;continue;}
  let y=height*0.5+block.top-center+self.scroll.offset(i,media)+pose.slide*(block.font*0.32+8.);
  if y+block.height<=0.||y>=height{continue;}
  let fade=if timed{karaoke::exit_alpha(at,plan.hold_end)}else{0.};
  let scale=if settings.reduce||!timed{1.}else{karaoke::scale(at,plan.start,plan.hold_end)};
  let lift=settings.lift&&!settings.reduce;
  let glow=settings.glow&&!settings.reduce&&fade>0.;
  let run_moving=|run:&Run|run.moving(at,lift)||glow&&run.glow_active(at);
  let sweeping=timed&&fade>0.&&(run_moving(&plan.main)||plan.backing.iter().any(&run_moving)||
   settings.romanization&&plan.roman.as_ref().is_some_and(&run_moving));
  moving|=animate&&timed&&(self.scroll.moving(i,media)||pose.moving
   || line.instrumental&&active&&plan.end-plan.start<=5000
   || (at>=plan.start&&at<plan.start+166)
   || (at>=plan.hold_end&&at<plan.hold_end+500)
   || sweeping);
  let alignment=match plan.align{0=>Align::Left,2=>Align::Right,_=>Align::Center};
  let mut row=div().absolute().w_full().top(px(y)).h(px(block.height))
   .flex().items_center().justify_center().overflow_hidden().opacity(pose.alpha);
  if timed&&settings.click_seek&&!line.instrumental{
   let cue=plan.start;
   let row=row.id(("lyric-line",i)).cursor_pointer().role(Role::Button).aria_label("Seek to lyric")
    .on_click(cx.listener(move |this:&mut MediaApp,_,window,cx|{
     // Use the original cue timestamp, not visual compensation or scroll lead.
     if let Some(fraction)=interaction::fraction_at(cue,this.status(cx).duration){
      this.lyrics_stage.resume_follow();this.seek(fraction,cx);cx.notify();
     }
     window.prevent_default();cx.stop_propagation();
    }));
   viewport=viewport.child(row.child(render_line(line,plan,at,block.font*scale,alignment,foreground,fade,settings,timed,language)));
  }else{
   viewport=viewport.child(row.child(render_line(line,plan,at,block.font*scale,alignment,foreground,fade,settings,timed,language)));
  }
 }
 if let Some(notice)=self.language_notice{viewport=viewport.child(div().absolute().top(px(6.)).left(px(6.)).max_w(px(width*0.65)).text_xs().text_color(foreground.opacity(0.72)).child(notice));}
 if settings.translations&&self.languages.len()>1{
  let label=language.filter(|x|!x.is_empty()).unwrap_or("Embedded");
  viewport=viewport.child(div().absolute().top(px(6.)).right(px(6.)).occlude()
   .on_mouse_down(MouseButton::Left,|_,_,cx|cx.stop_propagation())
   .child(Button::new("lyrics-translation-language").small().label(format!("Translation: {label}"))
    .accessibility_label("Next embedded translation language")
    .on_click(cx.listener(|this:&mut MediaApp,_,window,cx|{
     let stage=&mut this.lyrics_stage;
     if !stage.languages.is_empty(){stage.language_index=(stage.language_index+1)%stage.languages.len();stage.geometry=None;stage.reset_motion();}
     window.prevent_default();cx.stop_propagation();cx.notify();
    }))));
 }
 if manual&&(timed||settings.passive){
  viewport=viewport.child(div().absolute().bottom(px(8.)).left_0().w_full().flex().justify_center()
   .child(div().occlude().on_mouse_down(MouseButton::Left,|_,_,cx|cx.stop_propagation())
    .child(Button::new("resume-lyrics-follow").small().label("Resume auto-scroll")
    .accessibility_label("Resume auto-scroll")
    .on_click(cx.listener(|this:&mut MediaApp,_,window,cx|{this.lyrics_stage.resume_follow();window.prevent_default();cx.stop_propagation();cx.notify();})))));
 }
 // Opt-in trace of actual visible lyric render samples. No filesystem IO
 // or format allocation in a normal playback session.
 trace_motion(now,position,visual,playing,moving,at,data.active(at).and_then(|i|self.plans.get(i)));
 Some((viewport.into_any_element(),moving))
 }

}
fn trace_motion(now:f64,raw:f64,visual:f64,playing:bool,moving:bool,at:i64,plan:Option<&Plan>){
 use std::{fs::OpenOptions,io::Write,sync::{Mutex,OnceLock}};
 static TRACE:OnceLock<Option<Mutex<std::fs::File>>>=OnceLock::new();
 let Some(log)=TRACE.get_or_init(||std::env::var_os("HYPERMEDIA_LYRICS_MOTION_TRACE").and_then(|p|OpenOptions::new().create(true).append(true).open(p).ok()).map(Mutex::new))else{return;};
 let seg=plan.and_then(|p|p.main.segments.iter().find(|s|karaoke::moving(at,s.start,s.dur)));
 let (lo,hi,lift)=seg.map(|s|{let (lo,hi)=karaoke::sweep_edge(at,s.start,s.dur);(lo,hi,karaoke::wave_offset(at,s.start,s.dur,0,s.graphemes))}).unwrap_or((-1.,-1.,0.));
 if let Ok(mut f)=log.lock(){let _=writeln!(f,"{now:.6},{raw:.6},{visual:.6},{playing},{moving},{at},{lo:.6},{hi:.6},{lift:.6}");}
}

fn aligned(row:Div,align:Align)->Div{match align{Align::Left=>row.text_left(),Align::Right=>row.text_right(),Align::Center=>row.text_center()}}
// Native four-layer halo approximates the reference glow. It is only drawn
// for a run with an active cue envelope and never changes layout or introduces
// a filter surface. Lead, background vocals and romanization have their own clocks.
fn render_run(run:&Run,at:i64,font:f32,alignment:Align,foreground:Hsla,dim:f32,fade:f32,settings:Presentation)->AnyElement{
 let lift=(settings.lift&&!settings.reduce).then_some((font,fade));
 let base=run.styled(at,foreground,dim,fade,settings.reduce,lift,false);
 if !(settings.glow&&!settings.reduce&&fade>0.&&run.glow_active(at)){return base;}
 let mut layer=aligned(div().w_full().relative(),alignment);
 {
  for(x,y)in [(-1.5,0.),(1.5,0.),(0.,-1.5),(0.,1.5)]{
   layer=layer.child(aligned(div().absolute().left(px(x)).top(px(y)).w_full().text_color(foreground.opacity(0.)),alignment)
    .child(run.styled(at,foreground,0.,fade*0.11,settings.reduce,lift,true)));
  }
 }
 layer.child(base).into_any_element()
}
fn render_line(line:&Line,plan:&Plan,at:i64,font:f32,alignment:Align,foreground:Hsla,fade:f32,settings:Presentation,timed:bool,language:Option<&str>)->AnyElement{
 let dim=settings.dim(0.30);
 let mut row=aligned(div().w_full().max_w(px(860.)).px(px(16.)).text_size(px(font))
   .font_weight(FontWeight::SEMIBOLD).text_color(foreground.opacity(if timed{dim}else{0.85})),alignment);
 if line.instrumental{
  let progress=((at-plan.start)as f32/(plan.end-plan.start).max(1)as f32).clamp(0.,1.);
  let active=at>=plan.start&&at<plan.end;
  let alpha=if settings.reduce{1.}else{motion::ease((at-plan.start)as f32/150.)};
  let note_size=font*1.05;
  let fill=if settings.reduce{if at>=plan.start{1.}else{0.}}else if active||at>=plan.end{progress}else{0.};
  let note=|color:Hsla|div().absolute().bottom_0().left_0().w(px(note_size)).h(px(note_size))
   .flex().items_center().justify_center().text_size(px(note_size)).text_color(color).child("♪");
  let note_box=div().relative().w(px(note_size)).h(px(note_size))
   .child(note(foreground.opacity(dim)))
   .child(div().absolute().bottom_0().left_0().w_full().h(px(note_size*fill)).overflow_hidden()
     .child(note(foreground.opacity(alpha*fade))));
  let strip=div().flex().w_full();
  let strip=match alignment{Align::Left=>strip.justify_start(),Align::Right=>strip.justify_end(),Align::Center=>strip.justify_center()};
  return row.child(strip.child(note_box)).into_any_element();
 }
 if !timed{row=row.child(aligned(div().w_full(),alignment).child(line.text.clone()));}
 else{
  row=row.child(aligned(div().w_full(),alignment).child(render_run(&plan.main,at,font,alignment,foreground,dim,fade,settings)));
  let bg_dim=settings.dim(0.30*0.78);
  for run in &plan.backing{
   row=row.child(aligned(div().w_full().mt(px(font*0.1)).text_size(px(font*0.75)).font_weight(FontWeight::MEDIUM)
    .text_color(foreground.opacity(bg_dim)),alignment)
    .child(render_run(run,at,font*0.75,alignment,foreground,bg_dim,fade,settings)));
  }
 }
 if settings.romanization{if let Some(roman)=&plan.roman{
  let base=aligned(div().w_full().mt(px(font*0.12)).text_size(px(font*0.65)).text_color(foreground.opacity(0.60)),alignment);
  row=row.child(if timed&&!roman.segments.is_empty(){base.child(render_run(roman,at,font*0.65,alignment,foreground,0.60,fade,settings))}else{base.child(roman.text.clone())});
 }}
 if settings.translations{if let Some((lang,text))=plan.translation(language){
  row=row.child(aligned(div().w_full().mt(px(font*0.12)).text_size(px(font*0.60)).text_color(foreground.opacity(0.65)),alignment)
   .child(if lang.is_empty(){text.clone()}else{format!("{lang} · {text}")}));
 }}
 row.into_any_element()
}
#[cfg(test)]
mod tests{
 use super::*;
 fn test_settings()->Presentation{Presentation{stage:false,passive:false,translations:false,romanization:false,font_scale:1.,spacing:1.,intensity:1.,lift:false,glow:false,click_seek:true,manual_scroll:true,reduce:false,delay:0}}
 #[test]fn embedded_language_only_and_geometry_toggle(){
  let line=Line{start:100,dur:1000,text:"Test".into(),translations:vec![("en".into(),"Translation".into())],romanization:Some("Roman".into()),timed_roman:vec![Part{start:100,dur:1000,text:"Roman".into(),..Default::default()}],..Default::default()};
  let plan=Plan::new(&line,None);assert_eq!(plan.translation(Some("en")).unwrap().0,"en");assert!(plan.translation(Some("fr")).is_none());assert!(plan.roman.as_ref().unwrap().moving(200,false));
  let off=Geometry::new(std::slice::from_ref(&line),std::slice::from_ref(&plan),540.,440.,test_settings(),true,None);
  let mut cfg=test_settings();cfg.romanization=true;cfg.translations=true;
  let on=Geometry::new(&[line],&[plan],540.,440.,cfg,true,Some("en"));
  assert!(on.blocks[0].height>off.blocks[0].height);
  let none=Plan::new(&Line::default(),None);assert!(none.translations.is_empty()&&none.roman.is_none());
 }
 #[test]fn glyph_lift_does_not_move_whole_line_or_future_words(){
  let mut r=Run::default();
  r.add(&Part{start:1000,dur:400,text:"hé ".into(),..Default::default()});
  r.add(&Part{start:1600,dur:500,text:"next".into(),..Default::default()});
  let at=1200;let offsets=r.lift_offsets(at,30.,1.);
  assert!(!offsets.is_empty());assert!(offsets.iter().all(|(range,dy)|range.end<=3&&f32::from(*dy)<0.));
  assert_eq!(offsets,r.lift_offsets(at,30.,1.));
  assert!(r.lift_offsets(900,30.,1.).is_empty());
  assert!(r.lift_offsets(at,30.,0.).is_empty());
  assert!(r.moving(1450,true));assert!(!r.moving(1450,false));
  assert!(!r.moving(3500,true));
 }
 #[test]fn provider_parts_pro_rate_words_and_keep_syllable_gaps(){
  let mut r=Run::default();
  r.add(&Part{start:500,dur:600,text:"ab cd".into(),bg:false,background_group:None});
  assert_eq!(r.text,"ab cd");assert_eq!(r.segments.len(),2);
  assert_eq!((r.segments[0].start,r.segments[0].dur),(500,300));
  assert_eq!((r.segments[1].start,r.segments[1].dur),(800,300));
  let line=Run::line("one two",1000);assert_eq!(line.segments[0].start,1000);assert_eq!(line.segments[1].start,1050);
 }
 #[test]fn backing_rows_are_reserved_and_hold_independent_time(){
  let line=Line{start:0,dur:500,text:"lead".into(),parts:vec![
   Part{start:0,dur:500,text:"lead".into(),bg:false,background_group:None},
   Part{start:300,dur:500,text:"back one".into(),bg:true,background_group:Some(1)},
   Part{start:900,dur:500,text:"back two".into(),bg:true,background_group:Some(2)},
  ],instrumental:false,agent:Some("v1".into()),..Default::default()};
  let next=Line{start:600,dur:500,text:"next".into(),parts:vec![],instrumental:false,agent:Some("v2".into()),..Default::default()};
  let plan=Plan::new(&line,Some(&next));assert_eq!(plan.backing.len(),2);assert_eq!(plan.end,1400);
  assert_eq!(plan.hold_end,1450);assert!(plan.backing[0].moving(350,false));assert!(!plan.backing[1].moving(350,false));
  assert!(plan.backing[1].moving(1000,false));assert!(!plan.main.moving(1000,false));
  let next_plan=Plan::new(&next,None);let layout=Geometry::new(&[line,next],&[plan,next_plan],540.,440.,test_settings(),true,None);
  assert!(layout.blocks[0].height>layout.blocks[1].height*2.);
  assert_eq!(layout.blocks[1].top,layout.blocks[0].height);
 }
#[test]fn overlap_older_than_four_lines_and_stage_focus(){
 let lines=(0..8).map(|i|Line{start:1000+i*200,dur:if i==0{6000}else{400},text:format!("line {i}"),..Default::default()}).collect::<Vec<_>>();
 let plans=lines.iter().enumerate().map(|(i,l)|Plan::new(l,lines.get(i+1))).collect::<Vec<_>>();
 let geo=Geometry::new(&lines,&plans,600.,640.,test_settings(),true,None);
 let focus=7;
 let center=geo.overlap_center(&plans,focus,2400,500);
 assert!(center<geo.blocks[focus].center()); // first long vocal survives more than four intervening lines
 assert!(center-320.<=geo.blocks[0].top);
 assert!(center+320.>=geo.blocks[7].top+geo.blocks[7].height);
 let data:Lyrics=serde_json::from_value(serde_json::json!({
  "sync":"Word","lines":lines.iter().map(|l|serde_json::json!({"start":l.start,"dur":l.dur,"text":l.text,"parts":[],"instrumental":false})).collect::<Vec<_>>()
 })).unwrap();
 assert_eq!(geo.stage_focus(&data,499),None);
 assert_eq!(geo.stage_focus(&data,500),Some(0));
 for t in [1000,1400,1800,2200,2600]{assert!(geo.stage_focus(&data,t).is_some());}
 println!("overlap first block {} current {} => center {}",geo.blocks[0].center(),geo.blocks[7].center(),center);
}
#[test]fn backing_glow_is_independent_of_lead(){
 let l=Line{start:0,dur:500,text:"Lead".into(),parts:vec![
 Part{start:0,dur:400,text:"Lead".into(),..Default::default()},
 Part{start:1400,dur:500,text:"Backing".into(),bg:true,background_group:Some(1)},
 ],..Default::default()};
 let p=Plan::new(&l,None);
 assert!(p.main.glow_active(100));assert!(!p.backing[0].glow_active(100));
 assert!(!p.main.glow_active(1500));assert!(p.backing[0].glow_active(1500));
 assert!(p.backing[0].moving(1930,false));assert!(!p.backing[0].moving(1970,false));
 assert!(p.backing[0].glow_active(2500));assert!(!p.backing[0].glow_active(2600));
}

}
