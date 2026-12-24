use serde::{Deserialize,Deserializer,Serialize};
use std::{fs::File,io::{Read,Seek,SeekFrom},path::Path};
const LIMIT:usize=1024*1024;
const DAY:i64=86_400_000;
#[derive(Debug,Default,Deserialize,Serialize)]
pub struct Part { pub start:i32,pub dur:i32,pub text:String,#[serde(default)]pub bg:bool,#[serde(default)]pub background_group:Option<usize> }
#[derive(Debug,Default,Deserialize,Serialize)]
pub struct Line { pub start:i32,pub dur:i32,pub text:String,#[serde(default)]pub parts:Vec<Part>,#[serde(default)]pub instrumental:bool,#[serde(default)]pub agent:Option<String>,
 #[serde(default,deserialize_with="embedded_translations",skip_serializing_if="Vec::is_empty")]pub translations:Vec<(String,String)>,
 #[serde(default,deserialize_with="embedded_string",skip_serializing_if="Option::is_none")]pub romanization:Option<String>,
 #[serde(default,deserialize_with="embedded_roman",skip_serializing_if="Vec::is_empty")]pub timed_roman:Vec<Part>,
}
#[derive(Debug,Deserialize,Serialize)]
pub struct Lyrics{pub lines:Vec<Line>,pub sync:String,#[serde(default,deserialize_with="embedded_string",skip_serializing_if="Option::is_none")]pub language:Option<String>}

// Optional language data is deliberately independent of the primary lyric. A malformed
// auxiliary entry must not discard otherwise valid karaoke timings. Raw input is already
// bounded to LIMIT; output is bounded again at the ABI boundary.
fn embedded_string<'de,D:Deserializer<'de>>(d:D)->Result<Option<String>,D::Error>{
 Ok(match serde_json::Value::deserialize(d)?{serde_json::Value::String(v) if !v.trim().is_empty()=>Some(v),_=>None})
}
fn embedded_translations<'de,D:Deserializer<'de>>(d:D)->Result<Vec<(String,String)>,D::Error>{
 let value=serde_json::Value::deserialize(d)?;
 Ok(match value{serde_json::Value::Array(items)=>items.into_iter().filter_map(|v|serde_json::from_value::<(String,String)>(v).ok()).filter(|(lang,txt)|!lang.trim().is_empty()&&!txt.trim().is_empty()).collect(),_=>Vec::new()})
}
fn embedded_roman<'de,D:Deserializer<'de>>(d:D)->Result<Vec<Part>,D::Error>{
 let value=serde_json::Value::deserialize(d)?;
 Ok(match value{serde_json::Value::Array(items)=>items.into_iter().filter_map(|v|serde_json::from_value::<Part>(v).ok()).collect(),_=>Vec::new()})
}
#[derive(Deserialize)]
struct Rich{schema_version:u32,offset_ms:i32,lyrics:Lyrics}
fn rich(text:&str)->Option<Lyrics>{
 if text.len()>LIMIT{return None;} let r:Rich=serde_json::from_str(text).ok()?;
 if r.schema_version!=1||r.lyrics.sync!="Word"||i64::from(r.offset_ms).abs()>DAY||r.lyrics.lines.len()>10_000{return None;}
 let mut l=r.lyrics;
 let shift=|s:&mut i32,d:&mut i32|->Option<()>{
 if i64::from(*s).abs()>DAY||!(0..=DAY).contains(&i64::from(*d)){return None;}
 let e=(i64::from(*s)+i64::from(*d)+i64::from(r.offset_ms)).max(0);
 *s=(i64::from(*s)+i64::from(r.offset_ms)).max(0) as i32;*d=(e-i64::from(*s)).max(0) as i32;Some(())};
 for line in &mut l.lines{
  shift(&mut line.start,&mut line.dur)?;
  for p in &mut line.parts{shift(&mut p.start,&mut p.dur)?;}
  // The embedded offset is identical for original and romanized timing. An invalid
  // auxiliary span is ignored, rather than falling back and losing the main lyrics.
  line.timed_roman.retain_mut(|p|shift(&mut p.start,&mut p.dur).is_some());
 }
 l.lines.sort_by_key(|v|v.start);l.lines.iter().any(|v|!v.text.trim().is_empty()).then_some(l)
}
fn stamp(s:&str)->Option<i32>{let(m,s)=s.split_once(':')?;let m=m.parse::<u32>().ok()?;let s=s.parse::<f64>().ok()?;let ms=(f64::from(m)*60.+s)*1000.;(s>=0.&&s<60.&&ms<=DAY as f64).then_some(ms.round() as i32)}
fn portable(text:&str)->Option<Lyrics>{
 if text.len()>LIMIT{return None;}let(mut lines,mut plain,mut offset)=(Vec::new(),Vec::new(),0_i32);
 for raw in text.trim_start_matches('\u{feff}').lines().take(10000){
 let mut rest=raw.trim();let mut times=Vec::new();
 while let Some((tag,tail))=rest.strip_prefix('[').and_then(|s|s.split_once(']')){
 if let Some(t)=stamp(tag){times.push(t);rest=tail;}
 else if let Some(v)=tag.strip_prefix("offset:"){offset=v.trim().parse().unwrap_or(0);rest=tail;break;}
 else if tag.split_once(':').is_some_and(|(k,_)|k.chars().all(|c|c.is_alphabetic())){rest="";break;}else{break;}}
 if times.is_empty(){if !rest.is_empty(){plain.push(Line{text:rest.to_owned(),..Default::default()});}}
 else{for t in times{if lines.len()>=10_000{break;}lines.push(Line{start:t,text:rest.to_owned(),instrumental:rest.is_empty(),..Default::default()});}}
 }
 if lines.is_empty(){return (!plain.is_empty()).then_some(Lyrics{lines:plain,sync:"None".into(),language:None});}
 lines.sort_by_key(|l|l.start);
 for i in 0..lines.len(){let a=(i64::from(lines[i].start)+i64::from(offset)).clamp(0,DAY);
 let e=lines.get(i+1).map_or(a+10_000,|v|i64::from(v.start)+i64::from(offset)).clamp(a,DAY);lines[i].start=a as i32;lines[i].dur=(e-a)as i32;}
 lines.iter().any(|v|!v.text.is_empty()).then_some(Lyrics{lines,sync:"Line".into(),language:None})
}
#[derive(Default)]struct Tags{rich:Option<String>,plain:Option<String>}
impl Tags{fn set(&mut self,k:&str,v:&[u8]){if v.len()>LIMIT{return;}let Ok(v)=std::str::from_utf8(v)else{return;};
 if k.eq_ignore_ascii_case("YTM_RUST_RICH_LYRICS"){self.rich=Some(v.to_owned());}
 else if k.eq_ignore_ascii_case("LYRICS")||k.eq_ignore_ascii_case("UNSYNCEDLYRICS"){self.plain=Some(v.to_owned());}}}
fn next_u32(b:&mut &[u8])->Option<usize>{let(a,c)=b.split_at_checked(4)?;*b=c;Some(u32::from_le_bytes(a.try_into().ok()?)as usize)}
fn comments(mut b:&[u8])->Option<Tags>{let n=next_u32(&mut b)?;b=b.get(n..)?;let count=next_u32(&mut b)?;let mut tags=Tags::default();
 for _ in 0..count.min(100_000){let n=next_u32(&mut b)?;let(v,r)=b.split_at_checked(n)?;b=r;if let Some(i)=v.iter().position(|&b|b==b'='){if let Ok(k)=std::str::from_utf8(&v[..i]){tags.set(k,&v[i+1..]);}}}Some(tags)}
fn ogg(f:&mut File)->Option<Tags>{let(mut packet,mut serial,mut count)=(Vec::new(),None,0);
 for _ in 0..256{let mut h=[0;27];f.read_exact(&mut h).ok()?;if &h[..4]!=b"OggS"||h[4]!=0{return None;}
 let id=u32::from_le_bytes(h[14..18].try_into().ok()?);let mut seg=[0;255];let seg=&mut seg[..h[26]as usize];f.read_exact(seg).ok()?;
 if serial.is_none(){serial=Some(id);}if serial!=Some(id){f.seek(SeekFrom::Current(seg.iter().map(|v|i64::from(*v)).sum())).ok()?;continue;}
 for &n in seg.iter(){let len=packet.len().checked_add(n as usize)?;if len>8*LIMIT{return None;}
 let start=packet.len();packet.resize(len,0);f.read_exact(&mut packet[start..]).ok()?;
 if n<255{count+=1;if let Some(b)=packet.strip_prefix(b"OpusTags").or_else(||packet.strip_prefix(b"\x03vorbis")){return comments(b);}if count>=2{return None;}packet.clear();}}}None}
#[derive(Clone,Copy)]struct Atom{kind:[u8;4],start:u64,end:u64}
fn atom(f:&mut File,at:u64,end:u64)->Option<Atom>{if end.checked_sub(at)?<8{return None;}f.seek(SeekFrom::Start(at)).ok()?;let mut h=[0;8];f.read_exact(&mut h).ok()?;let n=u32::from_be_bytes(h[..4].try_into().ok()?)as u64;
 let(size,header)=if n==1{let mut b=[0;8];f.read_exact(&mut b).ok()?;(u64::from_be_bytes(b),16)}else if n==0{(end-at,8)}else{(n,8)};
 if size<header||size>end-at{return None;}Some(Atom{kind:h[4..].try_into().ok()?,start:at+header,end:at+size})}
fn payload(f:&mut File,a:Atom,skip:u64)->Option<Vec<u8>>{let at=a.start.checked_add(skip)?;let n=a.end.checked_sub(at)?;if n>LIMIT as u64{return None;}f.seek(SeekFrom::Start(at)).ok()?;let mut b=vec![0;n as usize];f.read_exact(&mut b).ok()?;Some(b)}
fn ilst(f:&mut File,mut at:u64,end:u64,t:&mut Tags){
 for _ in 0..100_000{let Some(a)=atom(f,at,end)else{break};at=a.end;if &a.kind!=b"\xa9lyr"&&&a.kind!=b"----"{continue;}
 let(mut pos,mut mean,mut name,mut data)=(a.start,None,None,None);
 for _ in 0..64{let Some(c)=atom(f,pos,a.end)else{break};pos=c.end;match &c.kind{b"mean"=>mean=payload(f,c,4),b"name"=>name=payload(f,c,4),b"data"=>data=payload(f,c,8),_=>{}}}
 if let Some(b)=data{if &a.kind==b"\xa9lyr"{t.set("LYRICS",&b);}else if mean.as_deref()==Some(b"org.ytm-rust")&&name.as_deref()==Some(b"RICH_LYRICS"){t.set("YTM_RUST_RICH_LYRICS",&b);}}}}
fn mp4(f:&mut File,mut at:u64,end:u64,depth:u8,t:&mut Tags){if depth>5{return;}for _ in 0..100_000{let Some(a)=atom(f,at,end)else{break};at=a.end;
 match &a.kind{b"moov"|b"udta"=>mp4(f,a.start,a.end,depth+1,t),b"meta"=>mp4(f,a.start.saturating_add(4),a.end,depth+1,t),b"ilst"=>ilst(f,a.start,a.end,t),_=>{}}}}
fn granularity(l:&Lyrics)->i32{
 if l.sync=="None"{return 1;} if l.sync=="Line"{return 2;}
 let mut proven_word=false;let mut proven_syllable=false;
 for line in &l.lines {
 let parts:Vec<&Part>=line.parts.iter().filter(|p|!p.bg&&!p.text.is_empty()).collect();
 if parts.len()<2{continue;}
 let joined=parts.iter().map(|p|p.text.as_str()).collect::<String>();
 if joined.trim()!=line.text.trim(){continue;}
 for p in parts.windows(2){
 let a=p[0].text.chars().last();let b=p[1].text.chars().next();
 if a.is_some_and(char::is_whitespace)||b.is_some_and(char::is_whitespace){proven_word=true;}
 else if a.is_some_and(|c|c.is_ascii_alphabetic())&&b.is_some_and(|c|c.is_ascii_alphabetic()){proven_syllable=true;}
 }
 }
 if proven_syllable{4}else if proven_word{3}else{5}
}
pub fn read(path:&Path)->Option<Lyrics>{
 let ext=path.extension()?.to_str()?.to_ascii_lowercase();if !matches!(ext.as_str(),"opus"|"ogg"|"oga"|"m4a"|"mp4"|"m4b"){return None;}
 let mut f=File::open(path).ok()?;let t=if matches!(ext.as_str(),"opus"|"ogg"|"oga"){ogg(&mut f)?}else{let len=f.metadata().ok()?.len();let mut t=Tags::default();mp4(&mut f,0,len,0,&mut t);t};
 t.rich.as_deref().and_then(rich).or_else(||t.plain.as_deref().and_then(portable))
}
#[cfg(windows)]
mod abi{
 use super::*; use std::{ffi::OsString,os::windows::ffi::OsStringExt};
 unsafe fn path(p:*const u16,n:usize)->Option<OsString>{if p.is_null()||n==0||n>32768{return None;}Some(OsString::from_wide(unsafe{std::slice::from_raw_parts(p,n)}))}
 #[unsafe(no_mangle)]pub extern "C" fn hypermedia_lyrics_abi()->u32{1}
 #[unsafe(no_mangle)]pub unsafe extern "C" fn hypermedia_lyrics_probe(p:*const u16,n:usize)->i32{
 std::panic::catch_unwind(||{let Some(p)= (unsafe{path(p,n)})else{return -1};read(Path::new(&p)).map_or(0,|l|granularity(&l))}).unwrap_or(-1)}
 #[unsafe(no_mangle)]pub unsafe extern "C" fn hypermedia_lyrics_read(p:*const u16,n:usize,out:*mut u8,capacity:usize)->isize{
 std::panic::catch_unwind(||{let Some(p)=(unsafe{path(p,n)})else{return -1;};let Some(l)=read(Path::new(&p))else{return 0;};let Ok(b)=serde_json::to_vec(&l)else{return -1;};
 if b.len()>4*LIMIT||out.is_null()||capacity<b.len(){return -1;}unsafe{std::ptr::copy_nonoverlapping(b.as_ptr(),out,b.len())};b.len()as isize}).unwrap_or(-1)}
}
#[cfg(test)]mod tests{use super::*;
 #[test]fn offset(){let l=portable("[offset:50]\n[00:01.00]One\n[00:02.00]\n[00:03.00]Two").unwrap();assert_eq!(l.lines[0].start,1050);assert!(l.lines[1].instrumental);}
 #[test]fn real(){if let Some(p)=std::env::var_os("HYPERMEDIA_LYRICS_TEST_FILE"){let l=read(Path::new(&p)).unwrap();assert_eq!(l.lines.len(),64);assert_eq!(l.lines.iter().map(|l|l.parts.len()).sum::<usize>(),359);}}
 #[test]fn rich_offset(){let l=rich(r#"{"schema_version":1,"offset_ms":-200,"lyrics":{"sync":"Word","lines":[{"start":100,"dur":500,"text":"Hi","parts":[{"start":100,"dur":300,"text":"Hi"}]}]}}"#).unwrap();assert_eq!((l.lines[0].start,l.lines[0].dur,l.lines[0].parts[0].dur),(0,400,200));}
}
#[cfg(test)]
mod containers {
 use super::*;
 use std::{io::Write, path::PathBuf};
 struct Fixture(PathBuf);
 impl Fixture {
  fn new(ext:&str, bytes:&[u8])->Self {
   let name=format!("hypermedia-lyrics-{}-{}.{ext}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
   let p=std::env::temp_dir().join(name);let mut f=File::create(&p).unwrap();f.write_all(bytes).unwrap();Self(p)
  }
 }
 impl Drop for Fixture{fn drop(&mut self){let _=std::fs::remove_file(&self.0);}}
 fn box_(name:&[u8;4],data:&[u8])->Vec<u8>{let mut b=Vec::new();b.extend(((data.len()+8)as u32).to_be_bytes());b.extend(name);b.extend(data);b}
 fn meta_lyrics(plain:&str,rich:&str)->Vec<u8>{
  let plain=box_(b"\xa9lyr",&box_(b"data",&[b"\0\0\0\x01\0\0\0\0".as_slice(),plain.as_bytes()].concat()));
  let rich=box_(b"----",&[box_(b"mean",b"\0\0\0\0org.ytm-rust"),box_(b"name",b"\0\0\0\0RICH_LYRICS"),box_(b"data",&[b"\0\0\0\x01\0\0\0\0".as_slice(),rich.as_bytes()].concat())].concat());
  box_(b"moov",&box_(b"udta",&box_(b"meta",&[b"\0\0\0\0".as_slice(),&box_(b"ilst",&[plain,rich].concat())].concat())))
 }
 fn page(flags:u8,segments:&[u8],body:&[u8])->Vec<u8>{
  let mut h=vec![0;27];h[..4].copy_from_slice(b"OggS");h[5]=flags;h[14]=1;h[26]=segments.len()as u8;h.extend(segments);h.extend(body);h
 }
 fn ogg_bytes(tags:&[&str])->Vec<u8>{
  let mut pkt=b"OpusTags".to_vec();pkt.extend(0_u32.to_le_bytes());pkt.extend((tags.len()as u32).to_le_bytes());
  for t in tags{pkt.extend((t.len()as u32).to_le_bytes());pkt.extend(t.as_bytes());}
  let mut b=page(2,&[8],b"OpusHead");
  let mut i=0;while pkt.len()-i>=255{b.extend(page(if i==0{0}else{1},&[255],&pkt[i..i+255]));i+=255;}
  b.extend(page(if i==0{0}else{1},&[(pkt.len()-i)as u8],&pkt[i..]));b
 }
 const RICH:&str=r#"{"schema_version":1,"offset_ms":50,"lyrics":{"sync":"Word","lines":[{"start":100,"dur":500,"text":"Hello world","parts":[{"start":100,"dur":200,"text":"Hel"},{"start":300,"dur":100,"text":"lo "},{"start":400,"dur":200,"text":"world"}]}]}}"#;
 #[test]fn mp4_rich_and_portable(){
  let f=Fixture::new("m4a",&meta_lyrics("[00:01.25]Plain",RICH));
  let l=read(&f.0).unwrap();assert_eq!(l.lines[0].start,150);assert_eq!(granularity(&l),4);
  let f=Fixture::new("m4a",&meta_lyrics("[00:01.25]Fallback","{bad"));
  let l=read(&f.0).unwrap();assert_eq!(l.lines[0].start,1250);assert_eq!(granularity(&l),2);
  let f=Fixture::new("m4a",&meta_lyrics("Plain words","{}"));assert_eq!(granularity(&read(&f.0).unwrap()),1);
 }
 const LANGUAGE_RICH:&str=r#"{"schema_version":1,"offset_ms":-250,"lyrics":{"sync":"Word","language":"ja","lines":[{"start":100,"dur":1300,"text":"Hello","parts":[{"start":100,"dur":1300,"text":"Hello"}],"translations":[["en-US","Hello"],["fr","Bonjour"],["zh-Hant","你好"],["en-US","Hello again"]],"romanization":"Kon'nichiwa","timed_roman":[{"start":100,"dur":400,"text":"Kon'","bg":false},{"start":500,"dur":600,"text":"nichiwa","bg":true,"background_group":9}]}]}}"#;
 fn assert_language(l:&Lyrics){
  assert_eq!(l.language.as_deref(),Some("ja"));
  let line=&l.lines[0];assert_eq!((line.start,line.dur),(0,1150));
  assert_eq!(line.translations.iter().map(|(lang,_)|lang.as_str()).collect::<Vec<_>>(),vec!["en-US","fr","zh-Hant","en-US"]);
  assert_eq!(line.translations[2].1,"你好");assert_eq!(line.translations[3].1,"Hello again");
  assert_eq!(line.romanization.as_deref(),Some("Kon'nichiwa"));
  assert_eq!(line.timed_roman.len(),2);assert_eq!((line.timed_roman[0].start,line.timed_roman[0].dur),(0,250));
  assert_eq!((line.timed_roman[1].start,line.timed_roman[1].dur),(250,600));assert!(line.timed_roman[1].bg);
  assert_eq!(line.timed_roman[1].background_group,Some(9));
 }
 #[test]fn embedded_language_both_containers_and_abi_payload(){
  let m4a=Fixture::new("m4a",&meta_lyrics("[00:01.25]Fallback",LANGUAGE_RICH));
  let rich_tag=format!("YTM_RUST_RICH_LYRICS={LANGUAGE_RICH}");
  let opus=Fixture::new("opus",&ogg_bytes(&["LYRICS=[00:01.25]Fallback",&rich_tag]));
  for f in [&m4a,&opus]{
   let data=read(&f.0).unwrap();assert_language(&data);
   let encoded=serde_json::to_vec(&data).unwrap();assert!(encoded.len()<4*LIMIT);
   let value:serde_json::Value=serde_json::from_slice(&encoded).unwrap();assert_eq!(value["lines"][0]["timed_roman"][1]["text"],"nichiwa");
  }
 }
 #[test]fn invalid_optional_languages_do_not_lose_primary(){
  let text=r#"{"schema_version":1,"offset_ms":10,"lyrics":{"sync":"Word","language":123,"lines":[{"start":100,"dur":500,"text":"Hello","parts":[{"start":100,"dur":500,"text":"Hello"}],"translations":[["en","Hello"],["","unknown"],{"x":"y"},["fr",""],["de","Hallo"]],"romanization":{},"timed_roman":[{"start":100,"dur":50,"text":"he"},{"start":200,"dur":-1,"text":"bad"},{"start":999999999,"dur":10,"text":"bad"},{"start":"no","dur":5,"text":"bad"},{"start":300,"dur":20,"text":" "},{"start":400,"dur":20,"text":"llo"}]}]}}"#;
  let l=rich(text).unwrap();assert_eq!(l.language,None);let line=&l.lines[0];assert_eq!(line.start,110);
  assert_eq!(line.translations,vec![("en".into(),"Hello".into()),("de".into(),"Hallo".into())]);assert_eq!(line.romanization,None);
  assert_eq!(line.timed_roman.iter().map(|p|(p.start,p.dur,p.text.as_str())).collect::<Vec<_>>(),vec![(110,50,"he"),(310,20," "),(410,20,"llo")]);
  let fallback=portable("[00:01.00]Fallback").unwrap();assert!(fallback.language.is_none());
  assert!(fallback.lines[0].translations.is_empty()&&fallback.lines[0].romanization.is_none()&&fallback.lines[0].timed_roman.is_empty());
  let encoded=serde_json::to_string(&fallback).unwrap();
  for key in ["language","translations","romanization","timed_roman"]{assert!(!encoded.contains(key));}
 }
 #[test]fn opus_continuation_and_malformed(){
  let rich=format!("YTM_RUST_RICH_LYRICS={RICH}");let padding=format!("COMMENT={}","a".repeat(1000));
  let f=Fixture::new("opus",&ogg_bytes(&[&padding,"LYRICS=[00:01.25]Fallback",&rich]));
  let l=read(&f.0).unwrap();assert_eq!(l.lines[0].start,150);assert_eq!(l.lines[0].parts.len(),3);
  let f=Fixture::new("opus",&ogg_bytes(&["LYRICS=[00:02.00]Fallback","YTM_RUST_RICH_LYRICS=bad"]));assert_eq!(read(&f.0).unwrap().lines[0].start,2000);
  let f=Fixture::new("opus",b"OggS\0\0");assert!(read(&f.0).is_none());
  let f=Fixture::new("m4a",b"\xff\xff\xff\xffmoov");assert!(read(&f.0).is_none());
 }
}
#[cfg(test)]
mod voice_tests {
 use super::*;
 #[test]fn explicit_singers_and_backing_survive_schema() {
 let source=r#"{"schema_version":1,"offset_ms":-250,"lyrics":{"sync":"Word","lines":[{"start":100,"dur":600,"text":"Test","agent":"v1","parts":[{"start":100,"dur":400,"text":"Test","bg":false},{"start":500,"dur":100,"text":"Response","bg":true,"background_group":7}]},{"start":500,"dur":600,"text":"Second","agent":"v2","parts":[]},{"start":1100,"dur":200,"text":"Shared","agent":"v1000","parts":[]},{"start":1300,"dur":200,"text":"Unknown","parts":[]}]}}"#;
 let lyrics=rich(source).unwrap();assert_eq!(lyrics.lines[0].agent.as_deref(),Some("v1"));
 assert_eq!(lyrics.lines[1].agent.as_deref(),Some("v2"));assert_eq!(lyrics.lines[2].agent.as_deref(),Some("v1000"));
 assert_eq!(lyrics.lines[3].agent,None);assert_eq!(lyrics.lines[0].parts[1].background_group,Some(7));
 assert!(lyrics.lines[0].parts[1].bg);assert_eq!(lyrics.lines[0].parts[1].start,250);
 let encoded=serde_json::to_string(&lyrics).unwrap();let decoded:Lyrics=serde_json::from_str(&encoded).unwrap();
 assert_eq!(decoded.lines[0].parts[1].background_group,Some(7));assert_eq!(decoded.lines[2].agent.as_deref(),Some("v1000"));
 }
}

mod engine;
