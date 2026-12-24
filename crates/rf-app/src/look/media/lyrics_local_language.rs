//! Optional, explicit, offline language generation for embedded lyrics.
//! A pinned manifest covers the standalone runtime, dictionaries and model data.
//! No core inference dependency, network call, audio-file write, or resident worker.
use super::lyrics_data::Lyrics;
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest,Sha256};
use std::{collections::{BTreeSet, BTreeMap},fs,io::{Read,Write},path::{Path,PathBuf},process::{Command,Stdio},sync::{Mutex,atomic::{AtomicBool,AtomicU64,Ordering}},time::{Duration,Instant}};

const NAME:&str="hypermedia-language-pack.json";
const DIR:&str="lyrics-language-v1";
const PIN:Option<&str>=option_env!("HYPERMEDIA_LANGUAGE_PACK_SHA256");
const ZIP_PIN:Option<&str>=option_env!("HYPERMEDIA_LANGUAGE_ZIP_SHA256");
const ZIP_NAME:&str="HyperMedia-Local-Language-JA-EN-v1.zip";
const ZIP_PREFIX:&str="Local lyrics language/";
const MAX_MANIFEST:u64=1024*1024;
const MAX_PACK:u64=768*1024*1024;
const MAX_RESPONSE:u64=2*1024*1024;
const MAX_LINES:usize=768;
static INSTALL_MUTEX:Mutex<()>=Mutex::new(());
static WORK_MUTEX:Mutex<()>=Mutex::new(());
static AVAILABLE:AtomicBool=AtomicBool::new(false);
static CHECKED:AtomicBool=AtomicBool::new(false);
static NONCE:AtomicU64=AtomicU64::new(0);

#[derive(Deserialize)]
struct Manifest{schema:u32,files:Vec<Entry>}
#[derive(Deserialize)]
struct Entry{path:String,bytes:u64,sha256:String}
fn pin()->Option<&'static str>{PIN.filter(|v|cfg!(target_os="windows")&&cfg!(target_arch="x86_64")&&v.len()==64&&v.bytes().all(|b|b.is_ascii_hexdigit()))}
pub(super) fn configured()->bool{pin().is_some()}
fn root()->Result<PathBuf>{crate::settings::app_dir().context("No HyperMedia settings directory").map(|p|p.join("format-support").join(DIR))}
pub(super) fn available()->bool{
 if !configured(){return false;}
 if !CHECKED.swap(true,Ordering::AcqRel){AVAILABLE.store(root().is_ok_and(|p|p.join(NAME).is_file()),Ordering::Release);}
 AVAILABLE.load(Ordering::Acquire)
}
pub(super) fn adjacent()->Option<PathBuf>{
 if !configured(){return None;}
 let exe=std::env::current_exe().ok()?;
 let p=exe.parent()?.join("Optional packs").join(ZIP_NAME);
 p.is_file().then_some(p)
}

