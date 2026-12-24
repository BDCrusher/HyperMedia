//! Decode only the authored preview frame, never the image's main canvas.
use super::*;

const PREVIEW_READY: i32 = 0x200;
const NEED_PREVIEW: i32 = 3;

struct Preview {
    width: u32,
    height: u32,
    colors: u32,
    alpha: bool,
    kind: i32,
    associated: bool,
    icc: Vec<u8>,
    cicp: Option<[u8; 4]>,
    bytes: Vec<u8>,
}

fn read_preview(source: &Path, pinned_bin: &Path, float: bool) -> Result<Preview> {
    let mut input = Vec::new();
    File::open(source)?.take(8 << 20).read_to_end(&mut input)?;
    let lib = Api::open(pinned_bin)?;
    let d = DecodeApi::get(&lib)?;
    let size: unsafe extern "C" fn(Ptr, *const PixelFormat, *mut usize) -> i32 =
        unsafe { mem::transmute(lib.symbol(b"JxlDecoderPreviewOutBufferSize\0")?) };
    let set: unsafe extern "C" fn(Ptr, *const PixelFormat, Ptr, usize) -> i32 =
        unsafe { mem::transmute(lib.symbol(b"JxlDecoderSetPreviewOutBuffer\0")?) };
    let mut format = PixelFormat {
        channels: 0,
        kind: 2,
        endian: 1,
        align: 0,
    };
    let decoder = Decoder::with_events(&d, &input, BASIC | COLOR | PREVIEW_READY)?;
    let mut preview = Preview {
        width: 0,
        height: 0,
        colors: 0,
        alpha: false,
        kind: 2,
        associated: false,
        icc: Vec::new(),
        cicp: None,
        bytes: Vec::new(),
    };
    for _ in 0..8 {
        match unsafe { (d.process)(decoder.raw) } {
            BASIC => {
                let b = decoder.get(d.basic, "Read JPEG XL preview dimensions")?;
                let [w, h] = b.preview_size;
                ensure!(
                    b.preview != 0 && w != 0 && h != 0,
                    "No embedded JPEG XL preview"
                );
                ensure!(
                    w <= 2048
                        && h <= 2048
                        && (w as u64 * h as u64) <= 2_097_152
                        && matches!(b.colors, 1 | 3)
                        && b.extras <= u32::from(b.alpha_bits != 0),
                    "Embedded preview geometry or channel layout is unsupported"
                );
                ensure!(
                    float || b.exp == 0 && b.alpha_exp == 0 && b.bits.max(b.alpha_bits) <= 16,
                    "Use Float TIFF for this embedded preview; PNG would reduce its precision"
                );
                // Float32 for the extended path, big endian for PNG integer samples,
                // little endian for the TIFF writer below.
                format.kind = if float {
                    0
                } else if b.bits.max(b.alpha_bits) <= 8 {
                    2
                } else {
                    3
                };
                format.endian = if float { 1 } else { 2 };
                format.channels = b.colors + u32::from(b.alpha_bits != 0);
                preview.width = w;
                preview.height = h;
                preview.colors = b.colors;
                preview.kind = format.kind;
                preview.alpha = b.alpha_bits != 0;
                preview.associated = b.alpha_associated != 0;
                ensure!(
                    float || !preview.associated,
                    "Use Float TIFF for an associated-alpha preview"
                );
            }
            COLOR => {
                let mut raw = mem::MaybeUninit::<Color>::zeroed();
                if unsafe { (d.profile)(decoder.raw, 1, raw.as_mut_ptr()) } == 0 {
                    let c = unsafe { raw.assume_init() };
                    if c.white == 1
                        && c.space == 0
                        && matches!(c.primaries, 1 | 9 | 11)
                        && matches!(c.transfer, 1 | 8 | 13 | 16 | 18)
                    {
                        preview.cicp = Some([
                            if c.primaries == 11 {
                                12
                            } else {
                                c.primaries as u8
                            },
                            c.transfer as u8,
                            0,
                            1,
                        ]);
                    }
                }
                let mut n = 0;
                ok(
                    unsafe { (d.icc_size)(decoder.raw, 1, &mut n) },
                    "Read embedded preview output ICC size",
                )?;
                ensure!(
                    (128..=4 << 20).contains(&n),
                    "Unsupported embedded preview output profile size"
                );
                preview.icc.resize(n, 0);
                ok(
                    unsafe { (d.icc)(decoder.raw, 1, preview.icc.as_mut_ptr(), n) },
                    "Read embedded preview output ICC",
                )?;
                let profile_model = if preview.colors == 1 {
                    b"GRAY"
                } else {
                    b"RGB "
                };
                ensure!(
                    preview.icc.get(16..20) == Some(profile_model)
                        && preview.icc.get(36..40) == Some(b"acsp"),
                    "Embedded preview ICC does not match its decoded samples"
                );
            }
            NEED_PREVIEW => {
                ensure!(
                    preview.width > 0 && !preview.icc.is_empty(),
                    "Missing embedded preview metadata"
                );
                let mut n = 0;
                ok(
                    unsafe { size(decoder.raw, &format, &mut n) },
                    "Size JPEG XL preview buffer",
                )?;
                let stride = format.channels as usize * bytes_per_sample(format.kind);
                ensure!(
                    n == preview.width as usize * preview.height as usize * stride,
                    "Unexpected JPEG XL preview geometry"
                );
                preview.bytes.resize(n, 0);
                ok(
                    unsafe { set(decoder.raw, &format, preview.bytes.as_mut_ptr().cast(), n) },
                    "Receive JPEG XL preview pixels",
                )?;
            }
            PREVIEW_READY if !preview.bytes.is_empty() => return Ok(preview),
            status => bail!("Embedded JPEG XL preview did not finish (status {status})"),
        }
    }
    bail!("Embedded JPEG XL preview exceeded its event budget")
}

