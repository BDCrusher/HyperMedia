//! Opt-in exact decoded caches. Budget is based on available physical RAM,
//! not an unlimited allocation. All cache data dies with the current player.
use std::collections::BTreeMap;
use filmcraft_time::Tick;
use crate::{Frame, Media};

const RESERVE: usize = 2 << 30;
#[cfg(windows)]
pub fn available_memory() -> usize {
    #[repr(C)]
    struct Status { length:u32, load:u32, total:u64, available:u64, page_total:u64, page_available:u64, virtual_total:u64, virtual_available:u64, extended:u64 }
    #[link(name="kernel32")]
    unsafe extern "system" { fn GlobalMemoryStatusEx(status:*mut Status)->i32; }
    let mut s=Status{length:std::mem::size_of::<Status>() as u32,load:0,total:0,available:0,page_total:0,page_available:0,virtual_total:0,virtual_available:0,extended:0};
    if unsafe{GlobalMemoryStatusEx(&mut s)}==0 { 0 } else { s.available.min(s.page_available).min(usize::MAX as u64) as usize }
}
#[cfg(not(windows))]
pub fn available_memory()->usize {0}

pub(crate) struct VideoCache {
    frames:BTreeMap<Tick,(Frame,usize)>, bytes:usize, budget:usize, warm:usize, whole:bool,
}
impl VideoCache {
    pub fn new(on:bool,_media:&Media)->Self {
        Self{frames:BTreeMap::new(),bytes:0,budget:if on {available_memory().saturating_sub(RESERVE)/3} else {0},warm:0,whole:true}
    }
    pub fn enabled(&self)->bool{self.budget>0}
    pub fn release_if_pressure(&mut self){if self.budget>0 && available_memory()<RESERVE{self.frames.clear();self.bytes=0;self.budget=0;}}
    pub fn get(&self,media:&Media,at:Tick,exact:bool)->Option<Frame>{
        if self.frames.is_empty(){return None;}
        let pts=media.indexed_picture_at(at)?;
        let mut f=self.frames.get(&pts)?.0.clone();
        let t=at.seconds();
        f.pts=if exact{t}else{media.info().video.as_ref().map(|v|v.frame_rate.as_f64()).filter(|r|*r>0.).map_or(f.pts,|fps|(t*fps+1e-6).floor()/fps)};
        Some(f)
    }
    pub fn remember(&mut self,f:&Frame,at:Tick){
        if self.budget==0{return;}
        if available_memory()<RESERVE {
            self.frames.clear(); self.bytes=0; self.budget=0; return;
        }
        let Some(pts)=f.indexed_pts else {return;};
        if self.frames.contains_key(&pts){return;}
        let size=crate::player::frame_bytes(f).saturating_add(128);
        if size>self.budget{return;}
        while self.bytes.saturating_add(size)>self.budget {
            self.whole=false;
            let (Some(&first),Some(&last))=(self.frames.keys().next(),self.frames.keys().next_back())else{break};
            let key=if at.0.abs_diff(first.0)>at.0.abs_diff(last.0){first}else{last};
            if let Some((_,n))=self.frames.remove(&key){self.bytes=self.bytes.saturating_sub(n);}
        }
        self.frames.insert(pts,(f.clone(),size)); self.bytes=self.bytes.saturating_add(size);
        crate::diagnostics::gauge("video.performance_cache_bytes",self.bytes as u64);
    }
    pub fn warm_one(&mut self,media:&Media,index:&[Tick])->bool{
        if self.budget==0 || !self.whole || self.frames.is_empty() || self.warm>=index.len(){return false;}
        // Only decode whole-file ahead when actual decoded dimensions suggest it fits.
        let estimate=self.frames.values().next().map_or(usize::MAX,|(_,n)|n.saturating_mul(index.len()));
        if estimate>self.budget || available_memory()<RESERVE{self.whole=false;return false;}
        let pts=index[self.warm];self.warm+=1;
        if !self.frames.contains_key(&pts){
            if let Ok(f)=media.exact_frame_at(pts) {
                if f.indexed_pts==Some(pts){self.remember(&f,pts);}
                else {self.whole=false;}
            } else {self.whole=false;}
        }
        crate::diagnostics::gauge("video.performance_cache_frames",self.frames.len() as u64);
        self.whole && self.warm<index.len()
    }
}

