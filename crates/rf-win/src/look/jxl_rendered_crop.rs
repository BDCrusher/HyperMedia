//! Pixel-removing rendered crops for coding structures the native-layer crop
//! cannot preserve. Re-encode the visible frames and rendered planes as Float32.
use super::{canvas, crop_region, publish, temporary};
use crate::look::{jxl_animation_export::JxlAnimationTransform, jxl_wide_writer as writer};
use anyhow::{Context, Result, ensure};
use jxl_bitstream::{Bitstream, U};
use jxl_image::{BitDepth, ExtraChannelType};
use jxl_oxide::color::{ColourEncoding, ColourSpace, RenderingIntent};
use jxl_oxide_common::Bundle;
use std::{
    path::{Path, PathBuf},
};

const FLOAT32: BitDepth = BitDepth::FloatSample {
    bits_per_sample: 32,
    exp_bits: 8,
};

pub fn save(
    source: &Path,
    target: &Path,
    selection: [f32; 4],
    edits: JxlAnimationTransform,
) -> Result<usize> {
    save_with_reference(source, target, selection, edits, || {
        anyhow::bail!("This JPEG XL crop requires the bundled color decoder")
    })
}

pub fn save_with_reference(
    source: &Path,
    target: &Path,
    selection: [f32; 4],
    edits: JxlAnimationTransform,
    prepare_reference_bin: impl FnOnce() -> Result<PathBuf>,
) -> Result<usize> {
    ensure!(
        target
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("jxl"))
            && target.symlink_metadata().is_err(),
        "Choose a new JPEG XL destination"
    );
    let data = canvas::codestream(source)?;
    let header = canvas::Header::parse(&data)?;
    let m = &header.image.metadata;
    let gray = match m.colour_encoding.colour_space() {
        ColourSpace::Rgb => false,
        ColourSpace::Grey => true,
        _ => anyhow::bail!("Rendered JPEG XL crop needs RGB or grayscale"),
    };
    let color = preserved_color(&data, &header.image)?;
    let safe_depth = |depth| match depth {
        BitDepth::IntegerSample { bits_per_sample } => (1..=24).contains(&bits_per_sample),
        BitDepth::FloatSample {
            bits_per_sample,
            exp_bits,
        } => exp_bits <= 8 && bits_per_sample <= exp_bits + 24,
    };
    ensure!(
        safe_depth(m.bit_depth)
            && m.ec_info.len() <= 8
            && m.ec_info.iter().all(|ec| safe_depth(ec.bit_depth)
                && !matches!(
                    ec.ty,
                    ExtraChannelType::NonOptional
                        | ExtraChannelType::Black
                        | ExtraChannelType::Cfa { .. }
                )),
        "Rendered crop cannot faithfully represent one of the JPEG XL sample types; try exact or viewport crop."
    );
    let extras = m
        .ec_info
        .iter()
        .cloned()
        .map(|mut ec| {
            ec.dim_shift = 0; // decoded full-resolution signal, not the original subsampling grid
            ec.bit_depth = FLOAT32;
            ec
        })
        .collect::<Vec<_>>();
    let plane_count = if gray { 1 } else { 3 } + extras.len();
    let plan = crop_region::Plan::new(
        selection,
        edits,
        m.orientation,
        header.image.size.width as usize,
        header.image.size.height as usize,
        plane_count,
    )?;
    let (ow, oh) = plan.size();
    let roi = plan.region();
    let out = writer::Canvas {
        w: ow,
        h: oh,
        depth: FLOAT32,
        gray,
        orientation: 1,
        profile: Some(
            writer::colour(&ColourEncoding::default()).context("Default JPEG XL color missing")?,
        ),
        extras: &extras,
        animation: m.animation.as_ref(),
    };
    let mut bytes = writer::header_with_color(&out, &m.tone_mapping, color)?;
    use jxl_oxide::color::{Primaries, TransferFunction, WhitePoint};
    let native_color = m.xyb_encoded
        && !matches!(&m.colour_encoding, ColourEncoding::Enum(profile)
        if profile.colour_space == ColourSpace::Rgb
            && profile.white_point == WhitePoint::D65
            && profile.primaries == Primaries::Srgb
            && matches!(profile.tf, TransferFunction::Srgb | TransferFunction::Linear));
    let (count, image_icc) =
        if native_color {
            let bin = prepare_reference_bin()?;
            let source = [
                header.image.width_with_orientation() as usize,
                header.image.height_with_orientation() as usize,
            ];
            let [x0, y0, rw, rh] = [roi.left, roi.top, roi.width, roi.height].map(|n| n as usize);
            let channels = if gray { 1 } else { 3 };
            let mut frames = 0;
            crate::look::jxl_animation_export::render_reference(
                &data,
                &bin,
                source,
                [x0, y0, rw, rh],
                channels,
                extras.len(),
                m.colour_encoding.want_icc(),
                |f| {
                    frames += 1;
                    plan.check_sequence(frames)?;
                    ensure!(
                        m.animation.is_some() || frames == 1,
                        "Unexpected JPEG XL animation"
                    );
                    ensure!(
                        f.extras.iter().all(|p| (y0..y0 + rh)
                            .all(|y| p[y * source[0] + x0..y * source[0] + x0 + rw]
                                .iter()
                                .all(|s| s.is_finite()))),
                        "Non-finite JPEG XL extra-plane samples cannot be exported"
                    );
                    writer::append_frame(
                        &mut bytes,
                        &out,
                        writer::Frame {
                            duration: f.duration,
                            timecode: f.timecode,
                            name: f.name,
                            last: f.last,
                            ..Default::default()
                        },
                        |c, x, y| {
                            let i = plan.source_index(x, y);
                            let sample = if c < channels {
                                f.colors[i * channels + c]
                            } else {
                                f.extras[c - channels][(y0 + i / rw) * source[0] + x0 + i % rw]
                            };
                            sample.to_bits() as i32
                        },
                    )
                },
            )?
        } else {
            let mut image = canvas::decode_with_buffer_width(&data, false)?;
            let reset_between = crop_region::can_reset_between_frames(&image)?;
            image.set_image_region(roi);
            image.set_render_spot_color(false);
            match &m.colour_encoding {
                ColourEncoding::Enum(profile) => {
                    // Ordinary in-gamut structured color is covered by the Rust decoder.
                    image.request_color_encoding(profile.clone());
                }
                ColourEncoding::IccProfile(_) => {
                    let icc = image
                        .original_icc()
                        .context("Missing original JPEG XL ICC profile")?
                        .to_vec();
                    // Original-space ICC does not require XYB color conversion.
                    image.set_cms(RenderCms);
                    image.request_icc(&icc).map_err(anyhow::Error::from_boxed)?;
                }
            }
            let count = image.num_loaded_keyframes();
            ensure!(
                count > 0 && (m.animation.is_some() || count == 1),
                "No complete display frames in JPEG XL"
            );
            plan.check_sequence(count)?;
            for i in 0..count {
                if reset_between && i != 0 {
                    image.set_image_region(roi); // evict independent full-frame backing buffers
                }
                let frame = image
                    .frame_header(i)
                    .context("Missing JPEG XL display frame")?;
                let rendered = image
                    .render_frame_cropped(i)
                    .map_err(anyhow::Error::from_boxed)?;
                let planar = rendered.image_planar();
                ensure!(
                    planar.len() == plane_count
                        && planar.iter().all(|p| (p.width(), p.height())
                            == (roi.width as usize, roi.height as usize)),
                    "Unexpected JPEG XL rendered plane dimensions"
                );
                ensure!(
                    planar
                        .iter()
                        .flat_map(|p| p.buf())
                        .all(|sample| sample.is_finite()),
                    "Non-finite JPEG XL samples cannot be exported"
                );
                writer::append_frame(
                    &mut bytes,
                    &out,
                    writer::Frame {
                        duration: frame.duration,
                        timecode: frame.timecode,
                        name: &frame.name,
                        last: i + 1 == count,
                        ..Default::default()
                    },
                    |c, x, y| planar[c].buf()[plan.source_index(x, y)].to_bits() as i32,
                )?;
            }
            (count, image.original_icc().map(<[u8]>::to_vec))
        };
    let check = canvas::decode(&bytes)?;
    ensure!(
        (check.width() as usize, check.height() as usize) == (out.w, out.h)
            && check.num_loaded_frames() == count
            && check.num_loaded_keyframes() == count
            && check.original_icc() == image_icc.as_deref(),
        "Rendered JPEG XL output did not validate"
    );
    let (temp, mut file) = temporary(target)?;
    crate::look::jxl_edited_metadata::rewrite(source, std::io::Cursor::new(&bytes), &mut file)?;
    file.sync_all()?;
    drop(file);
    publish(&temp.0, target)?;
    Ok(count)
}

