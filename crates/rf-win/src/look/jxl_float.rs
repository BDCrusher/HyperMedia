//! Scene-linear floating-point JPEG XL; never uses an integer preview.
use anyhow::{Context, Result, bail, ensure};
use exr::{math::Vec2, meta::attribute::Chromaticities};
use image::{Rgba, Rgba32FImage, RgbaImage};
use jxl::api::*;
use std::{io::Read, path::Path};

pub(super) const REFERENCE_WHITE: f32 = 80.;
const MAX_PIXELS: usize = 32_000_000;
const MAX_AXIS: usize = 12_288;
const MAX_ANIMATION_FRAMES: usize = 16_384;
pub(super) struct FloatJxl {
    pub(super) rgba: Rgba32FImage,
    pub(super) chromaticities: [f32; 8],
    to_rec709: [[f32; 3]; 3],
    grayscale: bool,
    pub(super) has_alpha: bool,
    pub(super) orientation: u8,
}

fn options() -> JxlDecoderOptions {
    let mut options = JxlDecoderOptions::default();
    // The decoder treats its limit as exclusive.
    options.sample_limit = Some(4 * MAX_PIXELS + 1);
    options.alpha_mode = AlphaMode::Premultiplied;
    options.high_precision = true;
    options.max_profile_level = ProfileLevel::Main10;
    options
}

fn chromaticities(profile: Option<&JxlColorProfile>) -> Option<Chromaticities> {
    let (white_point, primaries) = match profile {
        Some(JxlColorProfile::Simple(JxlColorEncoding::RgbColorSpace {
            white_point,
            primaries,
            transfer_function: JxlTransferFunction::Linear,
            ..
        })) => (white_point, primaries),
        // Gray has a defined white point, but no RGB primaries. Expand Y to
        // equal RGB samples in a Rec.709-primary basis with that source white.
        // The existing white adaptation then maps source-neutral to D65-neutral.
        Some(JxlColorProfile::Simple(JxlColorEncoding::GrayscaleColorSpace {
            white_point,
            transfer_function: JxlTransferFunction::Linear,
            ..
        })) => (white_point, &JxlPrimaries::SRGB),
        _ => return None,
    };
    let [(rx, ry), (gx, gy), (bx, by)] = match primaries {
        JxlPrimaries::SRGB => [(0.640, 0.330), (0.300, 0.600), (0.150, 0.060)],
        _ => primaries.to_xy_coords(),
    };
    let (wx, wy) = white_point.to_xy_coords();
    Some(Chromaticities {
        red: Vec2(rx, ry),
        green: Vec2(gx, gy),
        blue: Vec2(bx, by),
        white: Vec2(wx, wy),
    })
}

fn matrix(c: Chromaticities) -> Result<[[f32; 3]; 3]> {
    super::hdr_viewer::chromaticities_to_rec709(c, c.white)
        .context("Unsupported JPEG XL source chromaticities")
}

fn pixel_count((w, h): (usize, usize)) -> Option<usize> {
    if w == 0 || h == 0 || w > MAX_AXIS || h > MAX_AXIS {
        return None;
    }
    w.checked_mul(h).filter(|n| *n <= MAX_PIXELS)
}

fn layout(info: &JxlBasicInfo, animated: bool) -> bool {
    pixel_count(info.size).is_some()
        && info.animation.is_some() == animated
        && info.uses_original_profile
        && matches!(
            info.bit_depth,
            JxlBitDepth::Float {
                bits_per_sample: 2..=32,
                exponent_bits_per_sample: 1..=8
            }
        )
        && if animated {
            // OpenEXR export is explicitly flattened RGB(A). The decoder
            // supplies the primary alpha; other supported planes stay in JXL.
            info.extra_channels.len() <= 8
        } else {
            info.extra_channels.len() <= 1
                && info.extra_channels.iter().all(|x| x.ec_type == ExtraChannel::Alpha)
        }
}

pub(super) fn hint(path: &Path) -> bool {
    profile_hint(path, false)
}

pub(super) fn animated_hint(path: &Path) -> bool {
    profile_hint(path, true)
}

fn profile_hint(path: &Path, animated: bool) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut bytes = Vec::new();
    if file.take(256 << 10).read_to_end(&mut bytes).is_err() {
        return false;
    }
    let mut input = bytes.as_slice();
    let mut decoder = JxlDecoder::new(options());
    matches!(
        decoder.process(&mut input, None, None),
        Ok(Event::BasicInfo)
    ) && decoder
        .basic_info()
        .is_some_and(|info| layout(info, animated))
        && chromaticities(decoder.embedded_color_profile()).is_some_and(|c| matrix(c).is_ok())
}

