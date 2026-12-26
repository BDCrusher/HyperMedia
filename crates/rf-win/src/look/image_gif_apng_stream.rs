//! Bounded seekable GIF/APNG playback. Image's non-Send animation iterator lives
//! on a worker thread; viewers send frame requests and retain no eager frame bank.
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use image::{
    AnimationDecoder, Frames, ImageDecoder,
    codecs::{gif::GifDecoder, png::PngDecoder},
};

use super::{
    Decoded, DecodedSource,
    color::{AnimationColor, png_cicp_reader},
    exif_fields, shrink, to_bgra,
};
use crate::thumbs::Bgra;

type Frame = (Bgra, u32);
const MAX_INPUT: u64 = 1024 * 1024 * 1024;
const MAX_FRAME_COUNT: usize = 16_384;
const MAX_SIDE: u32 = 8192;
const MAX_CANVAS_PIXELS: u64 = 8_388_608;
const MAX_CACHE: usize = 24 * 1024 * 1024;

#[derive(Clone, Copy)]
enum Codec {
    Gif,
    Apng,
    Apng16,
}

#[derive(Clone, Copy)]
struct Info {
    codec: Codec,
    width: u32,
    height: u32,
    frames: usize,
    plays: Option<u16>,
}

struct Request {
    index: usize,
    cancel: Arc<AtomicBool>,
    result: mpsc::SyncSender<anyhow::Result<Option<Frame>>>,
}

/// A transferable handle; the decoder/file stay on their own worker.
pub struct GifApngStream {
    info: Info,
    requests: mpsc::SyncSender<Request>,
}

impl GifApngStream {
    pub fn open(path: &Path, max_side: u32) -> anyhow::Result<Option<(Self, Decoded)>> {
        if !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("gif")
                    || ext.eq_ignore_ascii_case("png")
                    || ext.eq_ignore_ascii_case("apng")
            })
        {
            return Ok(None);
        }
        let file = File::open(path)?;
        let total = file.metadata()?.len();
        let mut scan = BufReader::with_capacity(64 * 1024, file);
        let mut header = [0; 8];
        if scan.read_exact(&mut header).is_err() {
            return Ok(None);
        }
        let codec = if header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a") {
            Codec::Gif
        } else if &header == b"\x89PNG\r\n\x1a\n" {
            Codec::Apng
        } else {
            return Ok(None);
        };
        ensure!(
            total <= MAX_INPUT,
            "Animation exceeds the 1 GiB input limit"
        );
        scan.rewind()?;
        let info = match codec {
            Codec::Gif => gif_info(&mut scan)?,
            Codec::Apng | Codec::Apng16 => apng_info(&mut scan, total)?,
        };
        let Some(info) = info.filter(|info| info.frames > 1) else {
            return Ok(None);
        };
        canvas_limit(info.width, info.height)?;
        ensure!(max_side > 0, "Invalid animation preview size");
        let file = scan.into_inner();
        let (requests, receive) = mpsc::sync_channel::<Request>(1);
        let (ready, initial) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("directlook-gif-apng".into())
            .spawn(move || {
                let opening =
                    Worker::open(file, info, max_side.min(2048)).and_then(|(mut worker, exif)| {
                        let first = worker
                            .frame(0, || false)?
                            .context("Animation has no first frame")?;
                        let decoded = Decoded {
                            source: DecodedSource::Image,
                            frames: vec![first],
                            orientation: 1,
                            exif,
                            width: info.width,
                            height: info.height,
                        };
                        Ok((worker, decoded))
                    });
                match opening {
                    Ok((mut worker, decoded)) => {
                        if ready.send(Ok(decoded)).is_err() {
                            return;
                        }
                        while let Ok(job) = receive.recv() {
                            let result =
                                worker.frame(job.index, || job.cancel.load(Ordering::Relaxed));
                            let _ = job.result.send(result);
                        }
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                }
            })?;
        let decoded = initial
            .recv()
            .context("Animation worker stopped while opening")??;
        Ok(Some((Self { info, requests }, decoded)))
    }

    pub fn frame_count(&self) -> usize {
        self.info.frames
    }
    pub fn loop_plays(&self) -> Option<u16> {
        self.info.plays
    }

    pub fn frame(
        &mut self,
        index: usize,
        cancelled: impl Fn() -> bool,
    ) -> anyhow::Result<Option<Frame>> {
        ensure!(
            index < self.info.frames,
            "Animation frame index is out of range"
        );
        if cancelled() {
            return Ok(None);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let (result, response) = mpsc::sync_channel(1);
        let mut request = Request {
            index,
            cancel: cancel.clone(),
            result,
        };
        loop {
            if cancelled() {
                return Ok(None);
            }
            match self.requests.try_send(request) {
                Ok(()) => break,
                Err(mpsc::TrySendError::Full(pending)) => {
                    request = pending;
                    std::thread::sleep(Duration::from_millis(3));
                }
                Err(mpsc::TrySendError::Disconnected(_)) => bail!("Animation worker stopped"),
            }
        }
        loop {
            if cancelled() {
                cancel.store(true, Ordering::Relaxed);
                return Ok(None);
            }
            match response.recv_timeout(Duration::from_millis(12)) {
                Ok(result) => return if cancelled() { Ok(None) } else { result },
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    bail!("Animation worker stopped while decoding")
                }
            }
        }
    }
}

