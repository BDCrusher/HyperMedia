//! Lossless conversion of composed GIF/APNG animation samples with their
//! original play count and exact rational frame timing. Uses the pinned libjxl
//! beside DirectLook's existing bundled tools (no network or extra dependency).
use anyhow::{Context, Result, bail, ensure};
use image::{AnimationDecoder, ImageDecoder};

#[path = "jxl_animation_reencode.rs"]
mod reencode;
pub(super) use reencode::{cmyk_to_srgb, render_reference};
pub use reencode::exr_to_jxl::save as save_flat_exr_jxl;
pub use reencode::{JxlAnimationTransform, save_composed_jxl, save_composed_jxl_still, save_resized_jxl_still, save_embedded_preview_float, save_embedded_preview_sdr};
#[path = "jxl_orientation_edit.rs"]
mod orientation_edit;
pub use orientation_edit::save_jxl_orientation_edit;
pub(super) use orientation_edit::compose_orientation;
#[path = "jxl_webp_export.rs"]
mod webp_export;
use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    io::{BufReader, Read, Seek, Write},
    mem,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        System::LibraryLoader::{
            GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
            LoadLibraryExW,
        },
    },
    core::{PCSTR, PCWSTR},
};

const MAX_FILE: u64 = 128 << 20;
const MAX_FRAMES: usize = 512;
const MAX_AXIS: u32 = 8192;
const MAX_PIXELS: u64 = 8_388_608;
// Includes every submitted full canvas, not just one. Bounds libjxl's queue.
const MAX_FRAME_BYTES: u64 = 256 << 20;
const MAX_OUTPUT: u64 = 512 << 20;
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

type Ptr = *mut c_void;
type InitF<T> = unsafe extern "C" fn(*mut T);
type SetF<T> = unsafe extern "C" fn(Ptr, *const T) -> i32;
type ParallelInit = unsafe extern "C" fn(Ptr, usize) -> i32;
type ParallelWork = unsafe extern "C" fn(Ptr, u32, usize);
type ParallelRunner = unsafe extern "C" fn(Ptr, Ptr, ParallelInit, ParallelWork, u32, u32) -> i32;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Anim {
    tps_num: u32,
    tps_den: u32,
    loops: u32,
    timecodes: i32,
}
#[repr(C)]
struct Basic {
    container: i32,
    w: u32,
    h: u32,
    bits: u32,
    exp: u32,
    intensity: f32,
    min_nits: f32,
    relative: i32,
    below: f32,
    original: i32,
    preview: i32,
    animated: i32,
    orient: i32,
    colors: u32,
    extras: u32,
    alpha_bits: u32,
    alpha_exp: u32,
    alpha_associated: i32,
    preview_size: [u32; 2],
    anim: Anim,
    intrinsic: [u32; 2],
    padding: [u8; 100],
}
#[repr(C)]
struct Color {
    space: i32,
    white: i32,
    white_xy: [f64; 2],
    primaries: i32,
    rgb_xy: [f64; 6],
    transfer: i32,
    gamma: f64,
    intent: i32,
}
#[repr(C)]
struct Blend {
    mode: i32,
    source: u32,
    alpha: u32,
    clamp: i32,
}
#[repr(C)]
struct Layer {
    crop: i32,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    blend: Blend,
    save: u32,
}
#[repr(C)]
struct FrameHeader {
    ticks: u32,
    timecode: u32,
    name_len: u32,
    last: i32,
    layer: Layer,
}
#[repr(C)]
struct PixelFormat {
    channels: u32,
    kind: i32,
    endian: i32,
    align: usize,
}

// SHA-256 for the compiled-in libjxl 0.13 Windows archive (pin in the
// DirectLook build script). Do not put user-replaced libraries in-process.
const DLL_PINS: &[(&str, &str)] = &[
    (
        "brotlicommon.dll",
        "2f302085531b2b35695ce265d2809e1e5c3864c629f0d88fe7a01f1cb35ebe09",
    ),
    (
        "brotlidec.dll",
        "e690802f3f9b25626b0460ab0629702e7fe26920413d00399d290d4a13dd6919",
    ),
    (
        "brotlienc.dll",
        "d393e6756488e0d1a71de8e66e6885c08515c7ff1e92b2014b847ae260ab14bf",
    ),
    (
        "gif.dll",
        "22b133c5e3ef8b8a6aa2632b1be944a283f68071a6c99d8219acef5182083739",
    ),
    (
        "jpeg62.dll",
        "6311673de488449b98d38faa5e927fc3f58f68a6643e64e86fad5241bc68b649",
    ),
    (
        "jxl_cms.dll",
        "11320fb72d524a40d26a9612012175f0b846759cb071ed1b0ec5c44a48d328a1",
    ),
    (
        "jxl_threads.dll",
        "9d82803b23ec66415677e08ee86e915f4557777ed20dffd11c348376f8d94e3c",
    ),
    (
        "jxl.dll",
        "abcc2145cb3838e753efd9748174868773e6102ae010ae8a408c9db101bd7c6a",
    ),
    (
        "libpng16.dll",
        "bdff20ea183f9892ce895f0ea8f9661e43202cb5dd44a9c056cb20d36f48c92c",
    ),
    (
        "libsharpyuv.dll",
        "0c77c6bd0aa49603aa4fd21af3788a8d823ef3274a7bae4cce16ff539ef32895",
    ),
    (
        "libwebp.dll",
        "50a5458af578389406fe20cb09b0c70fef445350c2713c5993d6bda4aa323200",
    ),
    (
        "zlib1.dll",
        "4ce66441a98e0ab643daf4bab9f9c68296fab537214c0685377063321bdb8fde",
    ),
];

