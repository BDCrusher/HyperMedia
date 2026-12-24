//! Stateful JPEG XL animation playback. Scanning headers gives a bounded
//! timeline before rendering, without allocating a decoded copy of every frame.
use anyhow::{Context, ensure};
use jxl::api::*;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufReader, IoSliceMut, Read, Seek, SeekFrom};
use std::path::Path;

use super::{Decoded, DecodedSource, color, shrink, to_bgra};
use crate::thumbs::Bgra;
use exr::{math::Vec2, meta::attribute::Chromaticities};
use moxcms::{ColorProfile, DataColorSpace, Layout, TransformF32Executor, TransformOptions};
use std::sync::Arc;

const STILL_FILE_BYTES: u64 = 128 * 1024 * 1024;
// Match the native timed exporter. Animation reads and skips on disk, while
// the canvas/sample, frame-count and cache budgets still bound decoded memory.
// Keep a finite cap on compressed input to bound scan and decode work.
const ANIMATION_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PIXELS: usize = 12_582_912;
const MAX_LARGE_SDR_PIXELS: usize = 40_000_000;
const LARGE_SDR_DISPLAY_SIDE: u32 = 2048;
const MAX_SAMPLES: usize = 4 * MAX_PIXELS + 1;
const MAX_LARGE_SDR_SAMPLES: usize = 4 * MAX_LARGE_SDR_PIXELS + 1;
const MAX_EXTRAS: usize = 8;
const MAX_F32_PIXELS: usize = 8_388_608;
const CACHE_BYTES: usize = 24 * 1024 * 1024;
const FRAME_LIMIT: usize = 16_384;

// Bound seeks as well as reads. BufReader's default JXL skip implementation can
// report more input than the real file when seeking past its end.
struct Input {
    file: BufReader<File>,
    pos: u64,
    len: u64,
}

impl Input {
    fn seek(&mut self, offset: u64) -> io::Result<()> {
        if offset > self.len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "JPEG XL seek exceeds input",
            ));
        }
        self.file.seek(SeekFrom::Start(offset))?;
        self.pos = offset;
        Ok(())
    }
}

impl JxlBitstreamInput for Input {
    fn available_bytes(&mut self) -> io::Result<usize> {
        Ok((self.len - self.pos) as usize)
    }

