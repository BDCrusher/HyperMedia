//! Opt-in native HDR presentation. The regular DirectLook canvas stays SDR.
use super::decode::JxlStream;
use super::decode::color::{hdr_linear_nits, png_cicp, tone_map_nits};
use super::jxl_float;
#[path = "hdr_adjust.rs"]
mod adjust;
use adjust::{Adjustments, DisplayControls};
use anyhow::{Context, anyhow, bail, ensure};
use image::{DynamicImage, ImageDecoder, Rgb32FImage, codecs::png::PngDecoder};
use std::{
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::{OnceLock, mpsc},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::{
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
                ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
            },
            Dxgi::Common::{
                DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709,
                DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SAMPLE_DESC,
            },
            Dxgi::{
                CreateDXGIFactory1, DXGI_PRESENT, DXGI_SCALING_STRETCH,
                DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT, DXGI_SWAP_CHAIN_DESC1,
                DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter1,
                IDXGIFactory2, IDXGIOutput6, IDXGISwapChain3,
            },
            Gdi::{
                GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
            },
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::*,
    },
    core::{Interface, PCWSTR, w},
};

const CLASS: PCWSTR = w!("RustyFiles.DirectLook.HdrImage");
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);
const WM_ADJUST_PREVIEW: u32 = WM_APP + 17;
const TIMER_DISPLAY: usize = 1;
const TIMER_JXL_FRAME: usize = 2;
const JXL_PLAY_PAUSE: u32 = 4250;
const JXL_RESTART: u32 = 4251;

pub fn jxl_animation_hdr_hint(path: &Path) -> bool { JxlStream::hdr_hint(path) }
const MAX_INPUT: u64 = 64 * 1024 * 1024;
const MAX_SOURCE_PIXELS: u64 = 24_000_000;
type Rgba16Image = image::ImageBuffer<image::Rgba<u16>, Vec<u16>>;

pub fn open(path: &Path, owner: usize) -> anyhow::Result<()> {
    // Bind to the viewer that requested it, not whichever window later gains focus.
    let owner = HWND(owner as *mut _);
    ensure!(unsafe { IsWindow(Some(owner)).as_bool() }, "The image viewer is no longer open.");
    let monitor = unsafe { MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST) };
    ensure!(
        !monitor.is_invalid(),
        "No display found. The SDR image remains available."
    );
    let id = monitor.0 as usize;
    let path = path.to_path_buf();
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("DirectLook HDR".into())
        .spawn(move || {
            let result = run(path, HMONITOR(id as *mut _), &tx);
            if let Err(error) = result {
                let _ = tx.send(Err(format!("{error:#}")));
            }
        })?;
    match rx.recv_timeout(Duration::from_secs(15)) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(reason)) => bail!("{reason}"),
        Err(_) => bail!("The HDR window did not start. The SDR image remains available."),
    }
}

fn output_adapter(factory: &IDXGIFactory2, monitor: HMONITOR) -> anyhow::Result<(IDXGIAdapter1, bool, f32)> {
    unsafe {
        for i in 0..32 {
            let Ok(adapter) = factory.EnumAdapters1(i) else {
                break;
            };
            for j in 0..32 {
                let Ok(out) = adapter.EnumOutputs(j) else {
                    break;
                };
                let Ok(out) = out.cast::<IDXGIOutput6>() else {
                    continue;
                };
                let Ok(desc) = out.GetDesc1() else { continue };
                if desc.Monitor == monitor && desc.AttachedToDesktop.as_bool() {
                    let hdr = desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
                    let peak = if !hdr { 200. } else if (203. ..=10_000.).contains(&desc.MaxLuminance) { desc.MaxLuminance } else { 600. };
                    return Ok((adapter, hdr, peak));
                }
            }
        }
    }
    bail!("No active DXGI display was found for the preview.")
}

enum HdrSource {
    TaggedRgb(Rgba16Image, u8, u8),
    LinearExr(Rgb32FImage, ExrGamut, f32),
    LinearJxl(jxl_float::FloatJxl),
    TaggedJxl(Box<super::decode::TaggedHdrStill>),
    GainMap(Box<super::gain_map::GainImage>),
    JxlGainMap(Box<super::jxl_gain::Image>),
}

impl HdrSource {
    fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::TaggedRgb(img, ..) => img.dimensions(),
            Self::LinearExr(img, ..) => img.dimensions(),
            Self::LinearJxl(img) => img.rgba.dimensions(),
            Self::TaggedJxl(img) => img.size,
            Self::GainMap(img) => img.dimensions(),
            Self::JxlGainMap(img) => img.dimensions(),
        }
    }

    fn linear_nits(&self, x: u32, y: u32, gain_weight: f32) -> [f32; 3] {
        match self {
            Self::TaggedRgb(img, primaries, transfer) => {
                let [r,g,b,a] = img.get_pixel(x,y).0.map(|v| v as f32 / 65535.);
                hdr_linear_nits([r,g,b], *primaries, *transfer).map(|v| v*a)
            }
            Self::LinearExr(img, gamut, white) => exr_linear_709(img.get_pixel(x,y).0, *gamut).map(|v| v*white),
            Self::LinearJxl(img) => img.linear_nits(img.rgba.get_pixel(x,y).0),
            Self::TaggedJxl(img) => { let (nits,a)=img.straight_nits(x,y); nits.map(|v|v*a) },
            Self::GainMap(img) => img.rec709_nits(x,y,gain_weight),
            Self::JxlGainMap(img) => img.rec709_nits(x,y,gain_weight),
        }
    }
}