fn verify_pack(bin: &Path) -> Result<Vec<File>> {
    use sha2::{Digest, Sha256};
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    let mut pins = Vec::with_capacity(DLL_PINS.len());
    for &(name, hash) in DLL_PINS {
        let path = bin.join(name);
        // Disallow replacement/deletion until after FreeLibrary, as well as
        // limiting the number of bytes read even if the pack is damaged.
        let mut file = OpenOptions::new().read(true).share_mode(1).open(&path)?;
        ensure!(
            file.metadata()?.len() <= 16 << 20,
            "Unexpected JPEG XL DLL size: {name}"
        );
        let mut digest = Sha256::new();
        let mut buf = [0u8; 65536];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            digest.update(&buf[..n]);
        }
        ensure!(
            format!("{:x}", digest.finalize()) == hash,
            "Bundled JPEG XL DLL failed hash check: {name}"
        );
        let wide: Vec<_> = name.encode_utf16().chain(Some(0)).collect();
        // The loader may reuse already loaded dependencies by basename.
        // Reject any colliding module not from the verified directory.
        if let Ok(handle) = unsafe { GetModuleHandleW(PCWSTR(wide.as_ptr())) } {
            use std::os::windows::ffi::OsStringExt;
            let mut loaded = vec![0u16; 32768];
            let count = unsafe { GetModuleFileNameW(Some(handle), &mut loaded) } as usize;
            ensure!(
                count > 0 && count < loaded.len(),
                "Could not verify loaded JPEG XL DLL: {name}"
            );
            let loaded = PathBuf::from(std::ffi::OsString::from_wide(&loaded[..count]));
            ensure!(
                loaded.canonicalize()? == path.canonicalize()?,
                "Different JPEG XL dependency is already loaded: {name}"
            );
        }
        pins.push(file);
    }
    Ok(pins)
}

struct Module(HMODULE);
impl Drop for Module {
    fn drop(&mut self) {
        let _ = unsafe { FreeLibrary(self.0) };
    }
}
struct ParallelWorkers {
    _module: Module,
    state: Ptr,
    destroy: unsafe extern "C" fn(Ptr),
    run: ParallelRunner,
}
impl ParallelWorkers {
    fn open(bin: &Path, workers: usize) -> Result<Self> {
        // Api::open already verified and pinned this exact DLL and companions.
        let path = crate::wide::long_path(&bin.join("jxl_threads.dll"));
        let module = Module(
            unsafe {
                LoadLibraryExW(
                    PCWSTR(path.as_ptr()),
                    None,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            }
            .context("Could not load bundled JPEG XL CPU runner")?,
        );
        let symbol = |name: &'static [u8]| {
            unsafe { GetProcAddress(module.0, PCSTR(name.as_ptr())) }
                .context("Bundled JPEG XL CPU runner operation is missing")
        };
        // C signatures from jxl/thread_parallel_runner.h and parallel_runner.h.
        let create: unsafe extern "C" fn(*const c_void, usize) -> Ptr =
            unsafe { mem::transmute(symbol(b"JxlThreadParallelRunnerCreate\0")?) };
        let destroy: unsafe extern "C" fn(Ptr) =
            unsafe { mem::transmute(symbol(b"JxlThreadParallelRunnerDestroy\0")?) };
        let run: ParallelRunner =
            unsafe { mem::transmute(symbol(b"JxlThreadParallelRunner\0")?) };
        let state = unsafe { create(std::ptr::null(), workers) };
        ensure!(!state.is_null(), "Could not create JPEG XL CPU workers");
        Ok(Self { _module: module, state, destroy, run })
    }
}
impl Drop for ParallelWorkers {
    fn drop(&mut self) {
        unsafe { (self.destroy)(self.state) };
    }
}

const MIB: u64 = 1 << 20;
fn encoder_memory_headroom() -> Result<u64> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut memory = MEMORYSTATUSEX {
        dwLength: mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe { GlobalMemoryStatusEx(&mut memory) }.context("Could not check JPEG XL memory budget")?;
    Ok(memory.ullAvailPhys.min(memory.ullAvailPageFile))
}

fn bounded_workers(headroom: u64, logical_cpus: usize) -> usize {
    // Leave 1 GiB for other work. Treat 192 MiB/core as a conservative
    // planning allowance, not an allocation guarantee by the native codec.
    let by_memory = (headroom.saturating_sub(1024 * MIB) / (192 * MIB)).min(16) as usize;
    logical_cpus.saturating_sub(1).min(by_memory)
}