pub(super) fn decode(bytes: &[u8]) -> Result<FloatJxl> {
    decode_impl(bytes, None)
}

/// Decode a visible animation frame in its original linear RGB or gray encoding.
pub(super) fn decode_animation_frame(bytes: &[u8], index: usize) -> Result<FloatJxl> {
    ensure!(
        index < MAX_ANIMATION_FRAMES,
        "JPEG XL frame index exceeds the export limit"
    );
    decode_impl(bytes, Some(index))
}

fn find_frame(bytes: &[u8], index: usize) -> Result<VisibleFrameSeekTarget> {
    let mut scan_options = options();
    scan_options.scan_frames_only = true;
    let mut scan = JxlDecoder::new(scan_options);
    let mut input = bytes;
    ensure!(
        scan.process(&mut input, None, None)? == Event::BasicInfo,
        "Missing animated JPEG XL profile"
    );
    // The decoder enumerates visible frames, skipping internal reference frames
    // and constructing seek dependencies. No float raster is allocated here.
    for _ in 0..=(index + 1) * 2 {
        match scan.process(&mut input, None, None)? {
            Event::FrameHeader => {}
            Event::FrameComplete { has_more_frames } => {
                if let Some(frame) = scan.scanned_frames().get(index) {
                    return Ok(frame.seek_target);
                }
                if !has_more_frames {
                    break;
                }
            }
            Event::Complete => break,
            _ => bail!("Incomplete animated JPEG XL timeline"),
        }
    }
    bail!("Selected JPEG XL animation frame does not exist")
}

struct Prepared {
    size:(usize,usize),
    chromaticities:[f32;8],
    to_rec709:[[f32;3];3],
    native_channels:usize,
    grayscale:bool,
    has_alpha:bool,
    orientation:u8,
    bit_depth:JxlBitDepth,
    animation:Option<JxlAnimation>,
}

fn prepare(bytes:&[u8],animated:bool)->Result<(JxlDecoder,&[u8],Prepared)> {
    ensure!(bytes.len()<=64*1024*1024,"Float JPEG XL exceeds the compressed input budget");
    let mut input=bytes;
    let mut decoder=JxlDecoder::new(options());
    ensure!(decoder.process(&mut input,None,None)?==Event::BasicInfo,"Missing JPEG XL profile");
    let info=decoder.basic_info().context("Missing JPEG XL dimensions")?.clone();
    ensure!(layout(&info,animated),
        "Float JPEG XL export requires supported scene-linear float RGB or grayscale");
    let c=chromaticities(decoder.embedded_color_profile())
        .context("Float JPEG XL requires explicitly scene-linear RGB or grayscale")?;
    let expected=decoder.embedded_color_profile().cloned();
    let grayscale=matches!(expected.as_ref(),Some(JxlColorProfile::Simple(
        JxlColorEncoding::GrayscaleColorSpace{..})));
    let mut pixel_format=JxlPixelFormat::rgba_f32(info.extra_channels.len());
    if grayscale {
        // Native linear Y, then expand to RGB without color arithmetic.
        pixel_format.color_type=JxlColorType::GrayscaleAlpha;
    }
    let native_channels=pixel_format.color_type.samples_per_pixel();
    decoder.set_pixel_format(pixel_format)?;
    ensure!(decoder.output_color_profile()==expected.as_ref(),"JPEG XL decoder changed the source color profile");
    Ok((decoder,input,Prepared{
        size:info.size,chromaticities:[c.red.0,c.red.1,c.green.0,c.green.1,c.blue.0,c.blue.1,c.white.0,c.white.1],
        to_rec709:matrix(c)?,native_channels,grayscale,
        has_alpha:info.extra_channels.iter().any(|ch|ch.ec_type==ExtraChannel::Alpha),
        orientation:info.orientation as u8,bit_depth:info.bit_depth,animation:info.animation,
    }))
}

impl Prepared {
    fn raster(&self)->Result<Vec<f32>> {
        let mut buffer=Vec::<f32>::new();
        let count=pixel_count(self.size).context("Float JPEG XL exceeds the pixel budget")?;
        buffer.try_reserve_exact(count*4).context("Could not allocate float JPEG XL raster")?;
        buffer.resize(count*4,0.);
        Ok(buffer)
    }

