//! Composited JPEG XL in the original color encoding from the verified
//! bundled decoder. A scanline callback retains only the selected color ROI.
use super::*;
#[path = "jxl_reference_matrix.rs"]
mod reference_matrix;

type SampleCallback = unsafe extern "C" fn(Ptr, usize, usize, usize, *const c_void);
type SetCallback = unsafe extern "C" fn(Ptr, *const PixelFormat, SampleCallback, Ptr) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct CmsInterface {
    set_fields_data: Ptr,
    set_fields_from_icc:
        Option<unsafe extern "C" fn(Ptr, *const u8, usize, *mut Color, *mut i32) -> i32>,
    init_data: Ptr,
    init: Option<unsafe extern "C" fn(Ptr, usize, usize, *const c_void, *const c_void, f32) -> Ptr>,
    get_src_buf: Option<unsafe extern "C" fn(Ptr, usize) -> *mut f32>,
    get_dst_buf: Option<unsafe extern "C" fn(Ptr, usize) -> *mut f32>,
    run: Option<unsafe extern "C" fn(Ptr, usize, *const f32, *mut f32, usize) -> i32>,
    destroy: Option<unsafe extern "C" fn(Ptr)>,
}

struct ManagedColor {
    _module: Module,
    value: CmsInterface,
}
impl ManagedColor {
    // Caller holds the pack pins from Api::open until this module and decoder
    // are dropped, so the exact companion CMS DLL cannot be swapped.
    fn open(bin: &Path, _verified: &Api) -> Result<Self> {
        let wide = crate::wide::long_path(&bin.join("jxl_cms.dll"));
        let module = Module(
            unsafe {
                LoadLibraryExW(
                    PCWSTR(wide.as_ptr()),
                    None,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            }
            .context("Could not load bundled JPEG XL color management")?,
        );
        let ptr = unsafe { GetProcAddress(module.0, PCSTR(c"JxlGetDefaultCms".as_ptr().cast())) }
            .context("Bundled JPEG XL color manager is missing")?;
        let get: unsafe extern "C" fn() -> *const CmsInterface = unsafe { mem::transmute(ptr) };
        let value = unsafe { get().as_ref().copied() }.context("Missing JPEG XL color manager")?;
        Ok(Self {
            _module: module,
            value,
        })
    }
}

#[repr(C)]
struct CmsProfile<'a> {
    bytes: *const u8,
    size: usize,
    color: Color,
    channels: usize,
    _borrow: std::marker::PhantomData<&'a [u8]>,
}

struct CmsState {
    raw: Ptr,
    destroy: unsafe extern "C" fn(Ptr),
}
impl Drop for CmsState {
    fn drop(&mut self) {
        unsafe { (self.destroy)(self.raw) };
    }
}