struct Api {
    _module: Module,
    _pins: Vec<File>,
    create: unsafe extern "C" fn(*const c_void) -> Ptr,
    destroy: unsafe extern "C" fn(Ptr),
    err: unsafe extern "C" fn(Ptr) -> i32,
    init_basic: InitF<Basic>,
    set_basic: SetF<Basic>,
    set_level: unsafe extern "C" fn(Ptr, i32) -> i32,
    set_runner: unsafe extern "C" fn(Ptr, ParallelRunner, Ptr) -> i32,
    srgb: unsafe extern "C" fn(*mut Color, i32),
    set_color: SetF<Color>,
    set_icc: unsafe extern "C" fn(Ptr, *const u8, usize) -> i32,
    settings_create: unsafe extern "C" fn(Ptr, Ptr) -> Ptr,
    lossless: unsafe extern "C" fn(Ptr, i32) -> i32,
    distance_from_quality: unsafe extern "C" fn(f32) -> f32,
    distance: unsafe extern "C" fn(Ptr, f32) -> i32,
    extra_distance: unsafe extern "C" fn(Ptr, usize, f32) -> i32,
    option: unsafe extern "C" fn(Ptr, i32, i64) -> i32,
    init_frame: InitF<FrameHeader>,
    set_frame: SetF<FrameHeader>,
    add_image: unsafe extern "C" fn(Ptr, *const PixelFormat, *const c_void, usize) -> i32,
    use_boxes: unsafe extern "C" fn(Ptr) -> i32,
    add_box: unsafe extern "C" fn(Ptr, *const u8, *const u8, usize, i32) -> i32,
    close: unsafe extern "C" fn(Ptr),
    process: unsafe extern "C" fn(Ptr, *mut *mut u8, *mut usize) -> i32,
}
impl Api {
    fn open(bin: &Path) -> Result<Self> {
        let dll = bin.join("jxl.dll");
        ensure!(
            dll.is_absolute() && dll.is_file(),
            "Bundled JPEG XL encoder DLL is missing"
        );
        let pins = verify_pack(bin)?;
        let wide = crate::wide::long_path(&dll);
        // Existing pinned pack location only; don't find dependencies in CWD or PATH.
        let module = Module(
            unsafe {
                LoadLibraryExW(
                    PCWSTR(wide.as_ptr()),
                    None,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            }
            .context("Could not load bundled JPEG XL encoder")?,
        );
        let addr = |name: &'static [u8]| {
            unsafe { GetProcAddress(module.0, PCSTR(name.as_ptr())) }.with_context(|| {
                format!(
                    "Missing JPEG XL encoder operation {}",
                    String::from_utf8_lossy(&name[..name.len() - 1])
                )
            })
        };
        // The bundled libjxl stable C ABI is declared above. Keep its module
        // alive at least until the encoder guard and all pointers are dropped.
        macro_rules! get {
            ($name:literal) => {
                unsafe { mem::transmute(addr(concat!($name, "\0").as_bytes())?) }
            };
        }
        let version: unsafe extern "C" fn() -> u32 = get!("JxlEncoderVersion");
        ensure!(
            unsafe { version() } == 13_000,
            "Unexpected bundled JPEG XL encoder ABI"
        );
        Ok(Self {
            create: get!("JxlEncoderCreate"),
            destroy: get!("JxlEncoderDestroy"),
            err: get!("JxlEncoderGetError"),
            init_basic: get!("JxlEncoderInitBasicInfo"),
            set_basic: get!("JxlEncoderSetBasicInfo"),
            set_level: get!("JxlEncoderSetCodestreamLevel"),
            set_runner: get!("JxlEncoderSetParallelRunner"),
            srgb: get!("JxlColorEncodingSetToSRGB"),
            set_color: get!("JxlEncoderSetColorEncoding"),
            set_icc: get!("JxlEncoderSetICCProfile"),
            settings_create: get!("JxlEncoderFrameSettingsCreate"),
            lossless: get!("JxlEncoderSetFrameLossless"),
            distance_from_quality: get!("JxlEncoderDistanceFromQuality"),
            distance: get!("JxlEncoderSetFrameDistance"),
            extra_distance: get!("JxlEncoderSetExtraChannelDistance"),
            option: get!("JxlEncoderFrameSettingsSetOption"),
            init_frame: get!("JxlEncoderInitFrameHeader"),
            set_frame: get!("JxlEncoderSetFrameHeader"),
            add_image: get!("JxlEncoderAddImageFrame"),
            use_boxes: get!("JxlEncoderUseBoxes"),
            add_box: get!("JxlEncoderAddBox"),
            close: get!("JxlEncoderCloseInput"),
            process: get!("JxlEncoderProcessOutput"),
            _module: module,
            _pins: pins,
        })
    }
}
impl Api {
    fn symbol(&self, name: &'static [u8]) -> Result<unsafe extern "system" fn() -> isize> {
        unsafe { GetProcAddress(self._module.0, PCSTR(name.as_ptr())) }.with_context(|| {
            format!(
                "Missing JPEG XL operation {}",
                String::from_utf8_lossy(&name[..name.len() - 1])
            )
        })
    }
}
struct Encoder<'a> {
    api: &'a Api,
    raw: Ptr,
    started: Instant,
    budget: Duration,
    effort: i64,
    lossy_quality: Option<u8>,
    workers: Option<ParallelWorkers>,
}
impl Drop for Encoder<'_> {
    fn drop(&mut self) {
        unsafe { (self.api.destroy)(self.raw) }
    }
}
impl<'a> Encoder<'a> {
    fn new(api: &'a Api) -> Result<Self> {
        let raw = unsafe { (api.create)(std::ptr::null()) };
        ensure!(!raw.is_null(), "Could not create JPEG XL encoder");
        Ok(Self {
            api,
            raw,
            started: Instant::now(),
            budget: Duration::from_secs(120),
            effort: 4,
            lossy_quality: None,
            workers: None,
        })
    }
    fn configure_effort(&mut self, effort: Option<u8>, bin: &Path) -> Result<()> {
        let Some(effort) = effort else { return Ok(()); };
        self.effort = i64::from(effort);
        if effort >= 8 {
            let headroom = encoder_memory_headroom()?;
            ensure!(headroom >= 512 * MIB, "Not enough available memory for high-effort JPEG XL animation");
            self.budget = self.budget.max(Duration::from_secs(3600));
            let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
            let count = bounded_workers(headroom, cores);
            if count >= 2 {
                self.workers = Some(ParallelWorkers::open(bin, count)?);
                let worker = self.workers.as_ref().expect("worker was installed");
                self.ok(
                    unsafe { (self.api.set_runner)(self.raw, worker.run, worker.state) },
                    "Enable bounded parallel JPEG XL encoding",
                )?;
            }
        } else if effort >= 5 {
            self.budget = self.budget.max(Duration::from_secs(1800));
        }
        Ok(())
    }

