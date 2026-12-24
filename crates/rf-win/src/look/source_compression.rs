//! Structural hints for "Match source". Unknown is the conservative default:
//! encoded format capability, profile and extension are not quality evidence.
use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
};

/// True = lossless compression; false = lossy compression; None = unknown.
/// Palette reduction (e.g. GIF) done before encoding cannot be inferred.
pub fn detect(path: &Path) -> Option<bool> {
    inspect(BufReader::new(File::open(path).ok()?))
}

fn inspect(mut input: impl Read + Seek) -> Option<bool> {
    let len = input.seek(SeekFrom::End(0)).ok()?;
    if len < 12 {
        return None;
    }
    let magic = read::<12>(&mut input, 0)?;
    if magic.starts_with(b"RIFF") && &magic[8..] == b"WEBP" {
        return webp(&mut input, len, &magic);
    }
    if magic.starts_with(b"\xff\xd8") {
        return jpeg(&mut input, len);
    }
    if magic.starts_with(b"\x89PNG\r\n\x1a\n") {
        let head = read::<25>(&mut input, 8)?;
        return (len >= 45
            && &head[..8] == b"\0\0\0\x0dIHDR"
            && be32(head[8..12].try_into().ok()?) > 0
            && be32(head[12..16].try_into().ok()?) > 0
            && head[18] == 0
            && head[19] == 0
            && head[20] <= 1)
            .then_some(true);
    }
    if magic.starts_with(b"GIF87a") || magic.starts_with(b"GIF89a") {
        return (len >= 14 && le16(&magic[6..8])? > 0 && le16(&magic[8..10])? > 0).then_some(true);
    }
    if magic.starts_with(b"BM") {
        return bmp(&mut input, len);
    }
    if matches!(&magic[..4], b"II*\0" | b"MM\0*") {
        return tiff(&mut input, len, &magic);
    }
    // JXL Modular can be lossy, AVIF can be lossless, and EXR/TIFF-family
    // extensions don't prove that every encoded part used the same mode.
    None
}

fn read<const N: usize>(input: &mut (impl Read + Seek), offset: u64) -> Option<[u8; N]> {
    input.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = [0; N];
    input.read_exact(&mut buf).ok()?;
    Some(buf)
}
fn be32(value: [u8; 4]) -> u32 {
    u32::from_be_bytes(value)
}
fn le16(value: &[u8]) -> Option<u16> {
    Some(u16::from_le_bytes(value.try_into().ok()?))
}
fn le32(value: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(value.try_into().ok()?))
}

const RIFF_CHUNKS: usize = 65_536;
fn webp(input: &mut (impl Read + Seek), len: u64, magic: &[u8; 12]) -> Option<bool> {
    let end = 8 + u64::from(le32(&magic[4..8])?);
    if end > len || end < 20 {
        return None;
    }
    let mut at = 12;
    let mut anim = false;
    let mut animation_flag = false;
    let mut extended = false;
    let mut still = None;
    let mut frames = 0usize;
    let mut lossless = true;
    let mut budget = RIFF_CHUNKS;
    while at < end {
        let (kind, start, stop, next) = riff_chunk(input, at, end, &mut budget)?;
        match &kind {
            b"VP8X" => {
                if at != 12 || stop - start != 10 {
                    return None;
                }
                extended = true;
                animation_flag = read::<1>(input, start)?[0] & 2 != 0;
            }
            b"ANIM" => {
                if !extended || !animation_flag || anim || stop - start != 6 {
                    return None;
                }
                anim = true;
            }
            b"ANMF" => {
                if !anim || still.is_some() || stop - start < 24 {
                    return None;
                }
                let mut part = start + 16;
                let mut mode = None;
                while part < stop {
                    let (kind, data, data_end, next) = riff_chunk(input, part, stop, &mut budget)?;
                    if let Some(found) = vp8(input, &kind, data, data_end)? {
                        if mode.replace(found).is_some() {
                            return None;
                        }
                    }
                    part = next;
                }
                lossless &= mode?;
                frames += 1;
            }
            _ => {
                if let Some(found) = vp8(input, &kind, start, stop)? {
                    if animation_flag || still.replace(found).is_some() {
                        return None;
                    }
                }
            }
        }
        at = next;
    }
    if anim && frames > 0 {
        Some(lossless)
    } else if !animation_flag {
        still
    } else {
        None
    }
}

