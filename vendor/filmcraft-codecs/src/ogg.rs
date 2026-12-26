//! Ogg audio source (`filmcraft-ogg` demux): Ogg Opus with our Opus decoder and Ogg Vorbis with the
//! bootstrap Vorbis decoder.
//!
//! Opus (RFC 7845): packet positions come from granule positions and TOC durations
//! ([`filmcraft_ogg::OpusTiming`]); the pre-skip samples land before 0 and are never returned, the
//! final page's end trimming is applied, and random access decodes [`crate::audio::OPUS_PRE_ROLL`]
//! of preceding packets first (so a seek gives the same samples as continuous playback).
//!
//! Vorbis: decoded once when opened (audio files are small next to video), aligned to the granule
//! positions (leading samples before the first page's granule and samples after the last page's
//! granule are dropped).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_media::{AudioStreamInfo, FrameRequest, MediaError, MediaInfo, MediaKind, MediaSource, SharedSource};
use filmcraft_ogg::{Codec, OggFile, OpusTiming};
use filmcraft_time::Tick;

use crate::CodecError;
use crate::audio::{OPUS_PRE_ROLL, OPUS_RATE, PacketDecoder, read_resampled};

impl filmcraft_ogg::ByteSource for crate::Src {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.0.read_at(offset, buf)
    }
}

pub fn sniff(head: &[u8]) -> bool {
    filmcraft_ogg::sniff(head)
}

struct OpusState {
    decoder: Option<PacketDecoder>,
    packets: HashMap<usize, Arc<Vec<Vec<f32>>>>,
    order: std::collections::VecDeque<usize>,
    last_decoded: Option<usize>,
    history: crate::audio_checkpoint::History,
}

enum Kind {
    Opus {
        head: Box<filmcraft_opus::OpusHead>,
        timing: OpusTiming,
        state: Mutex<OpusState>,
    },
    VorbisIndexed(VorbisIndexed),
    /// Fully decoded planar samples.
    Pcm {
        rate: u32,
        samples: Vec<Vec<f32>>,
    },
}

pub struct OggSource {
    info: MediaInfo,
    bytes: crate::Src,
    file: OggFile,
    stream: usize,
    kind: Kind,
}

impl OggSource {
    pub fn open(name: &str, bytes: Arc<[u8]>) -> crate::Result<Self> {
        Self::open_reader(name, Arc::new(filmcraft_media::reader::MemReader(bytes)))
    }

