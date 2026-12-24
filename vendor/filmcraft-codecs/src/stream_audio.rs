//! Bounded playback of standalone FLAC, MP3 and guarded PCM WAV/AIFF through Symphonia.
use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_media::{
    AudioStreamInfo, FrameRequest, MediaError, MediaInfo, MediaKind, MediaSource, Result,
    SharedReader, SharedSource,
};
use filmcraft_time::Tick;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{
    CODEC_TYPE_FLAC, CODEC_TYPE_MP3, CODEC_TYPE_PCM_S16LE, CODEC_TYPE_PCM_S24LE,
    CODEC_TYPE_PCM_S32LE, CODEC_TYPE_PCM_F32LE, CODEC_TYPE_PCM_S16BE,
    CODEC_TYPE_PCM_S24BE, CODEC_TYPE_PCM_S32BE, Decoder, DecoderOptions,
};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource as SymphoniaSource, MediaSourceStream};
use symphonia::core::meta::{Limit, MetadataOptions};
use symphonia::core::probe::Hint;

const WINDOW_PACKETS: usize = 3;
const READ_BYTES: usize = 64 * 1024;
const MAX_BLOCK_FRAMES: usize = 65_535;
const MAX_AUDIO_OUTPUT_SAMPLES: usize = 8 * 1024 * 1024;

struct Input {
    reader: SharedReader,
    prefix: Vec<u8>,
    data_offset: u64,
    len: u64,
    pos: u64,
}

impl Read for Input {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let prefix_len = self.prefix.len() as u64;
        if self.pos < prefix_len {
            let start = self.pos as usize;
            let n = (self.prefix.len() - start).min(out.len());
            out[..n].copy_from_slice(&self.prefix[start..start + n]);
            self.pos += n as u64;
            return Ok(n);
        }
        let amount = self
            .len
            .saturating_sub(self.pos)
            .min(out.len() as u64)
            .min(READ_BYTES as u64) as usize;
        if amount != 0 {
            let at = self.data_offset + (self.pos - prefix_len);
            self.reader.read_at(at, &mut out[..amount])?;
            self.pos += amount as u64;
        }
        Ok(amount)
    }
}

impl Seek for Input {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(x) => Some(x),
            SeekFrom::End(x) => self.len.checked_add_signed(x),
            SeekFrom::Current(x) => self.pos.checked_add_signed(x),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "audio seek overflows"))?;
        self.pos = pos;
        Ok(pos)
    }
}

impl SymphoniaSource for Input {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

fn opening_bytes(reader: &SharedReader, at: u64, out: &mut [u8]) -> Result<()> {
    reader
        .read_at(at, out)
        .map_err(|e| MediaError::Io(e.to_string()))
}

/// Playback doesn't use embedded pictures or tags (the file browser owns those). Expose only
/// the metadata the decoder and its seeker need, rather than allocating arbitrary art here.
fn open_input(reader: SharedReader, mp3: bool) -> Result<Input> {
    let invalid = || MediaError::Unsupported("invalid standalone audio metadata".into());
    let mut at = 0;
    for _ in 0..8 {
        let mut tag = [0; 10];
        opening_bytes(&reader, at, &mut tag)?;
        if &tag[..3] != b"ID3" {
            break;
        }
        if tag[6..10].iter().any(|x| x & 0x80 != 0) {
            return Err(invalid());
        }
        let len = tag[6..10]
            .iter()
            .fold(0u64, |n, &x| (n << 7) | u64::from(x));
        at += 10
            + len
            + if tag[3] == 4 && tag[5] & 0x10 != 0 {
                10
            } else {
                0
            };
    }
    let mut prefix = Vec::new();
    if !mp3 {
        let mut sig = [0; 4];
        opening_bytes(&reader, at, &mut sig)?;
        if &sig != b"fLaC" {
            return Err(invalid());
        }
        prefix.extend_from_slice(&sig);
        at += 4;
        let mut keep_flag = None;
        let mut keep_table = false;
        let mut final_block = false;
        for n in 0..1024u32 {
            let mut h = [0; 4];
            opening_bytes(&reader, at, &mut h)?;
            let last = h[0] & 0x80 != 0;
            let kind = h[0] & 0x7f;
            let size = u32::from_be_bytes([0, h[1], h[2], h[3]]) as usize;
            if n == 0 && (kind != 0 || size != 34) {
                return Err(invalid());
            }
            let payload = at + 4;
            at = payload + size as u64;
            if at > reader.len() {
                return Err(invalid());
            }
            if n == 0 || kind == 3 && !keep_table && size <= 128 * 1024 {
                keep_table |= kind == 3;
                keep_flag = Some(prefix.len());
                h[0] = kind;
                prefix.extend_from_slice(&h);
                let start = prefix.len();
                prefix.resize(start + size, 0);
                opening_bytes(&reader, payload, &mut prefix[start..])?;
            }
            if last {
                final_block = true;
                break;
            }
        }
        if !final_block {
            return Err(invalid());
        }
        prefix[keep_flag.ok_or_else(invalid)?] |= 0x80;
    }
    let len = reader
        .len()
        .checked_sub(at)
        .and_then(|n| n.checked_add(prefix.len() as u64))
        .ok_or_else(invalid)?;
    Ok(Input {
        reader,
        prefix,
        data_offset: at,
        len,
        pos: 0,
    })
}

struct Block {
    at: u64,
    frames: usize,
    samples: SampleBuffer<f32>,
}

struct State {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track: u32,
    blocks: VecDeque<Block>,
    end: u64,
    eof: bool,
}

impl State {
    fn seek(&mut self, to: u64) -> Result<()> {
        // Accurate mode never estimates an MP3 sample timestamp from the byte ratio. It can
        // scan compressed headers on a far/backward seek; no decoded history is accumulated.
        let seek = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::TimeStamp {
                    ts: to,
                    track_id: self.track,
                },
            )
            .map_err(|e| MediaError::Decode(format!("audio seek: {e}")))?;
        self.decoder.reset();
        self.blocks.clear();
        self.end = seek.actual_ts;
        self.eof = false;
        Ok(())
    }

