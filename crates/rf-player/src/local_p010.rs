
use std::{path::Path,sync::Arc};
use std::sync::atomic::{AtomicU64,Ordering};
use filmcraft_codecs::{hw::{FrameCodec,NalCodec,StreamInfo},VideoDecoder};
use filmcraft_codecs::{Mp4Source,MkvSource};
use filmcraft_time::Tick;
use crate::{VideoSurface,VideoSurfaceSource};
use crate::media_foundation::{self,MfDecoder};

/// This narrow experiment deliberately excludes HDR, unusual track transforms,
/// complex edits, dynamic sample configurations, network sources and non-4K media.
pub struct LocalP010 {
    movie:NativeMovie,
    decoder:MfDecoder,
    viewport:Arc<AtomicU64>,
    sorted:PresentationOrder,
    size:(u32,u32),
    bits:u32,
    history_len:usize,
    next:usize,
    fed:bool,
    drained:bool,
    startup_reported:bool,
}
/// The demuxer owns the timestamps. For streams already in presentation order,
/// the decode index is just the ordinal, so no heap table is needed. Short
/// reordered clips need only two bytes per sample; longer clips keep u32.
enum PresentationOrder {
    Identity(usize),
    Compact(Vec<u16>),
    Wide(Vec<u32>),
}
impl PresentationOrder {
    fn new<K: Ord>(len: usize, mut key: impl FnMut(u32) -> K) -> Result<Self, &'static str> {
        let limit = u32::try_from(len).map_err(|_| "too many presentation samples")?;
        if limit == 0 { return Ok(Self::Identity(0)); }
        let mut prev = key(0);
        let mut ordered = true;
        for i in 1..limit {
            let current = key(i);
            if current <= prev { ordered = false; break; }
            prev = current;
        }
        if ordered { return Ok(Self::Identity(len)); }
        if len <= u16::MAX as usize + 1 {
            let mut indices: Vec<u16> = (0..limit).map(|i| i as u16).collect();
            indices.sort_unstable_by_key(|&i| key(u32::from(i)));
            if indices.windows(2).any(|w| key(u32::from(w[0])) == key(u32::from(w[1]))) {
                return Err("ambiguous presentation timestamps");
            }
            Ok(Self::Compact(indices))
        } else {
            let mut indices: Vec<u32> = (0..limit).collect();
            indices.sort_unstable_by_key(|&i| key(i));
            if indices.windows(2).any(|w| key(w[0]) == key(w[1])) {
                return Err("ambiguous presentation timestamps");
            }
            Ok(Self::Wide(indices))
        }
    }
    fn len(&self) -> usize {
        match self { Self::Identity(n) => *n, Self::Compact(v) => v.len(), Self::Wide(v) => v.len() }
    }
    fn heap_bytes(&self)->usize{
        match self{Self::Identity(_)=>0,Self::Compact(v)=>v.capacity().saturating_mul(2),Self::Wide(v)=>v.capacity().saturating_mul(4)}
    }
    fn first(&self) -> Option<u32> {
        (self.len() != 0).then(|| self.decode_index(0))
    }
    fn decode_index(&self, ordinal: usize) -> u32 {
        match self {
            Self::Identity(n) => { assert!(ordinal < *n); ordinal as u32 }
            Self::Compact(v) => u32::from(v[ordinal]),
            Self::Wide(v) => v[ordinal],
        }
    }
    fn find<K: Ord>(&self, target: &K, mut key: impl FnMut(u32) -> K) -> Result<usize, usize> {
        match self {
            Self::Compact(v) => v.binary_search_by_key(target, |&i| key(u32::from(i))),
            Self::Wide(v) => v.binary_search_by_key(target, |&i| key(i)),
            Self::Identity(n) => {
                let (mut lo, mut hi) = (0, *n);
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    match key(mid as u32).cmp(target) {
                        std::cmp::Ordering::Less => lo = mid + 1,
                        std::cmp::Ordering::Greater => hi = mid,
                        std::cmp::Ordering::Equal => return Ok(mid),
                    }
                }
                Err(lo)
            }
        }
    }
}
enum NativeMovie { Mp4(Arc<Mp4Source>), Mkv(Arc<MkvSource>) }
impl NativeMovie {
    fn count(&self)->usize{match self{Self::Mp4(m)=>m.native_video_track().unwrap().samples.len(),Self::Mkv(m)=>m.native_video_count()}}
    fn time(&self,i:usize)->Option<Tick>{match self{Self::Mp4(m)=>{let t=m.native_video_track()?;Some(Tick::from_rational(t.presentation_pts(i)?,1,i64::from(t.timescale)))},Self::Mkv(m)=>Some(m.native_video_time(i))}}
    fn raw(&self,i:usize)->i64{match self{Self::Mp4(m)=>m.native_video_track().unwrap().samples[i].pts,Self::Mkv(m)=>m.native_video_pts(i)}}
    fn sync(&self,i:usize)->usize{match self{Self::Mp4(m)=>m.native_video_track().unwrap().sync_sample_before(i),Self::Mkv(m)=>m.native_video_sync(i)}}
    fn packet(&self,i:usize)->Result<Vec<u8>,String>{match self{Self::Mp4(m)=>m.native_video_sample(i).map_err(|e|e.to_string()),Self::Mkv(m)=>m.native_video_packet(i).map_err(|e|e.to_string())}}
}
fn native_mkv_enabled()->bool{std::env::var("HYPERMEDIA_TEST_LOCAL_NV12_MKV_AVC").as_deref()==Ok("1")}
fn probe_row(row: &str) {
    use std::io::Write;
    if let Some(path)=std::env::var_os("HYPERMEDIA_REAL_TRACE")
        && let Ok(mut f)=std::fs::OpenOptions::new().append(true).create(true).open(path) {
        let _=writeln!(f,"{row}");
    }
}