    pub fn open_reader(name: &str, reader: filmcraft_media::SharedReader) -> crate::Result<Self> {
        let bytes = crate::Src(reader);
        let file = filmcraft_ogg::open(&bytes).map_err(|e| CodecError::Container(e.to_string()))?;
        for w in &file.warnings {
            log::warn!("{name}: {w}");
        }
        let stream = file
            .streams
            .iter()
            .position(|s| matches!(s.codec, Codec::Opus | Codec::Vorbis) && !s.packets.is_empty())
            .ok_or_else(|| CodecError::Unsupported("Ogg: no Opus or Vorbis stream".into()))?;
        let st = &file.streams[stream];
        let (kind, rate, channels, codec) = match st.codec {
            Codec::Opus => {
                let head = filmcraft_opus::OpusHead::parse(&st.headers[0]).map_err(|e| CodecError::Unsupported(format!("Opus: {e}")))?;
                let timing = OpusTiming::of(st, head.pre_skip as u32);
                let channels = head.channels as u32;
                (
                    Kind::Opus {
                        head: Box::new(head),
                        timing,
                        state: Mutex::new(OpusState { decoder: None, packets: HashMap::new(), order: Default::default(), last_decoded: None, history: Default::default() }),
                    },
                    OPUS_RATE,
                    channels,
                    "Opus",
                )
            }
            _ => {
                static INDEXED:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
                let indexed=if *INDEXED.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_AUDIO_VORBIS_INDEX").as_deref()!=Some(std::ffi::OsStr::new("0"))){
                    VorbisIndexed::try_open(&file,&bytes,stream).unwrap_or_else(|e|{log::warn!("Vorbis index unavailable: {e}");None})
                }else{None};
                if let Some(index)=indexed {
                    let (rate,ch)=(index.rate,index.ch as u32);
                    if std::env::var_os("HYPERMEDIA_TEST_CODEC_TRACE").is_some(){eprintln!("codec-route: rusty-vorbis-indexed");}
                    (Kind::VorbisIndexed(index),rate,ch,"Vorbis")
                }else{
                    let (rate,samples)=decode_vorbis(&file,&bytes,stream)?;
                    let ch=samples.len() as u32;
                    (Kind::Pcm {rate,samples},rate,ch,"Vorbis")
                }
            }
        };
        let frames = match &kind {
            Kind::Opus { timing, .. } => timing.total,
            Kind::Pcm { samples, .. } => samples.first().map_or(0, Vec::len) as i64,
            Kind::VorbisIndexed(index) => index.count as i64,
        };
        let info = MediaInfo {
            name: name.to_string(),
            kind: MediaKind::AudioOnly,
            duration: Tick::from_units(frames, rate as i64),
            video: None,
            audio_streams: vec![AudioStreamInfo { sample_rate: rate, channels: channels.max(1), codec: codec.into(), bits_per_sample: None }],
            container: "Ogg".into(),
            start_timecode: None,
            file_size: Some(bytes.0.len()),
        };
        Ok(Self { info, bytes, file, stream, kind })
    }

    /// The demuxed file.
    pub fn file(&self) -> &OggFile {
        &self.file
    }

    fn opus_packet(&self, st: &mut OpusState, head: &filmcraft_opus::OpusHead, timing: &OpusTiming, i: usize) -> crate::Result<Arc<Vec<Vec<f32>>>> {
        if let Some(p) = st.packets.get(&i) {
            return Ok(p.clone());
        }
        if let Some(p) = st.history.restore(i)? { return Ok(p); }
        let read = |k: usize| self.file.read_packet(&self.bytes, self.stream, k).map_err(|e| CodecError::Container(e.to_string()));
        if st.decoder.is_none() {
            st.decoder = Some(PacketDecoder::opus(head.clone())?);
        }
        // Non-sequential access: reset and decode the pre-roll (RFC 7845 §4.6; see OPUS_PRE_ROLL).
        let reset = st.last_decoded.is_none_or(|l| l + 1 != i);
        if reset {
            let d = st.decoder.as_mut().ok_or_else(|| CodecError::Decode("no audio decoder".into()))?;
            d.reset();
            let from = timing.starts.partition_point(|&x| x <= timing.starts[i] - OPUS_PRE_ROLL as i64).saturating_sub(1);
            for j in from..i {
                if let Ok(prev) = read(j) {
                    let _ = d.decode(&prev, 0);
                }
            }
        }
        let data = read(i)?;
        let default_opus = crate::audio_checkpoint::common_opus_default(head.channels,head.mapping_family);
        let tuned=crate::audio_checkpoint::tuned_ogg_opus_group(head.channels,head.mapping_family);
        let replay = if tuned.is_some() || default_opus || crate::audio_checkpoint::opus_enabled() {
            let decoder = st.decoder.as_ref().ok_or_else(|| CodecError::Decode("no audio decoder".into()))?;
            if let Some(group)=tuned {st.history.record_tuned(i,0,&data,decoder,reset,false,group)} else {if default_opus && decoder.is_fast_opus() && default_fast_opus_group(){st.history.record_tuned(i,0,&data,decoder,reset,false,192)}else{st.history.record_common_opus(i, 0, &data, decoder, reset, default_opus)}}
        } else { None };
        let r = st.decoder.as_mut().ok_or_else(|| CodecError::Decode("no audio decoder".into()))?.decode(&data, 0);
        if r.is_ok() { st.history.commit(i, replay); }
        st.last_decoded = Some(i);
        let p = Arc::new(r.unwrap_or_default());
        st.packets.insert(i, p.clone());
        st.order.push_back(i);
        let hot_limit=if tuned.is_some(){8}else{crate::audio_checkpoint::hot_limit_for(default_opus)};
        if (tuned.is_some() || default_opus || crate::audio_checkpoint::opus_enabled()) && st.order.len() > hot_limit {
            let cold = st.order[st.order.len() - hot_limit - 1];
            if st.history.cold_ready(cold) { st.packets.remove(&cold); }
        }
        if st.order.len() > 2048 {
            if let Some(old) = st.order.pop_front() { st.packets.remove(&old); st.history.remove(old); }
        }
        Ok(p)
    }
}