    fn fill(&mut self, through: u64, rate: u32, channels: usize) -> Result<()> {
        let mut failures = 0;
        while through >= self.end && !self.eof {
            let packet = match self.format.next_packet() {
                Ok(packet) => packet,
                Err(SymphoniaError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    self.eof = true;
                    break;
                }
                Err(SymphoniaError::IoError(e)) => return Err(MediaError::Io(e.to_string())),
                Err(e) => return Err(MediaError::Decode(e.to_string())),
            };
            if packet.track_id() != self.track {
                continue;
            }
            let decoded = match self.decoder.decode(&packet) {
                Ok(decoded) => decoded,
                Err(SymphoniaError::DecodeError(_)) => {
                    failures += 1;
                    if failures >= 32 {
                        return Err(MediaError::Decode("too many invalid audio packets".into()));
                    }
                    continue;
                }
                Err(e) => return Err(MediaError::Decode(e.to_string())),
            };
            let spec = *decoded.spec();
            if spec.rate != rate
                || spec.channels.count() != channels
                || decoded.frames() > MAX_BLOCK_FRAMES
            {
                return Err(MediaError::Unsupported(
                    "changing or oversized audio packet".into(),
                ));
            }
            let n = decoded.frames();
            if n == 0 {
                continue;
            }
            let recycled = if self.blocks.len() == WINDOW_PACKETS {
                self.blocks.pop_front().map(|old| old.samples)
            } else {
                None
            };
            let mut samples = recycled
                .filter(|buffer| buffer.capacity() >= n * channels)
                .unwrap_or_else(|| SampleBuffer::<f32>::new(n as u64, spec));
            // Symphonia copies the current packet into the prefix and updates
            // its written length. The buffer belongs to this cache slot.
            samples.copy_interleaved_ref(decoded);
            let at = packet.ts();
            self.end = self.end.max(at.saturating_add(n as u64));
            self.blocks.push_back(Block { at, frames: n, samples });
        }
        Ok(())
    }

    // Maximal contiguous span where the newest packet supplies both sample and
    // its neighbor. A later overlapping packet still wins, just like sample().
    fn same_rate_span(&self,at:u64,channels:usize,max_frames:usize,sample_count:u64)->Option<(&[f32],usize)>{
        for (index,block) in self.blocks.iter().rev().enumerate(){
            let Some(offset)=at.checked_sub(block.at) else{continue};
            if offset>=block.frames as u64{continue}
            let mut end=block.at.saturating_add(block.frames as u64).min(sample_count).min(self.end);
            for later in self.blocks.iter().rev().take(index){
                if later.at>at && later.frames!=0{end=end.min(later.at);}
            }
            let count=end.saturating_sub(at.saturating_add(1)).min(max_frames as u64) as usize;
            if count==0{return None}
            let lo=usize::try_from(offset).ok()?.checked_mul(channels)?;
            let hi=lo.checked_add((count+1).checked_mul(channels)?)?;
            return block.samples.samples().get(lo..hi).map(|s|(s,count))
        }
        None
    }
    fn frame(&self,at:u64,channels:usize)->Option<&[f32]>{
        self.blocks.iter().rev().find_map(|block|{
            let offset=at.checked_sub(block.at)?;
            if offset>=block.frames as u64{return None}
            let lo=offset as usize*channels;
            block.samples.samples().get(lo..lo+channels)
        })
    }
    fn sample(&self, at: u64, channel: usize, channels: usize) -> Option<f32> {
        self.blocks.iter().rev().find_map(|block| {
            let offset = at.checked_sub(block.at)?;
            (offset < block.frames as u64)
                .then(|| block.samples.samples()[offset as usize * channels + channel])
        })
    }
}