    fn next(&self,decoder:&mut JxlDecoder,input:&mut &[u8],mut samples:Vec<f32>)
        ->Result<(FloatJxl,Option<JxlFrameHeader>,bool)>{
        let (w,h)=self.size;
        let count=w*h;
        let stride=w*self.native_channels*4;
        // Every initialized bit pattern is valid storage for an f32. The
        // decoder borrows an aligned slice of that allocation temporarily.
        #[cfg(not(target_endian="little"))]
        compile_error!("float JPEG XL raster requires a little-endian target");
        let bytes=unsafe{std::slice::from_raw_parts_mut(samples.as_mut_ptr().cast::<u8>(),h*stride)};
        let mut header=None;
        let more=loop{
            let mut out=JxlOutputBuffer::new(bytes,h,stride);
            match decoder.process(input,Some(std::slice::from_mut(&mut out)),None)? {
                Event::FrameHeader=>{header=decoder.frame_header();}
                Event::FrameComplete{has_more_frames}=>break has_more_frames,
                _=>bail!("Incomplete or unsupported float JPEG XL"),
            }
        };
        if self.grayscale {
            for pixel in (0..count).rev() {
                let y=samples[2*pixel];
                let a=samples[2*pixel+1];
                samples[4*pixel..4*pixel+4].copy_from_slice(&[y,y,y,a]);
            }
        }
        let rgba=Rgba32FImage::from_raw(w as u32,h as u32,samples).context("Invalid float JPEG XL raster")?;
        ensure!(rgba.pixels().all(|p|p.0[..3].iter().all(|v|v.is_finite()) && (0. ..=1.).contains(&p.0[3])),
            "Float JPEG XL contains invalid RGB or alpha values");
        Ok((FloatJxl{
            rgba,chromaticities:self.chromaticities,to_rec709:self.to_rec709,grayscale:self.grayscale,
            has_alpha:self.has_alpha,orientation:self.orientation,
        },header,more))
    }
}

fn decode_impl(bytes: &[u8], index: Option<usize>) -> Result<FloatJxl> {
    let (mut decoder,mut input,layout)=prepare(bytes,index.is_some())?;
    if let Some(index)=index {
        let offset=usize::try_from(decoder.start_new_frame(find_frame(bytes,index)?)?)?;
        input=bytes.get(offset..).context("Selected JPEG XL frame offset is out of bounds")?;
    }
    let (frame,_,more)=layout.next(&mut decoder,&mut input,layout.raster()?)?;
    ensure!(index.is_some() || !more,"Unexpected frame in a still JPEG XL");
    Ok(frame)
}

pub(super) struct SequenceProfile {
    pub(super) timing:JxlAnimation,
    pub(super) bit_depth:u32,
    pub(super) exponent_bits:u32,
    pub(super) orientation:u8,
}

pub(super) struct SequenceFrame {
    pub(super) index:usize,
    pub(super) name:String,
    pub(super) ticks:u32,
}

/// Decode sequentially once and reuse the same Float32 raster for each visible frame.
/// EXR is flattened RGBA: auxiliary JXL channels are not pulled from the decoder.
pub(super) fn visit_sequence(bytes:&[u8],mut write:impl FnMut(SequenceFrame,&FloatJxl)->Result<()>)
    ->Result<SequenceProfile>{
    let (mut decoder,mut input,layout)=prepare(bytes,true)?;
    let timing=layout.animation.clone().context("Missing JPEG XL animation timing")?;
    let JxlBitDepth::Float{bits_per_sample, exponent_bits_per_sample}=layout.bit_depth else{
        bail!("This is not a floating-point JPEG XL");
    };
    let count=pixel_count(layout.size).context("Invalid Float JPEG XL canvas")?;
    const LIMIT:usize=134_217_728; // aggregate decoded pixels: at most 2 GiB of RGBA32F before EXR compression.
    const FRAMES:usize=2048;
    ensure!(count<=8_388_608,"EXR sequence export exceeds the per-frame pixel budget");
    let mut samples=layout.raster()?;
    for index in 0..FRAMES {
        ensure!(count.checked_mul(index+1).is_some_and(|n|n<=LIMIT),"EXR sequence exceeds the cumulative pixel budget");
        let (frame,header,more)=layout.next(&mut decoder,&mut input,samples)?;
        let header=header.context("Missing visible JPEG XL animation frame header")?;
        let ms=header.duration.context("Missing JPEG XL animation frame duration")?;
        // The API yields milliseconds. Every integer tick count up to u32::MAX
        // can be recovered by rounding its original rational timebase.
        let ticks=ms*f64::from(timing.tps_numerator)/(1000.*f64::from(timing.tps_denominator));
        let rounded=ticks.round();
        ensure!(rounded.is_finite() && (0. ..=f64::from(u32::MAX)).contains(&rounded) && (ticks-rounded).abs()<0.001,
            "Invalid JPEG XL frame timing");
        write(SequenceFrame{index,name:header.name,ticks:rounded as u32},&frame)?;
        if !more {
            ensure!(index>0,"JPEG XL contains fewer than two displayed frames");
            return Ok(SequenceProfile{timing,bit_depth:bits_per_sample as u32,exponent_bits:exponent_bits_per_sample as u32,orientation:layout.orientation});
        }
        samples=frame.rgba.into_raw();
    }
    bail!("EXR sequence exceeds the frame-count limit")
}