    fn read(&mut self, buffers: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        let mut total = 0;
        for buffer in buffers {
            let available = (self.len - self.pos) as usize;
            let limit = available.min(buffer.len());
            let mut offset = 0;
            while offset < limit {
                match Read::read(&mut self.file, &mut buffer[offset..limit]) {
                    Ok(0) => return Ok(total),
                    Ok(n) => {
                        self.pos += n as u64;
                        offset += n;
                        total += n;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
            if limit < buffer.len() {
                break;
            }
        }
        Ok(total)
    }

    fn skip(&mut self, bytes: usize) -> io::Result<usize> {
        let n = bytes.min((self.len - self.pos) as usize);
        if n != 0 {
            self.file.seek_relative(n as i64)?;
            self.pos += n as u64;
        }
        Ok(n)
    }
}

type Frame = (Bgra, u32);

pub struct JxlStream {
    decoder: JxlDecoder,
    input: Input,
    frames: Vec<VisibleFrameInfo>,
    display_delays: Vec<u32>,
    loop_count: u32,
    pixels: Raster,
    color: DisplayColor,
    // None means the decoder must seek before its next frame (e.g. after a fault).
    next: Option<usize>,
    size: (usize, usize),
    max_side: u32,
    cache: VecDeque<(usize, Frame)>,
    cache_bytes: usize,
}

fn options(scan: bool, high_precision: bool) -> JxlDecoderOptions {
    let mut opts = JxlDecoderOptions::default();
    opts.sample_limit = Some(MAX_SAMPLES);
    opts.alpha_mode = AlphaMode::Unpremultiplied;
    opts.max_profile_level = ProfileLevel::Main10;
    opts.scan_frames_only = scan;
    opts.high_precision = high_precision;
    opts
}

impl JxlStream {
    pub fn open(path: &Path, max_side: u32) -> anyhow::Result<Option<(Self, Decoded)>> {
        let Some((mut stream, orientation)) = Self::open_impl(path, max_side, false)? else { return Ok(None); };
        let preview = stream.first_preview(orientation)?;
        Ok(Some((stream,preview)))
    }

    /// General SDR still fallback. Dedicated float/HDR routes must run first.
    pub fn decode_first_still(path: &Path, max_side: u32) -> anyhow::Result<Option<Decoded>> {
        Self::open_impl(path, max_side, true)?.map(|(mut stream,orientation)| stream.first_preview(orientation)).transpose()
    }

    pub(in crate::look) fn hdr_hint(path: &Path) -> bool {
        let read = || -> anyhow::Result<bool> {
            if !Self::jxl_path(path) { return Ok(false); }
            let file=File::open(path)?;
            let len=file.metadata()?.len();
            if len > ANIMATION_FILE_BYTES { return Ok(false); }
            // Do not scan or decode frames just to decide if the menu is applicable.
            let mut input=Input { file:BufReader::with_capacity(16*1024,file), pos:0, len:len.min(4<<20) };
            let mut scan=JxlDecoder::new(options(true,false));
            if scan.process(&mut input,None,None)?!=Event::BasicInfo { return Ok(false); }
            let Some(info)=scan.basic_info() else { return Ok(false); };
            let linear=matches!(scan.embedded_color_profile(),Some(JxlColorProfile::Simple(
                JxlColorEncoding::RgbColorSpace{transfer_function:JxlTransferFunction::Linear,..}
                | JxlColorEncoding::GrayscaleColorSpace{transfer_function:JxlTransferFunction::Linear,..})));
            Ok(info.animation.is_some() && (is_known_hdr(scan.embedded_color_profile())
                || linear && matches!(info.bit_depth,JxlBitDepth::Float{..})))
        };
        read().unwrap_or(false)
    }

    pub(in crate::look) fn open_hdr(path: &Path) -> anyhow::Result<Option<Self>> {
        if !Self::hdr_hint(path) { return Ok(None); }
        let Some((mut stream,_))=Self::open_impl(path,1,false)? else { return Ok(None); };
        ensure!(stream.color.hdr() && matches!(stream.pixels,Raster::Float(_)),
            "This JPEG XL animation's output color space is not supported in HDR preview");
        stream.load_hdr_frame(0)?;
        Ok(Some(stream))
    }

    fn jxl_path(path: &Path) -> bool {
        path.extension().and_then(|s| s.to_str()).is_some_and(|s| s.eq_ignore_ascii_case("jxl"))
    }

    pub(in crate::look) fn hdr_dimensions(&self) -> (u32,u32) {
        (self.size.0 as u32,self.size.1 as u32)
    }

    pub(in crate::look) fn load_hdr_frame(&mut self, index:usize) -> anyhow::Result<()> {
        self.decode_index(index, || false)?.context("JPEG XL native HDR frame not available")?;
        Ok(())
    }

    pub(in crate::look) fn hdr_nits(&self, x:u32,y:u32) -> [f32;3] {
        let Raster::Float(pixels)=&self.pixels else { return [0.;3]; };
        let i=(y as usize*self.size.0 + x as usize)*4;
        let p=&pixels[i..i+4];
        let alpha=finite(p[3]).clamp(0.,1.);
        self.color.native_nits([p[0],p[1],p[2]].map(finite)).unwrap_or([0.;3]).map(|v|v*alpha)
    }

    fn open_impl(
        path: &Path,
        max_side: u32,
        still: bool,
    ) -> anyhow::Result<Option<(Self, u8)>> {
        if !Self::jxl_path(path) {
            return Ok(None);
        }
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        if still {
            ensure!(len <= STILL_FILE_BYTES, "Still JPEG XL exceeds 128 MiB compressed");
        } else {
            ensure!(len <= ANIMATION_FILE_BYTES, "Animated JPEG XL exceeds 512 MiB compressed");
        }
        let mut input = Input {
            file: BufReader::with_capacity(128 * 1024, file),
            pos: 0,
            len,
        };
        let mut scan_options = options(true, false);
        if !still {
            scan_options.sample_limit = Some(MAX_LARGE_SDR_SAMPLES);
        }
        let mut scan = JxlDecoder::new(scan_options);
        ensure!(
            scan.process(&mut input, None, None)? == Event::BasicInfo,
            "Missing JPEG XL basic information"
        );
        let info = scan
            .basic_info()
            .context("Missing JPEG XL dimensions")?
            .clone();
        if still == info.animation.is_some() {
            return Ok(None);
        }
        // Only keep explicitly scene-linear float and tagged HDR on
        // the dedicated HDR path. Float precision does not imply HDR:
        // authored sRGB/ICC float stills use the color-aware fallback.
        let profile = scan.embedded_color_profile();
        let scene_linear_float = matches!(info.bit_depth, JxlBitDepth::Float { .. })
            && matches!(profile, Some(JxlColorProfile::Simple(
                JxlColorEncoding::RgbColorSpace { transfer_function: JxlTransferFunction::Linear, .. }
                | JxlColorEncoding::GrayscaleColorSpace { transfer_function: JxlTransferFunction::Linear, .. }
            )));
        if still && (scene_linear_float || is_known_hdr(profile)) {
            return Ok(None);
        }
        let loop_count = info
            .animation
            .as_ref()
            .map_or(1, |animation| animation.num_loops);
        let (w, h) = info.size;
        let count = w.checked_mul(h).context("JPEG XL canvas overflow")?;
        let large_sdr = !still
            && count > MAX_PIXELS && count <= MAX_LARGE_SDR_PIXELS
            && w <= 8192 && h <= 8192
            && matches!(info.bit_depth, JxlBitDepth::Int { bits_per_sample: 1..=8 })
            && info.extra_channels.is_empty()
            && is_srgb(profile);
        ensure!(
            large_sdr || ((1..=MAX_PIXELS).contains(&count) && w <= 8192 && h <= 8192),
            "JPEG XL exceeds the canvas budget for this playback format"
        );
        // The RGBA pixel format displays only the first alpha. Later alpha
        // planes are auxiliary masks; ignore them here without blocking preview
        // or the original-sample exporter, which decodes all planes independently.
        ensure!(
            info.extra_channels.len() <= MAX_EXTRAS,
            "Animated JPEG XL exceeds supported auxiliary layout"
        );
        let input_is_float = matches!(info.bit_depth, JxlBitDepth::Float { .. });
        let high = input_is_float
            || !matches!(
                info.bit_depth,
                JxlBitDepth::Int {
                    bits_per_sample: 1..=8
                }
            )
            || info
                .extra_channels
                .iter()
                .any(|x| x.ec_type == ExtraChannel::Alpha);

        let mut complete = false;
        for _ in 0..=FRAME_LIMIT * 2 {
            match scan.process(&mut input, None, None)? {
                Event::FrameHeader => {}
                Event::FrameComplete { has_more_frames } => {
                    ensure!(
                        scan.scanned_frames().len() <= FRAME_LIMIT,
                        "Animated JPEG XL exceeds the frame-count limit"
                    );
                    if !has_more_frames {
                        complete = true;
                        break;
                    }
                }
                Event::Complete => {
                    complete = true;
                    break;
                }
                _ => anyhow::bail!("Incomplete animated JPEG XL timeline"),
            }
        }
        ensure!(complete, "Animated JPEG XL exceeds the timeline scan limit");
        let frames = scan.scanned_frames().to_vec();
        drop(scan);
        let display_delays = timeline_delays(frames.iter().map(|f| f.duration_ms));
        if frames.len() < if still { 1 } else { 2 } {
            return Ok(None);
        }

        input.seek(0)?;
        let mut decode_options = options(false, high);
        if large_sdr {
            decode_options.sample_limit = Some(MAX_LARGE_SDR_SAMPLES);
        }
        let mut decoder = JxlDecoder::new(decode_options);
        ensure!(
            decoder.process(&mut input, None, None)? == Event::BasicInfo,
            "Missing JPEG XL basic information"
        );
        // Keep fast byte output only for true sRGB. Other profiles are rendered
        // with floating-point samples so clipping/quantization comes after color conversion.
        decoder.set_pixel_format(JxlPixelFormat::rgba8(info.extra_channels.len()))?;
        let fast = !high && is_srgb(decoder.output_color_profile());
        ensure!(!large_sdr || fast, "Large JPEG XL animation needs native 8-bit sRGB display");
        if !fast {
            ensure!(
                count <= MAX_F32_PIXELS,
                "Animated JPEG XL precision path exceeds 8,388,608 pixels"
            );
            decoder.set_pixel_format(JxlPixelFormat::rgba_f32(info.extra_channels.len()))?;
        }
        let color = DisplayColor::new(decoder.output_color_profile(), input_is_float)?;
        let mut pixels = if fast {
            Raster::Bytes(Vec::new())
        } else {
            Raster::Float(Vec::new())
        };
        pixels.allocate(count * 4)?;

        let stream = Self {
            decoder,
            input,
            frames,
            display_delays,
            loop_count,
            pixels,
            color,
            next: Some(0),
            size: (w, h),
            max_side,
            cache: VecDeque::new(),
            cache_bytes: 0,
        };
        Ok(Some((stream, info.orientation as u8)))
    }

    fn first_preview(&mut self, orientation:u8) -> anyhow::Result<Decoded> {
        let first=self.frame(0, || false)?.context("No animated JPEG XL frame")?;
        rf_core::diagnostics::label("image.codec","JPEG XL");
        rf_core::diagnostics::label("image.input_pack",
            if matches!(self.pixels,Raster::Bytes(_)) {"streamed native JPEG XL"}
            else {"streamed native JPEG XL high precision (SDR canvas)"});
        Ok(Decoded {
            source:DecodedSource::Image, frames:vec![first], orientation, exif:Vec::new(),
            width:self.size.0 as u32, height:self.size.1 as u32,
        })
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn loop_plays(&self) -> Option<u16> {
        (self.loop_count != 0).then_some(self.loop_count.min(u16::MAX as u32) as u16)
    }

    /// Zero denotes the file's infinite loop marker.
    pub fn original_loop_count(&self) -> u32 {
        self.loop_count
    }

    pub fn display_delays(&self) -> &[u32] {
        &self.display_delays
    }

    pub fn original_frame_duration_ms(&self, index: usize) -> Option<f64> {
        self.frames.get(index).map(|frame| frame.duration_ms)
    }

    pub fn frame(
        &mut self,
        index: usize,
        cancelled: impl Fn() -> bool,
    ) -> anyhow::Result<Option<Frame>> {
        ensure!(
            index < self.frames.len(),
            "JPEG XL frame index is out of range"
        );
        if cancelled() {
            return Ok(None);
        }
        if let Some((_, (hit, delay))) = self.cache.iter().find(|(i, _)| *i == index) {
            return Ok(Some((clone_bgra(hit), *delay)));
        }

        if self.decode_index(index,cancelled)?.is_none() { return Ok(None); }
        let (w,h)=self.size;
        let shown = match &self.pixels {
            Raster::Bytes(samples) if w * h > MAX_PIXELS => {
                downscale_large_sdr(samples, w, h, self.max_side.min(LARGE_SDR_DISPLAY_SIDE))?
            }
            pixels => {
                let rgba = match pixels {
                    Raster::Bytes(samples) => samples.clone(),
                    Raster::Float(samples) => self.color.display(samples)?,
                };
                let img = image::RgbaImage::from_raw(w as u32, h as u32, rgba)
                    .context("Invalid JPEG XL pixels")?;
                to_bgra(shrink(img, self.max_side))
            }
        };
        let ms = self.display_delays[index];
        let size = shown.data.len();
        if size <= CACHE_BYTES {
            while self.cache_bytes + size > CACHE_BYTES || self.cache.len() >= 5 {
                if let Some((_, (old, _))) = self.cache.pop_front() {
                    self.cache_bytes -= old.data.len()
                }
            }
            self.cache_bytes += size;
            self.cache.push_back((index, (clone_bgra(&shown), ms)));
        }
        Ok(Some((shown, ms)))
    }

    fn decode_index(&mut self,index:usize,cancelled:impl Fn()->bool) -> anyhow::Result<Option<f64>> {
        ensure!(index<self.frames.len(),"JPEG XL frame index is out of range");
        if self.next.take() != Some(index) {
            let offset = self
                .decoder
                .start_new_frame(self.frames[index].seek_target)?;
            self.input.seek(offset)?;
        }
        let (w, h) = self.size;
        let mut delay = self.frames[index].duration_ms;
        loop {
            if cancelled() {
                return Ok(None);
            }
            let stride = w * self.pixels.bytes_per_pixel();
            let mut buffer = JxlOutputBuffer::new(self.pixels.as_bytes_mut(), h, stride);
            match self.decoder.process(
                &mut self.input,
                Some(std::slice::from_mut(&mut buffer)),
                None,
            )? {
                Event::FrameHeader => {
                    if let Some(value) = self
                        .decoder
                        .frame_header()
                        .and_then(|header| header.duration)
                    {
                        delay = value;
                    }
                }
                Event::FrameComplete { .. } => break,
                _ => anyhow::bail!("Incomplete animated JPEG XL frame"),
            }
        }
        self.next = Some(index + 1);
        Ok(Some(delay))
    }
}

// Large animated SDR needs one source-size decoder buffer, reused across
// frames. Sample it directly into the display-sized BGRA buffer so playback
// never clones a full frame just to downscale it. Bounded 2×2 stratified
// samples keep the amount of per-frame downscale work tied to the preview.
fn downscale_large_sdr(s: &[u8], w: usize, h: usize, max_side: u32) -> anyhow::Result<Bgra> {
    ensure!(w > 0 && h > 0 && s.len() == w * h * 4, "Invalid JPEG XL large preview geometry");
    let side = usize::try_from(max_side.max(1))?.min(w.max(h));
    let (ow, oh) = ((w * side / w.max(h)).max(1), (h * side / w.max(h)).max(1));
    let xmap = (0..ow).map(|i| {
        ((4*i + 1)*w/(4*ow), (4*i + 3)*w/(4*ow))
    }).collect::<Vec<_>>();
    let mut data = Vec::new();
    data.try_reserve_exact(ow * oh * 4)?;
    for y in 0..oh {
        let a = (4*y + 1)*h/(4*oh) * w * 4;
        let b = (4*y + 3)*h/(4*oh) * w * 4;
        for &(x0, x1) in &xmap {
            let (x0, x1) = (x0 * 4, x1 * 4);
            for c in [2, 1, 0] {
                data.push(((u16::from(s[a+x0+c]) + u16::from(s[a+x1+c])
                    + u16::from(s[b+x0+c]) + u16::from(s[b+x1+c]) + 2) / 4) as u8);
            }
            data.push(255);
        }
    }
    Ok(Bgra { width: ow as u32, height: oh as u32, data })
}

/// Structured PQ/HLG stills with arbitrary *valid* RGB primaries/white,
/// and grayscale. The named-gamut HDR PNG path remains unchanged.
pub(in crate::look) struct TaggedHdrStill {
    pub(in crate::look) size: (u32, u32),
    rgba: Vec<f32>,
    color: DisplayColor,
}
impl TaggedHdrStill {
    pub(in crate::look) fn read(mut bytes: &[u8]) -> anyhow::Result<Self> {
        let mut opts = options(false, true);
        opts.sample_limit = Some(MAX_F32_PIXELS * 4 + 1);
        let mut decoder = JxlDecoder::new(opts);
        ensure!(decoder.process(&mut bytes, None, None)? == Event::BasicInfo, "Missing JPEG XL still HDR info");
        let info = decoder.basic_info().context("Missing JPEG XL still HDR size")?;
        let (w,h) = info.size;
        let n = w.checked_mul(h).filter(|&n|(1..=MAX_F32_PIXELS).contains(&n))
            .context("JPEG XL still HDR exceeds the Float32 canvas budget")?;
        ensure!(info.animation.is_none() && w <= 8192 && h <= 8192 && info.extra_channels.len() <= MAX_EXTRAS,
            "Unsupported JPEG XL still HDR layout");
        let extras = info.extra_channels.len();
        ensure!(is_known_hdr(decoder.embedded_color_profile()), "JPEG XL still needs a known PQ or HLG transfer");
        decoder.set_pixel_format(JxlPixelFormat::rgba_f32(extras))?;
        let color = DisplayColor::new(decoder.output_color_profile(), false)?;
        ensure!(color.hdr(), "JPEG XL decoder did not retain the HDR transfer");
        let mut raster = Raster::Float(Vec::new());
        raster.allocate(n * 4)?;
        loop {
            let mut output = JxlOutputBuffer::new(raster.as_bytes_mut(),h,w * 16);
            match decoder.process(&mut bytes, Some(std::slice::from_mut(&mut output)), None)? {
                Event::FrameHeader => {}
                Event::FrameComplete { has_more_frames: false } => break,
                _ => anyhow::bail!("Incomplete JPEG XL HDR still"),
            }
        }
        let Raster::Float(rgba) = raster else { unreachable!() };
        Ok(Self{size:(w as u32,h as u32),rgba,color})
    }
    pub(in crate::look) fn straight_nits(&self,x:u32,y:u32) -> ([f32;3],f32) {
        let i=(y as usize * self.size.0 as usize+x as usize)*4;
        let vals = &self.rgba[i..i+4];
        let nits = self.color.native_nits([vals[0],vals[1],vals[2]].map(finite)).unwrap_or([0.;3]);
        (nits,finite(vals[3]).clamp(0.,1.))
    }
}

pub(super) enum Raster {
    Bytes(Vec<u8>),
    Float(Vec<f32>),
}
impl Raster {
    pub(super) fn allocate(&mut self, samples: usize) -> anyhow::Result<()> {
        match self {
            Self::Bytes(p) => {
                p.try_reserve_exact(samples)?;
                p.resize(samples, 0);
            }
            Self::Float(p) => {
                p.try_reserve_exact(samples)?;
                p.resize(samples, 0.);
            }
        }
        Ok(())
    }
    pub(super) fn bytes_per_pixel(&self) -> usize {
        match self {
            Self::Bytes(_) => 4,
            Self::Float(_) => 16,
        }
    }
    pub(super) fn as_bytes_mut(&mut self) -> &mut [u8] {
        match self {
            Self::Bytes(p) => p,
            Self::Float(p) => {
                // The output is explicitly native-endian f32; all bit patterns
                // are valid and Vec<f32> guarantees the decoder's alignment.
                unsafe { std::slice::from_raw_parts_mut(p.as_mut_ptr().cast::<u8>(), p.len() * 4) }
            }
        }
    }
}

const ID_MATRIX: [[f32; 3]; 3] = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];

fn is_known_hdr(profile: Option<&JxlColorProfile>) -> bool {
    matches!(
        profile,
        Some(JxlColorProfile::Simple(
            JxlColorEncoding::RgbColorSpace {
                transfer_function: JxlTransferFunction::PQ | JxlTransferFunction::HLG,
                ..
            } | JxlColorEncoding::GrayscaleColorSpace {
                transfer_function: JxlTransferFunction::PQ | JxlTransferFunction::HLG,
                ..
            }
        ))
    )
}

pub(super) fn is_srgb(profile: Option<&JxlColorProfile>) -> bool {
    matches!(
        profile,
        Some(JxlColorProfile::Simple(
            JxlColorEncoding::RgbColorSpace {
                white_point: JxlWhitePoint::D65,
                primaries: JxlPrimaries::SRGB,
                transfer_function: JxlTransferFunction::SRGB,
                ..
            } | JxlColorEncoding::GrayscaleColorSpace {
                white_point: JxlWhitePoint::D65,
                transfer_function: JxlTransferFunction::SRGB,
                ..
            }
        ))
    )
}

pub(super) enum DisplayColor {
    Srgb,
    Simple {
        to_srgb: [[f32; 3]; 3],
        transfer: JxlTransferFunction,
        linear_hdr: bool,
    },
    Icc {
        tx: Arc<TransformF32Executor>,
        gray: bool,
    },
}

impl DisplayColor {
    pub(super) fn new(profile: Option<&JxlColorProfile>, source_float: bool) -> anyhow::Result<Self> {
        if is_srgb(profile) {
            return Ok(Self::Srgb);
        }
        let profile = profile.context("Missing JPEG XL output profile")?;
        let (matrix, transfer) = match profile {
            JxlColorProfile::Simple(JxlColorEncoding::RgbColorSpace {
                white_point,
                primaries,
                transfer_function,
                ..
            }) => {
                let transform =
                    if *white_point == JxlWhitePoint::D65 && *primaries == JxlPrimaries::SRGB {
                        ID_MATRIX
                    } else {
                        let [(rx, ry), (gx, gy), (bx, by)] = match primaries {
                            JxlPrimaries::SRGB => [(0.640, 0.330), (0.300, 0.600), (0.150, 0.060)],
                            p => p.to_xy_coords(),
                        };
                        let (wx, wy) = white_point.to_xy_coords();
                        let c = Chromaticities {
                            red: Vec2(rx, ry),
                            green: Vec2(gx, gy),
                            blue: Vec2(bx, by),
                            white: Vec2(wx, wy),
                        };
                        super::super::hdr_viewer::chromaticities_to_rec709(c, c.white)
                            .context("Unsupported JPEG XL primaries")?
                    };
                (transform, transfer_function.clone())
            }
            JxlColorProfile::Simple(JxlColorEncoding::GrayscaleColorSpace {
                transfer_function,
                ..
            }) => (ID_MATRIX, transfer_function.clone()),
            JxlColorProfile::Icc(bytes) => {
                ensure!(
                    bytes.len() <= 4 * 1024 * 1024,
                    "Animated JPEG XL ICC profile exceeds bounds"
                );
                let src = ColorProfile::new_from_slice(bytes)?;
                let gray = src.color_space == DataColorSpace::Gray;
                ensure!(
                    gray || src.color_space == DataColorSpace::Rgb,
                    "Unsupported JPEG XL ICC color model"
                );
                let src_layout = if gray { Layout::Gray } else { Layout::Rgba };
                let tx = src.create_transform_f32(
                    src_layout,
                    &ColorProfile::new_srgb(),
                    Layout::Rgba,
                    TransformOptions::default(),
                )?;
                return Ok(Self::Icc { tx, gray });
            }
            _ => anyhow::bail!("Unsupported JPEG XL rendered color space"),
        };
        if let JxlTransferFunction::Gamma(g) = transfer {
            ensure!(g.is_finite() && g > 0., "Invalid JPEG XL gamma");
        }
        let linear_hdr = source_float && transfer == JxlTransferFunction::Linear;
        Ok(Self::Simple {
            to_srgb: matrix,
            transfer,
            linear_hdr,
        })
    }

    pub(super) fn display(&self, samples: &[f32]) -> anyhow::Result<Vec<u8>> {
        let mut dest = Vec::new();
        dest.try_reserve_exact(samples.len())?;
        if let Self::Icc { tx, gray } = self {
            let mut input = [0.; 4096];
            let mut converted = [0.; 4096];
            for src in samples.chunks(4096) {
                let count = src.len() / 4;
                if *gray {
                    for (i, p) in src.chunks_exact(4).enumerate() {
                        input[i] = finite(p[0]).clamp(0., 1.);
                    }
                } else {
                    for (out, input) in input.iter_mut().zip(src) {
                        *out = finite(*input).clamp(0., 1.);
                    }
                }
                tx.transform(
                    &input[..if *gray { count } else { src.len() }],
                    &mut converted[..src.len()],
                )?;
                for (p, q) in converted[..src.len()]
                    .chunks_exact(4)
                    .zip(src.chunks_exact(4))
                {
                    dest.extend_from_slice(&[byte(p[0]), byte(p[1]), byte(p[2]), byte(q[3])]);
                }
            }
        } else {
            for p in samples.chunks_exact(4) {
                let rgb = [p[0], p[1], p[2]].map(finite);
                let [r, g, b] = self.pixel(rgb);
                dest.extend_from_slice(&[r, g, b, byte(p[3])]);
            }
        }
        Ok(dest)
    }

    fn hdr(&self)->bool {
        matches!(self,Self::Simple {transfer:JxlTransferFunction::PQ|JxlTransferFunction::HLG,..}
            | Self::Simple {linear_hdr:true,..})
    }

    fn native_nits(&self,rgb:[f32;3])->Option<[f32;3]> {
        let Self::Simple {to_srgb,transfer,linear_hdr}=self else {return None;};
        if *transfer==JxlTransferFunction::PQ {
            let nits=color::hdr_source_linear_nits(rgb.map(|v|v.clamp(0.,1.)),1,16);
            return Some(map(*to_srgb,nits));
        }
        if *transfer==JxlTransferFunction::HLG {
            let light=rgb.map(|v|{
                let v=v.clamp(0.,1.);
                if v<=0.5 {v*v/3.} else {(((v-0.559_910_7)/0.178_832_77).exp()+0.284_668_92)/12.}
            });
            let converted=map(*to_srgb,light);
            let y=dot([0.2126,0.7152,0.0722],converted).max(0.);
            return Some(converted.map(|v|v*(1000.*y.powf(0.2))));
        }
        linear_hdr.then(||map(*to_srgb,rgb).map(|v|v*80.))
    }

    fn pixel(&self, rgb: [f32; 3]) -> [u8; 3] {
        if let Some(nits)=self.native_nits(rgb) { return color::tone_map_nits(nits); }
        match self {
            Self::Srgb => rgb.map(byte),
            Self::Simple {to_srgb,transfer,..} => map(*to_srgb,rgb.map(|n|decode_sdr(n,transfer))).map(color::srgb_byte),
            Self::Icc { .. } => unreachable!("ICC transforms run in bounded batches"),
        }
    }
}

fn finite(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(-1.0e20, 1.0e20)
    } else {
        0.
    }
}
fn byte(v: f32) -> u8 {
    (finite(v).clamp(0., 1.) * 255.).round() as u8
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn map(matrix: [[f32; 3]; 3], rgb: [f32; 3]) -> [f32; 3] {
    matrix.map(|row| dot(row, rgb))
}
fn decode_sdr(v: f32, t: &JxlTransferFunction) -> f32 {
    let unsigned = v.abs().min(16.);
    let light = match t {
        JxlTransferFunction::Linear => return v,
        JxlTransferFunction::SRGB if unsigned <= 0.04045 => unsigned / 12.92,
        JxlTransferFunction::SRGB => ((unsigned + 0.055) / 1.055).powf(2.4),
        // Do not mirror the power curve for negative BT.709 RGB.
        JxlTransferFunction::BT709 if v < 0.081 => return v / 4.5,
        JxlTransferFunction::BT709 => ((unsigned + 0.099) / 1.099).powf(1. / 0.45),
        JxlTransferFunction::Gamma(g) => unsigned.powf(g.recip()),
        JxlTransferFunction::DCI => unsigned.powf(2.6),
        _ => unreachable!("HDR transfer handled separately"),
    };
    light.copysign(v)
}

// Quantize cumulative frame boundaries, not each frame in isolation:
// 60 fps uses 17/16/17 ms, without a 20 ms floor or accumulating rounding drift.
// Truly sub-millisecond frames get a small floor so playback cannot busy-loop.
fn timeline_delays(ms: impl IntoIterator<Item = f64>) -> Vec<u32> {
    let mut end: f64 = 0.;
    ms.into_iter().map(|delay| {
        let start = end.round();
        end += if delay.is_finite() { delay.clamp(0., f64::from(u32::MAX)) } else { 0. };
        (end.round() - start).clamp(1., f64::from(u32::MAX)) as u32
    }).collect()
}

#[cfg(test)]
mod timing_tests {
    use super::*;

    #[test]
    fn rounds_frame_boundaries_without_slowing_sixty_fps() {
        let delays = timeline_delays([1000. / 60.; 60]);
        assert_eq!(&delays[..3], &[17, 16, 17]);
        assert_eq!(delays.iter().sum::<u32>(), 1000);
        assert_eq!(timeline_delays([0., 4., 10., 20., 50.]), [1, 4, 10, 20, 50]);
    }
}

fn clone_bgra(b: &Bgra) -> Bgra {
    Bgra {
        width: b.width,
        height: b.height,
        data: b.data.clone(),
    }
}
