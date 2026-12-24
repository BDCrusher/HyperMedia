//! Precision-preserving re-encode of visible JPEG XL animation frames.
//! Source and destination use the existing verified libjxl pack.
use super::*;
#[path = "jxl_resize_samples.rs"]
mod resize_samples;
#[path = "exr_to_jxl.rs"]
pub(super) mod exr_to_jxl;

fn associated_alpha(bits:u32,exp:u32)->ExtraInfo {
    ExtraInfo{kind:0,bits,exp,dim_shift:0,name_len:0,associated:1,spot:[0.;4],cfa:0}
}
fn install_alpha(e:&Encoder<'_>,alpha:&ExtraInfo)->Result<()> {
    let dynamic=DecodeApi::get(&e.api)?;
    e.ok(unsafe{(dynamic.set_extra)(e.raw,0,alpha)},"Preserve OpenEXR associated alpha")
}

#[path = "jxl_reference_color.rs"]
mod reference_color;
pub(in crate::look) use reference_color::{cmyk_to_srgb, render_reference};
use std::{
    alloc::{Layout, alloc, dealloc},
    ffi::{CStr, c_char},
    ptr,
    sync::atomic::AtomicUsize,
};

/// Crop is [left, top, right, bottom) in oriented source pixels. Rotate
/// clockwise, then apply flips in the output's horizontal/vertical axes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JxlAnimationTransform {
    pub crop: Option<[u32; 4]>,
    pub clockwise_turns: u8,
    pub flip_horizontal: bool,
    pub flip_vertical: bool,
}

struct Geometry {
    crop: [usize; 4],
    out: (usize, usize),
    source: (usize, usize),
    transform: JxlAnimationTransform,
}
impl Geometry {
    fn new(w: u32, h: u32, transform: JxlAnimationTransform) -> Result<Self> {
        let [l, t, r, b] = transform.crop.unwrap_or([0, 0, w, h]);
        ensure!(
            l < r && t < b && r <= w && b <= h && transform.clockwise_turns < 4,
            "Invalid JPEG XL animation transform or crop"
        );
        let crop = [l, t, r, b].map(|v| v as usize);
        let out = if transform.clockwise_turns % 2 == 0 {
            (r - l, b - t)
        } else {
            (b - t, r - l)
        };
        Ok(Self {
            crop,
            out: (out.0 as usize, out.1 as usize),
            source: (w as usize, h as usize),
            transform,
        })
    }
    fn transform<'a>(
        &self,
        input: &'a [u8],
        output: &'a mut Vec<u8>,
        bpp: usize,
    ) -> Result<&'a [u8]> {
        let (sw, sh) = self.source;
        ensure!(
            input.len() == sw * sh * bpp,
            "JPEG XL native raster has an unexpected length"
        );
        let (ow, oh) = self.out;
        let [l, t, r, b] = self.crop;
        if self.transform.clockwise_turns == 0
            && !self.transform.flip_horizontal
            && !self.transform.flip_vertical
            && self.crop == [0, 0, sw, sh]
        {
            return Ok(input);
        }
        output.clear();
        output.try_reserve_exact(ow * oh * bpp)?;
        let (cw, ch) = (r - l, b - t);
        for row in 0..oh {
            let y = if self.transform.flip_vertical {
                oh - 1 - row
            } else {
                row
            };
            if self.transform.clockwise_turns == 0 && !self.transform.flip_horizontal {
                let at = ((t + y) * sw + l) * bpp;
                output.extend_from_slice(&input[at..at + ow * bpp]);
                continue;
            }
            for col in 0..ow {
                let x = if self.transform.flip_horizontal {
                    ow - 1 - col
                } else {
                    col
                };
                let (x, y) = match self.transform.clockwise_turns {
                    0 => (x, y),
                    1 => (y, ch - 1 - x),
                    2 => (cw - 1 - x, ch - 1 - y),
                    3 => (cw - 1 - y, x),
                    _ => unreachable!(),
                };
                let offset = ((t + y) * sw + l + x) * bpp;
                output.extend_from_slice(&input[offset..offset + bpp]);
            }
        }
        Ok(output)
    }
}

#[repr(C)]
struct ExtraInfo {
    kind: i32,
    bits: u32,
    exp: u32,
    dim_shift: u32,
    name_len: u32,
    associated: i32,
    spot: [f32; 4],
    cfa: u32,
}

