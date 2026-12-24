//! Preserve 16-bit sample codes rather than exporting the viewer's SDR surface.
use super::{Orientation, Pair, crop_pixels};
use anyhow::{Context, Result, bail, ensure};
use png::{BitDepth, ColorType, Decoder, Encoder, Limits, chunk::ChunkType};
use std::{fs::OpenOptions, io::{Cursor, Read, Write}, path::Path};

const MAX_INPUT: u64 = 64 * 1024 * 1024;
const MAX_PIXELS: u64 = 24_000_000;
const MAX_METADATA: usize = 8 * 1024 * 1024;

pub(super) fn save(source: &Path, target: &Path, orientation: Orientation, crop: Option<Pair>) -> Result<()> {
    let mut bytes = Vec::new();
    std::fs::File::open(source)?.take(MAX_INPUT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_INPUT, "HDR PNG exceeds the input size limit");
    let output = encode_copy(bytes, orientation, crop)?;
    let mut file = OpenOptions::new().write(true).create_new(true).open(target)?;
    let result = file.write_all(&output).and_then(|_| file.sync_all());
    drop(file);
    if result.is_err() { let _ = std::fs::remove_file(target); }
    result?;
    Ok(())
}

fn encode_copy(bytes: Vec<u8>, orientation: Orientation, selection: Option<Pair>) -> Result<Vec<u8>> {
    let geometry = orientation != Orientation::default() || selection.is_some();
    let metadata = read_chunks(&bytes, geometry)?;
    let mut decoder = Decoder::new(Cursor::new(&bytes));
    decoder.set_limits(Limits { bytes: 256 * 1024 * 1024 });
    // The source bytes of these chunks are kept unchanged without inflating profiles or text.
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_ignore_text_chunk(true);
    let mut reader = decoder.read_info().context("Could not read the HDR PNG")?;
    let info = reader.info();
    ensure!(
        info.bit_depth == BitDepth::Sixteen && matches!(info.color_type, ColorType::Rgb | ColorType::Rgba | ColorType::Grayscale | ColorType::GrayscaleAlpha),
        "Export requires a 16-bit grayscale or RGB PNG, with or without alpha"
    );
    let w = info.width as usize;
    let h = info.height as usize;
    ensure!(w > 0 && h > 0 && w as u64 * h as u64 <= MAX_PIXELS, "HDR PNG exceeds the pixel limit");
    let color = info.color_type;
    let bytes_per_pixel = color.samples() * 2;
    let mut raster = vec![0; reader.output_buffer_size().context("HDR PNG exceeds the decoder budget")?];
    let frame = reader.next_frame(&mut raster)?;
    reader.finish()?;
    ensure!(frame.color_type == color && frame.bit_depth == BitDepth::Sixteen
        && raster.len() == w*h*bytes_per_pixel, "Unexpected HDR PNG raster layout");

    if !geometry {
        // An untouched copy also retains unknown ancillary metadata exactly.
        return Ok(bytes);
    }
    let (dw, dh) = orientation.dimensions(w, h);
    let [left, top, right, bottom] = crop_pixels(selection, dw, dh).context("Empty crop")?;
    let (ow, oh) = (right-left, bottom-top);
    let actually_cropped = (ow, oh) != (dw, dh);
    let mut transformed = Vec::with_capacity(ow*oh*bytes_per_pixel);
    for y in top..bottom {
        for x in left..right {
            let (sx, sy) = orientation.source(x, y, w, h);
            let i = (sy*w + sx) * bytes_per_pixel;
            transformed.extend_from_slice(&raster[i..i+bytes_per_pixel]);
        }
    }
    drop(raster);

    let mut output = Vec::new();
    let mut encoder = Encoder::new(&mut output, ow as u32, oh as u32);
    encoder.set_color(color);
    encoder.set_depth(BitDepth::Sixteen);
    let mut writer = encoder.write_header()?;
    for (name, data) in metadata {
        match &name {
            // Metadata describing the source image's entire pixel population
            // is no longer valid after crop. Absence means unknown.
            b"cLLI" if actually_cropped => {}
            b"pHYs" if orientation.quarter % 2 != 0 => {
                let mut density: [u8; 9] = data.try_into()?;
                density[..8].rotate_left(4);
                writer.write_chunk(ChunkType(name), &density)?;
            }
            _ => writer.write_chunk(ChunkType(name), data)?,
        }
    }
    writer.write_image_data(&transformed)?;
    writer.finish()?;
    Ok(output)
}