    fn ok(&self, status: i32, step: &str) -> Result<()> {
        ensure!(
            status == 0,
            "{step}: reference JPEG XL encoder failed (code {})",
            unsafe { (self.api.err)(self.raw) }
        );
        Ok(())
    }
    fn live(&self) -> Result<()> {
        ensure!(
            self.started.elapsed() < self.budget,
            "JPEG XL animation export took too long"
        );
        Ok(())
    }
    fn setup(&self, meta: &Source, timing: &Timing) -> Result<PixelFormat> {
        let mut basic = mem::MaybeUninit::<Basic>::zeroed();
        unsafe { (self.api.init_basic)(basic.as_mut_ptr()) };
        let mut basic = unsafe { basic.assume_init() };
        basic.w = meta.w;
        basic.h = meta.h;
        basic.bits = meta.depth;
        basic.original = i32::from(self.lossy_quality.is_none());
        basic.animated = 1;
        basic.anim = Anim {
            tps_num: timing.rate.0,
            tps_den: timing.rate.1,
            loops: meta.plays,
            timecodes: 0,
        };
        basic.orient = meta.orientation;
        basic.colors = if meta.gray { 1 } else { 3 };
        basic.extras = u32::from(!meta.opaque);
        basic.alpha_bits = if meta.opaque { 0 } else { meta.depth };
        self.ok(
            unsafe { (self.api.set_level)(self.raw, 10) },
            "Set JPEG XL level",
        )?;
        self.ok(
            unsafe { (self.api.set_basic)(self.raw, &basic) },
            "Set JPEG XL animation header",
        )?;
        if let Some(icc) = &meta.icc {
            self.ok(
                unsafe { (self.api.set_icc)(self.raw, icc.as_ptr(), icc.len()) },
                "Preserve original ICC profile",
            )?;
        } else {
            let mut color = mem::MaybeUninit::<Color>::zeroed();
            unsafe { (self.api.srgb)(color.as_mut_ptr(), i32::from(meta.gray)) };
            let mut color = unsafe { color.assume_init() };
            if let Some([primaries, transfer]) = meta.cicp {
                color.primaries = primaries;
                color.transfer = transfer;
            } else if !meta.srgb {
                if let Some(chroma) = meta.chroma {
                    let xy = |pair: (png::ScaledFloat, png::ScaledFloat)| {
                        [
                            f64::from(pair.0.into_value()),
                            f64::from(pair.1.into_value()),
                        ]
                    };
                    color.white = 2;
                    color.white_xy = xy(chroma.white);
                    if !meta.gray {
                        color.primaries = 2;
                        for (i, pair) in [chroma.red, chroma.green, chroma.blue]
                            .into_iter()
                            .enumerate()
                        {
                            color.rgb_xy[i * 2..i * 2 + 2].copy_from_slice(&xy(pair));
                        }
                    }
                }
                if let Some(gamma) = meta.gamma {
                    color.transfer = 65535;
                    color.gamma = gamma;
                }
            }
            self.ok(
                unsafe { (self.api.set_color)(self.raw, &color) },
                "Preserve animation color encoding",
            )?;
        }
        if !meta.boxes.is_empty() {
            self.ok(
                unsafe { (self.api.use_boxes)(self.raw) },
                "Enable JPEG XL metadata container",
            )?;
            for (kind, data) in &meta.boxes {
                self.ok(
                    unsafe {
                        (self.api.add_box)(self.raw, kind.as_ptr(), data.as_ptr(), data.len(), 1)
                    },
                    "Preserve animation metadata",
                )?;
            }
        }
        Ok(PixelFormat {
            channels: basic.colors + basic.extras,
            kind: if meta.depth == 16 { 3 } else { 2 },
            endian: 0,
            align: 0,
        })
    }
    fn add(&self, pix: &PixelFormat, samples: &[u8], ticks: u32) -> Result<()> {
        self.add_named(pix, samples, ticks, 0, None, false).map(|_| ())
    }
    fn add_named(
        &self,
        pix: &PixelFormat,
        samples: &[u8],
        ticks: u32,
        timecode: u32,
        name: Option<&std::ffi::CStr>,
        conservative_modular: bool,
    ) -> Result<Ptr> {
        self.live()?;
        if self.effort >= 8 {
            ensure!(
                encoder_memory_headroom()? >= 384 * MIB,
                "High-effort JPEG XL export stopped because available memory fell below 384 MiB"
            );
        }
        let settings = unsafe { (self.api.settings_create)(self.raw, std::ptr::null_mut()) };
        ensure!(
            !settings.is_null(),
            "Could not create JPEG XL frame settings"
        );
        if let Some(quality) = self.lossy_quality {
            // Quality 100 is still a lossy override. Pixel-exact output is
            // selected by Lossless instead; alpha always remains exact.
            let distance = unsafe { (self.api.distance_from_quality)(f32::from(quality)) }.max(0.1);
            self.ok(
                unsafe { (self.api.distance)(settings, distance) },
                "Set JPEG XL color quality",
            )?;
            if matches!(pix.channels, 2 | 4) {
                self.ok(
                    unsafe { (self.api.extra_distance)(settings, 0, 0.) },
                    "Preserve animation alpha exactly",
                )?;
            }
        } else {
            self.ok(
                unsafe { (self.api.lossless)(settings, 1) },
                "Enable lossless animation",
            )?;
        }
        self.ok(
            unsafe { (self.api.option)(settings, 0, self.effort) },
            "Set compression effort",
        )?;
        self.ok(
            unsafe { (self.api.option)(settings, 12, 1) },
            "Keep transparent RGB",
        )?;
        if conservative_modular {
            // Adjacent binary32 bit patterns can have signed representations
            // whose differences overflow the default modular transforms.
            // Keep all Float32 bits without introducing a transform or predictor.
            for id in [25, 27] {
                self.ok(
                    unsafe { (self.api.option)(settings, id, 0) },
                    "Keep full-precision JPEG XL modular samples",
                )?;
            }
        }
        let mut frame = mem::MaybeUninit::<FrameHeader>::zeroed();
        unsafe { (self.api.init_frame)(frame.as_mut_ptr()) };
        let mut frame = unsafe { frame.assume_init() };
        frame.ticks = ticks;
        frame.timecode = timecode;
        self.ok(
            unsafe { (self.api.set_frame)(settings, &frame) },
            "Set exact animation time",
        )?;
        if let Some(name) = name {
            let set_name: unsafe extern "C" fn(Ptr, *const std::ffi::c_char) -> i32 =
                unsafe { mem::transmute(self.api.symbol(b"JxlEncoderSetFrameName\0")?) };
            self.ok(
                unsafe { set_name(settings, name.as_ptr()) },
                "Preserve JPEG XL frame name",
            )?;
        }
        self.ok(
            unsafe { (self.api.add_image)(settings, pix, samples.as_ptr().cast(), samples.len()) },
            "Encode animation frame",
        )?;
        Ok(settings)
    }
    fn save(&self, target: &Path) -> Result<()> {
        let (stage, mut dst) = Stage::new(target)?;
        self.write_output(&mut dst)?;
        dst.sync_all()?;
        drop(dst);
        crate::fileops::rename_no_replace(&stage.0, target)
            .context("Could not save JPEG XL animation without overwriting")?;
        Ok(())
    }