const MAX_DECODER_HEAP: usize = 512 << 20;
const ALIGNMENT: usize = 64;
#[repr(C)]
struct MemoryManager {
    opaque: Ptr,
    alloc: unsafe extern "C" fn(Ptr, usize) -> Ptr,
    free: unsafe extern "C" fn(Ptr, Ptr),
}
unsafe extern "C" fn take_memory(opaque: Ptr, bytes: usize) -> Ptr {
    let Some(total) = bytes.checked_add(ALIGNMENT) else {
        return ptr::null_mut();
    };
    let Ok(layout) = Layout::from_size_align(total, ALIGNMENT) else {
        return ptr::null_mut();
    };
    // The decoder guard owns this counter longer than any callback.
    let used = unsafe { &*opaque.cast::<AtomicUsize>() };
    if used
        .try_update(Ordering::AcqRel, Ordering::Relaxed, |now| {
            now.checked_add(total).filter(|&n| n <= MAX_DECODER_HEAP)
        })
        .is_err()
    {
        return ptr::null_mut();
    }
    let base = unsafe { alloc(layout) };
    if base.is_null() {
        used.fetch_sub(total, Ordering::AcqRel);
        return ptr::null_mut();
    }
    unsafe {
        base.cast::<usize>().write(total);
        base.add(ALIGNMENT).cast()
    }
}
unsafe extern "C" fn release_memory(opaque: Ptr, data: Ptr) {
    if data.is_null() {
        return;
    }
    let base = unsafe { data.cast::<u8>().sub(ALIGNMENT) };
    let total = unsafe { base.cast::<usize>().read() };
    // The size was validated and initialized by take_memory. The allocator
    // contract returns each live pointer to this function at most once.
    unsafe { dealloc(base, Layout::from_size_align_unchecked(total, ALIGNMENT)) };
    unsafe { &*opaque.cast::<AtomicUsize>() }.fetch_sub(total, Ordering::AcqRel);
}

