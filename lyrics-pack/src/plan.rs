use super::{karaoke,layout::{Align,Voices}};
use crate::{Line,Part,Lyrics};
use unicode_segmentation::UnicodeSegmentation as _;
use std::ops::Range;
#[derive(Default,serde::Serialize)]
struct Run {text:String,segments:Vec<Segment>}
#[derive(serde::Serialize)]
struct Segment {range:Range<usize>,start:i64,dur:i64,graphemes:usize,wave_end:i64}
impl Run {
 // Match Braccato's whitespace tokenization: provider duration is distributed
 // only among non-space graphemes, no invented timing for the spaces.
 fn chunks(text:&str)->Vec<(Range<usize>,bool,usize)>{
  let mut result:Vec<(Range<usize>,bool,usize)>=Vec::new();
  for (i,g) in text.grapheme_indices(true){
   let space=g.chars().all(char::is_whitespace);
   if let Some((range,_,count))=result.last_mut().filter(|(_,s,_)|*s==space){range.end=i+g.len();*count+=1;}
   else{result.push((i..i+g.len(),space,1));}
  }result
 }
 fn add(&mut self,part:&Part){
  let base=self.text.len();self.text.push_str(&part.text);
  let chunks=Self::chunks(&part.text);let total=chunks.iter().filter(|(_,s,_)|!*s).map(|(_,_,n)|*n).sum::<usize>().max(1);
  let mut at=0;
  for (span,space,n) in chunks{
   if space{continue;}let begin=(i64::from(part.dur)as f64*at as f64/total as f64).round()as i64;
   at+=n;let end=(i64::from(part.dur)as f64*at as f64/total as f64).round()as i64;
   self.segments.push(Segment{range:base+span.start..base+span.end,start:i64::from(part.start)+begin,dur:end-begin,graphemes:n,wave_end:karaoke::wave_end(end-begin,n).ceil()as i64});
  }
 }
 fn line(text:&str,start:i64)->Self{
  let mut s=Self{text:text.to_owned(),..Default::default()};let mut i=0_i64;
  for (range,space,n) in Self::chunks(text){if !space{s.segments.push(Segment{range,start:start+i*50,dur:0,graphemes:n,wave_end:0});i+=1;}}
  s
 }
}
#[derive(serde::Serialize)]
struct Plan {align:u8,main:Run,backing:Vec<Run>,roman:Option<Run>,translations:Vec<(String,String)>,start:i64,end:i64,hold_end:i64}
impl Plan {
 fn new(line:&Line,next:Option<&Line>)->Self {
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
}

#[unsafe(no_mangle)]pub unsafe extern "C" fn hypermedia_lyrics_engine_plan(input:*const u8,len:usize,out:*mut u8,capacity:usize)->isize{
 if input.is_null()||out.is_null()||len>4*1024*1024||capacity>16*1024*1024{return -1;}
 let result=std::panic::catch_unwind(||{
  let data:Lyrics=serde_json::from_slice(unsafe{std::slice::from_raw_parts(input,len)}).ok()?;
  let voices=Voices::new(data.lines.iter().filter(|v|!v.instrumental).filter_map(|v|v.agent.as_deref()));
  let plans=data.lines.iter().enumerate().map(|(i,line)|{
    let mut plan=Plan::new(line,data.lines.get(i+1));plan.align=match voices.align(line.agent.as_deref()){Align::Left=>0,Align::Center=>1,Align::Right=>2};plan
  }).collect::<Vec<_>>();
  serde_json::to_vec(&plans).ok()
 });
 match result{Ok(Some(v))if v.len()<=capacity=>{unsafe{std::ptr::copy_nonoverlapping(v.as_ptr(),out,v.len())};v.len()as isize},_=>-1}
}
