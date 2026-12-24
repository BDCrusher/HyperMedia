//! Full-precision HDR still export (never sourced from the SDR preview).
use super::{ExrGamut, HdrSource, MAX_INPUT, Path, Read, exr_transform_709, read_exr_source, read_source, straighten_exr_alpha};
use anyhow::{Context, Result, bail, ensure};
use std::io::Write;

pub(super) fn save(source: &Path, target: &Path) -> Result<()> {
    if target.symlink_metadata().is_ok() {
        bail!("Output already exists; choose a new file name");
    }
    let extension = source.extension().and_then(|ext| ext.to_str()).unwrap_or_default();
    if ["jpg", "jpeg", "jpe"].iter().any(|&ext| extension.eq_ignore_ascii_case(ext)) {
        return super::save_gain_map_png(source, target);
    }
    let is_exr = extension.eq_ignore_ascii_case("exr");
    let bytes = if is_exr {
        let mut bytes = Vec::new();
        std::fs::File::open(source)?.take(MAX_INPUT + 1).read_to_end(&mut bytes)?;
        let (mut image, gamut, white, alpha) = read_exr_source(&bytes, true)
            .context("HDR PNG export requires a supported linear OpenEXR image part")?;
        let has_transparency = match &alpha {
            Some(alpha) => straighten_exr_alpha(&mut image, alpha)?,
            None => false,
        };
        ensure!(image.as_raw().iter().any(|v| v.is_finite() && *v > 80. / white),
            "OpenEXR has no samples above the 80-nit reference white");
        encode(image.width(), image.height(), has_transparency, 9, 16, |x, y| {
            let mut pixel = exr_pixel(image.get_pixel(x,y).0, gamut, white);
            if let Some(alpha) = &alpha {
                pixel[3] = (alpha.get_pixel(x,y).0[0] * 65535.).round() as u16;
            }
            pixel
        })?
    } else {
        match read_source(source)? {
            HdrSource::TaggedRgb(image, p, t) => {
                encode(image.width(), image.height(), true, p, t, |x, y| image.get_pixel(x,y).0)?
            }
            HdrSource::JxlGainMap(image) => {
                let (w,h) = image.dimensions();
                encode(w,h,true,9,16,|x,y| nits_to_pq2020(image.straight_nits(x,y,1.)))?
            }
            HdrSource::TaggedJxl(image) => {
                let (w,h) = image.size;
                encode(w,h,true,9,16,|x,y| nits_to_pq2020(image.straight_nits(x,y)))?
            }
            _ => bail!("Use a supported still image with explicit HDR color metadata"),
        }
    };
    std::fs::OpenOptions::new().write(true).create_new(true).open(target)?.write_all(&bytes)?;
    Ok(())
}

fn nits_to_pq2020(([r,g,b],alpha):([f32;3],f32)) -> [u16;4] {
    let [r,g,b]=[
        0.6274039*r + 0.3292830*g + 0.0433131*b,
        0.0690973*r + 0.9195404*g + 0.0113623*b,
        0.0163914*r + 0.0880133*g + 0.8955953*b,
    ].map(pq16);
    [r,g,b,(alpha*65535.).round() as u16]
}

fn encode(w: u32, h: u32, rgba: bool, primaries: u8, transfer: u8, pixel: impl Fn(u32,u32) -> [u16;4]) -> Result<Vec<u8>> {
    ensure!(matches!(primaries, 1 | 9 | 12) && matches!(transfer, 16 | 18),
        "Unsupported HDR PNG color signaling");
    let mut output = Vec::new();
    let mut enc = png::Encoder::new(&mut output, w, h);
    enc.set_color(if rgba { png::ColorType::Rgba } else { png::ColorType::Rgb });
    enc.set_depth(png::BitDepth::Sixteen);
    enc.set_compression(png::Compression::Fast);
    let mut writer = enc.write_header()?;
    // Identity matrix and full-range RGB, not source YCbCr sample coding.
    writer.write_chunk(png::chunk::ChunkType(*b"cICP"), &[primaries, transfer, 0, 1])?;
    {
        let mut stream = writer.stream_writer_with_size(32 * 1024)?;
        let pixel_size = if rgba { 8 } else { 6 };
        let mut row = vec![0; w as usize * pixel_size];
        for y in 0..h {
            for (x, dest) in row.chunks_exact_mut(pixel_size).enumerate() {
                for (sample, out) in pixel(x as u32,y).into_iter().zip(dest.chunks_exact_mut(2)) {
                    out.copy_from_slice(&sample.to_be_bytes());
                }
            }
            stream.write_all(&row)?;
        }
        stream.finish()?;
    }
    writer.finish()?;
    Ok(output)
}