enum WorkerFrames {
    Rust(Frames<'static>),
    Wuffs(super::gif_native::WuffsGif),
}
impl WorkerFrames {
    fn next(&mut self,show:bool,max_side:u32)->anyhow::Result<Option<Option<Frame>>> {
        match self {
            Self::Wuffs(native)=>native.next(show,max_side),
            Self::Rust(frames)=>{
                let Some(frame)=frames.next() else{return Ok(None)};
                let frame=frame?;
                if !show{return Ok(Some(None))}
                let (n,d)=frame.delay().numer_denom_ms();
                let delay=if d==0{100}else{(n/d).max(20)};
                Ok(Some(Some((to_bgra(shrink(frame.into_buffer(),max_side)),delay))))
            }
        }
    }
}
fn worker_decoder(file:&File,info:Info,allow_native:bool)->anyhow::Result<(WorkerFrames,AnimationColor,Vec<(String,String)>)>{
    let (frames,color,exif)=open_decoder(file,info)?;
    if allow_native && matches!(info.codec,Codec::Gif) {
        // Drop the old buffered reader before rewinding the shared File handle.
        drop(frames);
        if let Ok(native)=super::gif_native::WuffsGif::open(file,info.width,info.height) {
            return Ok((WorkerFrames::Wuffs(native),color,exif))
        }
        let (frames,color,exif)=open_decoder(file,info)?;
        return Ok((WorkerFrames::Rust(frames),color,exif))
    }
    Ok((WorkerFrames::Rust(frames),color,exif))
}

struct Worker {
    file: File,
    info: Info,
    max_side: u32,
    frames: Option<WorkerFrames>,
    native_allowed: bool,
    color: AnimationColor,
    cursor: usize,
    cache: VecDeque<(usize, Frame)>,
    cache_bytes: usize,
}

impl Worker {
    fn open(
        file: File,
        info: Info,
        max_side: u32,
    ) -> anyhow::Result<(Self, Vec<(String, String)>)> {
        let native_allowed = super::gif_native::enabled();
        let (frames, color, exif) = worker_decoder(&file, info, native_allowed)?;
        Ok((
            Self {
                file,
                info,
                max_side,
                frames: Some(frames), 
                native_allowed,
                color,
                cursor: 0,
                cache: VecDeque::new(),
                cache_bytes: 0,
            },
            exif,
        ))
    }

