//! Experimental exact native AAC/Opus history: retain compressed units and full state snapshots.
//! The original live decoder is never touched on a logical cache hit.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use crate::{audio::PacketDecoder, CodecError, Result};

fn group_limit_for(mp4_aac:bool)->usize {
    static G:std::sync::OnceLock<Option<usize>>=std::sync::OnceLock::new();
    G.get_or_init(||std::env::var("HYPERMEDIA_TEST_AUDIO_CHECKPOINT_GROUP").ok().and_then(|x|x.parse::<usize>().ok()).filter(|n|(16..=384).contains(n))).unwrap_or(if mp4_aac {64} else {32})
}
fn group_limit()->usize { group_limit_for(false) }
pub(crate) fn hot_limit_for(mp4_aac:bool)->usize {
    static H:std::sync::OnceLock<Option<usize>>=std::sync::OnceLock::new();
    H.get_or_init(||std::env::var("HYPERMEDIA_TEST_AUDIO_CHECKPOINT_HOT").ok().and_then(|x|x.parse::<usize>().ok()).filter(|n|(8..=512).contains(n))).unwrap_or(if mp4_aac {64} else {256})
}
pub(crate) fn hot_limit()->usize { hot_limit_for(false) }

// Common audio-only MP4 AAC-LC first. Other containers and profiles retain their prior opt-in policy.
pub(crate) fn mp4_aac_default(asc:&[u8], channels:usize, rate:u32)->bool {
    if !(1..=2).contains(&channels) || !matches!(rate, 44100|48000) || asc.first().is_none_or(|v|*v>>3!=2) {return false;}
    static OFF:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
    !*OFF.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_MP4_AAC_CHECKPOINT_OFF").as_deref()==Some(std::ffi::OsStr::new("1")))
}
pub(crate) fn common_opus_default(channels:usize,mapping_family:u8)->bool {
    if !(1..=2).contains(&channels) || mapping_family!=0 {return false;}
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*OFF.get_or_init(|| std::env::var_os("HYPERMEDIA_TEST_COMMON_OPUS_DEFAULT_OFF").as_deref()==Some(std::ffi::OsStr::new("1")))
}
fn extra_profiles_enabled()->bool {
    static OFF:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
    !*OFF.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_EXTRA_PROFILE_DEFAULT_OFF").as_deref()==Some(std::ffi::OsStr::new("1")))
}
pub(crate) fn tuned_aac_group(asc:&[u8],channels:u32,rate:u32)->Option<usize>{
    if !extra_profiles_enabled() || rate!=48000 || asc.first().is_none_or(|v| *v>>3!=2) { return None; }
    match channels {6=>Some(256),8=>Some(384),_=>None}
}
pub(crate) fn tuned_mp4_opus_group(channels:u32,rate:u32,mapping_family:u8)->Option<usize>{
    (extra_profiles_enabled() && channels==2 && rate==48000 && mapping_family==0).then_some(256)
}
pub(crate) fn tuned_ogg_opus_group(channels:usize,mapping_family:u8)->Option<usize>{
    if !extra_profiles_enabled() || mapping_family!=1{return None;}
    match channels{6=>Some(256),8=>Some(192),_=>None}
}
const MAX_UNIT: usize = 64 * 1024;
type Pcm = Arc<Vec<Vec<f32>>>;

pub(crate) fn aac_enabled() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *E.get_or_init(|| std::env::var_os("HYPERMEDIA_TEST_AUDIO_CHECKPOINT").as_deref() == Some(std::ffi::OsStr::new("1")))
}
pub(crate) fn opus_enabled() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *E.get_or_init(|| std::env::var_os("HYPERMEDIA_TEST_AUDIO_OPUS_CHECKPOINT").as_deref() == Some(std::ffi::OsStr::new("1")))
}
pub(crate) fn enabled(audio_only: bool) -> bool { audio_only && (aac_enabled() || opus_enabled()) }