impl FloatJxl {
    pub(super) fn linear_nits(&self, rgba: [f32; 4]) -> [f32; 3] {
        let [r, g, b, _] = rgba.map(|v| v.clamp(-1.0e30, 1.0e30));
        if self.grayscale {
            // A neutral Y remains exactly neutral, avoiding RGB-matrix rounding.
            return [r * REFERENCE_WHITE; 3];
        }
        self.to_rec709
            .map(|row| (row[0] * r + row[1] * g + row[2] * b) * REFERENCE_WHITE)
    }
}

pub(super) fn tone_map(img: &FloatJxl) -> RgbaImage {
    RgbaImage::from_fn(img.rgba.width(), img.rgba.height(), |x, y| {
        let [r, g, b, a] = img.rgba.get_pixel(x, y).0;
        let rgb = if a > 0. {
            [r / a, g / a, b / a, a]
        } else {
            [0.; 4]
        };
        let [r, g, b] = super::decode::color::tone_map_nits(img.linear_nits(rgb));
        Rgba([r, g, b, (a * 255.).round() as u8])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_to_camera_size_budget_but_not_unbounded() {
        assert_eq!(pixel_count((6000, 4000)), Some(24_000_000));
        assert_eq!(pixel_count((8000, 4000)), Some(32_000_000));
        assert_eq!(pixel_count((8001, 4000)), None);
        assert_eq!(pixel_count((MAX_AXIS + 1, 1)), None);
        assert_eq!(pixel_count((0, 4000)), None);
    }

    #[test]
    fn scene_linear_gray_retains_its_white_without_inventing_chroma() {
        let profile = JxlColorProfile::Simple(JxlColorEncoding::GrayscaleColorSpace {
            white_point: JxlWhitePoint::Chromaticity {
                wx: 0.3457,
                wy: 0.3585,
            },
            transfer_function: JxlTransferFunction::Linear,
            rendering_intent: RenderingIntent::Relative,
        });
        let c = chromaticities(Some(&profile)).unwrap();
        assert_eq!(c.white, Vec2(0.3457, 0.3585));
        let img = FloatJxl {
            rgba: Rgba32FImage::new(1, 1),
            chromaticities: [
                c.red.0, c.red.1, c.green.0, c.green.1, c.blue.0, c.blue.1, c.white.0, c.white.1,
            ],
            to_rec709: matrix(c).unwrap(),
            grayscale: true,
            has_alpha: false,
            orientation: 1,
        };
        assert_eq!(img.linear_nits([-0.125; 4]), [-10.; 3]);
        assert_eq!(img.linear_nits([8.; 4]), [640.; 3]);
    }

    #[test]
    fn custom_gamut_adapts_white_and_rejects_singular_primaries() {
        let c = Chromaticities {
            red: Vec2(0.68, 0.32),
            green: Vec2(0.30, 0.65),
            blue: Vec2(0.15, 0.06),
            white: Vec2(0.3457, 0.3585),
        };
        let m = matrix(c).unwrap();
        for sum in m.map(|row| row.iter().sum::<f32>()) {
            assert!((sum - 1.).abs() < 1e-6);
        }
        assert!(m[0][0] > 1.1);
        assert!(matrix(Chromaticities { green: c.red, ..c }).is_err());
    }
}