// png's decoder skips bad ancillary CRCs by default. Do not turn damaged tags
// into valid-looking output by silently regenerating their CRC.
fn crc_ok(name: &[u8; 4], data: &[u8], expected: &[u8]) -> bool {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut index = 0;
        while index < 256 {
            let mut value = index as u32;
            let mut bit = 0;
            while bit < 8 {
                value = (value >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(value & 1));
                bit += 1;
            }
            table[index] = value;
            index += 1;
        }
        table
    };
    let sum = name.iter().chain(data).fold(!0u32, |acc, &next| {
        (acc >> 8) ^ TABLE[((acc as u8) ^ next) as usize]
    });
    expected == (!sum).to_be_bytes()
}

fn read_chunks(bytes: &[u8], geometry: bool) -> Result<Vec<([u8; 4], &[u8])>> {
    ensure!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "HDR export requires a PNG");
    let mut cursor = 8usize;
    let mut saved = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut metadata_bytes = 0;
    let mut raster = false;
    let mut ended = false;
    while cursor + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[cursor..cursor+4].try_into()?) as usize;
        let end = (cursor+12).checked_add(len).filter(|&end| end <= bytes.len()).context("Truncated HDR PNG chunk")?;
        let name: [u8; 4] = bytes[cursor+4..cursor+8].try_into()?;
        let data = &bytes[cursor+8..end-4];
        let repeatable = matches!(&name, b"IDAT" | b"tEXt" | b"zTXt" | b"iTXt");
        if !repeatable && (geometry || matches!(&name, b"cICP" | b"mDCV" | b"cLLI" | b"IHDR")) {
            ensure!(seen.insert(name), "Duplicate PNG metadata or header");
        }
        match &name {
            b"IHDR" => ensure!(cursor == 8 && len == 13, "Invalid PNG header"),
            b"IDAT" => raster = true,
            b"IEND" => {
                ended = end == bytes.len() && len == 0;
                break;
            }
            b"acTL" | b"fcTL" | b"fdAT" => bail!("HDR copy currently supports still PNGs only"),
            b"cICP" => ensure!(!raster && data.len() == 4,
                "Invalid PNG cICP metadata"),
            b"mDCV" => ensure!(!raster && len == 24, "Invalid PNG mastering-display metadata"),
            b"cLLI" => ensure!(!raster && len == 8, "Invalid PNG content-light metadata"),
            b"pHYs" if geometry => ensure!(!raster && len == 9 && data[8] <= 1, "Invalid PNG pixel density"),
            b"sBIT" | b"PLTE" | b"tRNS" | b"bKGD" | b"iCCP" | b"cHRM" | b"gAMA" | b"sRGB" => {
                ensure!(!geometry || !raster, "Unsupported PNG metadata order");
            }
            b"tEXt" | b"zTXt" | b"iTXt" if geometry => ensure!(
                !data.starts_with(b"XML:com.adobe.xmp\0"),
                "Cannot safely update HDR PNG geometry with embedded XMP; save an unedited HDR copy instead"
            ),
            _ if geometry => bail!("Cannot safely update HDR PNG geometry with {} metadata; save an unedited HDR copy instead", String::from_utf8_lossy(&name)),
            _ => {}
        }
        if &name == b"cICP" {
            ensure!(crc_ok(&name, data, &bytes[end-4..end]), "Invalid HDR cICP checksum");
        }
        if geometry && !matches!(&name, b"IHDR" | b"IDAT") {
            metadata_bytes += len + 12;
            ensure!(metadata_bytes <= MAX_METADATA, "HDR PNG metadata exceeds the safe size limit");
            ensure!(crc_ok(&name, data, &bytes[end-4..end]), "Invalid PNG metadata checksum");
            saved.push((name, data));
        }
        cursor = end;
    }
    ensure!(ended && raster, "PNG is incomplete");
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(transfer: u8, exif: bool) -> Vec<u8> {
        let raster: Vec<u8> = (0..24u16).flat_map(|v| (v*2339+7).to_be_bytes()).collect();
        let mut result = Vec::new();
        let mut enc = Encoder::new(&mut result, 3, 2);
        enc.set_color(ColorType::Rgba);
        enc.set_depth(BitDepth::Sixteen);
        let mut writer = enc.write_header().unwrap();
        writer.write_chunk(ChunkType(*b"cICP"), &[9,transfer,0,1]).unwrap();
        writer.write_chunk(ChunkType(*b"cLLI"), &[0,2,0,0,0,1,0,0]).unwrap();
        writer.write_chunk(ChunkType(*b"mDCV"), &[0;24]).unwrap();
        writer.write_chunk(ChunkType(*b"pHYs"), &[0,0,0,10,0,0,0,20,1]).unwrap();
        if exif { writer.write_chunk(ChunkType(*b"eXIf"), b"II\x2a\x00\x08\x00\x00\x00\x00\x00\x00\x00\x00\x00").unwrap(); }
        writer.write_image_data(&raster).unwrap();
        writer.finish().unwrap();
        result
    }

    fn pixels(bytes: &[u8]) -> ((u32,u32), Vec<[u8;8]>) {
        let mut reader = Decoder::new(Cursor::new(bytes)).read_info().unwrap();
        let mut raster = vec![0; reader.output_buffer_size().unwrap()];
        let frame = reader.next_frame(&mut raster).unwrap();
        ((frame.width, frame.height), raster.chunks_exact(8).map(|v| v.try_into().unwrap()).collect())
    }

    #[test]
    fn pq_and_hlg_unedited_are_byte_identical_even_with_exif() {
        for transfer in [16,18] {
            let original = fixture(transfer,true);
            assert_eq!(original, encode_copy(original.clone(),Orientation::default(),None).unwrap());
        }
    }

    #[test]
    fn turns_and_flips_raw_rgba16_and_swaps_density_without_retagging() {
        let source = fixture(16, false);
        let (_, px) = pixels(&source);
        let out = encode_copy(source,Orientation { quarter: 1, horizontal: true, vertical: false },None).unwrap();
        assert_eq!(pixels(&out),((2,3),vec![px[0],px[3],px[1],px[4],px[2],px[5]]));
        let chunks: std::collections::HashMap<_,_> = read_chunks(&out,true).unwrap().into_iter().collect();
        assert_eq!(chunks[b"cICP"], &[9,16,0,1]);
        assert_eq!(chunks[b"pHYs"], &[0,0,0,20,0,0,0,10,1]);
        assert_eq!(chunks[b"cLLI"], &[0,2,0,0,0,1,0,0]);
    }

    #[test]
    fn crop_preserves_hlg_samples_and_mastering_but_removes_stale_light_levels() {
        let source = fixture(18,false);
        let (_, px) = pixels(&source);
        let out = encode_copy(source,Orientation::default(),Some(((0.,0.),(1./3.,1.)))).unwrap();
        assert_eq!(pixels(&out),((1,2),vec![px[0],px[3]]));
        let chunks: std::collections::HashMap<_,_> = read_chunks(&out,true).unwrap().into_iter().collect();
        assert_eq!(chunks[b"cICP"], &[9,18,0,1]);
        assert_eq!(chunks[b"mDCV"], &[0;24]);
        assert!(!chunks.contains_key(b"cLLI"));
    }

    #[test]
    fn untagged_16bit_gray_alpha_retains_all_channel_values_after_rotation() {
        let mut source = Vec::new();
        let samples = [32u16, 66, 1027, 2014, 55001, 63217, 904, 65535];
        {
            let mut e = Encoder::new(&mut source, 2, 2);
            e.set_color(ColorType::GrayscaleAlpha);
            e.set_depth(BitDepth::Sixteen);
            e.write_header().unwrap().write_image_data(&samples.map(u16::to_be_bytes).concat()).unwrap();
        }
        let bytes = encode_copy(source, Orientation { quarter: 1, ..Orientation::default() }, None).unwrap();
        let mut reader = Decoder::new(Cursor::new(bytes)).read_info().unwrap();
        let mut output = vec![0; reader.output_buffer_size().unwrap()];
        let frame = reader.next_frame(&mut output).unwrap();
        assert_eq!(frame.bit_depth, BitDepth::Sixteen);
        assert_eq!(frame.color_type, ColorType::GrayscaleAlpha);
        assert_eq!(output, [55001u16,63217,32,66,904,65535,1027,2014].map(u16::to_be_bytes).concat());
    }

    #[test]
    fn accepts_sdr_and_rejects_stale_exif_and_corrupted_raster() {
        let sdr = fixture(13,false);
        assert_eq!(sdr,encode_copy(sdr.clone(),Orientation::default(),None).unwrap());
        let mut source = fixture(16,true);
        let flip = Orientation { horizontal: true, ..Orientation::default() };
        assert!(encode_copy(source.clone(),flip,None).unwrap_err().to_string().contains("eXIf"));
        let mut bad_tag = fixture(16, false);
        let cicp = bad_tag.windows(4).position(|v| v == b"cICP").unwrap();
        bad_tag[cicp + 8] ^= 1;
        assert!(encode_copy(bad_tag,Orientation::default(),None).unwrap_err().to_string().contains("checksum"));
        let idat = source.windows(4).position(|v| v == b"IDAT").unwrap();
        source[idat+7] ^= 128;
        assert!(encode_copy(source,Orientation::default(),None).is_err());
    }
}