fn riff_chunk(
    input: &mut (impl Read + Seek),
    at: u64,
    end: u64,
    budget: &mut usize,
) -> Option<([u8; 4], u64, u64, u64)> {
    *budget = budget.checked_sub(1)?;
    let start = at.checked_add(8)?;
    if start > end {
        return None;
    }
    let h = read::<8>(input, at)?;
    let n = u64::from(le32(&h[4..])?);
    let stop = start.checked_add(n)?;
    let next = stop.checked_add(n & 1)?;
    (next <= end).then_some((h[..4].try_into().ok()?, start, stop, next))
}

fn vp8(input: &mut (impl Read + Seek), kind: &[u8; 4], at: u64, end: u64) -> Option<Option<bool>> {
    match kind {
        b"VP8 " if end - at >= 10 => {
            let start = read::<6>(input, at)?;
            (start[0] & 1 == 0 && &start[3..] == b"\x9d\x01\x2a").then_some(Some(false))
        }
        b"VP8L" if end - at >= 5 => {
            let start = read::<5>(input, at)?;
            (start[0] == 0x2f && start[4] >> 5 == 0).then_some(Some(true))
        }
        b"VP8 " | b"VP8L" => None,
        _ => Some(None),
    }
}

// Classic JPEG SOF3/7/11/15 are lossless predictive, unlike DCT SOFs.
// JPEG-LS and JPEG 2000 have other syntax; don't guess from the extension.
fn jpeg(input: &mut (impl Read + Seek), len: u64) -> Option<bool> {
    let mut at = 2u64;
    for _ in 0..4096 {
        if at + 4 > len {
            return None;
        }
        if read::<1>(input, at)?[0] != 255 {
            return None;
        }
        at += 1;
        let marker = (0..64).find_map(|_| {
            let value = read::<1>(input, at)?[0];
            at += 1;
            (value != 255).then_some(value)
        })?;
        if matches!(marker, 0x00 | 0x01 | 0xd0..=0xda | 0xde | 0xf7) {
            return None;
        }
        let n = u64::from(u16::from_be_bytes(read::<2>(input, at)?));
        if n < 2 || at + n > len {
            return None;
        }
        let classified = match marker {
            0xc3 | 0xc7 | 0xcb | 0xcf => Some(true),
            0xc0 | 0xc1 | 0xc2 | 0xc5 | 0xc6 | 0xc9 | 0xca | 0xcd | 0xce => Some(false),
            _ => None,
        };
        if classified.is_some() {
            let head = read::<6>(input, at + 2)?;
            return (head[0] != 0
                && u16::from_be_bytes([head[3], head[4]]) > 0
                && head[5] > 0
                && n == 8 + 3 * u64::from(head[5]))
            .then_some(classified?)
            .or(None);
        }
        at += n;
    }
    None
}

fn bmp(input: &mut (impl Read + Seek), len: u64) -> Option<bool> {
    let dib = le32(&read::<4>(input, 14)?)?;
    if len < 14 + u64::from(dib) {
        return None;
    }
    let bits_at = if dib == 12 { 24 } else { 28 };
    let bits = le16(&read::<2>(input, bits_at)?)?;
    if !matches!(bits, 1 | 4 | 8 | 16 | 24 | 32) {
        return None;
    }
    match dib {
        12 => Some(true),
        // BI_RGB, RLE8/RLE4, BITFIELDS, ALPHABITFIELDS.
        40 | 52 | 56 | 108 | 124 => {
            matches!(le32(&read::<4>(input, 30)?)?, 0..=3 | 6).then_some(true)
        }
        _ => None,
    }
}