    fn frame(
        &mut self,
        index: usize,
        cancelled: impl Fn() -> bool,
    ) -> anyhow::Result<Option<Frame>> {
        if cancelled() {
            return Ok(None);
        }
        if let Some((_, (b, ms))) = self.cache.iter().find(|(i, _)| *i == index) {
            return Ok(Some((clone_pixels(b), *ms)));
        }
        if index < self.cursor || self.frames.is_none() {
            // File clones share a cursor; drop the old buffered reader before rewinding.
            self.frames = None;
            let (frames, color, _) = worker_decoder(&self.file, self.info, self.native_allowed)?;
            self.frames = Some(frames);
            self.color = color;
            self.cursor = 0;
        }
        let (mut bgra,delay) = loop {
            if cancelled() { return Ok(None); }
            let at=self.cursor;
            let shown=at==index;
            let native=matches!(self.frames.as_ref(),Some(WorkerFrames::Wuffs(_)));
            let next=self.frames.as_mut().context("Animation decoder missing")?.next(shown,self.max_side);
            match next {
                Ok(Some(frame))=>{
                    self.cursor+=1;
                    if shown { break frame.context("Animation did not produce requested frame")?; }
                }
                result=>{
                    self.frames=None;
                    if native {
                        // Replay through the prior decoder on malformed or unsupported GIFs.
                        self.native_allowed=false;
                        let (frames,color,_)=worker_decoder(&self.file,self.info,false)?;
                        self.frames=Some(frames);self.color=color;self.cursor=0;
                    }else{
                        if let Err(error)=result {return Err(error)}
                        bail!("Animation ended before its declared frame count")
                    }
                }
            }
        };
        if cancelled() {return Ok(None)}
        self.color.apply_bgra(&mut bgra.data);
        if bgra.data.len() <= MAX_CACHE {
            let len = bgra.data.len();
            while self.cache_bytes + len > MAX_CACHE || self.cache.len() >= 5 {
                if let Some((_, (previous, _))) = self.cache.pop_front() {
                    self.cache_bytes -= previous.data.len();
                }
            }
            self.cache_bytes += len;
            self.cache.push_back((index, (clone_pixels(&bgra), delay)));
        }
        Ok(Some((bgra, delay)))
    }
}

fn clone_pixels(b: &Bgra) -> Bgra {
    Bgra {
        width: b.width,
        height: b.height,
        data: b.data.clone(),
    }
}

/// Reuse the native full-resolution high-precision APNG compositor for a
/// color-managed SDR export, without playback scaling or timing clamps.
pub(super) fn original_apng16(file: &File) -> anyhow::Result<(Frames<'static>, Option<u16>)> {
    let mut scan = BufReader::new(file.try_clone()?);
    scan.rewind()?;
    let info = apng_info(&mut scan, file.metadata()?.len())?.context("Missing APNG control")?;
    ensure!(matches!(info.codec, Codec::Apng16), "Expected 16-bit APNG");
    canvas_limit(info.width, info.height)?;
    let (frames, _, _) = open_decoder(file, info)?;
    Ok((frames, info.plays))
}
pub(in crate::look) fn apng16_source_hint(path: &Path) -> bool {
    fn check(path: &Path) -> anyhow::Result<bool> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        ensure!(len <= 128 << 20, "APNG exceeds export input limit");
        let mut r = BufReader::new(file);
        let mut sig = [0; 8];
        r.read_exact(&mut sig)?;
        if &sig != b"\x89PNG\r\n\x1a\n" {
            return Ok(false);
        }
        r.rewind()?;
        Ok(apng_info(&mut r, len)?.is_some_and(|i| {
            matches!(i.codec, Codec::Apng16)
                && (2..=512).contains(&i.frames)
                && u64::from(i.width) * u64::from(i.height) <= 4_194_304
        }))
    }
    check(path).unwrap_or(false)
}

pub(in crate::look) fn visit_native_apng16(
    file: &File,
    frame: impl FnMut(
        usize,
        (u32, u32),
        bool,
        &[u16],
        png::FrameControl,
        png::AnimationControl,
    ) -> anyhow::Result<()>,
) -> anyhow::Result<usize> {
    visit_native_apng16_through(file, None, frame)
}