/// Decode a Vorbis stream fully, aligned to its granule positions.
fn decode_vorbis(file: &OggFile, bytes: &crate::Src, s: usize) -> crate::Result<(u32, Vec<Vec<f32>>)> {
    decode_vorbis_backend(file, bytes, s, true).or_else(|_| decode_vorbis_backend(file, bytes, s, false))
}

fn decode_vorbis_backend(file: &OggFile, bytes: &crate::Src, s: usize, allow_fast: bool) -> crate::Result<(u32, Vec<Vec<f32>>)> {
    let st = &file.streams[s];
    if st.headers.len() < 3 {
        return Err(CodecError::Decode("Vorbis: missing header packets".into()));
    }
    let vi = filmcraft_ogg::VorbisInfo::parse(&st.headers[0]).ok_or_else(|| CodecError::Decode("Vorbis: bad identification header".into()))?;
    let mut dec = PacketDecoder::vorbis_ogg(&st.headers, vi.sample_rate, allow_fast)?;
    let ch = vi.channels.max(1) as usize;
    let mut out: Vec<Vec<f32>> = vec![Vec::new(); ch];
    let mut lead: Option<i64> = None;
    for (i, p) in st.packets.iter().enumerate() {
        let data = file.read_packet(bytes, s, i).map_err(|e| CodecError::Container(e.to_string()))?;
        let decoded=dec.decode_owned(data,0);
        if dec.is_fast_vorbis() && decoded.is_err() { return Err(CodecError::Decode("fast Vorbis packet failed; replay using baseline".into())); }
        if let Ok(pcm) = decoded {
            for (c, o) in out.iter_mut().enumerate() {
                if let Some(src) = pcm.get(c) {
                    o.extend_from_slice(src);
                }
            }
        }
        if lead.is_none()
            && let Some(g) = p.granule
        {
            // samples decoded through the first granule page beyond its granule precede time 0
            lead = Some((out[0].len() as i64 - g).max(0));
        }
    }
    let lead = lead.unwrap_or(0) as usize;
    for o in &mut out {
        o.drain(..lead.min(o.len()));
    }
    if st.saw_eos
        && let Some(g) = st.last_granule
    {
        for o in &mut out {
            o.truncate(g.max(0) as usize);
        }
    }
    Ok((vi.sample_rate, out))
}