type GetF<T> = unsafe extern "C" fn(Ptr, *mut T) -> i32;
struct DecodeApi {
    create: unsafe extern "C" fn(*const MemoryManager) -> Ptr,
    destroy: unsafe extern "C" fn(Ptr),
    subscribe: unsafe extern "C" fn(Ptr, i32) -> i32,
    set_input: unsafe extern "C" fn(Ptr, *const u8, usize) -> i32,
    close: unsafe extern "C" fn(Ptr),
    process: unsafe extern "C" fn(Ptr) -> i32,
    basic: GetF<Basic>,
    extra: unsafe extern "C" fn(Ptr, usize, *mut ExtraInfo) -> i32,
    extra_name: unsafe extern "C" fn(Ptr, usize, *mut c_char, usize) -> i32,
    profile: unsafe extern "C" fn(Ptr, i32, *mut Color) -> i32,
    icc_size: unsafe extern "C" fn(Ptr, i32, *mut usize) -> i32,
    icc: unsafe extern "C" fn(Ptr, i32, *mut u8, usize) -> i32,
    frame: GetF<FrameHeader>,
    frame_name: unsafe extern "C" fn(Ptr, *mut c_char, usize) -> i32,
    buffer_size: unsafe extern "C" fn(Ptr, *const PixelFormat, *mut usize) -> i32,
    output: unsafe extern "C" fn(Ptr, *const PixelFormat, Ptr, usize) -> i32,
    render_spots: unsafe extern "C" fn(Ptr, i32) -> i32,
    extra_size: unsafe extern "C" fn(Ptr, *const PixelFormat, *mut usize, u32) -> i32,
    extra_output: unsafe extern "C" fn(Ptr, *const PixelFormat, Ptr, usize, u32) -> i32,
    extra_input: unsafe extern "C" fn(Ptr, *const PixelFormat, *const u8, usize, u32) -> i32,
    set_extra: unsafe extern "C" fn(Ptr, usize, *const ExtraInfo) -> i32,
    set_extra_name: unsafe extern "C" fn(Ptr, usize, *const c_char, usize) -> i32,
}
impl DecodeApi {
    fn get(lib: &Api) -> Result<Self> {
        macro_rules! get {
            ($name:literal) => {
                unsafe { mem::transmute(lib.symbol(concat!($name, "\0").as_bytes())?) }
            };
        }
        Ok(Self {
            create: get!("JxlDecoderCreate"),
            destroy: get!("JxlDecoderDestroy"),
            subscribe: get!("JxlDecoderSubscribeEvents"),
            set_input: get!("JxlDecoderSetInput"),
            close: get!("JxlDecoderCloseInput"),
            process: get!("JxlDecoderProcessInput"),
            basic: get!("JxlDecoderGetBasicInfo"),
            extra: get!("JxlDecoderGetExtraChannelInfo"),
            extra_name: get!("JxlDecoderGetExtraChannelName"),
            profile: get!("JxlDecoderGetColorAsEncodedProfile"),
            icc_size: get!("JxlDecoderGetICCProfileSize"),
            icc: get!("JxlDecoderGetColorAsICCProfile"),
            frame: get!("JxlDecoderGetFrameHeader"),
            frame_name: get!("JxlDecoderGetFrameName"),
            buffer_size: get!("JxlDecoderImageOutBufferSize"),
            output: get!("JxlDecoderSetImageOutBuffer"),
            render_spots: get!("JxlDecoderSetRenderSpotcolors"),
            extra_size: get!("JxlDecoderExtraChannelBufferSize"),
            extra_output: get!("JxlDecoderSetExtraChannelBuffer"),
            extra_input: get!("JxlEncoderSetExtraChannelBuffer"),
            set_extra: get!("JxlEncoderSetExtraChannelInfo"),
            set_extra_name: get!("JxlEncoderSetExtraChannelName"),
        })
    }
}
struct Decoder<'a> {
    d: &'a DecodeApi,
    raw: Ptr,
    _counter: Box<AtomicUsize>,
    // The C decoder borrows the complete input and may access it until dropped.
    _input: &'a [u8],
}
impl Drop for Decoder<'_> {
    fn drop(&mut self) {
        unsafe { (self.d.destroy)(self.raw) }
    }
}
impl<'a> Decoder<'a> {
    fn new(d: &'a DecodeApi, input: &'a [u8]) -> Result<Self> {
        Self::with_events(d, input, BASIC | COLOR | FRAME | FULL_IMAGE)
    }
    fn with_events(d: &'a DecodeApi, input: &'a [u8], events: i32) -> Result<Self> {
        let mut counter = Box::new(AtomicUsize::new(0));
        let manager = MemoryManager {
            opaque: ptr::from_mut(counter.as_mut()).cast(),
            alloc: take_memory,
            free: release_memory,
        };
        let raw = unsafe { (d.create)(&manager) };
        ensure!(
            !raw.is_null(),
            "Could not allocate a bounded JPEG XL decoder"
        );
        let decoder = Self {
            d,
            raw,
            _counter: counter,
            _input: input,
        };
        ok(
            unsafe { (d.render_spots)(raw, 0) },
            "Disable spot color compositing",
        )?;
        ok(
            unsafe { (d.subscribe)(raw, events) },
            "Subscribe to JPEG XL events",
        )?;
        ok(
            unsafe { (d.set_input)(raw, input.as_ptr(), input.len()) },
            "Read source JPEG XL",
        )?;
        unsafe { (d.close)(raw) };
        Ok(decoder)
    }
    fn get<T>(&self, get: GetF<T>, step: &str) -> Result<T> {
        let mut out = mem::MaybeUninit::<T>::zeroed();
        ok(unsafe { get(self.raw, out.as_mut_ptr()) }, step)?;
        Ok(unsafe { out.assume_init() })
    }
}
const BASIC: i32 = 0x40;
const COLOR: i32 = 0x100;
const FRAME: i32 = 0x400;
const FULL_IMAGE: i32 = 0x1000;
const NEED_BUFFER: i32 = 5;
fn ok(status: i32, step: &str) -> Result<()> {
    ensure!(
        status == 0,
        "{step}: JPEG XL decoder failed (status {status})"
    );
    Ok(())
}
#[path = "jxl_embedded_preview.rs"]
mod embedded_preview;
pub use embedded_preview::{save_embedded_preview_sdr, save_embedded_preview_float};

// Pinned libjxl represents up to 23 mantissa bits in its Float32 transport.
fn valid_float_depth(bits: u32, exponent: u32) -> bool {
    (1..=8).contains(&exponent) && (exponent + 3..=exponent + 24).contains(&bits)
}

fn split_primary_alpha(info: &Basic) -> bool {
    info.alpha_exp == 0 && (23..=24).contains(&info.alpha_bits) && info.bits < 23
}