pub(in crate::look) fn visit_native_apng16_through(
    file: &File,
    last: Option<usize>,
    mut frame: impl FnMut(
        usize,
        (u32, u32),
        bool,
        &[u16],
        png::FrameControl,
        png::AnimationControl,
    ) -> anyhow::Result<()>,
) -> anyhow::Result<usize> {
    let len = file.metadata()?.len();
    ensure!(len <= 128 << 20, "APNG exceeds export input limit");
    let mut r = BufReader::new(file.try_clone()?);
    r.rewind()?;
    let mut sig = [0; 8];
    r.read_exact(&mut sig)?;
    ensure!(&sig == b"\x89PNG\r\n\x1a\n", "Not a PNG source");
    r.rewind()?;
    let info = apng_info(&mut r, len)?.context("Missing APNG animation control")?;
    ensure!(
        matches!(info.codec, Codec::Apng16) && (2..=512).contains(&info.frames),
        "Native export requires a 16-bit APNG with 2–512 frames"
    );
    canvas_limit(info.width, info.height)?;
    r.rewind()?;
    let (mut decoder, _) = Png16::open(r, info, None)?;
    let png_info = decoder.reader.info();
    let control = png_info.animation_control.context("Missing APNG control")?;
    let gray = matches!(
        png_info.color_type,
        png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha
    );
    let count = if let Some(index) = last {
        ensure!(index < info.frames, "Selected APNG frame is not in the source");
        index + 1
    } else {
        info.frames
    };
    for i in 0..count {
        let (fc, _) = decoder.next_composed()?;
        frame(
            i,
            (info.width, info.height),
            gray,
            &decoder.canvas,
            fc,
            control,
        )?;
        decoder.dispose(fc);
    }
    if count == info.frames {
        decoder.reader.finish()?;
    }
    Ok(count)
}
fn open_decoder(
    file: &File,
    info: Info,
) -> anyhow::Result<(Frames<'static>, AnimationColor, Vec<(String, String)>)> {
    let mut input = BufReader::with_capacity(64 * 1024, file.try_clone()?);
    input.rewind()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(160 * 1024 * 1024);
    let check_dimensions = |actual| {
        ensure!(
            actual == (info.width, info.height),
            "Animation canvas changed"
        );
        Ok::<(), anyhow::Error>(())
    };
    match info.codec {
        Codec::Gif => {
            let mut decoder = GifDecoder::new(input)?;
            check_dimensions(decoder.dimensions())?;
            decoder.set_limits(limits)?;
            let icc = decoder.icc_profile().ok().flatten();
            Ok((
                decoder.into_frames(),
                AnimationColor::new(icc.as_deref(), None),
                Vec::new(),
            ))
        }
        Codec::Apng16 => {
            let cicp = png_cicp_reader(&mut input);
            input.rewind()?;
            let (decoder, exif) = Png16::open(input, info, cicp)?;
            Ok((
                Frames::new(Box::new(decoder)),
                AnimationColor::new(None, None),
                exif,
            ))
        }
        Codec::Apng => {
            let cicp = png_cicp_reader(&mut input);
            input.rewind()?;
            let mut decoder = PngDecoder::with_limits(input, limits)?;
            check_dimensions(decoder.dimensions())?;
            ensure!(decoder.is_apng()?, "PNG animation control is missing");
            let icc = if cicp.is_none() {
                decoder.icc_profile().ok().flatten()
            } else {
                None
            };
            let (_, exif) = decoder
                .exif_metadata()
                .ok()
                .flatten()
                .map(|b| exif_fields(&b, 1))
                .unwrap_or_default();
            Ok((
                decoder.apng()?.into_frames(),
                AnimationColor::new(icc.as_deref(), cicp),
                exif,
            ))
        }
    }
}

fn canvas_limit(w: u32, h: u32) -> anyhow::Result<()> {
    ensure!(
        w > 0
            && h > 0
            && w <= MAX_SIDE
            && h <= MAX_SIDE
            && u64::from(w) * u64::from(h) <= MAX_CANVAS_PIXELS,
        "Animation canvas exceeds the bounded playback limit"
    );
    Ok(())
}

fn u8_at(r: &mut impl Read) -> std::io::Result<u8> {
    let mut byte = [0];
    r.read_exact(&mut byte)?;
    Ok(byte[0])
}

fn skip(r: &mut (impl Read + Seek), bytes: u64, total: u64) -> anyhow::Result<()> {
    let until = r
        .stream_position()?
        .checked_add(bytes)
        .context("Invalid animation data offset")?;
    ensure!(until <= total, "Truncated animation data");
    r.seek_relative(bytes as i64)?;
    Ok(())
}

fn palette_len(flags: u8) -> u64 {
    if flags & 0x80 != 0 {
        3u64 << ((flags & 7) + 1)
    } else {
        0
    }
}