    fn write_output(&self, dst: &mut File) -> Result<()> {
        let mut bytes = 0;
        self.drain_output(dst, &mut bytes, true, MAX_OUTPUT, None)?;
        ensure!(bytes > 0, "No JPEG XL animation output");
        Ok(())
    }
    fn drain_output(&self, dst: &mut File, bytes: &mut u64, close: bool, cap:u64, disk:Option<&Path>) -> Result<()> {
        if close {
            unsafe { (self.api.close)(self.raw) };
        }
        let mut buf = [0u8; 64 * 1024];

        loop {
            self.live()?;
            let mut ptr = buf.as_mut_ptr();
            let mut available = buf.len();
            let status = unsafe { (self.api.process)(self.raw, &mut ptr, &mut available) };
            ensure!(available <= buf.len(), "Invalid JPEG XL output write");
            let used = buf.len() - available;
            let next=bytes.checked_add(used as u64).context("JPEG XL output size overflow")?;
            ensure!(next<=cap, "JPEG XL animation exceeds the automatic output limit");
            if let Some(dir)=disk && used>0 && (*bytes==0 || *bytes / (4 << 20) != next / (4 << 20)) {
                let free=super::animation_save::free_space(dir)?;
                ensure!(free>=((512+4)<<20),"Not enough free space; JPEG XL export keeps at least 512 MiB available.");
            }
            *bytes=next;
            dst.write_all(&buf[..used])?;
            match status {
                0 => break,
                2 if used > 0 => (),
                _ => self.ok(status, "Write JPEG XL animation")?,
            }
        }

        Ok(())
    }
}
struct Stage(PathBuf);
impl Stage {
    fn new(target: &Path) -> Result<(Self, File)> {
        let dir = target.parent().context("Invalid JPEG XL destination")?;
        for _ in 0..32 {
            let path = dir.join(format!(
                ".directlook-jxl-{}-{}.tmp",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(f) => return Ok((Self(path), f)),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(err) => return Err(err.into()),
            }
        }
        bail!("Could not stage JPEG XL output")
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct Source {
    w: u32,
    h: u32,
    depth: u32,
    gray: bool,
    opaque: bool,
    plays: u32,
    orientation: i32,
    icc: Option<Vec<u8>>,
    cicp: Option<[i32; 2]>,
    srgb: bool,
    chroma: Option<png::SourceChromaticities>,
    gamma: Option<f64>,
    boxes: Vec<([u8; 4], Vec<u8>)>,
}
impl Source {
    fn basic(w: u32, h: u32, depth: u32, gray: bool, plays: u32) -> Result<Self> {
        ensure!(
            w > 0
                && h > 0
                && w <= MAX_AXIS
                && h <= MAX_AXIS
                && u64::from(w) * u64::from(h) <= MAX_PIXELS,
            "Animation exceeds the JPEG XL export canvas limit"
        );
        Ok(Self {
            w,
            h,
            depth,
            gray,
            opaque: false,
            plays,
            orientation: 1,
            icc: None,
            cicp: None,
            srgb: true,
            chroma: None,
            gamma: None,
            boxes: Vec::new(),
        })
    }
}
struct Timing {
    rate: (u32, u32),
    ticks: Vec<u32>,
}
fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b > 0 {
        (a, b) = (b, a % b)
    }
    a
}
impl Timing {
    fn exact(frames: &[(u32, u32)]) -> Result<Self> {
        let mut rate = 1u128;
        let mut numerators = Vec::with_capacity(frames.len());
        for &(n, d) in frames {
            ensure!(
                n > 0 && d > 0,
                "A zero-duration frame cannot be kept visible at its exact duration in JPEG XL"
            );
            let (n, d) = (u128::from(n), u128::from(d));
            let c = gcd(n, d);
            let (n, d) = (n / c, d / c);
            // At most u64, to allow final reduction by GCD of frame numerators.
            rate = (rate / gcd(rate, d))
                .checked_mul(d)
                .filter(|&v| v <= u64::MAX as u128)
                .context("Animation timing denominators exceed JPEG XL's exact representation")?;
            numerators.push((n, d));
        }
        let durations: Vec<_> = numerators
            .into_iter()
            .map(|(n, d)| n * (rate / d))
            .collect();
        let unit = durations
            .iter()
            .copied()
            .reduce(gcd)
            .context("Empty animation")?;
        let reduction = gcd(rate, unit);
        let a = u32::try_from(rate / reduction)
            .context("Animation timing exceeds JPEG XL's exact timebase")?;
        let b = u32::try_from(unit / reduction)
            .context("Animation timing exceeds JPEG XL's exact timebase")?;
        let ticks = durations
            .into_iter()
            .map(|n| u32::try_from(n / unit))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(Self {
            rate: (a, b),
            ticks,
        })
    }
}

/// Encode decoded canvas samples exactly, use explicit JPEG XL quality, or
/// follow the source compression class (not an unknowable original quality).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnimationCompression {
    MatchSource { quality: u8 },
    Lossless,
    Lossy { quality: u8 },
}
impl AnimationCompression {
    fn quality(self, source_lossy: bool) -> Result<Option<u8>> {
        let quality = match self {
            Self::Lossless => return Ok(None),
            Self::MatchSource { quality } if source_lossy => quality,
            Self::MatchSource { .. } => return Ok(None),
            Self::Lossy { quality } => quality,
        };
        ensure!((1..=100).contains(&quality), "JPEG XL quality must be 1Ã¢â‚¬â€œ100");
        Ok(Some(quality))
    }
}

/// Encode opaque SDR video frames directly with the shipped JPEG XL library.
pub fn save_video_frames(
    target: &Path, bin: &Path, shape: (u32,u32), count: u32, fps: u16, large: bool,
    mut frame: impl FnMut(u32) -> Result<Vec<u8>>,
) -> Result<()> {
    let (w,h) = shape;
    let mut source = Source::basic(w,h,8,false,0)?;
    source.opaque = true;
    let timing = Timing { rate: (u32::from(fps),1), ticks: Vec::new() };
    let api = Api::open(bin)?;
    let mut encoder = Encoder::new(&api)?;
    encoder.lossy_quality = Some(85);
    encoder.effort = 3;
    encoder.budget = Duration::from_secs(if large { 3600 } else { 600 });
    let format = encoder.setup(&source,&timing)?;
    let (stage,mut dst) = Stage::new(target)?;
    let mut bytes = 0;
    for index in 0..count {
        let mut rgba = frame(index)?;
        // Opaque clips do not need an alpha channel in the codestream.
        for i in 0..(w as usize*h as usize) {
            rgba.copy_within(i*4..i*4+3,i*3);
        }
        rgba.truncate(w as usize*h as usize*3);
        encoder.add(&format,&rgba,1)?;
        encoder.drain_output(&mut dst,&mut bytes,index+1==count,
            if large {u64::MAX} else {MAX_OUTPUT},target.parent())?;
    }
    ensure!(bytes>0,"Empty JPEG XL export");
    dst.sync_all()?;
    drop(dst);
    crate::fileops::rename_no_replace(&stage.0,target)?;
    Ok(())
}

/// Returns false for a non-animation, so ordinary still export keeps its original path.
pub fn try_export(source: &Path, target: &Path, pinned_bin: &Path) -> Result<bool> {
    try_export_large(source,target,pinned_bin,false)
}

pub fn try_export_large(source: &Path, target: &Path, pinned_bin: &Path, large: bool) -> Result<bool> {
    try_export_with_compression(source, target, pinned_bin, large, AnimationCompression::Lossless)
}

pub fn try_export_with_compression(
    source: &Path,
    target: &Path,
    pinned_bin: &Path,
    large: bool,
    mode: AnimationCompression,
) -> Result<bool> {
    try_export_with_options(source, target, pinned_bin, large, mode, None)
}

/// An optional effort from 1 to 10 trades CPU time for compression decisions
/// without changing the requested quality or the conversion's other limits.
/// Maximum-effort presets can use the bundled, memory-aware CPU thread runner.
pub fn try_export_with_options(
    source: &Path,
    target: &Path,
    pinned_bin: &Path,
    large: bool,
    mode: AnimationCompression,
    effort: Option<u8>,
) -> Result<bool> {
    ensure!(effort.is_none_or(|value| (1..=10).contains(&value)), "JPEG XL effort must be 1–10");
    let ext = source
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "gif" | "png" | "apng" | "webp") {
        return Ok(false);
    }
    ensure!(
        source.is_absolute() && target.is_absolute() && target.symlink_metadata().is_err(),
        "Invalid or already existing JPEG XL destination"
    );
    // Keep the source immutable between timing scan and frame decode.
    use std::os::windows::fs::OpenOptionsExt;
    let file = OpenOptions::new().read(true).share_mode(1).open(source)?;
    let len = file.metadata()?.len();
    ensure!(
        len <= if large && ext=="webp" { u64::from(u32::MAX)+8 } else { MAX_FILE },
        "Animation exceeds the JPEG XL export input limit"
    );
    match ext.as_str() {
        "gif" => export_gif(file, target, pinned_bin, mode.quality(false)?, effort),
        "webp" => {
            let source_lossy = matches!(mode, AnimationCompression::MatchSource { .. })
                && super::source_compression::detect(source) == Some(false);
            webp_export::export(file, len, target, pinned_bin, large, mode.quality(source_lossy)?, effort)
        }
        _ => export_apng(file, len, target, pinned_bin, mode.quality(false)?, effort),
    }
}