fn buffer_format(info: &Basic) -> Result<PixelFormat> {
    ensure!(
        info.extras <= 8 && matches!(info.colors, 1 | 3),
        "JPEG XL export requires gray or RGB with at most eight extra planes"
    );
    let is_float = info.exp != 0;
    ensure!(
        info.bits > 0
            && if is_float {
                valid_float_depth(info.bits, info.exp)
            } else {
                info.bits <= 24
            },
        "The source JPEG XL color precision cannot be preserved by this export"
    );
    if info.alpha_bits > 0 {
        ensure!(
            if info.alpha_exp != 0 {
                valid_float_depth(info.alpha_bits, info.alpha_exp)
            } else {
                info.alpha_bits <= 24
            },
            "The source JPEG XL alpha precision cannot be preserved by this export"
        );
    }
    let alpha_bits = if split_primary_alpha(info) {
        0
    } else {
        info.alpha_bits
    };
    let packed_bits = info.bits.max(alpha_bits);
    Ok(PixelFormat {
        channels: info.colors + u32::from(alpha_bits > 0),
        kind: if is_float || info.alpha_exp != 0 || packed_bits > 16 {
            0
        } else if packed_bits <= 8 {
            2
        } else {
            3
        },
        endian: 0,
        align: 0,
    })
}
fn configure_color(d: &Decoder<'_>, e: &Encoder<'_>) -> Result<()> {
    // Use original structured profile (not its generated ICC equivalent)
    // whenever present so Linear, PQ and HLG remain signaled authentically.
    let mut profile = mem::MaybeUninit::<Color>::zeroed();
    if unsafe { (d.d.profile)(d.raw, 0, profile.as_mut_ptr()) } == 0 {
        let profile = unsafe { profile.assume_init() };
        ensure!(
            matches!(profile.space, 0 | 1),
            "Unsupported native JPEG XL color model"
        );
        e.ok(
            unsafe { (e.api.set_color)(e.raw, &profile) },
            "Preserve JPEG XL source color encoding",
        )?;
    } else {
        let mut size = 0usize;
        ok(
            unsafe { (d.d.icc_size)(d.raw, 0, &mut size) },
            "Read original JPEG XL ICC size",
        )?;
        ensure!(
            (1..=4 << 20).contains(&size),
            "Original JPEG XL ICC profile exceeds the export limit"
        );
        let mut profile = vec![0u8; size];
        ok(
            unsafe { (d.d.icc)(d.raw, 0, profile.as_mut_ptr(), size) },
            "Read original JPEG XL ICC profile",
        )?;
        e.ok(
            unsafe { (e.api.set_icc)(e.raw, profile.as_ptr(), size) },
            "Preserve original JPEG XL ICC profile",
        )?;
    }
    Ok(())
}
fn bytes_per_sample(kind: i32) -> usize {
    match kind {
        0 => 4,
        2 => 1,
        3 => 2,
        _ => unreachable!(),
    }
}

struct Plane {
    index: u32,
    format: PixelFormat,
    full_float: bool,
    raw_integer_bits: Option<u32>,
    pixels: Vec<u8>,
    output: Vec<u8>,
}
fn configure_planes(
    d: &Decoder<'_>,
    e: &Encoder<'_>,
    basic: &Basic,
    source_pixels: usize,
    mut frame_bytes: usize,
) -> Result<Vec<Plane>> {
    let mut planes = Vec::new();
    let mut seen_alpha = false;
    for index in 0..basic.extras {
        let mut extra = mem::MaybeUninit::<ExtraInfo>::zeroed();
        ok(
            unsafe { (d.d.extra)(d.raw, index as usize, extra.as_mut_ptr()) },
            "Read original JPEG XL extra plane",
        )?;
        let extra = unsafe { extra.assume_init() };
        ensure!(
            extra.dim_shift == 0 && extra.name_len <= 1024,
            "Cannot exactly re-encode subsampled or oversized named JPEG XL extra planes"
        );
        // Full-resolution scalar planes, not indexed sensor mosaics or CMYK.
        ensure!(
            matches!(extra.kind, 0..=3 | 6 | 15 | 16),
            "Unsupported JPEG XL extra plane type {}",
            extra.kind
        );
        ensure!(
            extra.bits > 0
                && if extra.exp == 0 {
                    extra.bits <= 24
                } else {
                    valid_float_depth(extra.bits, extra.exp)
                },
            "Cannot preserve source JPEG XL extra plane sample precision"
        );
        // libjxl's lower-color-depth conversion can round a high-depth extra
        // plane by one. Read such independent planes from raw integer grids.
        let raw_integer_bits =
            (extra.exp == 0 && extra.bits >= 23 && basic.bits < 23).then_some(extra.bits);
        e.ok(
            unsafe { (d.d.set_extra)(e.raw, index as usize, &extra) },
            "Preserve JPEG XL extra plane metadata",
        )?;
        if extra.name_len > 0 {
            let mut name = vec![0u8; extra.name_len as usize + 1];
            ok(
                unsafe {
                    (d.d.extra_name)(d.raw, index as usize, name.as_mut_ptr().cast(), name.len())
                },
                "Read original JPEG XL extra plane name",
            )?;
            let name = CStr::from_bytes_with_nul(&name)?;
            e.ok(
                unsafe {
                    (d.d.set_extra_name)(
                        e.raw,
                        index as usize,
                        name.as_ptr(),
                        name.to_bytes().len(),
                    )
                },
                "Preserve JPEG XL extra plane name",
            )?;
        }
        if extra.kind == 0 && !seen_alpha {
            ensure!(
                extra.bits == basic.alpha_bits && extra.exp == basic.alpha_exp,
                "JPEG XL primary alpha metadata mismatch"
            );
            seen_alpha = true;
            if !split_primary_alpha(basic) {
                // Libjxl interleaves the first alpha unless we explicitly use
                // the independent integer grid as the input to the encoder.
                continue;
            }
            // The separate plane also preserves associated alpha: keep its
            // original flag and transform the stored color samples without
            // dividing by alpha (which would round or erase zero-alpha RGB).
        }
        let format = PixelFormat {
            channels: 1,
            kind: if extra.exp != 0 || extra.bits > 16 {
                0
            } else if extra.bits <= 8 {
                2
            } else {
                3
            },
            endian: 0,
            align: 0,
        };
        let size = source_pixels * bytes_per_sample(format.kind);
        frame_bytes += size;
        ensure!(
            frame_bytes <= 192 << 20,
            "JPEG XL source planes exceed the per-frame export budget"
        );
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(size)?;
        pixels.resize(size, 0);
        planes.push(Plane {
            index,
            format,
            full_float: extra.exp != 0 && extra.bits == 32,
            raw_integer_bits,
            pixels,
            output: Vec::new(),
        });
    }
    ensure!(
        seen_alpha == (basic.alpha_bits != 0),
        "JPEG XL alpha metadata mismatch"
    );
    Ok(planes)
}