enum PacketBytes { Copy(Vec<u8>), SourceHash(u64) }
struct Input { bytes: PacketBytes, start: u64 }
pub(crate) fn local_surround_default(local:bool, audio_only:bool, channels:u32, rate:u32, mapping_family:u8)->bool {
    if !local || !audio_only || channels!=6 || rate!=48000 || mapping_family!=1 {return false}
    static OFF:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
    !*OFF.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_SURROUND_DEFAULT_OFF").as_deref()==Some(std::ffi::OsStr::new("1")))
}
pub(crate) fn reference_surround_enabled()->bool {
    static E:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
    *E.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_OPUS_REFERENCE_PACKETS").as_deref()==Some(std::ffi::OsStr::new("1")))
}
fn packet_hash(bytes:&[u8])->u64 {
    use std::hash::{Hash,Hasher};
    let mut hasher=std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}
struct RunData { initial: PacketDecoder, inputs: Vec<Input>, mp4_aac:bool, common_opus:bool }
struct Run { first: usize, inner: Mutex<RunData> }
#[derive(Clone)]
pub(crate) struct Entry { run: Arc<Run>, offset: usize }
struct Cursor { run: Arc<Run>, decoder: PacketDecoder, next: usize, last: Option<Pcm> }
#[derive(Default)]
pub(crate) struct History {
    active: Option<Arc<Run>>,
    entries: HashMap<usize, Entry>,
    cursor: Option<Cursor>,
}

impl History {
    // Previous packets within a tiny interrupted run are still uncompressed.
    fn end_run(&mut self) {
        if let Some(run) = self.active.take() {
            let len = run.inner.lock().map(|x| x.inputs.len()).unwrap_or_else(|_|group_limit());
            if len < 4 {
                for j in 0..len {
                    let i = run.first + j;
                    if self.entries.get(&i).is_some_and(|e| Arc::ptr_eq(&e.run, &run)) {
                        self.entries.remove(&i);
                    }
                }
            }
        }
    }

    pub(crate) fn record(&mut self, i: usize, start: u64, bytes: &[u8], decoder: &PacketDecoder, reset: bool) -> Option<Entry> {
        self.record_with_policy(i,start,bytes,decoder,reset,false)
    }
    pub(crate) fn record_with_policy(&mut self, i: usize, start: u64, bytes: &[u8], decoder: &PacketDecoder, reset: bool, mp4_aac:bool) -> Option<Entry> {
        self.record_policy(i,start,bytes,decoder,reset,mp4_aac,false,false,None)
    }
    pub(crate) fn record_common_opus(&mut self, i:usize,start:u64,bytes:&[u8],decoder:&PacketDecoder,reset:bool,common_opus:bool)->Option<Entry>{
        self.record_policy(i,start,bytes,decoder,reset,false,common_opus,false,None)
    }
    pub(crate) fn record_referenced(&mut self,i:usize,start:u64,bytes:&[u8],decoder:&PacketDecoder,reset:bool)->Option<Entry>{
        self.record_policy(i,start,bytes,decoder,reset,false,true,true,None)
    }
    pub(crate) fn record_tuned(&mut self,i:usize,start:u64,bytes:&[u8],decoder:&PacketDecoder,reset:bool,aac:bool,group:usize)->Option<Entry>{
        self.record_policy(i,start,bytes,decoder,reset,aac,!aac,false,Some(group))
    }
    fn record_policy(&mut self, i:usize,start:u64,bytes:&[u8],decoder:&PacketDecoder,reset:bool,mp4_aac:bool,common_opus:bool,reference:bool,tuned:Option<usize>)->Option<Entry>{
        let limit=tuned.unwrap_or_else(||if reference {256} else {group_limit_for(mp4_aac || common_opus)});
        if bytes.len() > MAX_UNIT {
            self.end_run();
            return None;
        }
        let can_append = !reset && self.active.as_ref().is_some_and(|r| {
            r.inner.lock().is_ok_and(|d| d.mp4_aac == mp4_aac && d.common_opus == common_opus && d.inputs.len() < limit && r.first.checked_add(d.inputs.len()) == Some(i))
        });
        if !can_append {
            self.end_run();
            let initial = decoder.clone_audio_checkpoint_policy(mp4_aac,common_opus)?;
            self.active = Some(Arc::new(Run { first: i, inner: Mutex::new(RunData { initial, inputs: Vec::with_capacity(limit), mp4_aac, common_opus }) }));
        }
        let run = self.active.as_ref()?.clone();
        let offset;
        {
            let mut d = run.inner.lock().ok()?;
            offset = d.inputs.len();
            d.inputs.push(Input { bytes: if reference { PacketBytes::SourceHash(packet_hash(bytes)) } else { PacketBytes::Copy(bytes.to_vec()) }, start });
        }
        Some(Entry { run, offset })
    }