fn bound_queue(meta: &Source, frames: usize) -> Result<()> {
    ensure!(
        (2..=MAX_FRAMES).contains(&frames),
        "JPEG XL animation export supports 2ÃƒÂ¢Ã¢â€šÂ¬Ã¢â‚¬Å“512 frames"
    );
    let bytes =
        u64::from(meta.w) * u64::from(meta.h) * 4 * u64::from(meta.depth / 8) * frames as u64;
    ensure!(
        bytes <= MAX_FRAME_BYTES,
        "JPEG XL animation export exceeds the 256 MiB decoded frame budget"
    );
    Ok(())
}

fn export_gif(file: File, target: &Path, bin: &Path, lossy_quality: Option<u8>, effort: Option<u8>) -> Result<bool> {
    use super::decode::AnimationRepeat;
    use image::codecs::gif::GifDecoder;
    let mut file = BufReader::new(file);
    let plays = match super::decode::gif_export_repeat(&mut file)? {
        AnimationRepeat::Infinite => 0,
        AnimationRepeat::Once => 1,
        AnimationRepeat::More(n) => u32::from(n) + 1,
    };
    let mut gif = GifDecoder::new(file)?;
    let (w, h) = gif.dimensions();
    let mut source = Source::basic(w, h, 8, false, plays)?;
    source.icc = gif.icc_profile()?.filter(|p| !p.is_empty());
    if let Some(p) = &source.icc {
        ensure!(
            p.len() <= 4 << 20,
            "GIF ICC profile exceeds the JPEG XL export limit"
        );
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_AXIS);
    limits.max_image_height = Some(MAX_AXIS);
    limits.max_alloc = Some(128 << 20);
    gif.set_limits(limits)?;
    let mut frames = gif.into_frames();
    let Some(first) = frames.next().transpose()? else {
        return Ok(false);
    };
    let Some(second) = frames.next().transpose()? else {
        return Ok(false);
    };
    // GIF GCE delay is already integral centiseconds. A fixed 100 tps
    // handles every legal nonzero GIF duration without a predecode pass.
    let timing = Timing {
        rate: (100, 1),
        ticks: Vec::new(),
    };
    let api = Api::open(bin)?;
    let mut encoder = Encoder::new(&api)?;
    encoder.lossy_quality = lossy_quality;
    encoder.configure_effort(effort, bin)?;
    let format = encoder.setup(&source, &timing)?;
    for (i, frame) in std::iter::once(Ok(first))
        .chain(std::iter::once(Ok(second)))
        .chain(frames)
        .enumerate()
    {
        bound_queue(&source, (i + 1).max(2))?;
        let frame = frame?;
        let (n, d) = frame.delay().numer_denom_ms();
        ensure!(
            n > 0 && d > 0 && n % (10 * d) == 0,
            "A zero-duration GIF frame cannot be kept visible at its exact duration in JPEG XL"
        );
        let rgba = frame.into_buffer();
        ensure!(rgba.dimensions() == (w, h), "Invalid composed GIF canvas");
        encoder.add(&format, rgba.as_raw(), n / (10 * d))?;
    }
    encoder.save(target)?;
    Ok(true)
}

