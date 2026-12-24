//! Local native software AV1 fallback. The C shim owns every dav1d ABI struct.
use std::{ffi::c_void, ptr::NonNull, sync::Arc};
use filmcraft_frame::{Chroma, PixelData, VideoFrame};
use crate::{CodecError, Result, video::{DecodedFrame, VideoDecoder}};

#[repr(C)]
struct Picture {
    planes: [*const u8; 3],
    stride: [isize; 2],
    pts: i64,
    w: i32,
    h: i32,
    depth: i32,
    layout: i32,
    matrix: i32,
    transfer: i32,
    primaries: i32,
    full_range: i32,
}
unsafe extern "C" {
    fn dl_dav1d_open(ctx: *mut *mut c_void, threads: i32) -> i32;
    fn dl_dav1d_close(ctx: *mut c_void);
    fn dl_dav1d_reset(ctx: *mut c_void);
    fn dl_dav1d_process(ctx: *mut c_void, data: *const u8, len: usize, pts: i64,
        emit: unsafe extern "C" fn(*mut c_void, *const Picture) -> i32, opaque: *mut c_void) -> i32;
}
pub(crate) struct Native {
    ctx: NonNull<c_void>,
    config: Vec<u8>,
    primed: bool,
    limited: bool,
}
// SAFETY: Native exclusively owns the context; calls require &mut self.
// There are no installed callbacks except the synchronous picture drain.
unsafe impl Send for Native {}

impl Native {
    pub(crate) fn new(config: Vec<u8>) -> Result<Self> {
        let mut ctx = std::ptr::null_mut();
        let limited = filmcraft_media::cancel::background();
        let threads = if limited {1} else {std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 4))};
        let err = unsafe { dl_dav1d_open(&mut ctx, threads as i32) };
        if err != 0 { return Err(CodecError::Decode(format!("dav1d open: {err}"))); }
        Ok(Self { ctx: NonNull::new(ctx).ok_or_else(|| CodecError::Decode("dav1d open returned no context".into()))?, config, primed: false, limited })
    }
    fn process(&self, bytes: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let mut frames = Vec::new();
        let err = unsafe { dl_dav1d_process(self.ctx.as_ptr(), bytes.as_ptr(), bytes.len(),
            pts, picture, (&mut frames as *mut Vec<DecodedFrame>).cast()) };
        if err < 0 { Err(CodecError::Decode(format!("dav1d decode: {err}"))) } else { Ok(frames) }
    }
}
impl Drop for Native {
    fn drop(&mut self) { unsafe { dl_dav1d_close(self.ctx.as_ptr()) } }
}
impl VideoDecoder for Native {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        if !self.primed {
            if !self.config.is_empty() { self.process(&self.config, pts)?; }
            self.primed = true;
        }
        self.process(sample, pts)
    }
    fn flush(&mut self) -> Vec<DecodedFrame> { self.process(&[], 0).unwrap_or_default() }
    fn reset(&mut self) {
        unsafe { dl_dav1d_reset(self.ctx.as_ptr()) }
        self.primed = false;
    }
    fn name(&self) -> &str { "dav1d AV1" }
    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        Some(filmcraft_av1::is_key_frame_unit(sample))
    }
    fn thread_limited(&self) -> bool { self.limited }
}

unsafe fn plane<T: Copy>(ptr: *const u8, stride: isize, w: usize, h: usize, neutral: Option<T>) -> Option<Vec<T>> {
    let mut dst = Vec::new();
    let bytes = w.checked_mul(std::mem::size_of::<T>())?;
    let cells = w.checked_mul(h)?;
    dst.try_reserve_exact(cells).ok()?;
    if let Some(v) = neutral {
        dst.resize(cells, v);
    } else {
        if ptr.is_null() || stride.unsigned_abs() < bytes || ptr.align_offset(std::mem::align_of::<T>()) != 0
            || stride % std::mem::align_of::<T>() as isize != 0 {
            return None;
        }
        for y in 0..h {
            let offset = stride.checked_mul(y as isize)?;
            // SAFETY: The live dav1d picture describes this row and its stride;
            // the C caller keeps it alive until this callback returns.
            let row = unsafe { std::slice::from_raw_parts(ptr.offset(offset).cast::<T>(), w) };
            dst.extend_from_slice(row);
        }
    }
    Some(dst)
}
unsafe extern "C" fn picture(user: *mut c_void, ptr: *const Picture) -> i32 {
    // SAFETY: Both pointers are provided by the synchronous process call.
    let p = unsafe { &*ptr };
    let output = unsafe { &mut *user.cast::<Vec<DecodedFrame>>() };
    let Some(frame) = (unsafe { convert(p) }) else { return -22; };
    if output.try_reserve(1).is_err() { return -12; }
    output.push(frame);
    0
}
unsafe fn convert(p: &Picture) -> Option<DecodedFrame> {
    let w = usize::try_from(p.w).ok()?;
    let h = usize::try_from(p.h).ok()?;
    if w == 0 || h == 0 || w.checked_mul(h)? > 4096 * 2304 * 4 { return None; }
    let (chroma, cw, ch, mono) = match p.layout {
        0 => (Chroma::C420, w.div_ceil(2), h.div_ceil(2), true),
        1 => (Chroma::C420, w.div_ceil(2), h.div_ceil(2), false),
        2 => (Chroma::C422, w.div_ceil(2), h, false),
        3 => (Chroma::C444, w, h, false),
        _ => return None,
    };
    // SAFETY: Dims and sample type come from the live native picture.
    let data = unsafe { match p.depth {
        8 => PixelData::Yuv8 {
            planes: [
                Arc::new(plane(p.planes[0],p.stride[0],w,h,None)?),
                Arc::new(plane(p.planes[1],p.stride[1],cw,ch,mono.then_some(128u8))?),
                Arc::new(plane(p.planes[2],p.stride[1],cw,ch,mono.then_some(128u8))?),
            ], chroma, alpha: None },
        10 | 12 => {
            let neutral = mono.then_some(1u16 << (p.depth-1));
            PixelData::Yuv16 { planes: [
                Arc::new(plane(p.planes[0],p.stride[0],w,h,None)?),
                Arc::new(plane(p.planes[1],p.stride[1],cw,ch,neutral)?),
                Arc::new(plane(p.planes[2],p.stride[1],cw,ch,neutral)?),
            ], chroma, alpha: None, bits: p.depth as u32 }
        }
        _ => return None,
    } };
    let width = w as u32;
    let height = h as u32;
    let color = crate::hw_frame::av1_color(width,height,p.matrix as u8,p.transfer as u8,p.primaries as u8,p.full_range != 0);
    Some(DecodedFrame { pts:p.pts, draft:false, frame:VideoFrame {width,height,data,color,par:(1,1),pts:filmcraft_time::Tick::ZERO} })
}