fn nv12_hd_enabled()->bool{std::env::var_os("HYPERMEDIA_TEST_LOCAL_NV12_HD").as_deref()==Some(std::ffi::OsStr::new("1"))}
fn p010_hd_enabled(media:&crate::Media)->bool{
    match std::env::var("HYPERMEDIA_TEST_LOCAL_P010_HD").as_deref(){
        Ok("1")=>true,
        Ok("0")=>false,
        _=>media.info().video.as_ref().is_some_and(|v|{
            let fps=v.frame_rate.as_f64();
            fps.is_finite() && ((29.96..=30.01).contains(&fps) || (59.93..=60.0).contains(&fps))
        }),
    }
}
impl LocalP010 {
    pub fn open(path:&Path,viewport:Arc<AtomicU64>)->Result<Self,String>{
        if !path.extension().and_then(|s|s.to_str()).is_some_and(|s|s.eq_ignore_ascii_case("mp4") || native_mkv_enabled() && s.eq_ignore_ascii_case("mkv")){
            return Err("expected supported local video".into())
        }
        let media=crate::open(path).map_err(|e|e.to_string())?;
        Self::from_media(&media,viewport)
    }
    pub fn eligible(media:&crate::Media)->bool{
        if native_mkv_enabled() && media.indexed_mkv().is_some_and(|m|m.native_avc_entry().is_some()) {return std::env::var("HYPERMEDIA_TEST_LOCAL_NV12_H264").as_deref()==Ok("1");}
        let Some(movie)=media.indexed_mp4() else{return false;};
        let Some(t)=movie.native_video_track() else{return false;};
        let Some(info)=t.entries.first().and_then(media_foundation::stream_info) else{return false;};
        match info {
            StreamInfo::Nal(n) if n.codec==NalCodec::Hevc => n.bit_depth_luma==10 && n.bit_depth_chroma==10 && n.chroma_format_idc==1 && !n.interlaced && n.par==(1,1) && n.color==filmcraft_color::ColorInfo::REC709 && (matches!(n.crop,(0,0,1920,1080)|(0,0,2560,1440)|(0,0,3840,2160))||n.crop==(0,0,1280,720)&&p010_hd_enabled(media)),
            StreamInfo::Nal(n) if n.codec==NalCodec::H264=>std::env::var("HYPERMEDIA_TEST_LOCAL_NV12_H264").as_deref()==Ok("1"),
            StreamInfo::Frame(f) if f.codec==FrameCodec::Av1=>std::env::var("HYPERMEDIA_TEST_LOCAL_NV12_AV1").as_deref()==Ok("1"),
            StreamInfo::Frame(f) if f.codec==FrameCodec::Vp9=>std::env::var("HYPERMEDIA_TEST_LOCAL_NV12_VP9").as_deref()==Ok("1"),
            _=>false,
        }
    }
    pub fn from_media(media:&crate::Media,viewport:Arc<AtomicU64>)->Result<Self,String>{
        let startup=crate::diagnostics::timer();
        if native_mkv_enabled() && let Some(movie)=media.indexed_mkv() {return Self::from_mkv(movie,viewport,startup); }
        let movie=media.indexed_mp4().ok_or("no parsed local MP4")?;
        let t=movie.native_video_track().ok_or("no track")?;
        let identity=[1<<16,0,0,0,1<<16,0,0,0,1<<30];
        if t.timescale==0 || t.samples.is_empty() || t.samples.len()>2_000_000 || t.entries.len()!=1
            || t.samples.iter().any(|f|f.description_index!=1)
            || t.matrix!=identity || t.edits.len()>1
            || t.edits.iter().any(|e|e.media_rate!=(1<<16)||e.media_time<0)
        {return Err("unsupported MP4 timeline or transform".into())}
        let info=media_foundation::stream_info(&t.entries[0]).ok_or("no decoder configuration")?;
        let bits=match &info {
            StreamInfo::Nal(n) if n.codec==NalCodec::Hevc && n.bit_depth_luma==10=>10,
            StreamInfo::Nal(n) if n.codec==NalCodec::H264 && n.bit_depth_luma==8
                && n.bit_depth_chroma==8 && n.chroma_format_idc==1 && !n.interlaced
                && (n.crop==(0,0,1920,1080)||n.crop==(0,0,1280,720)&&nv12_hd_enabled())
                && std::env::var("HYPERMEDIA_TEST_LOCAL_NV12_H264").as_deref()==Ok("1")=>8,
            StreamInfo::Frame(f) if matches!(f.codec,FrameCodec::Av1|FrameCodec::Vp9) && f.profile==0
                && f.bit_depth==8 && !f.mono && f.subsampling==(1,1)
                && (f.size==(1920,1080)||f.size==(1280,720)&&nv12_hd_enabled())
                && (f.codec==FrameCodec::Av1 && f.color==Some(filmcraft_color::ColorInfo::REC709) || f.codec==FrameCodec::Vp9 && movie.native_video_sample(0).ok().and_then(|p|f.picture_params(&p)).is_some_and(|p|p.size==f.size && p.bit_depth==8 && p.subsampling==(1,1) && p.color==filmcraft_color::ColorInfo::REC709))
                && (f.codec==FrameCodec::Av1 && std::env::var("HYPERMEDIA_TEST_LOCAL_NV12_AV1").as_deref()==Ok("1") || f.codec==FrameCodec::Vp9 && std::env::var("HYPERMEDIA_TEST_LOCAL_NV12_VP9").as_deref()==Ok("1"))=>8,
            _=>return Err("unsupported native codec or bit-depth".into()),
        };
        let mut decoder=MfDecoder::new(info)?;
        let size=decoder.native_rec709_size(bits).ok_or("require progressive native SDR Rec.709")?;
        if (bits==10 && size!=(3840,2160) && !(size==(1920,1080)
            && std::env::var("HYPERMEDIA_TEST_LOCAL_P010_FHD").as_deref()!=Ok("0")) && !(size==(2560,1440) && std::env::var("HYPERMEDIA_TEST_LOCAL_P010_QHD").as_deref()==Ok("1")) && !(size==(1280,720)&&p010_hd_enabled(media)))
            || (bits==8 && size!=(1920,1080) && !(size==(1280,720)&&nv12_hd_enabled())) {
            return Err("native playback is not enabled for this size".into());
        }
        // Smaller archives are opt-in and only for Full HD. Set once per
        // decoder/device; 4K retains the tested sixteen-frame window.
        let history_len=if bits==10 && size==(1920,1080)
            && std::env::var("HYPERMEDIA_TEST_FHD_HISTORY_10").as_deref()==Ok("1") {10} else {16};
        decoder.set_history(history_len);
        // Exact timestamp validation is unchanged; omit the table for an
        // already ordered track, and compact short reordered sample indices.
        let presentation=|i:u32|t.presentation_pts(i as usize);
        let sorted=PresentationOrder::new(t.samples.len(),presentation).map_err(str::to_owned)?;
        if sorted.first().and_then(presentation)!=Some(0) {
            return Err("trimmed first picture requires CPU fallback".into());
        }
        // Player retains the index allocation count for on-demand diagnostics.
        let first=t.sync_sample_before(0);
        let packet=movie.native_video_sample(first).map_err(|e|e.to_string())?;
        if first!=0 || !decoder.verified_restart(&packet){return Err("first sample is not valid IDR".into());}
        if let Some(t)=startup{crate::diagnostics::since("video.native_open_total",t);}
        Ok(Self{movie:NativeMovie::Mp4(movie),decoder,viewport,sorted,size,bits,history_len,next:0,fed:false,drained:false,startup_reported:false})
    }
    fn from_mkv(movie:Arc<MkvSource>,viewport:Arc<AtomicU64>,startup:Option<std::time::Instant>)->Result<Self,String>{
        let entry=movie.native_avc_entry().ok_or("unsupported native Matroska geometry or timeline")?;
        let info=media_foundation::stream_info(entry).ok_or("no decoder configuration")?;
        if !matches!(&info,StreamInfo::Nal(n) if n.codec==NalCodec::H264 && n.bit_depth_luma==8 && n.bit_depth_chroma==8 && n.chroma_format_idc==1 && !n.interlaced && (n.crop==(0,0,1920,1080)||n.crop==(0,0,1280,720)&&nv12_hd_enabled())) || std::env::var("HYPERMEDIA_TEST_LOCAL_NV12_H264").as_deref()!=Ok("1"){return Err("unsupported native Matroska AVC".into());}
        let mut decoder=MfDecoder::new(info)?;
        let size=decoder.native_rec709_size(8).ok_or("require progressive native SDR Rec.709")?;
        if size!=(1920,1080) && !(size==(1280,720)&&nv12_hd_enabled()){return Err("unsupported native Matroska size".into());}
        let movie=NativeMovie::Mkv(movie);
        let sorted=PresentationOrder::new(movie.count(),|i|movie.time(i as usize)).map_err(|_|"ambiguous Matroska timeline".to_owned())?;
        if sorted.first().and_then(|i|movie.time(i as usize))!=Some(Tick::ZERO){return Err("ambiguous Matroska timeline".into());}
        if movie.sync(0)!=0 || !decoder.verified_restart(&movie.packet(0)?){return Err("first Matroska sample is not valid IDR".into());}
        // Player retains the index allocation count for on-demand diagnostics.
        decoder.set_history(16);
        if let Some(t)=startup{crate::diagnostics::since("video.native_open_total",t);}
        Ok(Self{movie,decoder,viewport,sorted,size,bits:8,history_len:16,next:0,fed:false,drained:false,startup_reported:false})
    }
    fn indexed_ordinal(&self,pts:Tick)->Result<usize,String>{
        let result=match &self.movie {
            NativeMovie::Mp4(m)=>{
                let track=m.native_video_track().ok_or("no track")?;
                let scale=i64::from(track.timescale);
                let p=pts.to_rational_round(1,scale);
                if Tick::from_rational(p,1,scale)!=pts{return Err("not exact indexed time".into());}
                self.sorted.find(&Some(p),|i|track.presentation_pts(i as usize))
            }
            NativeMovie::Mkv(m)=>self.sorted.find(&pts,|i|m.native_video_time(i as usize)),
        };
        result.map_err(|_|"sample not indexed".into())
    }
    fn get(&mut self,pts:Tick)->Result<VideoSurface,String>{
        static PROFILE:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
        let profile=*PROFILE.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_SEEK_STAGE_PROFILE").as_deref()==Some(std::ffi::OsStr::new("1")));
        let started=profile.then(std::time::Instant::now);
        let profile_before=self.decoder.timings();
        let mut reset_measure=None;
        let startup=(!self.startup_reported).then(crate::diagnostics::timer).flatten();
        let ready=std::time::Instant::now()+std::time::Duration::from_millis(400);
        let bits=loop {
            let packed=self.viewport.load(Ordering::Acquire);
            if packed!=0 || std::time::Instant::now()>=ready{break packed;}
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        if let Some(t)=startup{crate::diagnostics::since("video.native_first_viewport_wait",t);}
        let decode=(!self.startup_reported).then(crate::diagnostics::timer).flatten();
        let(w,h)=((bits>>32) as u32,bits as u32);
        if w==0||h==0||w>4096||h>2304{return Err("native viewport missing or out of bounds".into())}
        let ordinal=self.indexed_ordinal(pts)?;
        let index=self.sorted.decode_index(ordinal) as usize;
        let raw=self.movie.raw(index);
        if !self.decoder.has_history_pts(raw){
            let reset=self.drained
                || self.decoder.latest_history().is_some_and(|last|last>raw)
                || self.fed && index.saturating_sub(self.next)>20;
            let mut verified_packet=None;
            let mut seek_skip_before=None;
            if reset{
                let begin=self.movie.sync(index);
                let packet=self.movie.packet(begin)?;
                if !self.decoder.verified_restart(&packet){return Err("seek target not in closed-IDR interval".into())}
                probe_row(&format!("native_reset,{},{},{},{}",pts.0,begin,index,self.next));
                let reset_start=profile.then(std::time::Instant::now);
                self.decoder.reset();
                if let Some(at)=reset_start{reset_measure=Some((begin,at.elapsed()));}
                let retain_from=self.movie.raw(self.sorted.decode_index(ordinal.saturating_sub(self.history_len-1)) as usize);
                self.decoder.probe_set_before(retain_from);
                if std::env::var("HYPERMEDIA_TEST_SKIP_DISPOSABLE_PREROLL").as_deref()!=Ok("0"){
                    seek_skip_before=Some(retain_from);
                }
                verified_packet=Some(packet);
                self.next=begin;
                self.drained=false;
            }
            while !self.decoder.has_history_pts(raw){
                if self.next==self.movie.count(){
                    if self.drained {return Err("exact picture absent after decode drain".into());}
                    self.drained=true;
                    if !self.decoder.flush().is_empty(){ return Err("native drain returned CPU frames".into()); }
                    continue;
                }
                let packet=match verified_packet.take(){
                    Some(packet)=>packet,
                    None=>self.movie.packet(self.next)?,
                };
                let sample_pts=self.movie.raw(self.next);
                // During an explicit seek only, skip samples already outside the exact retained
                // history whose NAL syntax proves they cannot be referenced by another picture.
                // The target, reference pictures, and all sixteen retained frames still decode.
                // Frame-coded AV1/VP9 conservatively return false from is_disposable.
                if seek_skip_before.is_some_and(|cutoff|sample_pts<cutoff) &&
                    self.decoder.is_disposable(&packet){
                    crate::diagnostics::count("video.native_seek_disposable_skipped",1);
                    self.next+=1;
                    continue;
                }
                let pictures=self.decoder.decode(&packet,sample_pts).map_err(|e|e.to_string())?;
                if !pictures.is_empty()||self.decoder.native_rec709_size(self.bits)!=Some(self.size){return Err("native picture format changed".into());}
                self.next+=1;
                self.fed=true;
            }
        }
        if let Some(t)=decode{crate::diagnostics::since("video.native_first_decode",t);}
        let paint=(!self.startup_reported).then(crate::diagnostics::timer).flatten();
        // Pressure is bounded. The caller remains on the same audio clock; this waits
        // only on the decode worker for existing scene leases, never on the UI thread.
        let until=std::time::Instant::now()+std::time::Duration::from_millis(24);
        loop{
            if let Some(mut surface)=self.decoder.paint_shared(raw,w,h).map_err(|e|e.to_string())?{
                surface.pts=pts;
                if let Some(t)=paint{crate::diagnostics::since("video.native_first_paint",t);}
                if let Some(t)=startup{crate::diagnostics::since("video.native_first_surface_total",t);}
                self.startup_reported=true;
                if let Some((begin,reset))=reset_measure && let Some(at)=started{
                    let after=self.decoder.timings();
                    probe_row(&format!("native_seek_profile,{},{},{},{:.4},{:.4},{:.4},{:.4},{}",pts.0,begin,index,
                        reset.as_secs_f64()*1000.,(after.decode-profile_before.decode).as_secs_f64()*1000.,(after.readback-profile_before.readback).as_secs_f64()*1000.,at.elapsed().as_secs_f64()*1000.,after.frames-profile_before.frames));
                }
                return Ok(surface)
            }
            if std::time::Instant::now()>=until{return Err("native presentation ring busy".into())}
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}
impl VideoSurfaceSource for LocalP010 {
    fn diagnostic_index_heap_bytes(&self)->usize{self.sorted.heap_bytes()}
    fn surface(&mut self,pts:Tick,generation:u64)->Option<VideoSurface>{
        match self.get(pts) {
            Ok(frame)=>Some(frame),
            Err(e)=>{
                crate::diagnostics::count("video.native_source_declined",1);
                if let Some((local,nonlocal))=self.decoder.memory(){
                  probe_row(&format!("native_decline,{generation},{},{local},{nonlocal},{}",pts.0,e.replace(['\n','\r',',']," ")));
                }else{
                  probe_row(&format!("native_decline,{generation},{},0,0,{}",pts.0,e.replace(['\n','\r',',']," ")));
                }
                log::debug!("native HEVC presentation declined: {e}");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests{
    #[test]
    fn ordered_timeline_uses_no_index_allocation() {
        let order=PresentationOrder::new(2_000_000,|i|Some(i64::from(i)*3)).unwrap();
        assert!(matches!(&order,PresentationOrder::Identity(2_000_000)));
        assert_eq!(order.first(),Some(0));
        assert_eq!(order.find(&Some(2_999_997),|i|Some(i64::from(i)*3)),Ok(999_999));
        assert_eq!(order.find(&Some(1),|i|Some(i64::from(i)*3)),Err(1));
        assert_eq!(order.decode_index(1_999_999),1_999_999);
    }
    #[test]
    fn reordered_timeline_matches_full_sort_and_lookup() {
        for len in [0usize,1,5,65536,65537,200000] {
            let time=|i:u32| if i%4==1 && (i as usize+1)<len {i+1} else if i%4==2 {i-1}else{i};
            let order=PresentationOrder::new(len,time).unwrap();
            let mut expected:Vec<u32>=(0..len as u32).collect();
            expected.sort_unstable_by_key(|&i|time(i));
            assert_eq!(order.len(),expected.len());
            assert_eq!(order.first(),expected.first().copied());
            if len>=5 && len<=65536 { assert!(matches!(&order,PresentationOrder::Compact(_))); }
            if len>65536 { assert!(matches!(&order,PresentationOrder::Wide(_))); }
            for (ordinal,&idx) in expected.iter().enumerate() {
                assert_eq!(order.decode_index(ordinal),idx);
                assert_eq!(order.find(&time(idx),time),Ok(ordinal));
            }
            assert_eq!(order.find(&(len as u32+2),time),Err(len));
        }
    }
    #[test]
    fn duplicate_and_missing_keys_keep_existing_order_validation() {
        assert!(PresentationOrder::new(3,|i|[0,1,1][i as usize]).is_err());
        assert!(PresentationOrder::new(3,|i|[2,0,2][i as usize]).is_err());
        let ordered=PresentationOrder::new(3,|i|[None,Some(0),Some(3)][i as usize]).unwrap();
        assert_eq!(ordered.first().and_then(|i|[None,Some(0),Some(3)][i as usize]),None);
        assert!(PresentationOrder::new(3,|i|[None,None,Some(3)][i as usize]).is_err());
    }

    use super::*;
#[test]
    #[ignore="real hardware seek and independent exact capture benchmark"]
    fn compare_seek_stages_and_exact_single_capture(){
        use std::hash::{Hash,Hasher};
        let path=std::env::var_os("HYPERMEDIA_P010_TEST_FIXTURE").expect("fixture");
        let media=crate::open(Path::new(&path)).unwrap();
        let timeline=media.presentation_index();
        let viewport=Arc::new(AtomicU64::new((832u64<<32)|468));
        let mut n=LocalP010::from_media(&media,viewport).unwrap();
        fn hash(p:&filmcraft_frame::PixelData)->u64{
            let mut h=std::collections::hash_map::DefaultHasher::new();
            match p{filmcraft_frame::PixelData::Yuv8{planes,..}=>planes.hash(&mut h),filmcraft_frame::PixelData::Yuv16{planes,bits,..}=>{bits.hash(&mut h);planes.hash(&mut h)},_=>panic!("not planar")}
            h.finish()
        }
        drop(n.get(timeline[0]).unwrap());
        for trial in 0..3 {for ord in [645,505,816,238,305,186] {
            if ord>=timeline.len(){continue;}
            let at=timeline[ord];
            let a=n.decoder.timings();let start=std::time::Instant::now();
            drop(n.get(at).unwrap());
            let elapsed=start.elapsed();let b=n.decoder.timings();
            let raw=n.movie.raw(n.sorted.decode_index(n.indexed_ordinal(at).unwrap()) as usize);
            let gpu=n.decoder.recall(raw).unwrap().unwrap();let gpu_hash=hash(&gpu.frame.data);
            let now=std::time::Instant::now();let cpu=media.exact_export_frame_at(at).unwrap();let cap=now.elapsed();
            let cpu_hash=hash(&cpu.planes);
            println!("SEEK_STAGE,{trial},{ord},{:.4},{:.4},{:.4},{:.4},{},{:016x},{:016x}",elapsed.as_secs_f64()*1000.,(b.decode-a.decode).as_secs_f64()*1000.,(b.readback-a.readback).as_secs_f64()*1000.,cap.as_secs_f64()*1000.,b.frames-a.frames,gpu_hash,cpu_hash);
        }}
    }
    #[test]
    #[ignore = "requires Windows hardware H.264 Matroska fixture"]
    fn native_mkv_exact_index_and_gpu_bytes() {
        let path=std::env::var_os("HYPERMEDIA_P010_TEST_FIXTURE").expect("provide isolated Matroska fixture");
        let media=crate::open(Path::new(&path)).unwrap();
        let timeline=media.presentation_index();
        assert!(timeline.len()>700);
        let viewport=Arc::new(AtomicU64::new((832u64<<32)|468));
        let mut n=LocalP010::from_media(&media,viewport).expect("guarded AVC Matroska");
        assert!(matches!(n.movie, NativeMovie::Mkv(_)));
        assert_eq!(timeline.len(),n.sorted.len());
        for (ordinal,&at) in timeline.iter().enumerate(){assert_eq!(n.indexed_ordinal(at).unwrap(),ordinal);assert_eq!(media.indexed_picture_at(at),Some(at));}
        for ordinal in [0,1,59,240,90,682,562,563] {
            let at=timeline[ordinal];
            drop(n.get(at).expect("exact Matroska picture"));
            let raw=n.movie.raw(n.sorted.decode_index(ordinal) as usize);
            n.decoder.compare_shared_yuv_planes(raw,&[n.size,(832,468),(831,469)]).expect("exact GPU surface bytes");
            println!("MKV native exact frame {ordinal} at {at:?}");
        }
    }

    #[test]
    #[ignore = "requires hardware packed P010 decode"]
    fn actual_packed_full_plane_fingerprint(){
        use std::hash::{Hash,Hasher};
        let p=std::env::var_os("HYPERMEDIA_P010_TEST_FIXTURE").expect("provide isolated fixture");
        let viewport=Arc::new(AtomicU64::new((832u64<<32)|468));
        let mut native=LocalP010::open(Path::new(&p),viewport).expect("supported isolated fixture");
        for frame in [0,1,59,240,90,682,562,563]{
            let pts=Tick::from_rational(frame,1,60);
            drop(native.get(pts).expect("exact shared surface"));
            let ordinal=native.indexed_ordinal(pts).unwrap();
            let raw=native.movie.raw(native.sorted.decode_index(ordinal) as usize);
            let decoded=native.decoder.recall(raw).unwrap().expect("packed frame recall");
            let mut fingerprint=std::collections::hash_map::DefaultHasher::new();
            if let filmcraft_frame::PixelData::Yuv16{planes,bits,..}=decoded.frame.data {
                assert_eq!(bits,10);
                for plane in planes {plane.hash(&mut fingerprint);}
            } else {panic!("expected exact 10-bit planar frame");}
            println!("PACKPLANES,{frame},{:016x}",fingerprint.finish());
        }
    }

    #[test]
    #[ignore = "requires real Windows native hardware decode"]
    fn native_seek_copy_batch_timing(){
        use std::hash::{Hash,Hasher};
        let p=std::env::var_os("HYPERMEDIA_P010_TEST_FIXTURE").expect("provide isolated fixture");
        let viewport=Arc::new(AtomicU64::new((832u64<<32)|468));
        let mut native=LocalP010::open(Path::new(&p),viewport).expect("supported isolated fixture");
        drop(native.get(Tick::ZERO).unwrap());
        for trial in 0..5 {
            for frame in [240,120,682,562,360,240,480,360] {
                let pts=Tick::from_rational(frame,1,60);
                let at=std::time::Instant::now();
                drop(native.get(pts).expect("exact shared surface"));
                let elapsed=at.elapsed().as_secs_f64()*1000.;
                let ordinal=native.indexed_ordinal(pts).unwrap();
                let raw=native.movie.raw(native.sorted.decode_index(ordinal) as usize);
                let pixels=native.decoder.paint(raw,832,468,true).expect("actual exact pixel readback");
                let mut hasher=std::collections::hash_map::DefaultHasher::new();
                pixels.hash(&mut hasher);
                println!("BATCH_SEEK,{trial},{frame},{elapsed:.4},{:016x}",hasher.finish());
            }
        }
    }

    #[test]
    #[ignore = "requires real Windows hardware decode and same-adapter YUV sharing"]
    fn packed_history_matches_all_p010_components(){
        let p=std::env::var_os("HYPERMEDIA_P010_TEST_FIXTURE").expect("provide isolated fixture");
        let viewport=Arc::new(AtomicU64::new((1152u64<<32)|648));
        let mut native=LocalP010::open(Path::new(&p),viewport).expect("supported isolated fixture");
        for frame in [0,1,59,240,90,682,562]{
            let pts=Tick::from_rational(frame,1,60);
            drop(native.get(pts).expect("exact native texture"));
            let ordinal=native.indexed_ordinal(pts).unwrap();
            let raw=native.movie.raw(native.sorted.decode_index(ordinal) as usize);
            native.decoder.prove_packed_p010(raw).expect("exact P010 history packing");
        }
    }

    #[test]
    #[ignore = "requires real Windows hardware decode and same-adapter YUV sharing"]
    fn shared_yuv_planes_match_every_pixel(){
        let p=std::env::var_os("HYPERMEDIA_P010_TEST_FIXTURE").expect("provide isolated fixture");
        let viewport=Arc::new(AtomicU64::new((1152u64<<32)|648));
        let mut native=LocalP010::open(Path::new(&p),viewport).expect("supported isolated fixture");
        let sizes=[native.size,(1152,648),(831,469)];
        for frame in [0,1,59,240,90,682,562]{
            let pts=Tick::from_rational(frame,1,60);
            drop(native.get(pts).expect("exact native texture"));
            let ordinal=native.indexed_ordinal(pts).unwrap();
            let raw=native.movie.raw(native.sorted.decode_index(ordinal) as usize);
            native.decoder.compare_shared_yuv_planes(raw,&sizes).expect("exact cross-device GPU output");
            println!("Shared YUV plane readback matched all bytes: frame {frame}, sizes {sizes:?}");
        }
    }

    #[test]
    #[ignore = "requires real Windows HEVC P010 hardware fixture"]
    fn exact_identity_shader_matches_every_pixel(){
        let p=std::env::var_os("HYPERMEDIA_P010_TEST_FIXTURE").expect("provide isolated fixture");
        let viewport=Arc::new(AtomicU64::new((1152u64<<32)|648));
        let mut native=LocalP010::open(Path::new(&p),viewport).expect("supported isolated HEVC fixture");
        let sizes=[native.size,(1152,648),(831,469),(1920,1080)];
        for frame in [0,1,59,90,240,360,240,241,682,562,563]{
            let pts=Tick::from_rational(frame,1,60);
            drop(native.get(pts).expect("exact native texture"));
            let ordinal=native.indexed_ordinal(pts).unwrap();
            let raw=native.movie.raw(native.sorted.decode_index(ordinal) as usize);
            native.decoder.compare_identity_shader(raw,&sizes).expect("exact GPU output");
            println!("all output bytes matched at frame {frame}, sizes {sizes:?}");
        }
    }
    #[test]
    #[ignore = "requires real Windows HEVC P010 hardware fixture"]
    fn real_main10_native_lease_at_an_exact_pts(){
        let p=std::env::var_os("HYPERMEDIA_P010_TEST_FIXTURE").expect("provide isolated fixture");
        let viewport=Arc::new(AtomicU64::new((1152u64<<32)|648));
        let mut native=LocalP010::open(Path::new(&p),viewport).expect("supported isolated HEVC fixture");
        for frame in [0,1,90,682,562,563] {
            let pts=Tick::from_rational(frame,1,60);
            let surface=native.get(pts).expect("exact native texture");
            assert_eq!((surface.width,surface.height,surface.pts),(1152,648,pts));
            assert_ne!(surface.adapter,(0,0));
            assert_ne!(surface.ready_key,0);
        }
    }
}