fn read_source(path: &Path) -> anyhow::Result<HdrSource> {
    if path.extension().and_then(|e| e.to_str()).is_some_and(|e|
        ["avif","heic","heif","hif"].iter().any(|ext| e.eq_ignore_ascii_case(ext))) {
        let (image, primaries, transfer) = super::hdr_avif::read(path, None).or_else(|tagged_error|
            super::bmff_gain::read(path).map_err(|gain_error|
                anyhow::anyhow!("Tagged HDR: {tagged_error:#}. Gain map: {gain_error:#}")))?;
        return Ok(HdrSource::TaggedRgb(image,primaries,transfer));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_INPUT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_INPUT, "HDR image exceeds the preview input budget");
    if bytes.starts_with(&[0xff,0xd8]) {
        return Ok(HdrSource::GainMap(Box::new(super::gain_map::GainImage::from_bytes(&bytes)?)));
    }
    if bytes.starts_with(&[0x76, 0x2f, 0x31, 0x01]) {
        // Native HDR shows premultiplied EXR over black, including emission at A=0.
        let (img, gamut, white, _) = read_exr_source(&bytes, false)?;
        return Ok(HdrSource::LinearExr(img, gamut, white));
    }
    let (img, primaries, transfer) = if bytes.starts_with(&[0xff, 0x0a])
        || bytes.starts_with(b"\0\0\0\x0cJXL \x0d\x0a\x87\x0a")
    {
        if let Ok(Some(gain))=super::jxl_gain::Image::read(&bytes) {
            return Ok(HdrSource::JxlGainMap(Box::new(gain)));
        }
        if let Ok(float)=jxl_float::decode(&bytes) {
            return Ok(HdrSource::LinearJxl(float));
        }
        match super::decode::routes::read_hdr_jxl(&bytes) {
            Ok(tagged) => tagged,
            Err(prior) => return super::decode::TaggedHdrStill::read(&bytes)
                .map(|still| HdrSource::TaggedJxl(Box::new(still)))
                .with_context(|| format!("Named-gamut JPEG XL HDR: {prior:#}")),
        }
    } else {
        read_png_source(bytes)?
    };
    Ok(HdrSource::TaggedRgb(img, primaries, transfer))
}

/// A cheap pre-scan for menu gating, not a claim that the auxiliary data is valid.
pub fn bmff_gain_map_hint(path: &Path) -> bool { super::bmff_gain::hint(path) }

pub fn gain_map_hint(path: &Path) -> bool { super::gain_map::hint(path) }
pub fn jxl_gain_map_hint(path: &Path) -> bool { super::jxl_gain::hint(path) }

pub fn save_gain_map_png(source: &Path, target: &Path) -> anyhow::Result<()> {
    super::gain_map::save_png(source, target)
}

#[path = "hdr_export.rs"]
mod hdr_export;

/// Export a still HDR source without using the SDR preview surface.
pub fn save_reconstructed_hdr_png(source: &Path, target: &Path) -> anyhow::Result<()> {
    hdr_export::save(source, target)
}

#[path = "float_exr_export.rs"]
mod float_exr_export;

pub fn float_jxl_hint(path:&Path) -> bool { jxl_float::hint(path) }

/// Whether the source header supports a float animation-frame EXR export.
pub fn float_jxl_animation_hint(path: &Path) -> bool {
    jxl_float::animated_hint(path)
}

/// Save one zero-based visible scene-linear JPEG XL frame as associated-alpha FLOAT EXR.
pub fn save_float_jxl_animation_frame(source: &Path, index: usize, target: &Path) -> anyhow::Result<()> {
    float_exr_export::save_jxl_animation_frame(source, index, target)
}


/// Flatten every visible scene-linear floating JPEG XL frame into a
/// Float32 OpenEXR sequence plus a rational timing/loop manifest.
pub fn save_float_jxl_animation_sequence(source:&Path)->anyhow::Result<(usize,std::path::PathBuf)>{
    let export=float_exr_export::save_jxl_float_sequence(source)?;
    Ok((export.frames,export.path))
}

pub fn save_float_openexr(source:&Path,target:&Path) -> anyhow::Result<()> {
    float_exr_export::save(source,target)
}

/// Export the selected JPEG XL data plane as a single Float32 EXR channel.
pub fn save_jxl_data_plane(source: &Path, plane: usize, frame: usize, target: &Path) -> anyhow::Result<()> {
    float_exr_export::save_jxl_data_plane(source, plane, frame, target)
}

/// Export all supported data planes of one JPEG XL frame in a multichannel EXR.
pub fn save_all_jxl_data_planes(source: &Path, frame: usize, target: &Path) -> anyhow::Result<()> {
    float_exr_export::save_all_jxl_data_planes(source, frame, target)
}

/// Copy the complete original OpenEXR container without decoding or re-encoding.
pub fn save_original_openexr_copy(source: &Path, target: &Path) -> anyhow::Result<()> {
    float_exr_export::copy_original(source, target)
}