fn ordinary(meta:&fs::Metadata)->bool{
 if meta.file_type().is_symlink(){return false;}
 #[cfg(windows)]{use std::os::windows::fs::MetadataExt; if meta.file_attributes()&0x400!=0{return false;}}
 meta.is_dir()||meta.is_file()
}
fn relative(s:&str)->bool{
 !s.is_empty()&&s.len()<240&&s.split('/').all(|c|{
  let stem=c.split('.').next().unwrap_or("").to_ascii_uppercase();
  !c.is_empty()&&c!="."&&c!=".."&&!c.ends_with(['.',' '])&&!matches!(stem.as_str(),"CON"|"PRN"|"AUX"|"NUL"|"COM1"|"COM2"|"COM3"|"COM4"|"COM5"|"COM6"|"COM7"|"COM8"|"COM9"|"LPT1"|"LPT2"|"LPT3"|"LPT4"|"LPT5"|"LPT6"|"LPT7"|"LPT8"|"LPT9")&&
  c.bytes().all(|b|b.is_ascii_alphanumeric()||b"_-(). ".contains(&b))
 })
}
fn read_manifest(base:&Path,pin:&str)->Result<(Manifest,Vec<u8>)>{
 let p=base.join(NAME);let md=fs::symlink_metadata(&p)?;
 ensure!(ordinary(&md)&&md.is_file()&&md.len()<=MAX_MANIFEST,"Unsafe local language manifest");
 let bytes=fs::read(&p)?;
 ensure!(format!("{:x}",Sha256::digest(&bytes)).eq_ignore_ascii_case(pin),"Local language pack manifest does not match this build");
 let m=parse_manifest(&bytes,pin)?;Ok((m,bytes))
}
fn parse_manifest(bytes:&[u8],pin:&str)->Result<Manifest>{
 ensure!(bytes.len() as u64<=MAX_MANIFEST&&format!("{:x}",Sha256::digest(bytes)).eq_ignore_ascii_case(pin),"Local language manifest does not match this build");
 let m:Manifest=serde_json::from_slice(bytes)?;
 ensure!(m.schema==1&&!m.files.is_empty()&&m.files.len()<=5000,"Unsupported local language manifest");
 let mut seen=BTreeSet::new();let mut total=0u64;
 for x in &m.files{
  ensure!(relative(&x.path)&&x.path!=NAME&&seen.insert(x.path.to_ascii_lowercase()),"Unsafe or duplicate language path");
  ensure!(x.sha256.len()==64&&x.sha256.bytes().all(|b|b.is_ascii_hexdigit()),"Invalid language file hash");
  total=total.checked_add(x.bytes).context("Language pack size overflow")?;
  ensure!(total<=MAX_PACK,"Language pack too large");
 }
 ensure!(seen.contains("runtime/python.exe")&&seen.contains("worker.py"),"Missing local language worker");
 Ok(m)
}
fn inspect(base:&Path,at:&Path,depth:usize,out:&mut BTreeMap<String,u64>)->Result<()>{
 ensure!(depth<=32,"Language pack is nested too deeply");
 for entry in fs::read_dir(at)?{
  let ent=entry?;let path=ent.path();let md=fs::symlink_metadata(&path)?;
  ensure!(ordinary(&md),"Language pack contains a link or unsupported object");
  if md.is_dir(){inspect(base,&path,depth+1,out)?;}else{
   let relative=path.strip_prefix(base)?.to_str().context("Non-Unicode language path")?.replace('\\',"/");
   ensure!(self::relative(&relative)&&out.len()<5001,"Invalid language path");
   ensure!(out.insert(relative,md.len()).is_none(),"Duplicate language path");
  }
 }
 Ok(())
}
fn copy_checked(src:&Path,entry:&Entry,dst:impl Write)->Result<()>{
 let path=src.join(&entry.path);let md=fs::symlink_metadata(&path)?;
 ensure!(ordinary(&md)&&md.is_file()&&md.len()==entry.bytes,"Language file size mismatch");
 copy_reader(fs::File::open(&path)?,entry,dst)
}
fn copy_reader(mut f:impl Read,entry:&Entry,mut dst:impl Write)->Result<()>{
 let mut hash=Sha256::new();let mut buf=[0u8;64*1024];let mut total=0u64;
 loop{let n=f.read(&mut buf)?;if n==0{break;}
  total+=n as u64;ensure!(total<=entry.bytes,"Language file changed");hash.update(&buf[..n]);dst.write_all(&buf[..n])?;
 }
 ensure!(total==entry.bytes&&format!("{:x}",hash.finalize()).eq_ignore_ascii_case(&entry.sha256),"Language file hash mismatch");
 Ok(())
}
fn inventory(base:&Path,m:&Manifest)->Result<()>{
 let meta=fs::symlink_metadata(base)?;ensure!(meta.is_dir()&&ordinary(&meta),"Language pack is not an ordinary directory");
 let mut actual=BTreeMap::new();inspect(base,base,0,&mut actual)?;
 actual.remove(NAME);
 ensure!(actual.len()==m.files.len(),"Language pack has unmanifested or missing files");
 for ent in &m.files{ensure!(actual.get(&ent.path)==Some(&ent.bytes),"Language file missing or size mismatch");}
 Ok(())
}
fn verify(base:&Path,pin:&str)->Result<()>{
 let (m,_)=read_manifest(base,pin)?;inventory(base,&m)?;
 for e in &m.files{copy_checked(base,e,std::io::sink())?;}
 Ok(())
}
struct StageDir(PathBuf);
impl Drop for StageDir{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
pub(super) fn install(manifest:&Path)->Result<()>{
 if manifest.extension().and_then(|v|v.to_str()).is_some_and(|v|v.eq_ignore_ascii_case("zip")){return install_zip(manifest);}
 let pin=pin().context("This build has no pinned language pack")?;
 ensure!(manifest.file_name().and_then(|v|v.to_str())==Some(NAME),"Choose the extracted language pack manifest");
 let source=manifest.parent().context("No language folder")?.canonicalize()?;
 let _lock=INSTALL_MUTEX.lock().map_err(|_|anyhow::anyhow!("Language installer busy"))?;
 let target=root()?;let parent=target.parent().context("No package directory")?;fs::create_dir_all(parent)?;
 let parent=parent.canonicalize()?;let target=parent.join(DIR);
 if target.exists(){
  verify(&target,pin).context("An existing language pack is invalid; keep it unchanged")?;
  AVAILABLE.store(true,Ordering::Release);CHECKED.store(true,Ordering::Release);return Ok(())
 }
 let (m,bytes)=read_manifest(&source,pin)?;inventory(&source,&m)?;
 let tmp=(0..32).find_map(|_|{let p=parent.join(format!(".language-{}-{}",std::process::id(),NONCE.fetch_add(1,Ordering::Relaxed)));fs::create_dir(&p).ok().map(|_|StageDir(p))}).context("Could not stage language pack")?;
 for entry in &m.files{
  let dest=tmp.0.join(&entry.path);fs::create_dir_all(dest.parent().context("Missing parent")?)?;
  let mut f=fs::OpenOptions::new().write(true).create_new(true).open(dest)?;
  copy_checked(&source,entry,&mut f)?;
 }
 fs::write(tmp.0.join(NAME),bytes)?;
 verify(&tmp.0,pin)?;
 fs::rename(&tmp.0,&target)?;
 AVAILABLE.store(true,Ordering::Release);CHECKED.store(true,Ordering::Release);
 Ok(())
}

fn install_zip(path:&Path)->Result<()>{
 use std::io::{Seek,SeekFrom};
 let pin=pin().context("This build has no pinned language pack")?;
 let zip_pin=ZIP_PIN.filter(|v|v.len()==64&&v.bytes().all(|b|b.is_ascii_hexdigit())).context("No verified local language ZIP pin")?;
 let _lock=INSTALL_MUTEX.lock().map_err(|_|anyhow::anyhow!("Language installer busy"))?;
 let target=root()?;let parent=target.parent().context("No package directory")?;fs::create_dir_all(parent)?;
 let parent=parent.canonicalize()?;let target=parent.join(DIR);
 if target.exists(){verify(&target,pin).context("Existing language pack invalid; kept unchanged")?;AVAILABLE.store(true,Ordering::Release);CHECKED.store(true,Ordering::Release);return Ok(());}
 let md=fs::symlink_metadata(path)?;ensure!(ordinary(&md)&&md.is_file()&&md.len()<=MAX_PACK,"Invalid language ZIP");
 // Verify the complete release archive before even opening its directory.
 // Then verify each bounded uncompressed entry against the separate manifest.
 let mut file=fs::File::open(path)?;let mut hash=Sha256::new();let mut buf=[0u8;64*1024];let mut total=0u64;
 loop{let n=file.read(&mut buf)?;if n==0{break;}total+=n as u64;ensure!(total<=MAX_PACK,"Language ZIP too large");hash.update(&buf[..n]);}
 ensure!(total==md.len()&&format!("{:x}",hash.finalize()).eq_ignore_ascii_case(zip_pin),"Language ZIP does not match this build");
 file.seek(SeekFrom::Start(0))?;
 let mut archive=zip::ZipArchive::new(file)?;
 ensure!(archive.len()<=5001,"Too many language ZIP entries");
 let mut bytes=Vec::new();
 {let entry=archive.by_name(&format!("{ZIP_PREFIX}{NAME}"))?;
  ensure!(!entry.is_dir()&&entry.size()<=MAX_MANIFEST,"Invalid language ZIP manifest");
  entry.take(MAX_MANIFEST+1).read_to_end(&mut bytes)?;}
 let manifest=parse_manifest(&bytes,pin)?;
 let sizes:BTreeMap<_,_>=manifest.files.iter().map(|e|(e.path.as_str(),e.bytes)).collect();
 let mut seen=BTreeSet::new();
 for i in 0..archive.len(){
  let entry=archive.by_index(i)?;
  ensure!(!entry.is_dir()&&entry.unix_mode().is_none_or(|mode|mode&0o170000==0||mode&0o170000==0o100000),"Unsupported language ZIP entry type");
  let raw=entry.name()?;let name=raw.strip_prefix(ZIP_PREFIX).context("Unexpected ZIP root")?;
  ensure!(relative(name)&&seen.insert(name.to_ascii_lowercase()),"Unsafe or duplicate language ZIP entry");
  let size=if name==NAME{bytes.len() as u64}else{*sizes.get(name).context("ZIP entry not listed in manifest")?};
  ensure!(entry.size()==size,"Language ZIP entry size mismatch");
 }
 ensure!(archive.len()==manifest.files.len()+1,"Language ZIP entry count mismatch");
 let tmp=(0..32).find_map(|_|{let p=parent.join(format!(".language-{}-{}",std::process::id(),NONCE.fetch_add(1,Ordering::Relaxed)));fs::create_dir(&p).ok().map(|_|StageDir(p))}).context("Could not stage language pack")?;
 for info in &manifest.files{
  let entry=archive.by_name(&format!("{ZIP_PREFIX}{}",info.path))?;
  let dest=tmp.0.join(&info.path);fs::create_dir_all(dest.parent().context("Missing parent")?)?;
  let f=fs::OpenOptions::new().write(true).create_new(true).open(dest)?;
  copy_reader(entry,info,f)?;
 }
 fs::write(tmp.0.join(NAME),bytes)?;
 verify(&tmp.0,pin)?;
 fs::rename(&tmp.0,&target)?;
 AVAILABLE.store(true,Ordering::Release);CHECKED.store(true,Ordering::Release);
 Ok(())
}

#[derive(Serialize,Clone)]
pub(super) struct Row{pub text:String,pub roman:bool,pub translation:bool}
#[derive(Serialize,Clone)]
pub(super) struct Request{schema:u32,source:Option<String>,target:&'static str,rows:Vec<Row>}
#[derive(Deserialize)]
pub(super) struct Output{schema:u32,target:String,pub translation_status:String,rows:Vec<Extra>}
#[derive(Deserialize)]
struct Extra{roman:Option<String>,translation:Option<String>}
fn english(s:&str)->bool{s.split(['-','_']).next().is_some_and(|v|v.eq_ignore_ascii_case("en"))}
pub(super) fn request(data:&Lyrics,translation:bool,roman:bool)->Option<Request>{
 if data.lines.len()>MAX_LINES{return None;}
 let rows:Vec<_>=data.lines.iter().map(|l|{
  let valid=!l.instrumental&&!l.text.trim().is_empty()&&l.text.chars().count()<=512;
  Row{text:if valid{l.text.clone()}else{String::new()},roman:valid&&roman&&l.text.chars().any(|v|v.is_alphabetic()&&!v.is_ascii())&&l.romanization.as_ref().is_none_or(|v|v.trim().is_empty())&&l.timed_roman.is_empty(),translation:valid&&translation&&!data.language.as_deref().is_some_and(english)&&!l.translations.iter().any(|(code,v)|english(code)&&!v.trim().is_empty())}
 }).collect();
 if !rows.iter().any(|r|r.roman||r.translation){return None;}
 Some(Request{schema:1,source:data.language.as_ref().map(|v|v.to_ascii_lowercase().replace('_',"-")),target:"en",rows})
}
fn good(value:&str,original:&str)->bool{!value.trim().is_empty()&&value.chars().count()<=2048&&!value.chars().any(|v|v.is_control())&&!value.eq_ignore_ascii_case(original)}
pub(super) fn apply(data:&mut Lyrics,req:&Request,out:Output)->bool{
 if out.schema!=1||out.target!=req.target||out.rows.len()!=req.rows.len()||data.lines.len()!=req.rows.len(){return false;}
 // The entire request must still correspond to the currently loaded song.
 if data.lines.iter().zip(&req.rows).any(|(l,r)|!r.text.is_empty()&&l.text!=r.text){return false;}
 let mut changed=false;
 for ((line,row),result) in data.lines.iter_mut().zip(&req.rows).zip(out.rows){
  if row.roman&&line.timed_roman.is_empty()&&line.romanization.as_ref().is_none_or(|v|v.trim().is_empty()){
   if let Some(value)=result.roman.filter(|v|good(v,&row.text)){line.romanization=Some(value);changed=true;}
  }
  if row.translation&&!line.translations.iter().any(|(code,v)|english(code)&&!v.trim().is_empty()){
   if let Some(value)=result.translation.filter(|v|good(v,&row.text)){line.translations.push(("en-local".into(),value));changed=true;}
  }
 }
 changed
}

#[cfg(windows)]
mod job {
 use anyhow::{Result,ensure};
 use std::ffi::c_void;
 use std::os::windows::io::AsRawHandle;
 type Handle=*mut c_void;
 #[repr(C)]#[derive(Default)]struct Basic{per_process_time:i64,per_job_time:i64,flags:u32,min_ws:usize,max_ws:usize,active_process:u32,affinity:usize,priority:u32,scheduling_class:u32}
 #[repr(C)]#[derive(Default)]struct Io{read_ops:u64,write_ops:u64,other_ops:u64,read_bytes:u64,write_bytes:u64,other_bytes:u64}
 #[repr(C)]#[derive(Default)]struct Extended{basic:Basic,io:Io,process_memory:usize,job_memory:usize,peak_process:usize,peak_job:usize}
 #[link(name="kernel32")]unsafe extern "system"{
  fn CreateJobObjectW(attrs:*const c_void,name:*const u16)->Handle;
  fn SetInformationJobObject(job:Handle,class:i32,info:*const c_void,len:u32)->i32;
  fn AssignProcessToJobObject(job:Handle,process:Handle)->i32;
  fn CloseHandle(handle:Handle)->i32;
 }
 pub(super) struct Job(Handle);
 impl Drop for Job{fn drop(&mut self){unsafe{CloseHandle(self.0);}}}
 impl Job{
  pub(super) fn attach(child:&std::process::Child)->Result<Self>{
   let h=unsafe{CreateJobObjectW(std::ptr::null(),std::ptr::null())};ensure!(!h.is_null(),"Unable to create bounded language worker");
   let job=Self(h);
   let mut limits=Extended::default();
   limits.basic.flags=0x2000|0x100|0x8; // kill on close, process memory limit, one process
   limits.basic.active_process=1;limits.process_memory=768*1024*1024;
   ensure!(unsafe{SetInformationJobObject(h,9,(&limits as *const Extended).cast(),std::mem::size_of::<Extended>() as u32)}!=0,"Unable to set language memory limit");
   ensure!(unsafe{AssignProcessToJobObject(h,child.as_raw_handle().cast())}!=0,"Unable to constrain local language worker");
   Ok(job)
  }
 }
}
pub(super) fn generate(request:&Request,cancel:&AtomicBool)->Result<Output>{
 #[cfg(not(windows))]{let _=(request,cancel);anyhow::bail!("Local language pack is Windows x64 only");}
 #[cfg(windows)]{
  use std::os::windows::process::CommandExt;
  let wait_started=Instant::now();let _one=loop{match WORK_MUTEX.try_lock(){Ok(v)=>break v,Err(_)=>{ensure!(!cancel.load(Ordering::Acquire)&&wait_started.elapsed()<Duration::from_secs(2),"Local language worker is busy");std::thread::sleep(Duration::from_millis(20));}}};
  ensure!(!cancel.load(Ordering::Acquire),"Language work canceled");
  let pin=pin().context("No local language pack pin")?;let base=root()?.canonicalize()?;
  verify(&base,pin)?;
  ensure!(!cancel.load(Ordering::Acquire),"Language work canceled");
  let input=serde_json::to_vec(request)?;ensure!(input.len()<=1024*1024,"Language request too large");
   // CTranslate2 does not accept Windows verbatim (\\?\) model paths.
 // Convert only a canonical local drive path; UNC/network packages are unsupported.
 let normal=base.to_str().context("Local language path is not Unicode")?.strip_prefix(r"\\?\").unwrap_or(base.to_str().unwrap());
 ensure!(normal.as_bytes().get(1)==Some(&b':')&&normal.as_bytes().get(2)==Some(&b'\\')&&normal.len()<200,"Local language pack needs a short local-drive path");
 let base=PathBuf::from(normal);
 let mut child=Command::new(base.join("runtime/python.exe")).arg("-B").arg(base.join("worker.py")).current_dir(&base).creation_flags(0x08000000)
   .env_remove("PYTHONPATH").env_remove("PYTHONHOME").env("HF_HUB_OFFLINE","1").env("TRANSFORMERS_OFFLINE","1").env("OMP_NUM_THREADS","1").env("OPENBLAS_NUM_THREADS","1").env("MKL_NUM_THREADS","1").env("NUMEXPR_NUM_THREADS","1")
   .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
  // The trusted worker reads stdin before importing inference libraries; attach
  // and bound its process before delivering any request.
  let job=match job::Job::attach(&child){Ok(j)=>j,Err(e)=>{let _=child.kill();let _=child.wait();return Err(e)}};
  let mut stdin=child.stdin.take().context("Missing worker input")?;
  let stdout=child.stdout.take().context("Missing worker output")?;
  let writer=std::thread::spawn(move||stdin.write_all(&input));
  let reader=std::thread::spawn(move||{let mut data=Vec::new();stdout.take(MAX_RESPONSE+1).read_to_end(&mut data).map(|_|data)});
  let start=Instant::now();let result=loop{
   if cancel.load(Ordering::Acquire)||start.elapsed()>Duration::from_secs(35){let _=child.kill();break Err(anyhow::anyhow!("Local language work canceled or timed out"));}
   match child.try_wait(){Ok(Some(s))=>break if s.success(){Ok(())}else{Err(anyhow::anyhow!("Local language worker failed"))},Ok(None)=>std::thread::sleep(Duration::from_millis(20)),Err(e)=>{let _=child.kill();break Err(e.into())}}
  };
  let _=child.wait();drop(job);
  let written=writer.join().map_err(|_|anyhow::anyhow!("Language writer failed"))?;
  let bytes=reader.join().map_err(|_|anyhow::anyhow!("Language reader failed"))??;
  result?;written?;ensure!(bytes.len() as u64<=MAX_RESPONSE,"Language response too large");
  let output:Output=serde_json::from_slice(&bytes)?;
  ensure!(output.schema==1&&output.target==request.target&&output.rows.len()==request.rows.len(),"Language response mismatch");
  Ok(output)
 }
}
#[cfg(test)]
mod tests{
 use super::*;
 #[test]fn language_paths_are_strict(){
  for v in ["../x","a/../x","a\\b","C:/x","a//b","/a","CON/file","a. ","LPT1.txt","a:stream"]{assert!(!relative(v),"{v}");}
  assert!(relative("runtime/Lib/site-packages/setuptools/script (dev).tmpl"));
 }
}