pub(crate) struct AudioCache{
    blocks:BTreeMap<(usize,i64,usize),Vec<f32>>,bytes:usize,budget:usize,rate:u32,warm:usize,track:usize,
}
impl AudioCache{
    pub fn new(on:bool,rate:u32)->Self{Self{blocks:BTreeMap::new(),bytes:0,budget:if on{available_memory().saturating_sub(RESERVE)/12}else{0},rate,warm:0,track:0}}
    pub fn read(&mut self,media:&Media,track:usize,start:i64,frames:usize)->anyhow::Result<Vec<f32>>{
        if self.budget==0 && self.blocks.is_empty() && !media.info().has_video() && crate::source::owned_buffer_enabled(){return media.audio_stream(track,start,frames,self.rate);}
        if self.budget>0 && available_memory()<RESERVE{self.blocks.clear();self.bytes=0;self.budget=0;}
        let key=(track,start,frames);
        if let Some(v)=self.blocks.get(&key){crate::diagnostics::count("audio.performance_cache_hit",1);return Ok(v.clone());}
        // PCM at its native sample rate has no predictive decoding or resampler
        // boundary state. Exact cached blocks can serve an arbitrary sample range.
        if self.budget>0 && start>=0
            && let Some(info)=media.info().audio_streams.get(track)
            && info.sample_rate==self.rate && info.codec.to_ascii_lowercase().starts_with("pcm")
            && let Some(out)=self.pcm_range(track,start,frames,info.channels as usize){
            crate::diagnostics::count("audio.performance_cache_hit",1);
            return Ok(out);
        }
        let out=media.audio_stream(track,start,frames,self.rate)?;
        if self.budget>0{
            if available_memory()<RESERVE{self.blocks.clear();self.bytes=0;self.budget=0;}
            let n=out.len().saturating_mul(4).saturating_add(128);
            if self.bytes.saturating_add(n)<=self.budget {self.bytes+=n;self.blocks.insert(key,out.clone());}
        }
        Ok(out)
    }
    fn pcm_range(&self,track:usize,start:i64,frames:usize,ch:usize)->Option<Vec<f32>>{
        if ch==0{return None;}
        let end=start.checked_add(i64::try_from(frames).ok()?)?;
        let mut current=start;
        let mut out=Vec::new();
        while current<end{
            let aligned=current/1024*1024;
            let (_,samples)=self.blocks.range((track,aligned,0)..=(track,aligned,1024)).next_back()?;
            let available=i64::try_from(samples.len()/ch).ok()?;
            let skip=current-aligned;
            if skip>=available{return None;}
            let take=(available-skip).min(end-current);
            let from=usize::try_from(skip).ok()?.checked_mul(ch)?;
            let to=from.checked_add(usize::try_from(take).ok()?.checked_mul(ch)?)?;
            out.extend_from_slice(samples.get(from..to)?);
            current+=take;
        }
        Some(out)
    }
    pub fn warm_one(&mut self,media:&Media,track:usize,duration:f64)->bool{
        if self.budget==0||!duration.is_finite()||duration<=0.||self.rate==0{return false;}
        let Some(info)=media.info().audio_streams.get(track)else{return false;};
        let end=(duration*f64::from(self.rate)).ceil() as usize;
        if end.saturating_mul(info.channels as usize).saturating_mul(4)>self.budget || self.bytes>=self.budget{return false;}
        if self.track!=track{self.track=track;self.warm=0;}
        if self.warm>=end{return false;}
        let n=(end-self.warm).min(1024);
        let start=self.warm;self.warm+=n;
        self.read(media,track,start as i64,n).is_ok() && self.warm<end
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pcm_ranges_cross_exact_block_boundaries_without_approximation() {
        let mut c=AudioCache{blocks:BTreeMap::new(),bytes:0,budget:1<<20,rate:48000,warm:0,track:0};
        let a:Vec<f32>=(0..4096).map(|v|v as f32/4096.0).collect();
        c.blocks.insert((0,0,1024),a[..2048].to_vec());
        c.blocks.insert((0,1024,1024),a[2048..].to_vec());
        assert_eq!(c.pcm_range(0,1000,70,2).unwrap(),a[2000..2140]);
        assert!(c.pcm_range(0,2000,70,2).is_none());
        assert!(c.pcm_range(1,1000,70,2).is_none());
        assert!(c.pcm_range(0,0,1,0).is_none());
    }
    #[test]
    fn opted_out_caches_do_not_allocate_budget() {
        let a=AudioCache::new(false,48000);assert_eq!(a.budget,0);assert!(a.blocks.is_empty());
    }
    #[test]
    fn audio_warm_blocks_match_native_wav_decoder() {
        use std::io::Write;
        let path=std::env::temp_dir().join(format!("hypermedia-resource-audio-{}.wav",std::process::id()));
        let mut file=std::fs::OpenOptions::new().create_new(true).write(true).open(&path).unwrap();
        struct Temp(std::path::PathBuf);
        impl Drop for Temp{fn drop(&mut self){let _=std::fs::remove_file(&self.0);}}
        let temp=Temp(path);
        let frames=4096u32;let bytes=frames*4;
        file.write_all(b"RIFF").unwrap();file.write_all(&(36+bytes).to_le_bytes()).unwrap();
        file.write_all(b"WAVEfmt ").unwrap();file.write_all(&16u32.to_le_bytes()).unwrap();
        file.write_all(&1u16.to_le_bytes()).unwrap();file.write_all(&2u16.to_le_bytes()).unwrap();
        file.write_all(&48000u32.to_le_bytes()).unwrap();file.write_all(&192000u32.to_le_bytes()).unwrap();
        file.write_all(&4u16.to_le_bytes()).unwrap();file.write_all(&16u16.to_le_bytes()).unwrap();
        file.write_all(b"data").unwrap();file.write_all(&bytes.to_le_bytes()).unwrap();
        for i in 0..frames{file.write_all(&((i as i16).wrapping_mul(13)).to_le_bytes()).unwrap();file.write_all(&((i as i16).wrapping_mul(-7)).to_le_bytes()).unwrap();}
        drop(file);
        let media=crate::open(&temp.0).unwrap();
        let mut cache=AudioCache{blocks:BTreeMap::new(),bytes:0,budget:1<<20,rate:48000,warm:0,track:0};
        for i in 0..4 {let want=media.audio_stream(0,i*1024,1024,48000).unwrap();assert_eq!(cache.read(&media,0,i*1024,1024).unwrap(),want);assert_eq!(cache.read(&media,0,i*1024,1024).unwrap(),want);}
        for (start,len) in [(3,20),(990,80),(1111,901),(3040,1024)] {
            assert_eq!(cache.pcm_range(0,start,len,2).unwrap(),media.audio_stream(0,start,len,48000).unwrap());
        }
    }
}