fn exr_pixel(rgb: [f32;3], gamut: ExrGamut, white: f32) -> [u16;4] {
    let sane = rgb.map(|v| if v.is_finite() {v.clamp(-1.0e30, 1.0e30)} else {0.});
    let rgb2020 = if gamut == ExrGamut::Rec2020 {
        sane
    } else {
        let [r,g,b] = exr_transform_709(sane, gamut);
        [
            0.6274039*r + 0.3292830*g + 0.0433131*b,
            0.0690973*r + 0.9195404*g + 0.0113623*b,
            0.0163914*r + 0.0880133*g + 0.8955953*b,
        ]
    };
    let [r,g,b] = rgb2020.map(|v| pq16(v*white));
    [r,g,b,u16::MAX]
}

fn pq16(nits: f32) -> u16 {
    let p = (nits.clamp(0.,10_000.)/10_000.).powf(2610./16384.);
    ((((3424./4096.+2413./128.*p)/(1.+2392./128.*p)).powf(2523./32.))*65535.).round() as u16
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, Rgb32FImage};

    #[test]
    fn hdr_png_retains_color_tags_and_all_rgba16_codes() {
        let expected = [60001,60002,60003,47777];
        for (p,t) in [(1,16),(9,18),(12,16)] {
            let bytes = encode(2,1,true,p,t,|x,_| if x == 0 { expected } else { [0,1,2,3] }).unwrap();
            assert_eq!(super::super::png_cicp(&bytes), Some((p,t)));
            let decoded = image::load_from_memory(&bytes).unwrap().into_rgba16();
            assert_eq!(decoded.get_pixel(0,0).0,expected);
            assert_eq!(decoded.get_pixel(1,0).0,[0,1,2,3]);
        }
        assert!(encode(1,1,true,9,13,|_,_| expected).is_err());
    }

    #[test]
    fn exr_clips_only_after_converting_to_target_gamut() {
        let pixel = exr_pixel([250.,0.,0.], ExrGamut::Rec709, 80.);
        assert_eq!(pixel[0],u16::MAX); // 20,000 nits * .6274 > 10,000
        assert_eq!(pixel[1],pq16(20_000.*0.0690973));
        assert_eq!(pixel[2],pq16(20_000.*0.0163914));
    }

    #[test]
    fn exr_export_preserves_highlight_energy_and_original() {
        let dir = std::env::temp_dir();
        let file = dir.join(format!("directlook-exr-hdrcopy-{}.exr",std::process::id()));
        let dest = file.with_extension("png");
        let sdr = dir.join(format!("directlook-sdr-exr-hdrcopy-{}.exr",std::process::id()));
        let rejected = sdr.with_extension("png");
        let rgb = Rgb32FImage::from_raw(3,1,vec![1.,1.,1.,4.,4.,4.,8.,8.,8.]).unwrap();
        DynamicImage::ImageRgb32F(rgb).save(&file).unwrap();
        DynamicImage::ImageRgb32F(Rgb32FImage::new(2,1)).save(&sdr).unwrap();
        let original = std::fs::read(&file).unwrap();
        save(&file,&dest).unwrap();
        assert!(save(&file,&dest).is_err());
        assert!(save(&sdr,&rejected).is_err());
        assert!(!rejected.exists());
        assert_eq!(std::fs::read(&file).unwrap(), original);
        let bytes = std::fs::read(&dest).unwrap();
        for path in [&file,&dest,&sdr] { let _ = std::fs::remove_file(path); }
        assert_eq!(super::super::png_cicp(&bytes), Some((9,16)));
        let exported = image::load_from_memory(&bytes).unwrap().into_rgb16();
        let observed = exported.enumerate_pixels().map(|(_,_,p)| p.0[0]).collect::<Vec<_>>();
        let expected = [80.,320.,640.].map(pq16);
        assert_eq!(observed, expected);
    }
}