fn tiff(input: &mut (impl Read + Seek), len: u64, magic: &[u8; 12]) -> Option<bool> {
    let little = &magic[..2] == b"II";
    let num16 = |v: [u8; 2]| {
        if little {
            u16::from_le_bytes(v)
        } else {
            u16::from_be_bytes(v)
        }
    };
    let num32 = |v: [u8; 4]| {
        if little {
            u32::from_le_bytes(v)
        } else {
            u32::from_be_bytes(v)
        }
    };
    let mut at = u64::from(num32(magic[4..8].try_into().ok()?));
    let mut visited = [0; 256];
    let mut budget = 8192usize;
    for page in 0..visited.len() {
        if at < 8 || at + 2 > len || visited[..page].contains(&at) {
            return None;
        }
        visited[page] = at;
        let count = usize::from(num16(read(input, at)?));
        budget = budget.checked_sub(count)?;
        let next = at + 2 + count as u64 * 12;
        if count == 0 || next + 4 > len {
            return None;
        }
        let mut compression = None;
        for entry in (at + 2..next).step_by(12) {
            let h = read::<12>(input, entry)?;
            match num16(h[..2].try_into().ok()?) {
                // SubIFDs can use different codecs; do not ignore them.
                330 => return None,
                259 => {
                    if num16(h[2..4].try_into().ok()?) != 3
                        || num32(h[4..8].try_into().ok()?) != 1
                        || compression.is_some()
                    {
                        return None;
                    }
                    compression = Some(num16(h[8..10].try_into().ok()?));
                }
                _ => (),
            }
        }
        // TIFF's missing Compression tag defaults to 1. Old/new JPEG and
        // JPEG 2000 may use multiple processes; their tag is not decisive.
        if !matches!(compression.unwrap_or(1), 1..=5 | 8 | 32773 | 32946 | 50000) {
            return None;
        }
        at = u64::from(num32(read(input, next)?));
        if at == 0 {
            return Some(true);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    fn probe(bytes: &[u8]) -> Option<bool> {
        inspect(Cursor::new(bytes))
    }
    fn chunk(kind: &[u8; 4], value: &[u8]) -> Vec<u8> {
        let mut b = kind.to_vec();
        b.extend_from_slice(&(value.len() as u32).to_le_bytes());
        b.extend_from_slice(value);
        if value.len() & 1 == 1 {
            b.push(0);
        }
        b
    }
    fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
        let mut b = b"RIFF\0\0\0\0WEBP".to_vec();
        for chunk in chunks {
            b.extend_from_slice(chunk);
        }
        let size = b.len() as u32 - 8;
        b[4..8].copy_from_slice(&size.to_le_bytes());
        b
    }
    #[test]
    fn scans_actual_webp_frame_codecs() {
        let lossless = chunk(b"VP8L", &[0x2f, 0, 0, 0, 0]);
        let lossy = chunk(b"VP8 ", &[0, 0, 0, 0x9d, 1, 0x2a, 1, 0, 1, 0]);
        assert_eq!(probe(&riff(&[lossless.clone()])), Some(true));
        assert_eq!(probe(&riff(&[lossy.clone()])), Some(false));
        let nested = |image: &[u8]| chunk(b"ANMF", &[&[0; 16], image].concat());
        let mut chunks = vec![
            chunk(b"VP8X", &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            chunk(b"ANIM", &[0; 6]),
            nested(&lossless),
        ];
        assert_eq!(probe(&riff(&chunks)), Some(true));
        chunks.push(nested(&lossy));
        assert_eq!(probe(&riff(&chunks)), Some(false));
        chunks.push(chunk(b"ANMF", &[0; 24]));
        assert_eq!(probe(&riff(&chunks)), None);
        let mut broken = riff(&[lossless]);
        broken.pop();
        assert_eq!(probe(&broken), None);
    }
    #[test]
    fn known_stream_types_and_ambiguous_tiff() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0]);
        png.resize(45, 0);
        assert_eq!(probe(&png), Some(true));
        png[26] = 1; // Unknown PNG compression method.
        assert_eq!(probe(&png), None);
        assert_eq!(probe(b"GIF89a\x01\x00\x01\x00\x00\x00\x00\x3b"), Some(true));

        let mut bmp = [0u8; 60];
        bmp[..2].copy_from_slice(b"BM");
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        assert_eq!(probe(&bmp), Some(true));
        bmp[30] = 4; // Embedded JPEG does not tell us its JPEG process.
        assert_eq!(probe(&bmp), None);

        let mut tif = b"II*\0\x08\0\0\0\x01\0\x03\x01\x03\0\x01\0\0\0\x05\0\0\0\0\0\0\0".to_vec();
        assert_eq!(probe(&tif), Some(true));
        tif[18] = 7;
        assert_eq!(probe(&tif), None);
        tif[18] = 5;
        tif[22] = 8; // Linked page cycle.
        assert_eq!(probe(&tif), None);
    }

    #[test]
    fn distinguishes_classic_jpeg_sofs_and_unknown_codecs() {
        let jpeg = |code| {
            [
                255, 216, 255, 224, 0, 2, 255, code, 0, 11, 8, 0, 1, 0, 1, 1, 1, 17, 0,
            ]
        };
        for id in [0xc0, 0xc2, 0xca] {
            assert_eq!(probe(&jpeg(id)), Some(false));
        }
        for id in [0xc3, 0xc7, 0xcb, 0xcf] {
            assert_eq!(probe(&jpeg(id)), Some(true));
        }
        for id in [0xf7, 0xde, 0xda] {
            assert_eq!(probe(&jpeg(id)), None);
        }
        assert_eq!(probe(b"\xff\x0a12random JXL"), None);
        assert_eq!(probe(b"\0\0\0\x1cftypavif"), None);
    }
}