// Exact indexed Vorbis experiment. The initial decode records the original
// granule alignment and lengths; subsequent access reconstructs one lapped
// packet from its predecessor. Invalid streams fall back to the old PCM path.
struct VorbisSpan { packet: usize, start: usize, len: usize }
struct VorbisWindow {
    decoder: PacketDecoder,
    last: Option<usize>,
    hot: std::collections::VecDeque<(usize, Arc<Vec<Vec<f32>>>)>,
}
struct VorbisIndexed {
    rate: u32,
    ch: usize,
    count: usize,
    lead: usize,
    spans: Vec<VorbisSpan>,
    window: Mutex<VorbisWindow>,
    fallback: Mutex<Option<(u32,Vec<Vec<f32>>)>>,
}
impl VorbisIndexed {
    fn try_open(file: &OggFile, bytes: &crate::Src, stream: usize) -> crate::Result<Option<Self>> {
            let st=&file.streams[stream];
        if st.headers.len()<3 {return Ok(None)}
        let Some(vi)=filmcraft_ogg::VorbisInfo::parse(&st.headers[0]) else{return Ok(None)};
        let mut dec=PacketDecoder::vorbis_ogg(&st.headers,vi.sample_rate,true)?;
        if !dec.is_fast_vorbis(){return Ok(None)}
        let ch=vi.channels.max(1) as usize;
        let mut raw=0usize;
        let mut lead=None;
        let mut spans=Vec::new();
        let header_index=std::env::var_os("HYPERMEDIA_TEST_VORBIS_HEADER_INDEX").as_deref()!=Some(std::ffi::OsStr::new("0"));
        for (i,p) in st.packets.iter().enumerate() {
            let data=file.read_packet(bytes,stream,i).map_err(|e|CodecError::Container(e.to_string()))?;
            let n = if header_index && let Some(n)=dec.fast_vorbis_packet_frames(&data) {
                let Ok(n)=n else{return Ok(None)};
                if i==0 {0} else {n}
            } else {
                let Ok(pcm)=dec.decode_owned(data,0) else{return Ok(None)};
                if pcm.len()!=ch || pcm.iter().any(|s|s.len()!=pcm[0].len()){return Ok(None)}
                pcm[0].len()
            };
            if n!=0 {
                spans.push(VorbisSpan{packet:i,start:raw,len:n});
                raw=raw.checked_add(n).ok_or_else(||CodecError::Decode("Vorbis sample count overflow".into()))?;
            }
            if lead.is_none() && let Some(g)=p.granule {
                lead=Some((raw as i64-g).max(0) as usize);
            }
        }
        let lead=lead.unwrap_or(0).min(raw);
        let mut count=raw-lead;
        if st.saw_eos && let Some(g)=st.last_granule {count=count.min(g.max(0) as usize);}
        dec.reset();
        Ok(Some(Self{rate:vi.sample_rate,ch,count,lead,spans,window:Mutex::new(VorbisWindow{decoder:dec,last:None,hot:Default::default()}),fallback:Mutex::new(None)}))
    }
    fn packet(&self,source:&OggSource,w:&mut VorbisWindow,i:usize)->crate::Result<Arc<Vec<Vec<f32>>>> {
        if let Some((_,pcm))=w.hot.iter().find(|(n,_)|*n==i){return Ok(pcm.clone())}
        let read=|k|source.file.read_packet(&source.bytes,source.stream,k).map_err(|e|CodecError::Container(e.to_string()));
        if w.last.is_none_or(|l|l+1!=i) {
            w.decoder.reset();
            if i>0 {let prev=read(i-1)?;let _=w.decoder.decode_owned(prev,0)?;}
        }
        let pcm=Arc::new(w.decoder.decode_owned(read(i)?,0)?);
        w.last=Some(i);
        w.hot.push_back((i,pcm.clone()));
        if w.hot.len()>8 {w.hot.pop_front();}
        Ok(pcm)
    }
    fn read(&self,source:&OggSource,start:i64,frames:usize,rate:u32)->Result<AudioBuffer,MediaError>{
        if frames==0||rate==0||self.count==0{return Ok(AudioBuffer::silence(rate,self.ch,frames))}
        let ratio=self.rate as f64/rate as f64;
        let last=start.checked_add((frames-1) as i64).ok_or_else(||MediaError::Decode("audio request overflow".into()))?;
        let first_pos=start as f64*ratio;let last_pos=last as f64*ratio;
        if last_pos<0.0||first_pos>=self.count as f64{return Ok(AudioBuffer::silence(rate,self.ch,frames))}
        let lo=first_pos.max(0.0).floor() as usize;
        let hi=(last_pos.floor() as usize).saturating_add(1).min(self.count-1);
        let raw_lo=lo+self.lead;let raw_hi=hi+self.lead;
        let mut samples=vec![vec![0.0;hi-lo+1];self.ch];
        let first=self.spans.partition_point(|s|s.start.saturating_add(s.len)<=raw_lo);
        let mut w=self.window.lock().unwrap_or_else(|e|e.into_inner());
        for span in &self.spans[first..] {
            if span.start>raw_hi{break}
            let pcm=self.packet(source,&mut w,span.packet).map_err(MediaError::from)?;
            if pcm.len()!=self.ch||pcm.iter().any(|s|s.len()!=span.len){return Err(MediaError::Decode("Vorbis index mismatch".into()))}
            let a=span.start.max(raw_lo);let b=span.start.saturating_add(span.len).min(raw_hi+1);
            for (dst,src) in samples.iter_mut().zip(pcm.iter()){dst[a-raw_lo..b-raw_lo].copy_from_slice(&src[a-span.start..b-span.start]);}
        }
        drop(w);
        if crate::audio_memory::indexed_window_inplace(rate,self.rate,start,frames,lo,self.count) {return Ok(crate::audio_memory::finish_indexed_window(samples,rate,frames))}
        let mut out=AudioBuffer::silence(rate,self.ch,frames);
        for i in 0..frames {
            let pos=(start+i as i64) as f64*ratio;if pos<0.0{continue}
            let i0=pos.floor() as usize;if i0>=self.count{break}
            let f=(pos-i0 as f64) as f32;
            for (c,s) in samples.iter().enumerate(){let a=s[i0-lo];let b=s.get(i0-lo+1).copied().unwrap_or(a);out.channels[c][i]=a+(b-a)*f;}
        }
        Ok(out)
    }
}
fn default_fast_opus_group()->bool {
    static DEFAULT:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
    *DEFAULT.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_AUDIO_CHECKPOINT_GROUP").is_none())
}
fn opus_span_copy_enabled(channels: usize, family: u8)->bool {
    static DISABLED:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
    family==1 && matches!(channels,6|8) && !*DISABLED.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_OGG_OPUS_SPAN_COPY_OFF").as_deref()==Some(std::ffi::OsStr::new("1")))
}
impl MediaSource for OggSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn video_frame(&self, _req: FrameRequest) -> Result<Arc<VideoFrame>, MediaError> {
        Err(MediaError::NoStream("video"))
    }

    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer, MediaError> {
        let (head, timing, state) = match &self.kind {
            Kind::Pcm { rate, samples } => return Ok(read_resampled(samples, *rate, start, frames, sample_rate)),
            Kind::VorbisIndexed(index) => {
                let mut fallback=index.fallback.lock().unwrap_or_else(|e|e.into_inner());
                if let Some((rate,samples))=fallback.as_ref(){return Ok(read_resampled(samples,*rate,start,frames,sample_rate))}
                match index.read(self,start,frames,sample_rate) {
                    Ok(buf)=>return Ok(buf),
                    Err(e)=>{
                        log::warn!("Vorbis indexed packet invalid; reverting to baseline: {e}");
                        if std::env::var_os("HYPERMEDIA_TEST_CODEC_TRACE").is_some(){eprintln!("codec-route: vorbis-baseline-fallback");}
                        let (rate,samples)=decode_vorbis_backend(&self.file,&self.bytes,self.stream,false).map_err(MediaError::from)?;
                        let buf=read_resampled(&samples,rate,start,frames,sample_rate);
                        *fallback=Some((rate,samples));return Ok(buf)
                    }
                }
            },
            Kind::Opus { head, timing, state } => (head, timing, state),
        };
        let ch = head.channels.max(1);
        let span_copy = opus_span_copy_enabled(head.channels, head.mapping_family);
        let ratio = OPUS_RATE as f64 / sample_rate as f64;
        let exact = sample_rate == OPUS_RATE;
        let s0 = if exact { start } else { (start as f64 * ratio).floor() as i64 };
        let need = if exact { frames as i64 } else { (frames as f64 * ratio).ceil() as i64 + 2 };
        let mut src: Vec<Vec<f32>> = vec![vec![0.0; need.max(0) as usize]; ch];
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        let n = timing.starts.len();
        let mut i = timing.starts.partition_point(|&x| x <= s0.max(0)).saturating_sub(1);
        while i < n {
            let pk_start = timing.starts[i];
            if pk_start >= s0 + need || pk_start >= timing.total {
                break;
            }
            let pk = self.opus_packet(&mut st, head, timing, i)?;
            for (c, dst) in src.iter_mut().enumerate() {
                let Some(chan) = pk.get(c.min(pk.len().saturating_sub(1))) else { continue };
                if span_copy
                    && let Some(first) = 0i64.checked_sub(pk_start)
                    && let Some(last) = timing.total.checked_sub(pk_start)
                {
                    let lo=usize::try_from(first.max(0)).unwrap_or(usize::MAX).min(chan.len());
                    let hi=usize::try_from(last.max(0)).unwrap_or(usize::MAX).min(chan.len());
                    if lo<hi && let Some(clip_start)=pk_start.checked_add(lo as i64) {
                        crate::audio_memory::copy_span(dst,&chan[lo..hi],clip_start,s0);
                    }
                    continue;
                }
                for (k, v) in chan.iter().enumerate() {
                    let pos = pk_start + k as i64;
                    // before 0: pre-skip; at or after total: end trimming
                    if pos < 0 || pos >= timing.total {
                        continue;
                    }
                    let at = pos - s0;
                    if at >= 0 && (at as usize) < dst.len() {
                        dst[at as usize] = *v;
                    }
                }
            }
            i += 1;
        }
        drop(st);
        if exact && span_copy { return Ok(AudioBuffer{sample_rate,channels:src}); }
        let mut out = AudioBuffer::silence(sample_rate, ch, frames);
        if exact {
            out.channels = src;
            return Ok(out);
        }
        let frac = s0 as f64 - start as f64 * ratio;
        for k in 0..frames {
            let pos = k as f64 * ratio - frac;
            let i0 = pos.floor().max(0.0) as usize;
            let f = (pos - i0 as f64) as f32;
            for c in 0..ch {
                let a = src[c].get(i0).copied().unwrap_or(0.0);
                let b = src[c].get(i0 + 1).copied().unwrap_or(a);
                out.channels[c][k] = a + (b - a) * f;
            }
        }
        Ok(out)
    }
}

/// Ogg Opus / Vorbis; other Ogg codecs (FLAC) fall through to the bootstrap audio opener.
fn handles(head: &[u8]) -> bool {
    sniff(head) && (head.windows(8).any(|w| w == b"OpusHead") || head.windows(7).any(|w| w == b"\x01vorbis"))
}

pub fn opener(name: &str, bytes: Arc<[u8]>) -> Option<Result<SharedSource, MediaError>> {
    if !handles(&bytes[..bytes.len().min(4096)]) {
        return None;
    }
    Some(OggSource::open(name, bytes).map(|s| Arc::new(s) as SharedSource).map_err(Into::into))
}

/// [`filmcraft_media::ReaderOpener`] for Ogg Opus / Vorbis.
pub fn reader_opener(name: &str, head: &[u8], reader: &filmcraft_media::SharedReader) -> Option<Result<SharedSource, MediaError>> {
    if !handles(&head[..head.len().min(4096)]) {
        return None;
    }
    Some(OggSource::open_reader(name, reader.clone()).map(|s| Arc::new(s) as SharedSource).map_err(Into::into))
}