type Timeline = (u32, Vec<(u32, u32)>);
fn apng_timeline(input: &mut BufReader<File>, len: u64) -> Result<Option<Timeline>> {
    let mut signature = [0; 8];
    input.read_exact(&mut signature)?;
    ensure!(&signature == b"\x89PNG\r\n\x1a\n", "Invalid PNG signature");
    let mut control = None::<(u32, u32)>;
    let mut timings = Vec::new();
    for _ in 0..65_536 {
        let mut header = [0; 8];
        input.read_exact(&mut header)?;
        let size = u64::from(u32::from_be_bytes(header[..4].try_into()?));
        let start = input.stream_position()?;
        let end = start
            .checked_add(size + 4)
            .filter(|&v| v <= len)
            .context("Truncated APNG chunk")?;
        match &header[4..] {
            b"acTL" => {
                ensure!(
                    size == 8 && control.is_none(),
                    "Invalid APNG animation control"
                );
                let mut buf = [0; 8];
                input.read_exact(&mut buf)?;
                let count = u32::from_be_bytes(buf[..4].try_into()?);
                ensure!(
                    count <= MAX_FRAMES as u32,
                    "APNG exceeds the 512-frame JPEG XL export limit"
                );
                control = Some((count, u32::from_be_bytes(buf[4..].try_into()?)));
            }
            b"fcTL" => {
                ensure!(size == 26 && control.is_some(), "Invalid APNG timing chunk");
                let mut buf = [0; 26];
                input.read_exact(&mut buf)?;
                let n = u32::from(u16::from_be_bytes(buf[20..22].try_into()?));
                let d = u32::from(u16::from_be_bytes(buf[22..24].try_into()?));
                timings.push((n, if d == 0 { 100 } else { d }));
                ensure!(
                    timings.len() <= MAX_FRAMES,
                    "APNG exceeds the 512-frame JPEG XL export limit"
                );
            }
            b"IDAT" if control.is_none() => return Ok(None),
            b"IEND" => {
                let Some((count, plays)) = control else {
                    return Ok(None);
                };
                ensure!(
                    timings.len() == count as usize,
                    "Inconsistent APNG frame count"
                );
                return Ok((count >= 2).then_some((plays, timings)));
            }
            _ => (),
        }
        input.seek(std::io::SeekFrom::Start(end))?;
    }
    bail!("APNG exceeds the bounded JPEG XL timeline scan");
}