/// Match the reference renderer's CMYK ICC processing. The four original
/// JPEG XL samples remain in no-ink-is-one order for libjxl's CMS ABI.
pub(in crate::look) fn cmyk_to_srgb(
    bin: &Path,
    icc: &[u8],
    cmyk: &mut [f32],
    alpha: Option<&[f32]>,
) -> Result<Vec<u8>> {
    ensure!(cmyk.len() % 4 == 0 && alpha.is_none_or(|a| a.len() == cmyk.len()/4),
        "Invalid JPEG XL CMYK samples");
    const BATCH: usize = 2048;
    let api = Api::open(bin)?;
    let cms = ManagedColor::open(bin, &api)?;
    let hooks = cms.value;
    let init = hooks.init.context("Missing bundled CMYK CMS setup")?;
    let run = hooks.run.context("Missing bundled CMYK CMS transform")?;
    let destroy = hooks.destroy.context("Missing bundled CMYK CMS cleanup")?;
    let mut srgb: Color = unsafe { mem::zeroed() };
    unsafe { (api.srgb)(&mut srgb, 0) };
    srgb.intent = 1;
    let mut source: Color = unsafe { mem::zeroed() };
    let mut cmyk_kind = 0;
    let fields = hooks.set_fields_from_icc.context("Missing bundled CMYK ICC parser")?;
    ensure!(unsafe { fields(hooks.set_fields_data, icc.as_ptr(), icc.len(), &mut source, &mut cmyk_kind) } != 0
        && cmyk_kind != 0, "Bundled CMS rejected the JPEG XL CMYK profile");
    let target_icc = moxcms::ColorProfile::new_srgb().encode()?;
    let input = CmsProfile { bytes: icc.as_ptr(), size: icc.len(), color: source, channels: 4,
        _borrow: std::marker::PhantomData };
    let target = CmsProfile { bytes: target_icc.as_ptr(), size: target_icc.len(), color: srgb, channels: 3,
        _borrow: std::marker::PhantomData };
    let raw = unsafe { init(hooks.init_data, 1, BATCH, (&input as *const CmsProfile).cast(),
        (&target as *const CmsProfile).cast(), 255.) };
    ensure!(!raw.is_null(), "Bundled JPEG XL CMYK transform unavailable");
    let state = CmsState { raw, destroy };
    let mut rgb = [0f32; BATCH * 3];
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(cmyk.len())?;
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    for (index, pixels) in cmyk.chunks_mut(BATCH * 4).enumerate() {
        for v in pixels.iter_mut() { *v = v.clamp(0., 1.); }
        let rgb = &mut rgb[..pixels.len()/4*3];
        ensure!(unsafe { run(state.raw, 0, pixels.as_ptr(), rgb.as_mut_ptr(), pixels.len()/4) } != 0
            && rgb.iter().all(|v| v.is_finite()), "Bundled JPEG XL CMYK transform failed");
        for (i, px) in rgb.chunks_exact(3).enumerate() {
            rgba.extend_from_slice(&[byte(px[0]), byte(px[1]), byte(px[2]),
                alpha.map_or(255, |a| byte(a[index * BATCH + i]))]);
        }
    }
    Ok(rgba)
}

pub(in crate::look) struct ReferenceFrame<'a> {
    pub duration: u32,
    pub timecode: u32,
    pub name: &'a str,
    pub last: bool,
    pub colors: &'a [f32],
    pub extras: &'a [Vec<f32>],
}

struct Scanlines {
    source: [usize; 2],
    rect: [usize; 4], // left, top, width, height in decoder display space
    channels: usize,
    data: Vec<f32>,
    valid: bool,
}
impl Scanlines {
    fn new(source: [usize; 2], rect: [usize; 4], channels: usize) -> Result<Self> {
        let [l, t, w, h] = rect;
        ensure!(
            w > 0
                && h > 0
                && l.checked_add(w).is_some_and(|r| r <= source[0])
                && t.checked_add(h).is_some_and(|b| b <= source[1]),
            "Invalid JPEG XL reference crop rectangle"
        );
        let n = w
            .checked_mul(h)
            .and_then(|n| n.checked_mul(channels))
            .context("JPEG XL crop raster size overflow")?;
        let mut data = Vec::new();
        data.try_reserve_exact(n)?;
        data.resize(n, f32::NAN);
        Ok(Self {
            source,
            rect,
            channels,
            data,
            valid: true,
        })
    }
}
unsafe extern "C" fn scanline(opaque: Ptr, x: usize, y: usize, n: usize, pixels: *const c_void) {
    // No parallel runner is registered. The decoder calls this synchronously
    // on the processing thread and does not retain pixels after it returns.
    let state = unsafe { &mut *opaque.cast::<Scanlines>() };
    if !state.valid {
        return;
    }
    let Some(end) = x.checked_add(n).filter(|&r| r <= state.source[0]) else {
        state.valid = false;
        return;
    };
    if y >= state.source[1] || pixels.is_null() {
        state.valid = false;
        return;
    }
    let [l, t, w, h] = state.rect;
    let from = x.max(l);
    let to = end.min(l + w);
    if y < t || y >= t + h || from >= to {
        return;
    }
    let c = state.channels;
    let src = (from - x) * c;
    let dst = ((y - t) * w + from - l) * c;
    let count = (to - from) * c;
    let Some(output) = state.data.get_mut(dst..dst + count) else {
        state.valid = false;
        return;
    };
    let raw = pixels.cast::<f32>();
    // The C API promises n packed pixels in this stripe; from..to was
    // checked against both the stripe and the source/crop bounds above.
    for (i, value) in output.iter_mut().enumerate() {
        *value = unsafe { raw.add(src + i).read_unaligned() };
    }
}