/// Used only for exceptional high-depth planes. Require an independent,
/// unrotated full-size grid of unsigned integer samples; never fall back to
/// resampled or composited floating-point output on the "lossless" route.
fn fill_native_integer_planes(
    image: &jxl_oxide::JxlImage,
    frame: usize,
    ticks: u32,
    source: (usize, usize),
    planes: &mut [Plane],
) -> Result<()> {
    use jxl_render::ImageBuffer;
    let header = image
        .frame_header(frame)
        .context("Missing integer plane frame header")?;
    ensure!(
        !header.have_crop && header.resets_canvas && header.duration == ticks,
        "Exact mixed-depth export needs full replacement frames"
    );
    let render = image
        .render_frame(frame)
        .map_err(anyhow::Error::from_boxed)
        .context("Read native integer plane")?;
    ensure!(
        render.orientation() == 1,
        "Exact mixed-depth export needs an unrotated source grid"
    );
    let (_, buffers) = render.extra_channels();
    for plane in planes.iter_mut().filter(|p| p.raw_integer_bits.is_some()) {
        let bits = plane.raw_integer_bits.unwrap();
        let Some(ImageBuffer::I32(grid)) = buffers.get(plane.index as usize) else {
            bail!("Exact mixed-depth export needs an original integer sample grid");
        };
        ensure!(
            (grid.width(), grid.height()) == source,
            "Unexpected mixed-depth plane dimensions"
        );
        let max = (1u32 << bits) - 1;
        for (&n, dst) in grid.buf().iter().zip(plane.pixels.chunks_exact_mut(4)) {
            ensure!(
                n >= 0 && n as u32 <= max,
                "Invalid mixed-depth integer sample"
            );
            let sample = (f64::from(n) / f64::from(max)) as f32;
            dst.copy_from_slice(&sample.to_ne_bytes());
        }
    }
    Ok(())
}

fn account_slice(slice: &[u8], kind: i32, accumulated: &mut u64) -> Result<()> {
    *accumulated += slice.len() as u64;
    ensure!(
        *accumulated <= MAX_FRAME_BYTES,
        "JPEG XL re-encode exceeds the 256 MiB decoded frame budget"
    );
    if kind == 0 {
        ensure!(
            slice
                .chunks_exact(4)
                .all(|v| f32::from_ne_bytes(v.try_into().unwrap()).is_finite()),
            "JPEG XL float image contains non-finite samples"
        );
    }
    Ok(())
}

/// Re-encode the coalesced visible frames of a native original-profile JPEG XL
/// animation, without routing samples through the SDR preview. Full-resolution supported
/// extra planes are preserved. Source boxes and internal reference layers are not re-encoded.
pub fn save_composed_jxl(
    source: &Path,
    target: &Path,
    pinned_bin: &Path,
    transform: JxlAnimationTransform,
) -> Result<usize> {
    save_composed(source, target, pinned_bin, transform, true, None)
}