fn export_apng(file: File, len: u64, target: &Path, bin: &Path, lossy_quality: Option<u8>, effort: Option<u8>) -> Result<bool> {
    let mut input = BufReader::new(file);
    let Some((plays, times)) = apng_timeline(&mut input, len)? else {
        return Ok(false);
    };
    let timing = Timing::exact(&times)?;
    input.rewind()?;
    let mut png = png::Decoder::new_with_limits(input, png::Limits { bytes: 64 << 20 });
    png.set_transformations(png::Transformations::EXPAND);
    let mut reader = png.read_info()?;
    let (kind, depth) = reader.output_color_type();
    ensure!(
        matches!(depth, png::BitDepth::Eight | png::BitDepth::Sixteen),
        "Unsupported APNG output bit depth"
    );
    let gray = matches!(
        kind,
        png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha
    );
    let info = reader.info();
    ensure!(
        info.animation_control
            .is_some_and(|c| c.num_frames as usize == times.len() && c.num_plays == plays),
        "APNG timing header changed"
    );
    let mut source = Source::basic(info.width, info.height, depth as u32, gray, plays)?;
    source.srgb = info.srgb.is_some();
    source.gamma = info.source_gamma.map(|x| f64::from(x.into_value()));
    source.chroma = info.source_chromaticities;
    if let Some(c) = info.coding_independent_code_points {
        ensure!(
            c.matrix_coefficients == 0
                && c.is_video_full_range_image
                && matches!(c.color_primaries, 1 | 9 | 12)
                && matches!(c.transfer_function, 1 | 8 | 13 | 16 | 17 | 18),
            "APNG uses a color encoding this lossless JPEG XL export cannot preserve"
        );
        source.cicp = Some([i32::from(c.color_primaries), i32::from(c.transfer_function)]);
    } else if let Some(icc) = &info.icc_profile {
        ensure!(
            icc.len() <= 4 << 20,
            "APNG ICC profile exceeds the JPEG XL export limit"
        );
        source.icc = Some(icc.to_vec());
    }
    if let Some(exif) = &info.exif_metadata {
        ensure!(
            exif.len() <= 4 << 20,
            "APNG EXIF metadata exceeds the JPEG XL export limit"
        );
        if let Ok(e) = exif::Reader::new().read_raw(exif.to_vec()) {
            source.orientation = e
                .get_field(exif::Tag::Orientation, exif::In::PRIMARY)
                .and_then(|f| f.value.get_uint(0))
                .filter(|&v| (1..=8).contains(&v))
                .unwrap_or(1) as i32;
        }
        let mut box_data = vec![0; 4];
        box_data.extend_from_slice(exif);
        source.boxes.push((*b"Exif", box_data));
    }
    if let Some(xmp) = info
        .utf8_text
        .iter()
        .find(|text| text.keyword == "XML:com.adobe.xmp")
    {
        let bytes = xmp.get_text()?.into_bytes();
        ensure!(
            bytes.len() <= 4 << 20,
            "APNG XMP metadata exceeds the JPEG XL export limit"
        );
        source.boxes.push((*b"xml ", bytes));
    }
    bound_queue(&source, times.len())?;
    let api = Api::open(bin)?;
    let mut encoder = Encoder::new(&api)?;
    encoder.lossy_quality = lossy_quality;
    encoder.configure_effort(effort, bin)?;
    let format = encoder.setup(&source, &timing)?;
    let mut raw = vec![
        0u8;
        reader
            .output_buffer_size()
            .context("Invalid APNG frame buffer")?
    ];
    if reader.info().frame_control.is_none() {
        reader.next_frame(&mut raw)?;
    }
    let (w, h) = (source.w as usize, source.h as usize);
    let mut canvas = vec![0u16; w * h * 4];
    let mut restore = Vec::new();
    let mut bytes = Vec::new();
    let max = if depth == png::BitDepth::Sixteen {
        65535
    } else {
        255
    };
    let sample_bytes = (source.depth / 8) as usize;
    for (index, ticks) in timing.ticks.into_iter().enumerate() {
        encoder.live()?;
        let frame = reader.next_frame(&mut raw)?;
        let fc = reader
            .info()
            .frame_control
            .context("Missing APNG frame geometry")?;
        let actual = (
            fc.delay_num as u32,
            if fc.delay_den == 0 {
                100
            } else {
                fc.delay_den as u32
            },
        );
        ensure!(
            times[index] == actual,
            "APNG timeline does not match decoded frame"
        );
        let (x, y, fw, fh) = (
            fc.x_offset as usize,
            fc.y_offset as usize,
            frame.width as usize,
            frame.height as usize,
        );
        ensure!(
            x + fw <= w && y + fh <= h && frame.bit_depth == depth && frame.color_type == kind,
            "Invalid APNG frame geometry"
        );
        let prev = fc.dispose_op == png::DisposeOp::Previous;
        restore.clear();
        let step = kind.samples() * sample_bytes;
        for row in 0..fh {
            let start = ((y + row) * w + x) * 4;
            let dest = &mut canvas[start..start + fw * 4];
            if prev {
                restore.extend_from_slice(dest)
            }
            let src = raw
                .get(row * frame.line_size..row * frame.line_size + fw * step)
                .context("Truncated APNG row")?;
            for (pixel, input) in dest.chunks_exact_mut(4).zip(src.chunks_exact(step)) {
                let read = |i: usize| {
                    if sample_bytes == 2 {
                        u16::from_be_bytes([input[2 * i], input[2 * i + 1]])
                    } else {
                        u16::from(input[i])
                    }
                };
                let color = match kind {
                    png::ColorType::Rgba => [read(0), read(1), read(2), read(3)],
                    png::ColorType::Rgb => [read(0), read(1), read(2), max],
                    png::ColorType::GrayscaleAlpha => [read(0), read(0), read(0), read(1)],
                    png::ColorType::Grayscale => [read(0), read(0), read(0), max],
                    _ => bail!("Unsupported APNG composition color layout"),
                };
                if fc.blend_op == png::BlendOp::Source {
                    pixel.copy_from_slice(&color)
                } else {
                    over(pixel, color, max)
                }
            }
        }
        bytes.clear();
        bytes.try_reserve(w * h * format.channels as usize * sample_bytes)?;
        for p in canvas.chunks_exact(4) {
            let samples = if gray { &[p[0], p[3]][..] } else { p };
            for &v in samples {
                if sample_bytes == 2 {
                    bytes.extend_from_slice(&v.to_ne_bytes())
                } else {
                    bytes.push(v as u8)
                }
            }
        }
        encoder.add(&format, &bytes, ticks)?;
        if fc.dispose_op != png::DisposeOp::None {
            for row in 0..fh {
                let start = ((y + row) * w + x) * 4;
                let dest = &mut canvas[start..start + fw * 4];
                if prev {
                    dest.copy_from_slice(&restore[row * fw * 4..(row + 1) * fw * 4])
                } else {
                    dest.fill(0)
                }
            }
        }
    }
    reader.finish()?;
    encoder.save(target)?;
    Ok(true)
}

// Premultiply only while calculating OVER, retaining the original sample
// precision. Each composed snapshot is encoded as straight (unassociated) alpha.
fn over(dst: &mut [u16], src: [u16; 4], limit: u16) {
    let m = u64::from(limit);
    let a = u64::from(src[3]);
    if a == 0 {
        return;
    }
    if a == m || dst[3] == 0 {
        dst.copy_from_slice(&src);
        return;
    }
    let b = u64::from(dst[3]) * (m - a);
    let total = a * m + b;
    for n in 0..3 {
        dst[n] = ((u64::from(src[n]) * a * m + u64::from(dst[n]) * b + total / 2) / total) as u16;
    }
    dst[3] = ((total + m / 2) / m) as u16;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_timebase_retains_rationals_and_finite_schedule() {
        let timing = Timing::exact(&[(1, 24), (1, 60), (5, 1000)]).unwrap();
        assert_eq!(timing.rate, (600, 1));
        assert_eq!(timing.ticks, vec![25, 10, 3]);
        let reduced = Timing::exact(&[(6, 5), (9, 5)]).unwrap();
        assert_eq!(reduced.rate, (5, 3));
        assert_eq!(reduced.ticks, vec![2, 3]);
        assert!(Timing::exact(&[(0, 100)]).is_err());
        assert!(Timing::exact(&[(1, 65521), (1, 65519), (1, 65497)]).is_err());
    }
}