struct StreamingAudio {
    info: MediaInfo,
    sample_count: u64,
    rate: u32,
    channels: usize,
    mp3: bool,
    state: Mutex<State>,
}

impl StreamingAudio {
    fn open(name: &str, reader: SharedReader, ext: &str) -> Result<Self> {
        let size = reader.len();
        let mp3 = ext == "mp3";
        let input = if matches!(ext, "mp3" | "flac") {
            open_input(reader, mp3)?
        } else {
            Input { reader, prefix: Vec::new(), data_offset: 0, len: size, pos: 0 }
        };
        let mss = MediaSourceStream::new(Box::new(input), Default::default());
        let mut hint = Hint::new();
        hint.with_extension(ext);
        let fmt = FormatOptions {
            enable_gapless: mp3,
            ..Default::default()
        };
        let metadata = MetadataOptions {
            limit_metadata_bytes: Limit::Maximum(2 * 1024 * 1024),
            limit_visual_bytes: Limit::Maximum(256 * 1024),
        };
        let format = symphonia::default::get_probe()
            .format(&hint, mss, &fmt, &metadata)
            .map_err(|e| MediaError::Unsupported(e.to_string()))?
            .format;
        let track = format
            .default_track()
            .ok_or(MediaError::NoStream("audio"))?;
        let p = &track.codec_params;
        let supported = match ext {
            "mp3" => p.codec == CODEC_TYPE_MP3,
            "flac" => p.codec == CODEC_TYPE_FLAC,
            "wav" => matches!(p.codec, CODEC_TYPE_PCM_S16LE | CODEC_TYPE_PCM_S24LE | CODEC_TYPE_PCM_S32LE | CODEC_TYPE_PCM_F32LE),
            "aif" | "aiff" => matches!(p.codec, CODEC_TYPE_PCM_S16BE | CODEC_TYPE_PCM_S24BE | CODEC_TYPE_PCM_S32BE),
            _ => false,
        };
        if !supported {
            return Err(MediaError::Unsupported("format not supported by the bounded audio route".into()));
        }
        let rate = p
            .sample_rate
            .filter(|&r| r > 0 && r <= 655_350)
            .ok_or_else(|| MediaError::Unsupported("invalid audio sample rate".into()))?;
        let channels = p
            .channels
            .map(|c| c.count())
            .filter(|&c| (1..=8).contains(&c))
            .ok_or_else(|| MediaError::Unsupported("invalid audio channel count".into()))?;
        let sample_count = p
            .n_frames
            .filter(|&n| n > 0 && n <= (i64::MAX / 4) as u64)
            .ok_or_else(|| MediaError::Unsupported("unknown audio duration".into()))?;
        let mut decoder = symphonia::default::get_codecs()
            .make(p, &DecoderOptions::default())
            .map_err(|e| MediaError::Unsupported(e.to_string()))?;
        decoder.reset();
        let info = MediaInfo {
            name: name.to_string(),
            kind: MediaKind::AudioOnly,
            duration: Tick::from_units(sample_count as i64, rate as i64),
            video: None,
            audio_streams: vec![AudioStreamInfo {
                sample_rate: rate,
                channels: channels as u32,
                codec: ext.to_ascii_uppercase(),
                bits_per_sample: p.bits_per_sample,
            }],
            container: ext.to_ascii_uppercase(),
            start_timecode: None,
            file_size: Some(size),
        };
        let state = Mutex::new(State {
            track: track.id,
            format,
            decoder,
            blocks: VecDeque::with_capacity(WINDOW_PACKETS),
            end: 0,
            eof: false,
        });
        Ok(Self {
            info,
            sample_count,
            rate,
            channels,
            mp3,
            state,
        })
    }
}

impl MediaSource for StreamingAudio {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn video_frame(&self, _: FrameRequest) -> Result<Arc<VideoFrame>> {
        Err(MediaError::NoStream("video"))
    }