/// Losslessly re-encode a single original-profile JPEG XL image, optionally
/// transforming its oriented canvas and all supported full-resolution planes.
/// Source container boxes and embedded previews are not re-encoded.
pub fn save_composed_jxl_still(
    source: &Path,
    target: &Path,
    pinned_bin: &Path,
    transform: JxlAnimationTransform,
) -> Result<()> {
    save_composed(source, target, pinned_bin, transform, false, None).map(|_| ())
}

/// Resample an original-profile still without reducing its bit depth or
/// silently discarding data planes. Save to a lossless JPEG XL copy.
pub fn save_resized_jxl_still(
    source:&Path,target:&Path,pinned_bin:&Path,transform:JxlAnimationTransform,size:(u32,u32)
)->Result<()> {
    let size=(size.0 as usize,size.1 as usize);
    ensure!(resize_samples::size_ok(size),"Resize supports up to 8192 pixels per side and 8,388,608 pixels");
    save_composed(source,target,pinned_bin,transform,false,Some(size)).map(|_|())
}

fn save_composed(
    source: &Path,
    target: &Path,
    pinned_bin: &Path,
    transform: JxlAnimationTransform,
    animated: bool,
    resize: Option<(usize,usize)>,
) -> Result<usize> {
    use std::os::windows::fs::OpenOptionsExt;
    let source_ext = source
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or_default();
    ensure!(
        source.is_absolute()
            && target.is_absolute()
            && target.symlink_metadata().is_err()
            && source_ext.eq_ignore_ascii_case("jxl"),
        "Invalid source or already existing JPEG XL destination"
    );
    let file = OpenOptions::new().read(true).share_mode(1).open(source)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && (2..=MAX_FILE).contains(&metadata.len()),
        "Source JPEG XL exceeds the byte limit"
    );
    let mut input = Vec::new();
    input.try_reserve_exact(metadata.len() as usize)?;
    file.take(MAX_FILE + 1).read_to_end(&mut input)?;
    ensure!(
        input.len() as u64 <= MAX_FILE,
        "Source JPEG XL exceeds the byte limit"
    );
    if resize.is_some() {
        ensure!(!super::super::jxl_gain::has_gain_box(source), "Resize cannot keep an authored HDR gain map aligned; use an exact crop instead");
    }
    let lib = Api::open(pinned_bin)?;
    let d = DecodeApi::get(&lib)?;
    let decoder = Decoder::new(&d, &input)?;
    let e = Encoder::new(&lib)?;

    let mut format = None::<PixelFormat>;
    let mut geo = None::<Geometry>;
    let mut pixels = Vec::new();
    let mut output = Vec::new();
    let mut alpha = false;
    let mut planes = Vec::new();
    let mut frame = None::<FrameHeader>;
    let mut name = Vec::new();
    let mut encoded = 0usize;
    let mut accumulated = 0u64;
    let mut bpp = 0;
    let mut configured = false;
    let mut conservative_modular = false;
    let mut pending_buffer = false;
    let mut raw_planes = None;
    loop {
        e.live()?;
        match unsafe { (d.process)(decoder.raw) } {
            BASIC if format.is_none() => {
                let mut basic = decoder.get(d.basic, "Read original JPEG XL animation header")?;
                if animated {
                    ensure!(
                        basic.animated != 0 && basic.anim.tps_num > 0 && basic.anim.tps_den > 0,
                        "Source JPEG XL has no animation"
                    );
                } else {
                    ensure!(
                        basic.animated == 0,
                        "Source JPEG XL is animated; use lossless animation export"
                    );
                }
                ensure!(
                    basic.original != 0,
                    "JPEG XL source is transformed XYB: this precision-preserving re-encode needs an original-profile codestream"
                );
                let pix = buffer_format(&basic)?;
                let pixels_count = u64::from(basic.w) * u64::from(basic.h);
                ensure!(
                    basic.w <= MAX_AXIS
                        && basic.h <= MAX_AXIS
                        && (1..=MAX_PIXELS).contains(&pixels_count),
                    "Source image exceeds the JPEG XL canvas limit"
                );
                let shape = Geometry::new(basic.w, basic.h, transform)?;
                if resize.is_some() {
                    alpha=basic.alpha_bits>0;
                    ensure!(resize_samples::size_ok((basic.w as usize,basic.h as usize))
                        && basic.extras==u32::from(alpha) && basic.alpha_associated==0
                        && !split_primary_alpha(&basic),
                        "Resize needs a bounded still with only optional straight alpha. Save data planes separately for other layouts");
                }
                bpp = pix.channels as usize * bytes_per_sample(pix.kind);
                let size = pixels_count as usize * bpp;
                pixels.try_reserve_exact(size)?;
                pixels.resize(size, 0u8);
                let dimensions=resize.unwrap_or(shape.out);
                basic.w = dimensions.0 as u32;
                basic.h = dimensions.1 as u32;
                basic.intrinsic = [basic.w, basic.h];
                basic.orient = 1;
                basic.preview = 0;
                basic.preview_size = [0; 2];
                basic.container = 0;
                e.ok(
                    unsafe { (e.api.set_level)(e.raw, 10) },
                    "Set JPEG XL export level",
                )?;
                e.ok(
                    unsafe { (e.api.set_basic)(e.raw, &basic) },
                    "Preserve native JPEG XL header",
                )?;
                planes = configure_planes(&decoder, &e, &basic, pixels_count as usize, size)?;
                if planes.iter().any(|p| p.raw_integer_bits.is_some()) {
                    let image = jxl_oxide::JxlImage::builder()
                        .alloc_tracker(jxl_oxide::AllocTracker::with_limit(128 << 20))
                        .read(input.as_slice())
                        .map_err(anyhow::Error::from_boxed)
                        .context("Open mixed-depth JPEG XL for integer readback")?;
                    raw_planes = Some(image);
                }
                conservative_modular = (basic.exp != 0 && basic.bits == 32)
                    || (basic.alpha_exp != 0 && basic.alpha_bits == 32)
                    || planes.iter().any(|plane| plane.full_float);
                format = Some(pix);
                geo = Some(shape);
            }
            COLOR if !configured => {
                ensure!(
                    format.is_some(),
                    "Unexpected JPEG XL color event before basic header"
                );
                configure_color(&decoder, &e)?;
                configured = true;
            }
            FRAME if frame.is_none() && configured => {
                ensure!(
                    encoded < if animated { MAX_FRAMES } else { 1 },
                    "JPEG XL exceeds its visible-frame export limit"
                );
                let next = decoder.get(d.frame, "Read native JPEG XL animation frame timing")?;
                name.clear();
                ensure!(
                    next.name_len <= 1024,
                    "JPEG XL frame name exceeds the export limit"
                );
                if next.name_len > 0 {
                    name.resize(next.name_len as usize + 1, 0);
                    ok(
                        unsafe {
                            (d.frame_name)(decoder.raw, name.as_mut_ptr().cast(), name.len())
                        },
                        "Read original JPEG XL frame name",
                    )?;
                }
                frame = Some(next);
            }
            NEED_BUFFER if frame.is_some() && !pending_buffer => {
                let format = format.as_ref().context("Missing JPEG XL raster format")?;
                let mut size = 0usize;
                ok(
                    unsafe { (d.buffer_size)(decoder.raw, format, &mut size) },
                    "Check native JPEG XL raster size",
                )?;
                ensure!(
                    size == pixels.len(),
                    "Unexpected native JPEG XL raster size"
                );
                ok(
                    unsafe { (d.output)(decoder.raw, format, pixels.as_mut_ptr().cast(), size) },
                    "Set native JPEG XL raster output",
                )?;
                for plane in &mut planes {
                    if plane.raw_integer_bits.is_some() {
                        continue;
                    }
                    let mut size = 0;
                    ok(
                        unsafe {
                            (d.extra_size)(decoder.raw, &plane.format, &mut size, plane.index)
                        },
                        "Check native JPEG XL extra plane size",
                    )?;
                    ensure!(
                        size == plane.pixels.len(),
                        "Unexpected native JPEG XL extra plane size"
                    );
                    ok(
                        unsafe {
                            (d.extra_output)(
                                decoder.raw,
                                &plane.format,
                                plane.pixels.as_mut_ptr().cast(),
                                size,
                                plane.index,
                            )
                        },
                        "Read native JPEG XL extra plane",
                    )?;
                }
                pending_buffer = true;
            }
            FULL_IMAGE if pending_buffer => {
                pending_buffer = false;
                let frame = frame.take().context("Missing JPEG XL frame header")?;
                let format = format.as_ref().context("Missing JPEG XL raster format")?;
                let shape = geo.as_ref().context("Missing JPEG XL geometry")?;
                if let Some(image) = &raw_planes {
                    fill_native_integer_planes(
                        image,
                        encoded,
                        frame.ticks,
                        shape.source,
                        &mut planes,
                    )?;
                }
                let data = shape.transform(&pixels, &mut output, bpp)?;
                let resized=resize.map(|size| resize_samples::resize(data,shape.out,size,
                    format.channels as usize,bytes_per_sample(format.kind),alpha)).transpose()?;
                let slice=resized.as_deref().unwrap_or(data);
                account_slice(slice, format.kind, &mut accumulated)?;
                let name = if name.is_empty() {
                    None
                } else {
                    Some(CStr::from_bytes_with_nul(&name)?)
                };
                let settings = e.add_named(
                    format,
                    slice,
                    frame.ticks,
                    frame.timecode,
                    name,
                    conservative_modular,
                )?;
                for plane in &mut planes {
                    let slice = shape.transform(
                        &plane.pixels,
                        &mut plane.output,
                        bytes_per_sample(plane.format.kind),
                    )?;
                    account_slice(slice, plane.format.kind, &mut accumulated)?;
                    e.ok(
                        unsafe {
                            (d.extra_input)(
                                settings,
                                &plane.format,
                                slice.as_ptr(),
                                slice.len(),
                                plane.index,
                            )
                        },
                        "Preserve native JPEG XL extra plane samples",
                    )?;
                }
                encoded += 1;
            }
            0 => {
                ensure!(
                    (if animated { encoded >= 2 } else { encoded == 1 }) && frame.is_none(),
                    "JPEG XL source does not contain the expected complete frames"
                );
                break;
            }
            event => bail!(
                "Could not decode complete JPEG XL animation within its limits (status {event})"
            ),
        }
    }
    // Free native decode scratch space before libjxl compresses its queue.
    drop(decoder);
    drop(raw_planes);
    drop(pixels);
    drop(planes);
    drop(output);
    drop(input);
    let (pre_metadata, mut raw)=Stage::new(target)?;
    e.write_output(&mut raw)?;
    drop(raw);
    let (stage, mut output)=Stage::new(target)?;
    crate::look::jxl_edited_metadata::rewrite(source, File::open(&pre_metadata.0)?, &mut output)?;
    output.sync_all()?;
    drop(output);
    crate::fileops::rename_no_replace(&stage.0,target)
        .context("Could not save edited JPEG XL without overwriting")?;
    Ok(encoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_uses_f32_above_sixteen_integer_bits() {
        // The repr(C) header consists only of integers / floats.
        let mut basic: Basic = unsafe { mem::zeroed() };
        basic.colors = 3;
        for (bits, format) in [(1, 2), (8, 2), (9, 3), (16, 3), (17, 0), (24, 0)] {
            basic.bits = bits;
            assert_eq!(buffer_format(&basic).unwrap().kind, format);
        }
        for bits in [25, 31, 32] {
            basic.bits = bits;
            assert!(buffer_format(&basic).is_err());
        }
        basic.bits = 16;
        basic.exp = 5;
        assert_eq!(buffer_format(&basic).unwrap().kind, 0);
        basic.bits = 32;
        basic.exp = 8;
        assert_eq!(buffer_format(&basic).unwrap().kind, 0);
    }

    #[test]
    fn high_depth_primary_alpha_can_use_a_separate_sample_grid() {
        let mut basic: Basic = unsafe { mem::zeroed() };
        basic.colors = 3;
        basic.bits = 16;
        basic.alpha_bits = 24;
        assert_eq!(
            (
                buffer_format(&basic).unwrap().channels,
                buffer_format(&basic).unwrap().kind
            ),
            (3, 3)
        );
        basic.alpha_bits = 16;
        assert_eq!(buffer_format(&basic).unwrap().channels, 4);
        basic.alpha_bits = 32;
        basic.alpha_exp = 8;
        assert_eq!(
            (
                buffer_format(&basic).unwrap().channels,
                buffer_format(&basic).unwrap().kind
            ),
            (4, 0)
        );
    }

    #[test]
    fn crop_rotate_flip_operates_on_samples_not_quantized_preview() {
        let source: Vec<u8> = (0..24).collect();
        let g = Geometry::new(
            4,
            3,
            JxlAnimationTransform {
                crop: Some([1, 0, 4, 2]),
                clockwise_turns: 1,
                flip_horizontal: true,
                flip_vertical: false,
            },
        )
        .unwrap();
        let mut transformed = Vec::new();
        assert_eq!(g.out, (2, 3));
        assert_eq!(
            g.transform(&source, &mut transformed, 2).unwrap(),
            [2, 3, 10, 11, 4, 5, 12, 13, 6, 7, 14, 15]
        );
        assert!(
            Geometry::new(
                4,
                3,
                JxlAnimationTransform {
                    crop: Some([0, 0, 5, 2]),
                    ..Default::default()
                }
            )
            .is_err()
        );
    }
}