fn gif_info(r: &mut (impl Read + Seek)) -> anyhow::Result<Option<Info>> {
    let mut head = [0; 13];
    r.read_exact(&mut head)?;
    let word = |val: &[u8]| u32::from(u16::from_le_bytes([val[0], val[1]]));
    let (width, height) = (word(&head[6..8]), word(&head[8..10]));
    canvas_limit(width, height)?;
    r.seek_relative(palette_len(head[10]) as i64)?;
    let mut frames = 0;
    let mut plays = Some(1);
    let mut blocks = 12_000_000usize;
    loop {
        use_gif_block(&mut blocks)?;
        match u8_at(r)? {
            0x3b => break,
            0x2c => {
                let mut desc = [0; 9];
                r.read_exact(&mut desc)?;
                let (left, top, w, h) = (
                    word(&desc[..2]),
                    word(&desc[2..4]),
                    word(&desc[4..6]),
                    word(&desc[6..8]),
                );
                ensure!(
                    w > 0 && h > 0 && left + w <= width && top + h <= height,
                    "Invalid GIF frame rectangle"
                );
                frames += 1;
                ensure!(frames <= MAX_FRAME_COUNT, "GIF has more than 16,384 frames");
                r.seek_relative(palette_len(desc[8]) as i64)?;
                let _minimum_lzw_size = u8_at(r)?;
                skip_gif_blocks(r, &mut blocks)?;
            }
            0x21 => {
                let label = u8_at(r)?;
                if label == 0xff {
                    let n = u8_at(r)?;
                    if n == 0 {
                        continue;
                    }
                    if n == 11 {
                        let mut name = [0; 11];
                        r.read_exact(&mut name)?;
                        if &name == b"NETSCAPE2.0" || &name == b"ANIMEXTS1.0" {
                            let len = u8_at(r)?;
                            if len == 0 {
                                continue;
                            }
                            if len == 3 {
                                let mut data = [0; 3];
                                r.read_exact(&mut data)?;
                                if data[0] == 1 {
                                    let loops = u16::from_le_bytes([data[1], data[2]]);
                                    plays = (loops != 0).then(|| loops.saturating_add(1));
                                }
                            } else {
                                r.seek_relative(i64::from(len))?;
                            }
                        }
                    } else {
                        r.seek_relative(i64::from(n))?;
                    }
                }
                skip_gif_blocks(r, &mut blocks)?;
            }
            0 => continue, // tolerate padding between blocks
            _ => bail!("Invalid GIF data block"),
        }
    }
    Ok(Some(Info {
        codec: Codec::Gif,
        width,
        height,
        frames,
        plays,
    }))
}

fn use_gif_block(blocks: &mut usize) -> anyhow::Result<()> {
    *blocks = blocks
        .checked_sub(1)
        .context("GIF exceeded the block scan limit")?;
    Ok(())
}

fn skip_gif_blocks(r: &mut (impl Read + Seek), blocks: &mut usize) -> anyhow::Result<()> {
    loop {
        use_gif_block(blocks)?;
        let count = u8_at(r)?;
        if count == 0 {
            return Ok(());
        }
        // BufReader keeps nearby seeks in userspace; eventual EOF detects truncation.
        r.seek_relative(i64::from(count))?;
    }
}

fn apng_info(r: &mut (impl Read + Seek), total: u64) -> anyhow::Result<Option<Info>> {
    let mut header = [0; 25];
    r.read_exact(&mut header)?;
    ensure!(&header[12..16] == b"IHDR", "Invalid APNG image header");
    let (width, height) = (
        u32::from_be_bytes(header[16..20].try_into()?),
        u32::from_be_bytes(header[20..24].try_into()?),
    );
    skip(r, 8, total)?; // rest of IHDR + CRC
    for _ in 0..4096 {
        let mut chunk = [0; 8];
        r.read_exact(&mut chunk)?;
        let size = u32::from_be_bytes(chunk[..4].try_into()?);
        match &chunk[4..] {
            b"IDAT" | b"IEND" => return Ok(None),
            b"acTL" => {
                ensure!(size == 8, "Invalid APNG animation control");
                let mut actl = [0; 8];
                r.read_exact(&mut actl)?;
                let frames = u32::from_be_bytes(actl[..4].try_into()?) as usize;
                let count = u32::from_be_bytes(actl[4..].try_into()?);
                ensure!(
                    (1..=MAX_FRAME_COUNT).contains(&frames),
                    "Invalid or excessive APNG frame count"
                );
                let plays = (count != 0).then(|| u16::try_from(count).unwrap_or(u16::MAX));
                return Ok(Some(Info {
                    codec: if header[24] == 16 {
                        Codec::Apng16
                    } else {
                        Codec::Apng
                    },
                    width,
                    height,
                    frames,
                    plays,
                }));
            }
            _ => skip(r, u64::from(size) + 4, total)?,
        }
    }
    bail!("APNG exceeded the metadata chunk limit")
}

// png's streaming decoder retains the source's 16-bit channels. Only the final
// preview raster is reduced/SDR tone-mapped; disposal always uses original data.
struct Png16 {
    reader: png::Reader<BufReader<File>>,
    canvas: Vec<u16>,
    raw: Vec<u8>,
    restore: Vec<u16>,
    width: u32,
    height: u32,
    remaining: usize,
    icc: Option<Vec<u8>>,
    cicp: Option<(u8, u8)>,
}