fn preserved_color<'a>(
    data: &'a [u8],
    image: &jxl_oxide::ImageHeader,
) -> Result<Option<writer::PreservedColor<'a>>> {
    use jxl_image::{AnimationHeader, ExtraChannelInfo, PreviewHeader, SizeHeader};
    let mut bits = Bitstream::new(data);
    bits.skip_bits(16)?;
    SizeHeader::parse(&mut bits, ())?;
    if bits.read_bool()? {
        return Ok(None); // compact metadata form uses the default color bundle
    }
    if bits.read_bool()? {
        bits.skip_bits(3)?;
        if bits.read_bool()? {
            SizeHeader::parse(&mut bits, ())?;
        }
        if bits.read_bool()? {
            PreviewHeader::parse(&mut bits, ())?;
        }
        if bits.read_bool()? {
            AnimationHeader::parse(&mut bits, ())?;
        }
    }
    BitDepth::parse(&mut bits, ())?;
    bits.read_bool()?;
    let num_extra = bits.read_u32(0, 1, 2 + U(4), 1 + U(12))? as usize;
    ensure!(
        num_extra == image.metadata.ec_info.len(),
        "JPEG XL extra channel count changed"
    );
    for _ in 0..num_extra {
        ExtraChannelInfo::parse(&mut bits, ())?;
    }
    bits.read_bool()?; // XYB flag is not part of the output color bundle.
    let bundle_start = bits.num_read_bits();
    let prof = ColourEncoding::parse(&mut bits, ())?;
    let bundle_end = bits.num_read_bits();
    let icc = if prof.want_icc() {
        let mut bits = Bitstream::new(data);
        jxl_oxide::ImageHeader::parse(&mut bits, ())?;
        let start = bits.num_read_bits();
        // Header::parse already bounded the compressed and decoded profile sizes.
        jxl_color::icc::read_icc(&mut bits)?;
        start..bits.num_read_bits()
    } else {
        0..0
    };
    Ok(Some(writer::PreservedColor {
        encoded: data,
        bundle: bundle_start..bundle_end,
        icc,
    }))
}