pub fn save_embedded_preview_sdr(source: &Path, target: &Path, pinned_bin: &Path) -> Result<()> {
    let p = read_preview(source, pinned_bin, false)?;
    let (stage, mut file) = Stage::new(target)?;
    let mut info = png::Info::with_size(p.width, p.height);
    info.color_type = match (p.colors, p.alpha) {
        (1, false) => png::ColorType::Grayscale,
        (1, true) => png::ColorType::GrayscaleAlpha,
        (_, false) => png::ColorType::Rgb,
        (_, true) => png::ColorType::Rgba,
    };
    info.bit_depth = if p.kind == 2 {
        png::BitDepth::Eight
    } else {
        png::BitDepth::Sixteen
    };
    // A structured PQ or HLG profile is signaled explicitly, rather than silently treated as SDR.
    let cicp = p.cicp.filter(|c| matches!(c[1], 16 | 18));
    if cicp.is_none() {
        info.icc_profile = Some(p.icc.into());
    }
    let mut writer = png::Encoder::with_info(&mut file, info)?.write_header()?;
    if let Some(data) = cicp {
        writer.write_chunk(png::chunk::ChunkType(*b"cICP"), &data)?;
    }
    writer.write_image_data(&p.bytes)?;
    writer.finish()?;
    file.sync_all()?;
    drop(file);
    crate::fileops::rename_no_replace(&stage.0, target)?;
    Ok(())
}

pub fn save_embedded_preview_float(source: &Path, target: &Path, pinned_bin: &Path) -> Result<()> {
    let p = read_preview(source, pinned_bin, true)?;
    let (stage, mut file) = Stage::new(target)?;
    write_float_tiff(&mut file, &p)?;
    file.sync_all()?;
    drop(file);
    crate::fileops::rename_no_replace(&stage.0, target)?;
    Ok(())
}

fn write_float_tiff(w: &mut impl Write, p: &Preview) -> Result<()> {
    let channels = p.colors + u32::from(p.alpha);
    let inline = if channels == 1 { 32 } else { 32 | (32 << 16) };
    let inline_format = if channels == 1 { 3 } else { 3 | (3 << 16) };
    let is_offset = channels > 2;
    let entry_count = 12 + usize::from(p.alpha);
    let bits_pos = (8 + 2 + entry_count * 12 + 4) as u32;
    let format_pos = bits_pos + if is_offset { channels * 2 } else { 0 };
    let profile_pos = format_pos + if is_offset { channels * 2 } else { 0 };
    let strip_pos = (profile_pos + p.icc.len() as u32 + 3) & !3;
    let mut tags = vec![
        (256u16, 4u16, 1, p.width),
        (257, 4, 1, p.height),
        (258, 3, channels, if is_offset { bits_pos } else { inline }),
        (259, 3, 1, 1),
        (262, 3, 1, if p.colors == 1 { 1 } else { 2 }),
        (273, 4, 1, strip_pos),
        (277, 3, 1, channels),
        (278, 4, 1, p.height),
        (279, 4, 1, p.bytes.len() as u32),
        (284, 3, 1, 1),
        (
            339,
            3,
            channels,
            if is_offset { format_pos } else { inline_format },
        ),
        (34675, 7, p.icc.len() as u32, profile_pos),
    ];
    if p.alpha {
        tags.push((338, 3, 1, if p.associated { 1 } else { 2 }));
    }
    tags.sort_unstable_by_key(|tag| tag.0);
    w.write_all(b"II*\0\x08\0\0\0")?;
    w.write_all(&(entry_count as u16).to_le_bytes())?;
    for (tag, ty, n, value) in tags {
        w.write_all(&tag.to_le_bytes())?;
        w.write_all(&ty.to_le_bytes())?;
        w.write_all(&n.to_le_bytes())?;
        w.write_all(&value.to_le_bytes())?;
    }
    w.write_all(&[0; 4])?;
    if is_offset {
        for _ in 0..channels {
            w.write_all(&32u16.to_le_bytes())?;
        }
        for _ in 0..channels {
            w.write_all(&3u16.to_le_bytes())?;
        }
    }
    w.write_all(&p.icc)?;
    w.write_all(&[0; 3][..(strip_pos - profile_pos - p.icc.len() as u32) as usize])?;
    w.write_all(&p.bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_tiff_has_compatible_profile_and_unmodified_samples() -> Result<()> {
        let p = Preview {
            width: 1,
            height: 1,
            colors: 3,
            alpha: true,
            kind: 0,
            associated: false,
            icc: vec![3; 129],
            cicp: None,
            bytes: [0.25f32, 0.75, 1.5, 0.125]
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect(),
        };
        let mut bytes = Vec::new();
        write_float_tiff(&mut bytes, &p)?;
        assert_eq!(&bytes[..8], b"II*\0\x08\0\0\0");
        let data = |tag: u16| {
            let count = u16::from_le_bytes(bytes[8..10].try_into().unwrap()) as usize;
            bytes[10..10 + count * 12]
                .chunks_exact(12)
                .find(|entry| u16::from_le_bytes(entry[..2].try_into().unwrap()) == tag)
                .map(|entry| u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize)
                .unwrap()
        };
        assert_eq!(data(338), 2); // Unassociated alpha.
        let offset = data(34675);
        assert_eq!(&bytes[offset..offset + p.icc.len()], &p.icc);
        assert_eq!(&bytes[data(273)..], &p.bytes); // No clamping or conversion.
        Ok(())
    }
}