impl Png16 {
    fn open(
        input: BufReader<File>,
        meta: Info,
        cicp: Option<(u8, u8)>,
    ) -> anyhow::Result<(Self, Vec<(String, String)>)> {
        ensure!(
            u64::from(meta.width) * u64::from(meta.height) <= 4_194_304,
            "16-bit APNG exceeds the bounded canvas limit"
        );
        let mut decoder = png::Decoder::new_with_limits(
            input,
            png::Limits {
                bytes: 64 * 1024 * 1024,
            },
        );
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder.read_info()?;
        let info = reader.info();
        ensure!(
            info.bit_depth == png::BitDepth::Sixteen
                && (info.width, info.height) == (meta.width, meta.height),
            "16-bit APNG header changed"
        );
        ensure!(
            info.animation_control
                .is_some_and(|animation| animation.num_frames as usize == meta.frames),
            "16-bit APNG animation control changed"
        );
        let hidden_default = info.frame_control.is_none();
        let (_, exif) = info
            .exif_metadata
            .as_deref()
            .map(|b| exif_fields(b, 1))
            .unwrap_or_default();
        let icc = if cicp.is_none() {
            info.icc_profile
                .as_deref()
                .filter(|p| p.len() <= 4 * 1024 * 1024)
                .map(<[u8]>::to_vec)
        } else {
            None
        };
        let bytes = reader
            .output_buffer_size()
            .context("Invalid 16-bit APNG frame buffer")?;
        ensure!(
            bytes <= 32 * 1024 * 1024,
            "16-bit APNG frame buffer exceeds the limit"
        );
        let mut raw = vec![0; bytes];
        if hidden_default {
            reader.next_frame(&mut raw)?;
        }
        let canvas = vec![0; (meta.width * meta.height * 4) as usize];
        Ok((
            Self {
                reader,
                canvas,
                raw,
                restore: Vec::new(),
                width: meta.width,
                height: meta.height,
                remaining: meta.frames,
                icc,
                cicp,
            },
            exif,
        ))
    }

    fn next_composed(&mut self) -> anyhow::Result<(png::FrameControl, png::ColorType)> {
        let output = self.reader.next_frame(&mut self.raw)?;
        let fc = self
            .reader
            .info()
            .frame_control
            .context("Missing 16-bit APNG frame control")?;
        ensure!(
            output.bit_depth == png::BitDepth::Sixteen
                && output.width == fc.width
                && output.height == fc.height
                && fc
                    .x_offset
                    .checked_add(fc.width)
                    .is_some_and(|end| end <= self.width)
                && fc
                    .y_offset
                    .checked_add(fc.height)
                    .is_some_and(|end| end <= self.height),
            "Invalid 16-bit APNG frame geometry"
        );
        let channels = output.color_type.samples();
        ensure!(
            output.line_size >= output.width as usize * channels * 2,
            "Invalid 16-bit APNG scanline"
        );
        let (x, y, fw, fh) = (
            fc.x_offset as usize,
            fc.y_offset as usize,
            fc.width as usize,
            fc.height as usize,
        );
        let stride = self.width as usize * 4;
        let restore = fc.dispose_op == png::DisposeOp::Previous;
        self.restore.clear();
        for row in 0..fh {
            let dest = (y + row) * stride + x * 4;
            let span = &mut self.canvas[dest..dest + fw * 4];
            if restore {
                self.restore.extend_from_slice(span);
            }
            let start = row * output.line_size;
            let source = self
                .raw
                .get(start..start + fw * channels * 2)
                .context("Truncated 16-bit APNG scanline")?;
            for (dst, src) in span
                .chunks_exact_mut(4)
                .zip(source.chunks_exact(channels * 2))
            {
                let get = |i: usize| u16::from_be_bytes([src[i * 2], src[i * 2 + 1]]);
                let rgba = match output.color_type {
                    png::ColorType::Grayscale => [get(0), get(0), get(0), 65535],
                    png::ColorType::GrayscaleAlpha => [get(0), get(0), get(0), get(1)],
                    png::ColorType::Rgb => [get(0), get(1), get(2), 65535],
                    png::ColorType::Rgba => [get(0), get(1), get(2), get(3)],
                    _ => bail!("Unsupported 16-bit APNG pixel layout"),
                };
                if fc.blend_op == png::BlendOp::Over {
                    over16(dst, rgba);
                } else {
                    dst.copy_from_slice(&rgba);
                }
            }
        }

        Ok((fc, output.color_type))
    }