fn read_png_source(bytes: Vec<u8>) -> anyhow::Result<(Rgba16Image, u8, u8)> {
    let (primaries, transfer) = png_cicp(&bytes)
        .context("Native HDR preview requires a full-range RGB PNG tagged with PQ or HLG")?;
    ensure!(
        matches!(primaries, 1 | 9 | 12) && matches!(transfer, 16 | 18),
        "This image has no supported HDR source encoding"
    );
    let mut probe = PngDecoder::new(Cursor::new(bytes))?;
    ensure!(
        !probe.is_apng()?,
        "Native HDR preview does not animate APNG; use the regular SDR canvas for animation"
    );
    let (w, h) = probe.dimensions();
    ensure!(
        w > 0 && h > 0 && u64::from(w) * u64::from(h) <= MAX_SOURCE_PIXELS,
        "HDR image exceeds the pixel budget"
    );
    let orientation = probe
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(probe)?;
    image.apply_orientation(orientation);
    Ok((image.into_rgba16(), primaries, transfer))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ExrGamut { Rec709, Rec2020, DisplayP3, AcesCg, Aces2065, Custom([[f32;3]; 3]) }

#[path = "exr_rgb_matrix.rs"]
mod exr_rgb_matrix;
pub(super) use exr_rgb_matrix::to_rec709 as chromaticities_to_rec709;

fn exr_gamut(c: Option<exr::meta::attribute::Chromaticities>, neutral: Option<exr::math::Vec2<f32>>) -> anyhow::Result<ExrGamut> {
    use exr::{math::Vec2, meta::attribute::Chromaticities};
    let Some(c) = c.or_else(|| neutral.map(|_| Chromaticities {
        red: Vec2(0.640, 0.330), green: Vec2(0.300, 0.600),
        blue: Vec2(0.150, 0.060), white: Vec2(0.3127, 0.3290),
    })) else { return Ok(ExrGamut::Rec709); };
    if let Some(neutral) = neutral {
        return Ok(ExrGamut::Custom(exr_rgb_matrix::to_rec709(c, neutral)?));
    }
    let close = |point: exr::math::Vec2<f32>, x: f32, y: f32| {
        (point.0 - x).abs() <= 0.001 && (point.1 - y).abs() <= 0.001
    };
    if close(c.white, 0.3127, 0.3290) {
        if close(c.red, 0.640, 0.330) && close(c.green, 0.300, 0.600) && close(c.blue, 0.150, 0.060) {
            return Ok(ExrGamut::Rec709);
        }
        if close(c.red, 0.708, 0.292) && close(c.green, 0.170, 0.797) && close(c.blue, 0.131, 0.046) {
            return Ok(ExrGamut::Rec2020);
        }
        if close(c.red, 0.680, 0.320) && close(c.green, 0.265, 0.690) && close(c.blue, 0.150, 0.060) {
            return Ok(ExrGamut::DisplayP3);
        }
    }
    if close(c.white, 0.32168, 0.33767) {
        if close(c.red, 0.713, 0.293) && close(c.green, 0.165, 0.830) && close(c.blue, 0.128, 0.044) {
            return Ok(ExrGamut::AcesCg);
        }
        if close(c.red, 0.7347, 0.2653) && close(c.green, 0., 1.) && close(c.blue, 0.0001, -0.077) {
            return Ok(ExrGamut::Aces2065);
        }
    }
    Ok(ExrGamut::Custom(exr_rgb_matrix::to_rec709(c, c.white)?))
}

#[path = "exr_layout.rs"]
pub(super) mod exr_layout;

type ExrAlpha = exr_layout::AlphaPlane;

fn read_exr_source(bytes: &[u8], read_alpha: bool) -> anyhow::Result<(Rgb32FImage, ExrGamut, f32, Option<ExrAlpha>)> {
    ensure!(bytes.len() as u64 <= MAX_INPUT, "OpenEXR exceeds the HDR input budget");
    let (rgb, color, alpha) = exr_layout::decode(bytes, read_alpha, MAX_SOURCE_PIXELS as usize)?;
    // Standard EXR whiteLuminance is already in nits. Untagged files retain
    // DirectLook's documented 80-nit reference. Never reinterpret a bad tag.
    let white = color.white_luminance.unwrap_or(80.);
    ensure!(white.is_finite() && white > 0. && white <= 10_000.,
        "OpenEXR whiteLuminance is outside the supported 0–10,000 nit range");
    Ok((rgb, exr_gamut(color.chromaticities, color.adopted_neutral)?, white, alpha))
}

/// Convert premultiplied samples to straight alpha. Emissive RGB at A=0
/// is visible in EXR but cannot be faithfully represented in straight-alpha PNG.
fn straighten_exr_alpha(rgb: &mut Rgb32FImage, alpha: &ExrAlpha) -> anyhow::Result<bool> {
    let mut has_transparency = false;
    for (rgb, alpha) in rgb.pixels_mut().zip(alpha.pixels()) {
        let a = alpha.0[0];
        ensure!((0.0..=1.0).contains(&a), "OpenEXR contains invalid alpha; expected finite values from zero to one");
        has_transparency |= a != 1.;
        if a == 0. {
            ensure!(rgb.0.into_iter().all(|v| v == 0.),
                "OpenEXR contains emissive RGB at zero alpha, which straight-alpha PNG cannot represent");
        } else if a != 1. {
            rgb.0 = rgb.0.map(|v| if v.is_finite() {
                (f64::from(v) / f64::from(a)).clamp(-1.0e30, 1.0e30) as f32
            } else { 0. });
        }
    }
    Ok(has_transparency)
}

fn exr_linear_709(rgb: [f32; 3], gamut: ExrGamut) -> [f32; 3] {
    exr_transform_709(rgb.map(|v| if v.is_finite() { v.clamp(-1.0e30, 1.0e30) } else { 0. }), gamut)
}

fn exr_transform_709([r,g,b]: [f32; 3], gamut: ExrGamut) -> [f32; 3] {
    // Convert primaries in linear light, before mapping reference white to nits.
    match gamut {
        ExrGamut::Rec709 => [r,g,b],
        ExrGamut::Custom(m) => m.map(|row| row[0]*r + row[1]*g + row[2]*b),
        ExrGamut::Rec2020 => [
            1.66049*r - 0.58764*g - 0.07285*b,
           -0.12455*r + 1.13290*g - 0.00835*b,
           -0.01815*r - 0.10058*g + 1.11873*b,
        ],
        ExrGamut::DisplayP3 => [
            1.22494*r - 0.22494*g,
           -0.04206*r + 1.04206*g,
           -0.01964*r - 0.07864*g + 1.09828*b,
        ],
        // Linear color conversion, not the ACES creative/output rendering
        // transform. Bradford adapts ACES D60 to the scRGB D65 white point.
        ExrGamut::AcesCg => [
            1.705051*r - 0.6217921*g - 0.08325887*b,
           -0.1302564*r + 1.1408047*g - 0.01054832*b,
           -0.02400336*r - 0.128969*g + 1.1529723*b,
        ],
        ExrGamut::Aces2065 => [
            2.521686*r - 1.134131*g - 0.3875552*b,
           -0.2764799*r + 1.372719*g - 0.09623917*b,
           -0.01537806*r - 0.1529753*g + 1.1683534*b,
        ],
    }
}

pub(super) fn tone_map_exr_sdr(bytes: &[u8]) -> anyhow::Result<image::RgbaImage> {
    let (mut img, gamut, white, alpha) = read_exr_source(bytes, true)?;
    if let Some(alpha) = &alpha { straighten_exr_alpha(&mut img, alpha)?; }
    Ok(image::RgbaImage::from_fn(img.width(), img.height(), |x,y| {
        let [r,g,b] = tone_map_nits(exr_linear_709(img.get_pixel(x,y).0, gamut).map(|v| v*white));
        let a = alpha.as_ref().map_or(255, |a| (a.get_pixel(x,y).0[0] * 255.).round() as u8);
        image::Rgba([r,g,b,a])
    }))
}

#[cfg(test)]
fn exr_sc_rgb(rgb: [f32; 3], gamut: ExrGamut, white: f32) -> [u16; 4] {
    let [r,g,b] = exr_linear_709(rgb, gamut).map(|v| f16_bits((v*(white/80.)).clamp(-125., 125.)));
    [r,g,b,0x3c00]
}

#[cfg(test)]
fn sc_rgb(pixel: [u16; 4], primaries: u8, transfer: u8) -> [u16; 4] {
    let [r, g, b, a] = pixel;
    let rgb = hdr_linear_nits(
        [r, g, b].map(|v| f32::from(v) / 65535.),
        primaries,
        transfer,
    );
    // Windows scRGB uses 1.0 = 80 nits. Keep extended and negative color
    // components, and composite straight-alpha source pixels onto black.
    let scale = f32::from(a) / (65535. * 80.);
    [
        f16_bits(rgb[0] * scale),
        f16_bits(rgb[1] * scale),
        f16_bits(rgb[2] * scale),
        0x3c00,
    ]
}

fn f16_bits(x: f32) -> u16 {
    let bits = x.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mantissa = bits & 0x7fffff;
    if exp <= 0 {
        if exp < -10 {
            return sign;
        }
        let shift = (14 - exp) as u32;
        let m = mantissa | 0x800000;
        return sign | ((m + ((1 << (shift - 1)) - 1) + ((m >> shift) & 1)) >> shift) as u16;
    }
    if exp >= 31 {
        return sign | 0x7c00;
    }
    sign | (((exp as u32) << 10) + ((mantissa + 0xfff + ((mantissa >> 13) & 1)) >> 13)) as u16
}

// Keep this upload path shared with the Windows offscreen readback test. No
// image conversion belongs here: these are already encoded scRGB half-floats.
unsafe fn upload_sc_rgb(
    ctx: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    pixels: &[u16],
    width: u32,
    height: u32,
) -> anyhow::Result<()> {
    ensure!(pixels.len() as u64 == u64::from(width) * u64::from(height) * 4,
        "Incorrect scRGB pixel buffer size");
    let pitch = width.checked_mul(8).context("Invalid scRGB row pitch")?;
    unsafe { ctx.UpdateSubresource(texture, 0, None, pixels.as_ptr().cast(), pitch, 0) };
    Ok(())
}

struct OwnedMenu(HMENU);
impl Drop for OwnedMenu {
    fn drop(&mut self) {
        if !self.0.is_invalid() { let _ = unsafe { DestroyMenu(self.0) }; }
    }
}

unsafe fn preview_menu(animated: bool) -> anyhow::Result<(OwnedMenu, [HMENU; 4])> {
    let root = OwnedMenu(unsafe { CreateMenu()? });
    let mut settings = OwnedMenu(unsafe { CreatePopupMenu()? });
    let mut selections = [HMENU::default(); 4];
    for (group, (label, options)) in adjust::GROUPS.iter().enumerate() {
        let mut list = OwnedMenu(unsafe { CreatePopupMenu()? });
        for (i, text) in options.iter().enumerate() {
            let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
            unsafe { AppendMenuW(list.0, MF_STRING, (adjust::BASE + group as u32 * 10 + i as u32) as usize, PCWSTR(wide.as_ptr()))? };
        }
        let wide: Vec<u16> = label.encode_utf16().chain([0]).collect();
        unsafe { AppendMenuW(settings.0, MF_POPUP, list.0.0 as usize, PCWSTR(wide.as_ptr()))? };
        selections[group] = list.0;
        list.0 = HMENU::default(); // The parent now owns this submenu.
    }
    unsafe {
        AppendMenuW(settings.0, MF_SEPARATOR, 0, PCWSTR::null())?;
        AppendMenuW(settings.0, MF_STRING, adjust::RESET as usize, w!("Reset preview"))?;
        AppendMenuW(root.0, MF_POPUP, settings.0.0 as usize, w!("&Display adjustments"))?;
    }
    settings.0 = HMENU::default();
    if animated {
        let mut playback = OwnedMenu(unsafe { CreatePopupMenu()? });
        unsafe {
            AppendMenuW(playback.0, MF_STRING, JXL_PLAY_PAUSE as usize, w!("Pause or resume\tSpace"))?;
            AppendMenuW(playback.0, MF_STRING, JXL_RESTART as usize, w!("Restart animation"))?;
            AppendMenuW(root.0, MF_POPUP, playback.0.0 as usize, w!("&Playback"))?;
        }
        playback.0 = HMENU::default();
    }
    Ok((root, selections))
}

enum PreviewPixels {
    Native(Vec<u16>),
    Sdr(Vec<u8>),
}

impl PreviewPixels {
    fn new(hdr: bool, size: usize) -> Self {
        if hdr { Self::Native(vec![0; size]) } else { Self::Sdr(vec![0; size]) }
    }

    fn put(&mut self, i: usize, nits: [f32; 3]) {
        match self {
            Self::Native(p) => {
                let [r,g,b] = nits.map(|x| f16_bits((x/80.).clamp(-125.,125.)));
                p[i..i+4].copy_from_slice(&[r,g,b,0x3c00]);
            }
            Self::Sdr(p) => {
                let [r,g,b] = tone_map_nits(nits);
                p[i..i+4].copy_from_slice(&[b,g,r,255]);
            }
        }
    }

    unsafe fn upload(&self, ctx: &ID3D11DeviceContext, back: &ID3D11Texture2D, w: u32, h: u32) -> anyhow::Result<()> {
        match self {
            Self::Native(p) => unsafe { upload_sc_rgb(ctx,back,p,w,h) },
            Self::Sdr(p) => {
                ensure!(p.len() as u64 == u64::from(w) * u64::from(h) * 4, "Incorrect SDR pixel buffer size");
                unsafe { ctx.UpdateSubresource(back, 0, None, p.as_ptr().cast(), w * 4, 0) };
                Ok(())
            }
        }
    }
}

struct HdrMotion {
    stream: JxlStream,
    index: usize,
    completed: u32,
    due: Option<Instant>,
    finished: bool,
}

impl HdrMotion {
    fn new(stream:JxlStream) -> Self {
        Self {stream,index:0,completed:0,due:None,finished:false}
    }

    fn delay(&self) -> Duration {
        let ms=self.stream.original_frame_duration_ms(self.index).unwrap_or(100.);
        Duration::from_secs_f64(if ms.is_finite(){ms.clamp(1., f64::from(i32::MAX))/1000.}else{0.100})
    }

    fn restart(&mut self, now:Instant) -> anyhow::Result<()> {
        self.stream.load_hdr_frame(0)?;
        self.index=0;
        self.completed=0;
        self.finished=false;
        self.due=Some(now+self.delay());
        Ok(())
    }

    fn toggle(&mut self, now:Instant) -> anyhow::Result<bool> {
        if self.finished { self.restart(now)?; return Ok(true); }
        self.due=if self.due.is_some(){None}else{Some(now+self.delay())};
        Ok(false)
    }

    fn advance(&mut self, now:Instant) -> anyhow::Result<bool> {
        let Some(due)=self.due.filter(|due| *due<=now) else {return Ok(false);};
        let mut next=self.index+1;
        if next == self.stream.frame_count() {
            self.completed=self.completed.saturating_add(1);
            let plays=self.stream.original_loop_count();
            if plays>0 && self.completed>=plays {
                self.due=None;
                self.finished=true;
                return Ok(false);
            }
            next=0;
        }
        self.stream.load_hdr_frame(next)?;
        self.index=next;
        let delay=self.delay();
        // Keep the source cadence when on time. Rebase after an actual stall so
        // we don't flood the renderer with a backlog of expired frames.
        self.due=Some((due+delay).max(Instant::now()+Duration::from_millis(1)));
        Ok(true)
    }

    unsafe fn schedule(&self, hwnd:HWND, paused_by_os:bool) -> anyhow::Result<()> {
        let _=unsafe{KillTimer(Some(hwnd),TIMER_JXL_FRAME)};
        if let Some(due)=self.due {
            let ms=if paused_by_os {250} else {due.saturating_duration_since(Instant::now()).as_millis()
                .clamp(1,i32::MAX as u128) as u32};
            ensure!(unsafe{SetTimer(Some(hwnd),TIMER_JXL_FRAME,ms,None)}!=0,
                "Could not schedule the HDR animation frame");
        }
        Ok(())
    }
}

enum PreviewSource { Still(Box<HdrSource>), Motion(Box<HdrMotion>) }

impl PreviewSource {
    fn dimensions(&self)->(u32,u32) {
        match self {Self::Still(still)=>still.dimensions(),Self::Motion(anim)=>anim.stream.hdr_dimensions()}
    }
    fn weight(&self,peak:f32)->f32 {
        match self {
            Self::Still(still)=>match still.as_ref(){
                HdrSource::GainMap(img)=>img.weight(peak),
                HdrSource::JxlGainMap(img)=>img.weight(peak),
                _=>1.,
            },
            Self::Motion(_)=>1.,
        }
    }
    fn nits(&self,x:u32,y:u32,weight:f32)->[f32;3] {
        match self {Self::Still(still)=>still.linear_nits(x,y,weight),Self::Motion(anim)=>anim.stream.hdr_nits(x,y)}
    }
}

fn run(
    path: PathBuf,
    monitor: HMONITOR,
    started: &mpsc::SyncSender<Result<(), String>>,
) -> anyhow::Result<()> {
    let mut factory: IDXGIFactory2 = unsafe { CreateDXGIFactory1()? };
    let (adapter, hdr, mut peak) = output_adapter(&factory, monitor)?;
    let mut adjustments = Adjustments::default();
    let adapter_id = unsafe { adapter.GetDesc1()? }.AdapterLuid;
    let mut source = match JxlStream::open_hdr(&path)? {
        Some(stream)=>PreviewSource::Motion(Box::new(HdrMotion::new(stream))),
        None=>PreviewSource::Still(Box::new(read_source(&path)?)),
    };
    let animated=matches!(source,PreviewSource::Motion(_));
    let mut gain_weight = source.weight(peak);
    let (source_width, source_height) = source.dimensions();
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    ensure!(
        unsafe { GetMonitorInfoW(monitor, &mut mi).as_bool() },
        "Could not obtain the HDR display size"
    );
    let work = mi.rcWork;
    let cap_width = ((work.right - work.left) * 4 / 5).clamp(1, 2560) as u32;
    let cap_height = ((work.bottom - work.top) * 4 / 5).clamp(1, 1600) as u32;
    let scale = (cap_width as f32 / source_width as f32)
        .min(cap_height as f32 / source_height as f32)
        .min(1.);
    let photo_w = ((source_width as f32 * scale).round() as u32).max(1);
    let photo_h = ((source_height as f32 * scale).round() as u32).max(1);
    let w = photo_w.max(cap_width.min(440));
    let h = photo_h.max(cap_height.min(240));
    let (pad_x,pad_y) = ((w-photo_w)/2,(h-photo_h)/2);
    let mut pixels = PreviewPixels::new(hdr, (w*h*4) as usize);
    let render = |source: &PreviewSource, pixels: &mut PreviewPixels, weight, controls: DisplayControls| {
        for y in 0..photo_h {
            for x in 0..photo_w {
                let sx = ((x as u64 * source_width as u64) / photo_w as u64) as u32;
                let sy = ((y as u64 * source_height as u64) / photo_h as u64) as u32;
                let i = (((y+pad_y)*w + x+pad_x)*4) as usize;
                pixels.put(i, controls.apply(source.nits(sx, sy, weight)));
            }
        }
    };
    render(&source, &mut pixels, gain_weight, adjustments.controls(peak));
    let mut dpi_rect = RECT {
        left: 0,
        top: 0,
        right: w as i32,
        bottom: h as i32,
    };
    let title = format!(
        "{} | DirectLook {}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        match (hdr,animated) {
            (true,true)=>"Native HDR animation",
            (false,true)=>"HDR animation (SDR preview)",
            (true,false)=>"Native HDR",
            (false,false)=>"HDR controls (SDR preview)",
        }
    );
    let wide: Vec<u16> = title.encode_utf16().chain([0]).collect();
    unsafe {
        let hinst = GetModuleHandleW(None)?.into();
        static CLASS_OK: OnceLock<bool> = OnceLock::new();
        ensure!(
            *CLASS_OK.get_or_init(|| RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: hinst,
                lpszClassName: CLASS,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                ..Default::default()
            }) != 0),
            "Could not register the DirectLook HDR window"
        );
        let (mut menu, selections) = preview_menu(animated)?;
        for (group,(first,last,selected)) in adjustments.ids().enumerate() {
            CheckMenuRadioItem(selections[group],first,last,selected,MF_BYCOMMAND.0)?;
        }
        AdjustWindowRectEx(&mut dpi_rect, STYLE, true, WINDOW_EX_STYLE(0))?;
        let ww = dpi_rect.right - dpi_rect.left;
        let wh = dpi_rect.bottom - dpi_rect.top;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            PCWSTR(wide.as_ptr()),
            STYLE,
            work.left + (work.right - work.left - ww) / 2,
            work.top + (work.bottom - work.top - wh) / 2,
            ww,
            wh,
            None,
            Some(menu.0),
            Some(hinst),
            None,
        )?;
        menu.0 = HMENU::default(); // DestroyWindow releases the attached menu.
        let hwnd = HdrWindow(hwnd);
        let mut dev: Option<ID3D11Device> = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )?;
        let dev = dev.context("No D3D11 device")?;
        let ctx = ctx.context("No D3D11 context")?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: if hdr { DXGI_FORMAT_R16G16B16A16_FLOAT } else { DXGI_FORMAT_B8G8R8A8_UNORM },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: windows::Win32::Graphics::Dxgi::Common::DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        let swap: IDXGISwapChain3 = factory
            .CreateSwapChainForHwnd(&dev, hwnd.0, &desc, None, None)?
            .cast()?;
        if hdr {
            let support = swap.CheckColorSpaceSupport(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709)?;
            ensure!(
                support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32 != 0,
                "This display does not accept an scRGB HDR surface"
            );
            swap.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709)?;
        }
        let redraw = |pixels: &PreviewPixels| -> anyhow::Result<()> {
            let back: ID3D11Texture2D = swap.GetBuffer(0)?;
            pixels.upload(&ctx, &back, w, h)?;
            swap.Present(1, DXGI_PRESENT(0)).ok()?;
            Ok(())
        };
        let (active, active_hdr, active_peak) = output_adapter(&factory, MonitorFromWindow(hwnd.0, MONITOR_DEFAULTTONEAREST))?;
        let active_id = active.GetDesc1()?.AdapterLuid;
        ensure!(
            active_hdr == hdr && active_id.HighPart == adapter_id.HighPart && active_id.LowPart == adapter_id.LowPart,
            "The HDR display changed before preview started. Reopen it from the target display."
        );
        let _ = ShowWindow(hwnd.0, SW_SHOW);
        let new_weight = source.weight(active_peak);
        if (gain_weight - new_weight).abs() > 0.001 || (peak-active_peak).abs() > 0.001 {
            gain_weight = new_weight;
            peak = active_peak;
            render(&source, &mut pixels, gain_weight, adjustments.controls(peak));
        }
        redraw(&pixels).context("Could not present the HDR image")?;
        if animated { rf_core::diagnostics::count("image.hdr_motion_frames",1); }
        ensure!(SetTimer(Some(hwnd.0), TIMER_DISPLAY, 1200, None) != 0,
            "Could not monitor Windows HDR display changes");
        if let PreviewSource::Motion(motion)=&mut source {
            motion.due=Some(Instant::now()+motion.delay());
            motion.schedule(hwnd.0,false)?;
        }
        started
            .send(Ok(()))
            .map_err(|_| anyhow!("HDR preview request expired"))?;
        let mut msg = MSG::default();
        loop {
            let state = GetMessageW(&mut msg, None, 0, 0);
            if state.0 <= 0 {
                break;
            }
            let visible = msg.hwnd == hwnd.0 && !IsIconic(hwnd.0).as_bool();
            let current = if visible { MonitorFromWindow(hwnd.0, MONITOR_DEFAULTTONEAREST) } else { HMONITOR::default() };
            if visible && ((msg.message == WM_TIMER && msg.wParam.0==TIMER_DISPLAY) || (msg.message == WM_PAINT && current != monitor)) {
                // A desktop topology or HDR mode change invalidates the cached
                // output list. Never keep presenting unclipped FP16 to SDR.
                if !factory.IsCurrent().as_bool() {
                    factory = CreateDXGIFactory1()?;
                }
                let Ok((current_id, current_hdr, current_peak)) = output_adapter(&factory, current)
                    .and_then(|(out,hdr,peak)| Ok((out.GetDesc1()?.AdapterLuid,hdr,peak))) else { break; };
                if current_hdr != hdr || current_id.HighPart != adapter_id.HighPart || current_id.LowPart != adapter_id.LowPart {
                    break;
                }
                let new_weight = source.weight(current_peak);
                if (gain_weight-new_weight).abs() > 0.001 || (peak-current_peak).abs() > 0.001 {
                    gain_weight = new_weight;
                    peak = current_peak;
                    render(&source, &mut pixels, gain_weight, adjustments.controls(peak));
                    redraw(&pixels)?;
                }
            }
            let frame_timer=msg.hwnd==hwnd.0 && msg.message==WM_TIMER && msg.wParam.0==TIMER_JXL_FRAME;
            let motion_command=msg.hwnd==hwnd.0 && msg.message==WM_ADJUST_PREVIEW
                && matches!(msg.wParam.0 as u32,JXL_PLAY_PAUSE|JXL_RESTART);
            if (frame_timer || motion_command) && let PreviewSource::Motion(motion)=&mut source {
                let now=Instant::now();
                let changed=if motion_command {
                    if msg.wParam.0 as u32==JXL_RESTART { motion.restart(now)?; true }
                    else {motion.toggle(now)?}
                } else if visible {motion.advance(now)?} else {false};
                if changed && visible {
                    render(&source,&mut pixels,gain_weight,adjustments.controls(peak));
                    redraw(&pixels)?;
                    rf_core::diagnostics::count("image.hdr_motion_frames",1);
                }
                if let PreviewSource::Motion(motion)=&source { motion.schedule(hwnd.0,!visible)?; }
            }
            if visible && msg.message == WM_ADJUST_PREVIEW && adjustments.command(msg.wParam.0 as u32) {
                for (group,(first,last,selected)) in adjustments.ids().enumerate() {
                    CheckMenuRadioItem(selections[group], first, last, selected, MF_BYCOMMAND.0)?;
                }
                render(&source, &mut pixels, gain_weight, adjustments.controls(peak));
                redraw(&pixels)?;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if msg.hwnd == hwnd.0 && msg.message == WM_PAINT && !IsIconic(hwnd.0).as_bool() {
                redraw(&pixels)?;
            }
        }
        Ok(())
    }
}

