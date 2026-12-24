//! Bounded embedded cover reads for audio files whose Shell handlers return no thumbnail.
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use rf_win::thumbs::Bgra;

const MAX_TAG: usize = 16 * 1024 * 1024;

pub(in crate::look) fn embedded(path: &Path, size: u32) -> Option<Bgra> {
    use std::os::windows::fs::MetadataExt;
    let metadata = std::fs::metadata(path).ok()?;
    if rf_win::propcols::is_online_only(metadata.file_attributes()) { return None; }
    let mut file = File::open(path).ok()?;
    let mut magic = [0; 4];
    file.read_exact(&mut magic).ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;
    let picture = if magic[..3] == *b"ID3" {
        let mut header = [0; 10];
        file.read_exact(&mut header).ok()?;
        // Regular ID3v2.3/v2.4 tags. Unsupported tag or frame flags fall back to the Shell.
        let version = header[3];
        if !matches!(version, 3 | 4) || header[5] & 0xc0 != 0 { return None; }
        let length = syncsafe(header[6..10].try_into().ok()?)?;
        if length > MAX_TAG || length as u64 + 10 > metadata.len() { return None; }
        let mut tag = vec![0; length];
        file.read_exact(&mut tag).ok()?;
        apic(&tag, version)?.to_vec()
    } else if magic == *b"fLaC" {
        file.seek(SeekFrom::Start(4)).ok()?;
        flac_picture(&mut file)?
    } else { return None; };
    let mut reader = image::ImageReader::new(Cursor::new(picture)).with_guessed_format().ok()?;
    if !matches!(reader.format()?, image::ImageFormat::Jpeg | image::ImageFormat::Png | image::ImageFormat::WebP) { return None; }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(80 * 1024 * 1024);
    reader.limits(limits);
    let art = reader.decode().ok()?.thumbnail(size, size).into_rgba8();
    let (width, height) = art.dimensions();
    let mut data = art.into_raw();
    for pixel in data.chunks_exact_mut(4) { pixel.swap(0, 2); }
    Some(Bgra { width, height, data })
}

fn syncsafe(input: [u8; 4]) -> Option<usize> {
    if input.iter().any(|b| b & 0x80 != 0) { return None; }
    Some(input.into_iter().fold(0, |a, b| (a << 7) | b as usize))
}

fn apic(mut tag: &[u8], version: u8) -> Option<&[u8]> {
    let mut fallback = None;
    while let Some(header) = tag.get(..10) {
        if header[0] == 0 { break; }
        let bytes = header[4..8].try_into().ok()?;
        let len = if version == 4 { syncsafe(bytes)? } else { u32::from_be_bytes(bytes) as usize };
        let end = 10usize.checked_add(len)?;
        let frame = tag.get(10..end)?;
        tag = tag.get(end..)?;
        if &header[..4] != b"APIC" || header[9] != 0 || frame.len() < 4 { continue; }
        let (_, payload) = frame.split_first()?;
        let mime_end = payload.iter().position(|&b| b == 0)?;
        let (kind, desc) = payload.get(mime_end + 1..)?.split_first()?;
        let skip = match frame[0] {
            0 | 3 => desc.iter().position(|&b| b == 0).map(|i| i + 1),
            1 | 2 => desc.chunks_exact(2).position(|p| p == [0, 0]).map(|i| (i + 1) * 2),
            _ => None,
        }?;
        let picture = desc.get(skip..)?;
        if picture.is_empty() || &payload[..mime_end] == b"-->" { continue; }
        if *kind == 3 { return Some(picture); }
        fallback.get_or_insert(picture);
    }
    fallback
}

fn flac_picture(file: &mut File) -> Option<Vec<u8>> {
    fn number(data: &mut &[u8]) -> Option<usize> {
        let n = u32::from_be_bytes(data.get(..4)?.try_into().ok()?) as usize;
        *data = data.get(4..)?;
        Some(n)
    }
    let mut scanned = 4;
    let mut fallback = None;
    for _ in 0..128 {
        let mut header = [0; 4];
        file.read_exact(&mut header).ok()?;
        let len = u32::from_be_bytes([0, header[1], header[2], header[3]]) as usize;
        scanned += len + 4;
        if scanned > MAX_TAG { return fallback; }
        if header[0] & 0x7f == 6 {
            let mut block = vec![0; len];
            file.read_exact(&mut block).ok()?;
            let mut data = block.as_slice();
            let kind = number(&mut data)?;
            let mime_len = number(&mut data)?;
            let mime = data.get(..mime_len)?;
            data = data.get(mime_len..)?;
            let desc_len = number(&mut data)?;
            data = data.get(desc_len.checked_add(16)?..)?;
            let pic_len = number(&mut data)?;
            if mime != b"-->" && let Some(bytes) = data.get(..pic_len) {
                if kind == 3 { return Some(bytes.to_vec()); }
                if fallback.is_none() { fallback = Some(bytes.to_vec()); }
            }
        } else { file.seek(SeekFrom::Current(len as i64)).ok()?; }
        if header[0] & 0x80 != 0 { break; }
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn id3_prefers_front_art_and_rejects_truncated_data() {
        let frame = |kind| {
            let payload = [b"\0image/jpeg\0".as_slice(), &[kind, 0, 0xff, 0xd8, kind]].concat();
            [b"APIC".as_slice(), &(payload.len() as u32).to_be_bytes(), &[0, 0], &payload].concat()
        };
        let data = [frame(4), frame(3)].concat();
        assert_eq!(apic(&data, 3), Some(&[0xff, 0xd8, 3][..]));
        assert!(apic(&data[..12], 3).is_none());
        assert_eq!(syncsafe([0, 0, 1, 5]), Some(133));
        assert!(syncsafe([0, 0, 128, 4]).is_none());
    }
}