    fn next_preview(&mut self) -> anyhow::Result<image::Frame> {
        let (fc, color_type) = self.next_composed()?;
        let image = image::ImageBuffer::<image::Rgba<u16>, Vec<u16>>::from_raw(
            self.width,
            self.height,
            std::mem::take(&mut self.canvas),
        )
        .context("Invalid 16-bit APNG canvas")?;
        let native = image::DynamicImage::ImageRgba16(image);
        let converted = if self.icc.is_some()
            && matches!(
                color_type,
                png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha
            ) {
            // The composition canvas is RGBA, but a grayscale ICC profile
            // requires grayscale sample layout on the input to its transform.
            let rgba = native.as_rgba16().unwrap();
            let gray = image::ImageBuffer::from_fn(self.width, self.height, |x, y| {
                let p = rgba.get_pixel(x, y);
                image::LumaA([p[0], p[3]])
            });
            super::color::convert(
                &image::DynamicImage::ImageLumaA16(gray),
                self.icc.as_deref(),
                None,
            )
        } else {
            super::color::convert(&native, self.icc.as_deref(), self.cicp)
        };
        let native = native.into_rgba16();
        let preview = converted.unwrap_or_else(|| {
            image::RgbaImage::from_fn(self.width, self.height, |x, y| {
                image::Rgba(
                    native
                        .get_pixel(x, y)
                        .0
                        .map(|v| ((u32::from(v) + 128) / 257) as u8),
                )
            })
        });
        self.canvas = native.into_raw();

        self.dispose(fc);
        let den = if fc.delay_den == 0 {
            100
        } else {
            u32::from(fc.delay_den)
        };
        Ok(image::Frame::from_parts(
            preview,
            0,
            0,
            image::Delay::from_numer_denom_ms(u32::from(fc.delay_num) * 1000, den),
        ))
    }
    fn dispose(&mut self, fc: png::FrameControl) {
        let (x, y, fw, fh) = (
            fc.x_offset as usize,
            fc.y_offset as usize,
            fc.width as usize,
            fc.height as usize,
        );
        let stride = self.width as usize * 4;
        let restore = fc.dispose_op == png::DisposeOp::Previous;
        if fc.dispose_op != png::DisposeOp::None {
            for row in 0..fh {
                let dest = (y + row) * stride + x * 4;
                let span = &mut self.canvas[dest..dest + fw * 4];
                if restore {
                    span.copy_from_slice(&self.restore[row * fw * 4..(row + 1) * fw * 4]);
                } else {
                    span.fill(0);
                }
            }
        }
    }
}

impl Iterator for Png16 {
    type Item = image::ImageResult<image::Frame>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        Some(
            self.next_preview()
                .map_err(|e| image::ImageError::IoError(std::io::Error::other(e))),
        )
    }
}