type CmsError = Box<dyn std::error::Error + Send + Sync + 'static>;

struct RenderCms;
impl jxl_oxide::ColorManagementSystem for RenderCms {
    fn prepare_transform(
        &self,
        from: &[u8],
        to: &[u8],
        intent: RenderingIntent,
    ) -> std::result::Result<Box<dyn jxl_oxide::PreparedTransform>, CmsError> {
        use moxcms::{ColorProfile, DataColorSpace, Layout, TransformOptions};
        let from = ColorProfile::new_from_slice(from)?;
        let to = ColorProfile::new_from_slice(to)?;
        fn layout(color: DataColorSpace) -> std::result::Result<(Layout, usize), CmsError> {
            match color {
                DataColorSpace::Rgb => Ok((Layout::Rgb, 3)),
                DataColorSpace::Gray => Ok((Layout::Gray, 1)),
                _ => Err("Rendered JPEG XL ICC crop only supports RGB/gray transforms".into()),
            }
        }
        let (src, input_channels) = layout(from.color_space)?;
        let (dst, output_channels) = layout(to.color_space)?;
        let opts = TransformOptions {
            rendering_intent: moxcms::RenderingIntent::try_from(intent as u32)?,
            prefer_fixed_point: false,
            allow_use_cicp_transfer: false,
            ..Default::default()
        };
        let inner = from.create_transform_f32(src, &to, dst, opts)?;
        Ok(Box::new(PreparedRenderCms {
            inner,
            input_channels,
            output_channels,
        }))
    }
}

struct PreparedRenderCms {
    inner: std::sync::Arc<moxcms::TransformF32Executor>,
    input_channels: usize,
    output_channels: usize,
}

impl jxl_oxide::PreparedTransform for PreparedRenderCms {
    fn num_input_channels(&self) -> usize {
        self.input_channels
    }
    fn num_output_channels(&self) -> usize {
        self.output_channels
    }
    fn transform(&self, planes: &mut [&mut [f32]]) -> std::result::Result<(), CmsError> {
        const CHUNK: usize = 512;
        let n = planes
            .first()
            .ok_or("Missing JPEG XL ICC input planes")?
            .len();
        if planes.len() < self.input_channels.max(self.output_channels)
            || !planes.iter().all(|plane| plane.len() == n)
        {
            return Err("Unexpected JPEG XL ICC input size".into());
        }
        let mut input = [0.0; CHUNK * 3];
        let mut output = [0.0; CHUNK * 3];
        for start in (0..n).step_by(CHUNK) {
            let count = (n - start).min(CHUNK);
            for i in 0..count {
                for c in 0..self.input_channels {
                    input[i * self.input_channels + c] = planes[c][start + i];
                }
            }
            self.inner.transform(
                &input[..count * self.input_channels],
                &mut output[..count * self.output_channels],
            )?;
            for i in 0..count {
                for c in 0..self.output_channels {
                    planes[c][start + i] = output[i * self.output_channels + c];
                }
            }
        }
        Ok(())
    }
}