struct HdrWindow(HWND);
impl Drop for HdrWindow {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(Some(self.0)).as_bool() {
                let _ = DestroyWindow(self.0);
            }
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_COMMAND if lp.0 == 0 => {
            let _ = unsafe { PostMessageW(Some(hwnd), WM_ADJUST_PREVIEW, WPARAM(wp.0 & 0xffff), LPARAM(0)) };
            LRESULT(0)
        },
        WM_KEYDOWN if wp.0 == 0x20 && lp.0 & (1<<30)==0 => {
            let _=unsafe{PostMessageW(Some(hwnd),WM_ADJUST_PREVIEW,WPARAM(JXL_PLAY_PAUSE as usize),LPARAM(0))};
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 == 0x1b => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
#[path = "hdr_gpu_tests.rs"]
mod gpu_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_tagged_hdr_samples_without_quantizing_to_8_bits() {
        let path =
            std::env::temp_dir().join(format!("directlook-hdr-pq-{}.png", std::process::id()));
        let mut encoder = png::Encoder::new(std::fs::File::create(&path).unwrap(), 1, 1);
        encoder.set_depth(png::BitDepth::Sixteen);
        encoder.set_color(png::ColorType::Rgb);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_chunk(png::chunk::ChunkType(*b"cICP"), &[9, 16, 0, 1])
            .unwrap();
        writer
            .write_image_data(&[0x81, 0x2a, 0x07, 0xe1, 0x76, 0x3b])
            .unwrap();
        writer.finish().unwrap();
        let result = read_png_source(std::fs::read(&path).unwrap());
        let _ = std::fs::remove_file(path);
        let (img, p, t) = result.unwrap();
        assert_eq!((p, t), (9, 16));
        assert_eq!(img.get_pixel(0, 0).0, [0x812a, 0x07e1, 0x763b, 65535]);
    }

    #[test]
    fn exr_linear_values_remain_float_and_highlights_survive() {
        let path = std::env::temp_dir().join(format!("directlook-linear-{}.exr", std::process::id()));
        let rgb = Rgb32FImage::from_raw(2, 1, vec![2., 1., -0.5, 0., 4., 0.25]).unwrap();
        DynamicImage::ImageRgb32F(rgb).save(&path).unwrap();
        let result = read_source(&path);
        let _ = std::fs::remove_file(path);
        let source = result.unwrap();
        assert_eq!(source.dimensions(), (2, 1));
        assert_eq!(source.linear_nits(0,0,1.).map(|nits|f16_bits(nits / 80.)), [0x4000, 0x3c00, 0xb800]);
        assert_eq!(source.linear_nits(1,0,1.).map(|nits|f16_bits(nits / 80.)), [0, 0x4400, 0x3400]);
        assert_eq!(exr_sc_rgb([f32::NAN, f32::INFINITY, 1.], ExrGamut::Rec709, 80.), [0,0,0x3c00,0x3c00]);
        assert_ne!(exr_sc_rgb([0.,1.,0.], ExrGamut::Rec2020, 80.)[0] & 0x8000, 0);
    }

    #[test]
    fn scrgb_highlights_survive_above_sdr_white_and_alpha_is_respected() {
        assert_eq!(f16_bits(1.), 0x3c00);
        assert_eq!(f16_bits(-1.), 0xbc00);
        assert_eq!(f16_bits(2f32.powi(-24)), 1);
        let pq_100 = (0.5080784f32 * 65535.).round() as u16;
        let px = sc_rgb([pq_100, pq_100, pq_100, u16::MAX], 1, 16);
        assert_eq!(px, [0x3d00, 0x3d00, 0x3d00, 0x3c00]); // 100/80 = 1.25
        assert_eq!(sc_rgb([65535, 65535, 65535, 0], 9, 16), [0, 0, 0, 0x3c00]);
        assert_ne!(sc_rgb([0, 65535, 0, 65535], 9, 16)[0] & 0x8000, 0);
    }

    #[test]
    fn tagged_aces_exr_keeps_hdr_energy_and_separates_sdr_highlights() {
        use exr::{meta::attribute::Chromaticities, prelude::*};
        let mk = |r,g,b| Chromaticities {
            red: r, green: g, blue: b, white: Vec2(0.32168, 0.33767),
        };
        let fixtures = [
            (ExrGamut::AcesCg, mk(Vec2(0.713,0.293), Vec2(0.165,0.830), Vec2(0.128,0.044))),
            (ExrGamut::Aces2065, mk(Vec2(0.7347,0.2653), Vec2(0.,1.), Vec2(0.0001,-0.077))),
        ];
        for (index, (expected, chromaticities)) in fixtures.into_iter().enumerate() {
            let path = std::env::temp_dir().join(format!("directlook-aces-{}-{index}.exr", std::process::id()));
            let layer = Layer::new((4,1), LayerAttributes::default(), Encoding::SMALL_FAST_LOSSLESS,
                SpecificChannels::rgb(|p: Vec2<usize>| {
                    let v = 2f32.powi(p.x() as i32);
                    (v,v,v)
                }));
            let mut image = Image::from_layer(layer);
            image.attributes.chromaticities = Some(chromaticities);
            image.write().to_file(&path).unwrap();
            let native = read_source(&path);
            let bytes = std::fs::read(&path).unwrap();
            let _ = std::fs::remove_file(path);
            let native = native.unwrap();
            assert!(matches!(native, HdrSource::LinearExr(_, gamut, 80.) if gamut == expected));
            assert_eq!(native.linear_nits(3,0,1.).map(|nits|f16_bits(nits / 80.)), [0x4800,0x4800,0x4800]); // 8 * scRGB white
            let mapped = tone_map_exr_sdr(&bytes).unwrap();
            let reds: Vec<_> = mapped.pixels().map(|p| {
                let [r,g,b,a] = p.0;
                assert_eq!([r,r,255],[g,b,a]);
                r
            }).collect();
            assert!(reds.windows(2).all(|p| p[0] < p[1]) && reds[3] < 255, "{reds:?}");
        }
        let red = exr_linear_709([1.,0.,0.], ExrGamut::AcesCg);
        assert!(red[0] > 1.69 && red[1] < -0.12 && red[2] < -0.02);
    }
}