fn over16(dst: &mut [u16], src: [u16; 4]) {
    const MAX: u64 = 65_535;
    let a = u64::from(src[3]);
    if a == 0 {
        return;
    }
    if a == MAX || dst[3] == 0 {
        dst.copy_from_slice(&src);
        return;
    }
    let back = u64::from(dst[3]) * (MAX - a);
    let output_a = a * MAX + back;
    for i in 0..3 {
        let out = u64::from(src[i]) * a * MAX + u64::from(dst[i]) * back;
        dst[i] = ((out + output_a / 2) / output_a) as u16;
    }
    dst[3] = ((output_a + MAX / 2) / MAX) as u16;
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Delay, Rgba, RgbaImage};

    fn test_path(ext: &str) -> std::path::PathBuf {
        use std::sync::atomic::AtomicUsize;
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        std::env::temp_dir().join(format!(
            "directlook-anim-{}-{}.{ext}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn gif_stream_keeps_timing_rewinds_and_is_transferable() {
        fn assert_send<T: Send>() {}
        assert_send::<GifApngStream>();
        let path = test_path("gif");
        let mut e = image::codecs::gif::GifEncoder::new(File::create(&path).unwrap());
        e.set_repeat(image::codecs::gif::Repeat::Finite(3)).unwrap();
        for i in 0..9 {
            let img = RgbaImage::from_pixel(24, 12, Rgba([i * 10, 44, 60, 255]));
            e.encode_frame(image::Frame::from_parts(
                img,
                0,
                0,
                Delay::from_numer_denom_ms(60 + i as u32 * 10, 1),
            ))
            .unwrap();
        }
        drop(e);
        let (mut stream, first) = GifApngStream::open(&path, 12).unwrap().unwrap();
        assert_eq!(stream.frame_count(), 9);
        assert_eq!(stream.loop_plays(), Some(4));
        assert_eq!(first.frames.len(), 1);
        assert_eq!((first.width, first.height), (24, 12));
        assert_eq!((first.frames[0].0.width, first.frames[0].0.height), (12, 6));
        assert_eq!(first.frames[0].1, 60);
        assert!(stream.frame(7, || true).unwrap().is_none());
        for i in 1..9 {
            let (frame, delay) = stream.frame(i, || false).unwrap().unwrap();
            assert_eq!(delay, 60 + i as u32 * 10);
            assert_eq!(&frame.data[..4], &[60, 44, i as u8 * 10, 255]);
        }
        assert_eq!(stream.frame(1, || false).unwrap().unwrap().1, 70);
        assert_eq!(stream.frame(8, || false).unwrap().unwrap().1, 140);
        drop(stream);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn apng_counts_original_frames_without_retaining_them() {
        let path = test_path("png");
        let mut e = png::Encoder::new(File::create(&path).unwrap(), 32, 16);
        e.set_color(png::ColorType::Rgba);
        e.set_animated(3, 2).unwrap();
        let mut w = e.write_header().unwrap();
        for i in 0..3 {
            w.set_frame_delay(40 + i * 20, 1000).unwrap();
            w.write_image_data(&[i as u8 * 50, 0, 0, 255].repeat(32 * 16))
                .unwrap();
        }
        w.finish().unwrap();
        let (mut stream, first) = GifApngStream::open(&path, 64).unwrap().unwrap();
        assert_eq!(stream.frame_count(), 3);
        assert_eq!(stream.loop_plays(), Some(2));
        assert_eq!(first.frames.len(), 1);
        assert_eq!(first.frames[0].1, 40);
        let (frame, delay) = stream.frame(2, || false).unwrap().unwrap();
        assert_eq!(delay, 80);
        assert_eq!(&frame.data[..4], &[0, 0, 100, 255]);
        assert_eq!(stream.frame(0, || false).unwrap().unwrap().1, 40);
        drop(stream);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn still_png_keeps_the_normal_decoder_route() {
        let path = test_path("png");
        image::RgbaImage::from_pixel(2, 2, Rgba([4, 7, 12, 255]))
            .save(&path)
            .unwrap();
        assert!(GifApngStream::open(&path, 64).unwrap().is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn sixteen_bit_apng_blends_straight_alpha_then_reduces_and_restores_previous() {
        let path = test_path("apng");
        let mut e = png::Encoder::new(File::create(&path).unwrap(), 1, 1);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Sixteen);
        e.set_animated(3, 2).unwrap();
        let mut writer = e.write_header().unwrap();
        let frames = [
            [7014u16, 25111, 59222, 22222],
            [45133, 38101, 4999, 17333],
            [10987, 51618, 26008, 42999],
        ];
        for (i, rgba) in frames.iter().enumerate() {
            if i > 0 {
                writer.set_blend_op(png::BlendOp::Over).unwrap();
            }
            writer
                .set_dispose_op(if i == 1 {
                    png::DisposeOp::Previous
                } else {
                    png::DisposeOp::None
                })
                .unwrap();
            let bytes: Vec<_> = rgba.iter().flat_map(|pixel| pixel.to_be_bytes()).collect();
            writer.write_image_data(&bytes).unwrap();
        }
        writer.finish().unwrap();

        // Independent floating-point source-over oracle, including the native
        // 16-bit quantization step before conversion to the 8-bit SDR preview.
        let oracle = |src: [u16; 4], dst: [u16; 4]| {
            let src = src.map(|v| f64::from(v) / 65535.);
            let dst = dst.map(|v| f64::from(v) / 65535.);
            let alpha = src[3] + dst[3] * (1. - src[3]);
            let channel = |c: usize| {
                ((src[c] * src[3] + dst[c] * dst[3] * (1. - src[3])) / alpha * 65535.).round()
                    as u16
            };
            [
                channel(0),
                channel(1),
                channel(2),
                (alpha * 65535.).round() as u16,
            ]
        };
        let bgra = |rgba: [u16; 4]| {
            [rgba[2], rgba[1], rgba[0], rgba[3]].map(|v| (u32::from(v) + 128).div_euclid(257) as u8)
        };
        let (mut stream, first) = GifApngStream::open(&path, 64).unwrap().unwrap();
        assert_eq!(stream.frame_count(), 3);
        assert_eq!(stream.loop_plays(), Some(2));
        assert_eq!(first.frames[0].0.data, bgra(frames[0]));
        for (i, overlay) in frames.into_iter().enumerate().skip(1) {
            let (got, _) = stream.frame(i, || false).unwrap().unwrap();
            assert_eq!(got.data, bgra(oracle(overlay, frames[0])), "frame {i}");
        }
        drop(stream);
        let _ = std::fs::remove_file(path);
    }
}