    pub(crate) fn commit(&mut self, i: usize, entry: Option<Entry>) {
        if let Some(entry) = entry { self.entries.insert(i, entry); }
    }
    pub(crate) fn cold_ready(&self, i: usize) -> bool {
        self.entries.get(&i).is_some_and(|e| e.run.inner.lock().is_ok_and(|d| d.inputs.len() >= 4))
    }
    pub(crate) fn remove(&mut self, i: usize) {
        self.entries.remove(&i);
    }
    pub(crate) fn restore(&mut self, i:usize)->Result<Option<Pcm>> {
        self.restore_with(i, |_| Err(CodecError::Decode("no indexed packet reader".into())))
    }
    pub(crate) fn restore_with(&mut self, i:usize, mut read:impl FnMut(usize)->Result<Vec<u8>>)->Result<Option<Pcm>> {
        let Some(e) = self.entries.get(&i).cloned() else { return Ok(None) };
        let d = e.run.inner.lock().map_err(|_| CodecError::Decode("audio checkpoint lock".into()))?;
        if let Some(c) = &self.cursor {
            if Arc::ptr_eq(&c.run, &e.run) && c.next == e.offset + 1 {
                if let Some(last) = &c.last { return Ok(Some(last.clone())); }
            }
        }
        if self.cursor.as_ref().is_none_or(|c| !Arc::ptr_eq(&c.run, &e.run) || c.next > e.offset) {
            let decoder = d.initial.clone_audio_checkpoint_policy(d.mp4_aac,d.common_opus).ok_or_else(|| CodecError::Decode("invalid audio checkpoint".into()))?;
            self.cursor = Some(Cursor { run: e.run.clone(), decoder, next: 0, last: None });
        }
        let c = self.cursor.as_mut().ok_or_else(|| CodecError::Decode("missing audio replay cursor".into()))?;
        while c.next <= e.offset {
            let p = d.inputs.get(c.next).ok_or_else(|| CodecError::Decode("missing audio replay packet".into()))?;
            let decoded = match &p.bytes {
                PacketBytes::Copy(bytes)=>c.decoder.decode(bytes,p.start),
                PacketBytes::SourceHash(hash)=>{
                    let bytes=read(e.run.first.checked_add(c.next).ok_or_else(||CodecError::Decode("indexed audio packet overflow".into()))?)?;
                    if packet_hash(&bytes)!=*hash { return Err(CodecError::Decode("indexed audio source changed".into())); }
                    c.decoder.decode_owned(bytes,p.start)
                }
            };
            if c.next == e.offset {
                let pcm = Arc::new(decoded?);
                c.last = Some(pcm.clone());
                c.next += 1;
                return Ok(Some(pcm));
            }
            // Original initial decode also advanced through the same failed units.
            c.next += 1;
            c.last = None;
        }
        Err(CodecError::Decode("invalid audio replay offset".into()))
    }
}