fn read_profile(d: &Decoder<'_>, target: i32) -> Result<Vec<u8>> {
    let mut size = 0;
    ok(
        unsafe { (d.d.icc_size)(d.raw, target, &mut size) },
        "Read original/data JPEG XL profile size",
    )?;
    ensure!(
        (128..=4 << 20).contains(&size),
        "JPEG XL ICC profile exceeds crop limits"
    );
    let mut out = vec![0; size];
    ok(
        unsafe { (d.d.icc)(d.raw, target, out.as_mut_ptr(), size) },
        "Read original/data JPEG XL profile",
    )?;
    Ok(out)
}

pub(in crate::look) fn render_reference(
    input: &[u8],
    bin: &Path,
    source: [usize; 2],
    rect: [usize; 4],
    colors: usize,
    extra_count: usize,
    embedded: bool,
    mut emit: impl FnMut(ReferenceFrame<'_>) -> Result<()>,
) -> Result<(usize, Option<Vec<u8>>)> {
    ensure!(
        matches!(colors, 1 | 3) && extra_count <= 8,
        "Unsupported JPEG XL color/extra planes"
    );
    let extra_samples = source[0]
        .checked_mul(source[1])
        .context("JPEG XL source dimensions overflow")?;
    ensure!(
        extra_samples
            .checked_mul(extra_count)
            .is_some_and(|n| n <= 24_000_000),
        "JPEG XL extra planes exceed the color crop memory budget"
    );
    let mut roi = Box::new(Scanlines::new(source, rect, colors)?);
    let mut planes: Vec<Vec<f32>> = Vec::new();
    for _ in 0..extra_count {
        let mut p = Vec::new();
        p.try_reserve_exact(extra_samples)?;
        p.resize(extra_samples, f32::NAN);
        planes.push(p);
    }

    let lib = Api::open(bin)?;
    let cms = ManagedColor::open(bin, &lib)?;
    let api = DecodeApi::get(&lib)?;
    let set_cms: unsafe extern "C" fn(Ptr, CmsInterface) -> i32 =
        unsafe { mem::transmute(lib.symbol(b"JxlDecoderSetCms\0")?) };
    let set_profile: unsafe extern "C" fn(Ptr, *const Color, *const u8, usize) -> i32 =
        unsafe { mem::transmute(lib.symbol(b"JxlDecoderSetOutputColorProfile\0")?) };
    let set_callback: SetCallback =
        unsafe { mem::transmute(lib.symbol(b"JxlDecoderSetImageOutCallback\0")?) };
    let universe = PixelFormat {
        channels: colors as u32,
        kind: 0,
        endian: 0,
        align: 0,
    };
    let scalar = PixelFormat {
        channels: 1,
        ..universe
    };
    let d = Decoder::new(&api, input)?;
    ok(
        unsafe { set_cms(d.raw, cms.value) },
        "Set bundled JPEG XL color manager",
    )?;

    let mut original = None;
    let mut matrix_transform = None;
    let mut associated = false;
    let mut pending: Option<(FrameHeader, String)> = None;
    let mut active = false;
    let mut count = 0;
    let mut last = false;
    loop {
        match unsafe { (api.process)(d.raw) } {
            BASIC => {
                let b = d.get(api.basic, "Read source JPEG XL geometry")?;
                associated = b.alpha_associated != 0;
                ensure!(
                    [b.w as usize, b.h as usize] == source
                        && b.orient == 1
                        && b.colors as usize == colors
                        && b.extras as usize == extra_count,
                    "JPEG XL reference decoder geometry or planes disagree with the header"
                );
            }
            COLOR if original.is_none() => {
                let profile = read_profile(&d, 0)?;
                let matrix_target = if embedded && colors == 3 && !associated {
                    reference_matrix::MatrixTarget::validated(&profile).ok()
                } else {
                    None
                };
                if let Some(target) = matrix_target {
                    // Use linear Rec.2020 as a lossless coordinate space for
                    // XYB's extended range. In particular, do not request
                    // nonlinear sRGB: it would apply a different transfer.
                    let wide_linear = Color {
                        space: 0,
                        white: 1,
                        white_xy: [0.0; 2],
                        primaries: 9,
                        rgb_xy: [0.0; 6],
                        transfer: 8,
                        gamma: 0.0,
                        intent: 1,
                    };
                    ok(
                        unsafe { set_profile(d.raw, &wide_linear, ptr::null(), 0) },
                        "Render JPEG XL in linear Rec.2020 coordinates",
                    )?;
                    let mut got = mem::MaybeUninit::<Color>::zeroed();
                    ok(
                        unsafe { (api.profile)(d.raw, 1, got.as_mut_ptr()) },
                        "Read JPEG XL linear raster profile",
                    )?;
                    let got = unsafe { got.assume_init() };
                    ensure!(
                        got.space == 0
                            && got.white == 1
                            && got.primaries == 9
                            && got.transfer == 8
                            && got.intent == 1,
                        "JPEG XL decoder substituted its requested linear output"
                    );
                    matrix_transform = Some(target.from_linear(&read_profile(&d, 1)?)?);
                } else if embedded {
                    ok(
                        unsafe { set_profile(d.raw, ptr::null(), profile.as_ptr(), profile.len()) },
                        "Render JPEG XL into its exact original ICC profile",
                    )?;
                } else {
                    let mut structured = mem::MaybeUninit::<Color>::zeroed();
                    ok(
                        unsafe { (api.profile)(d.raw, 0, structured.as_mut_ptr()) },
                        "Read structured JPEG XL source color encoding",
                    )?;
                    let structured = unsafe { structured.assume_init() };
                    ok(
                        unsafe { set_profile(d.raw, &structured, ptr::null(), 0) },
                        "Render JPEG XL into its original structured color encoding",
                    )?;
                }
                ensure!(
                    matrix_transform.is_some() || read_profile(&d, 1)? == profile,
                    "JPEG XL decoder did not accept the exact source color encoding"
                );
                original = Some(profile);
            }
            FRAME if !active && pending.is_none() && !last && original.is_some() => {
                let f = d.get(api.frame, "Read JPEG XL display frame")?;
                ensure!(
                    f.name_len <= 1071,
                    "JPEG XL animation frame name is too long"
                );
                let name = if f.name_len == 0 {
                    String::new()
                } else {
                    let mut name = vec![0u8; f.name_len as usize + 1];
                    ok(
                        unsafe { (api.frame_name)(d.raw, name.as_mut_ptr().cast(), name.len()) },
                        "Read source JPEG XL frame name",
                    )?;
                    CStr::from_bytes_with_nul(&name)?.to_str()?.to_owned()
                };
                pending = Some((f, name));
            }
            NEED_BUFFER if !active && pending.is_some() => {
                roi.data.fill(f32::NAN);
                roi.valid = true;
                ok(
                    unsafe {
                        set_callback(
                            d.raw,
                            &universe,
                            scanline,
                            (&mut *roi as *mut Scanlines).cast(),
                        )
                    },
                    "Read JPEG XL crop scanlines",
                )?;
                for (index, plane) in planes.iter_mut().enumerate() {
                    let mut size = 0;
                    ok(
                        unsafe { (api.extra_size)(d.raw, &scalar, &mut size, index as u32) },
                        "Read included JPEG XL extra-plane size",
                    )?;
                    ensure!(
                        size == plane.len() * size_of::<f32>(),
                        "JPEG XL extra plane was not rendered at source resolution"
                    );
                    ok(
                        unsafe {
                            (api.extra_output)(
                                d.raw,
                                &scalar,
                                plane.as_mut_ptr().cast(),
                                size,
                                index as u32,
                            )
                        },
                        "Read included JPEG XL extra-plane samples",
                    )?;
                }
                active = true;
            }
            FULL_IMAGE if active => {
                active = false;
                let (f, name) = pending.take().context("Missing JPEG XL frame timing")?;
                ensure!(
                    roi.valid && roi.data.iter().all(|s| s.is_finite()),
                    "JPEG XL decoder did not render finite samples across the crop"
                );
                if let Some(transform) = &matrix_transform {
                    transform.apply(&mut roi.data)?;
                }
                last = f.last != 0;
                emit(ReferenceFrame {
                    duration: f.ticks,
                    timecode: f.timecode,
                    name: &name,
                    last,
                    colors: &roi.data,
                    extras: &planes,
                })?;
                count += 1;
            }
            0 => {
                ensure!(
                    count > 0 && last && !active && pending.is_none(),
                    "Incomplete JPEG XL render"
                );
                return Ok((count, if embedded { original } else { None }));
            }
            event => bail!("JPEG XL reference rendering failed (status {event})"),
        }
    }
}