    fn audio(&self, start: i64, frames: usize, rate: u32) -> Result<AudioBuffer> {
        if rate == 0 || frames.saturating_mul(self.channels) > MAX_AUDIO_OUTPUT_SAMPLES {
            return Err(MediaError::Unsupported(
                "invalid or oversized audio window".into(),
            ));
        }
        let mut out = AudioBuffer::silence(rate, self.channels, frames);
        let first_output = if start < 0 {
            (start.unsigned_abs()).min(frames as u64) as usize
        } else {
            0
        };
        if first_output == frames {
            return Ok(out);
        }
        let ratio = self.rate as f64 / rate as f64;
        let first = (start.saturating_add(first_output as i64) as f64 * ratio).floor() as u64;
        if first >= self.sample_count {
            return Ok(out);
        }
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.blocks.front().is_some_and(|b| first < b.at)
            || first > state.end.saturating_add(u64::from(self.rate) / 4)
        {
            // Prime Layer III's bit reservoir and overlap/MDCT before the requested position.
            // Frame-independent FLAC needs no such pre-roll.
            let preroll = if self.mp3 {
                u64::from(self.rate) / 3
            } else {
                0
            };
            state.seek(first.saturating_sub(preroll))?;
        }
        static FAST_LOOKUP:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
        let fast=*FAST_LOOKUP.get_or_init(||std::env::var("HYPERMEDIA_TEST_AUDIO_FRAME_LOOKUP").as_deref()!=Ok("0"));
        static SPAN:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
        let span=*SPAN.get_or_init(||std::env::var("HYPERMEDIA_TEST_AUDIO_SAME_RATE_SPAN").as_deref()!=Ok("0"))
            && rate==self.rate && start.saturating_add(frames as i64)<=9_007_199_254_740_992;
        let mut i=first_output;
        while i<frames {
            let pos = start.saturating_add(i as i64) as f64 * ratio;
            let at = pos.floor() as u64;
            if at >= self.sample_count {
                break;
            }
            let neighbor = (at + 1).min(self.sample_count - 1);
            let phase = (pos - at as f64) as f32;
            if neighbor >= state.end {
                state.fill(neighbor, self.rate, self.channels)?;
            }
            if span {
                if let Some((samples,count))=state.same_rate_span(at,self.channels,frames-i,self.sample_count){
                    // Keep the identical arithmetic even for NaN, signed zero,
                    // or values outside [-1,1]. Do not replace with a raw copy.
                    for (c,channel) in out.channels.iter_mut().enumerate(){
                        let a=samples[c..].iter().step_by(self.channels);
                        let b=samples[self.channels+c..].iter().step_by(self.channels);
                        for (dst,(&a,&b)) in channel[i..i+count].iter_mut().zip(a.zip(b)){
                            *dst=a+(b-a)*phase;
                        }
                    }
                    i+=count;
                    continue
                }
            }
            if fast{
                let a_frame=state.frame(at,self.channels);
                let b_frame=state.frame(neighbor,self.channels);
                for c in 0..self.channels{
                    let a=a_frame.map_or(0.0,|f|f[c]);
                    let b=b_frame.map_or(if state.eof{a}else{0.0},|f|f[c]);
                    // Same arithmetic and EOF/gap semantics, just locate the frame once.
                    out.channels[c][i]=a+(b-a)*phase;
                }
            }else{
                for c in 0..self.channels {
                    let a = state.sample(at, c, self.channels).unwrap_or(0.0);
                    let b = state
                        .sample(neighbor, c, self.channels)
                        .unwrap_or(if state.eof { a } else { 0.0 });
                    out.channels[c][i] = a + (b - a) * phase;
                }
            }
            i+=1;
        }
        Ok(out)
    }
}

pub(crate) fn reader_opener(
    name: &str,
    head: &[u8],
    reader: &SharedReader,
) -> Option<Result<SharedSource>> {
    let ext = name.rsplit('.').next()?.to_ascii_lowercase();
    let is_audio = match ext.as_str() {
        "mp3" | "flac" => head.starts_with(b"fLaC") || head.starts_with(b"ID3")
            || matches!(head, [0xff, b, ..] if b & 0xe0 == 0xe0),
        "wav" => head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WAVE"),
        "aif" | "aiff" => head.starts_with(b"FORM") && head.get(8..12) == Some(b"AIFF"),
        _ => false,
    };
    if !is_audio {
        return None;
    }
    StreamingAudio::open(name, reader.clone(), &ext)
        .ok()
        .map(|s| {
            log::debug!(
                "bounded standalone {} selected, {} Hz, {} channels",
                s.info.container,
                s.rate,
                s.channels
            );
            Ok(Arc::new(s) as SharedSource)
        })
}
