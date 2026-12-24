//! Metadata from the source file, not the display pipeline.
use std::{
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

#[derive(Default, Clone)]
pub(super) struct PhotoColor {
    profile: Option<String>,
    transfer: Option<&'static str>,
    hdr_png_copy: bool,
    png_16bit_copy: bool,
    gain_map_jpeg: bool,
    gain_map_bmff: bool,
    gain_map_jxl: bool,
    tagged_bmff_hdr: bool,
    native_hdr_avif: bool,
    hdr_jxl_animation: bool,
    jxl: Option<rf_win::look::jxl_inspect::JxlInfo>,
}

impl PhotoColor {
    pub(super) fn read(path: &Path) -> Self {
        let mut color = File::open(path)
            .and_then(|f| inspect(&mut BufReader::new(f)))
            .unwrap_or_default();
        if path.extension().and_then(|x| x.to_str()).is_some_and(|ext|
            ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg")) {
            color.gain_map_jpeg = rf_win::look::hdr_viewer::gain_map_hint(path);
        }
        if path.extension().and_then(|e| e.to_str()).is_some_and(|e|
            ["avif","heic","heif","hif"].iter().any(|ext| e.eq_ignore_ascii_case(ext))) {
            color.gain_map_bmff = rf_win::look::hdr_viewer::bmff_gain_map_hint(path);
            color.native_hdr_avif=rf_win::look::hdr_avif::native_hint(path);
            color.tagged_bmff_hdr = color.gain_map_bmff || color.native_hdr_avif || rf_win::look::hdr_avif::hint(path);
        }
        if path.extension().and_then(|e|e.to_str()).is_some_and(|e|e.eq_ignore_ascii_case("jxl"))
            && let Ok(jxl)=rf_win::look::jxl_inspect::inspect(path)
        {
            color.profile=Some(jxl.profile.clone());
            color.transfer=jxl.hdr_transfer;
            color.gain_map_jxl = rf_win::look::hdr_viewer::jxl_gain_map_hint(path);
            color.hdr_jxl_animation=rf_win::look::hdr_viewer::jxl_animation_hdr_hint(path);
            color.jxl=Some(jxl);
        }
        color
    }

    pub(super) fn jxl(&self) -> Option<&rf_win::look::jxl_inspect::JxlInfo> { self.jxl.as_ref() }

    pub(super) fn png_16bit_copy_supported(&self) -> bool { self.png_16bit_copy }

    pub(super) fn hdr_png_copy_supported(&self) -> bool {
        self.hdr_png_copy
    }

    pub(super) fn has_jpeg_gain_map(&self) -> bool {
        self.gain_map_jpeg
    }

    pub(super) fn has_jxl_gain_map(&self) -> bool { self.gain_map_jxl }

    pub(super) fn has_tagged_bmff_hdr(&self) -> bool { self.tagged_bmff_hdr }
    pub(super) fn native_hdr_avif(&self) -> bool { self.native_hdr_avif }
    pub(super) fn has_jxl_animation_hdr(&self) -> bool { self.hdr_jxl_animation }

    pub(super) fn label(&self) -> String {
        let profile = self.profile.as_deref().unwrap_or("Color profile unknown");
        let label = match self.transfer {
            Some(transfer) => format!("{profile} / {transfer}"),
            None => profile.to_owned(),
        };
        if self.gain_map_jpeg || self.gain_map_bmff || self.gain_map_jxl {
            format!("{label} / HDR gain map")
        } else {
            label
        }
    }
}

fn inspect(r: &mut (impl Read + Seek)) -> io::Result<PhotoColor> {
    let mut magic = [0; 12];
    r.read_exact(&mut magic)?;
    let kind = if &magic[..8] == b"\x89PNG\r\n\x1a\n" {
        r.seek(SeekFrom::Start(8))?;
        0
    } else if &magic[..2] == b"\xff\xd8" {
        r.seek(SeekFrom::Start(2))?;
        return jpeg(r);
    } else if &magic[..4] == b"RIFF" && &magic[8..] == b"WEBP" {
        1
    } else if &magic[4..8] == b"ftyp" {
        return bmff(r);
    } else {
        return Ok(PhotoColor::default());
    };
    let mut color = PhotoColor::default();
    let mut is_rgb16 = false;
    for _ in 0..1024 {
        let mut chunk = [0; 8];
        r.read_exact(&mut chunk)?;
        if kind == 0 {
            let len = u32::from_be_bytes(chunk[..4].try_into().unwrap());
            let mut consumed = 0;
            match &chunk[4..] {
                b"IDAT" | b"IEND" => break,
                b"IHDR" if len == 13 => {
                    let mut header = [0; 13];
                    r.read_exact(&mut header)?;
                    consumed = len;
                    is_rgb16 = header[8] == 16 && matches!(header[9], 2 | 6);
                    color.png_16bit_copy = header[8] == 16 && matches!(header[9], 0 | 2 | 4 | 6);
                }
                b"cICP" if len == 4 => {
                    let mut tags = [0; 4];
                    r.read_exact(&mut tags)?;
                    color.hdr_png_copy = is_rgb16 && matches!(tags, [1 | 9 | 12, 16 | 18, 0, 1]);
                    set_cicp(&mut color, u16::from(tags[0]), u16::from(tags[1]));
                    // cICP takes precedence over iCCP and sRGB.
                    break;
                }
                b"iCCP" if len >= 4 => {
                    let mut prefix = [0; 81];
                    consumed = len.min(prefix.len() as u32);
                    let prefix = &mut prefix[..consumed as usize];
                    r.read_exact(prefix)?;
                    let name_end = prefix.iter().position(|&v| v == 0).unwrap_or(0);
                    let name = &prefix[..name_end];
                    color.profile = Some(
                        if !name.is_empty()
                            && name.len() <= 79
                            && name.iter().all(|c| (32..=126).contains(c))
                        {
                            format!("ICC: {}", String::from_utf8_lossy(name))
                        } else {
                            "Embedded ICC".into()
                        },
                    );
                }
                b"sRGB" if len == 1 && color.profile.is_none() => {
                    color.profile = Some("sRGB".into());
                }
                _ => {}
            }
            r.seek(SeekFrom::Current(i64::from(len - consumed) + 4))?;
        } else {
            let len = u32::from_le_bytes(chunk[4..].try_into().unwrap());
            match &chunk[..4] {
                b"ICCP" if len >= 128 => {
                    color.profile = Some("Embedded ICC".into());
                    break;
                }
                b"VP8 " | b"VP8L" | b"ANIM" | b"ANMF" => break,
                _ => {}
            }
            r.seek(SeekFrom::Current(i64::from(len) + i64::from(len & 1)))?;
        }
    }
    Ok(color)
}

fn jpeg(r: &mut (impl Read + Seek)) -> io::Result<PhotoColor> {
    let mut color = PhotoColor::default();
    for _ in 0..1024 {
        let mut marker = [0; 1];
        r.read_exact(&mut marker)?;
        if marker[0] != 0xff {
            break;
        }
        for _ in 0..32 {
            r.read_exact(&mut marker)?;
            if marker[0] != 0xff {
                break;
            }
        }
        if matches!(marker[0], 0xff | 0xda | 0xd9) {
            break;
        }
        if matches!(marker[0], 0x01 | 0xd0..=0xd7) {
            continue;
        }
        let mut len = [0; 2];
        r.read_exact(&mut len)?;
        let Some(payload) = u16::from_be_bytes(len).checked_sub(2) else {
            break;
        };
        let mut consumed = 0;
        if marker[0] == 0xe2 && payload >= 14 {
            let mut signature = [0; 14];
            r.read_exact(&mut signature)?;
            consumed = 14;
            if &signature[..12] == b"ICC_PROFILE\0" && signature[12] == 1 && signature[13] > 0 {
                color.profile = Some("Embedded ICC".into());
                break;
            }
        }
        r.seek(SeekFrom::Current(i64::from(payload - consumed)))?;
    }
    Ok(color)
}

fn set_cicp(color: &mut PhotoColor, primaries: u16, transfer: u16) {
    color.transfer = match transfer {
        16 => Some("HDR (PQ)"),
        18 => Some("HDR (HLG)"),
        _ => None,
    };
    color.profile = match (primaries, transfer) {
        (1, 13) => Some("sRGB"),
        (1, _) => Some("BT.709 primaries"),
        (9, _) => Some("BT.2020 primaries"),
        (12, 13) => Some("Display P3"),
        (12, _) => Some("P3-D65 primaries"),
        _ => None,
    }
    .map(str::to_owned);
}

fn bmff_children<'a>(data: &'a [u8], mut visit: impl FnMut(&[u8; 4], &'a [u8])) {
    let mut remaining = data;
    for _ in 0..4096 {
        let Some(header) = remaining.get(..8) else {
            break;
        };
        let kind: &[u8; 4] = header[4..8].try_into().unwrap();
        let (len, offset) = match u32::from_be_bytes(header[..4].try_into().unwrap()) {
            0 => (remaining.len() as u64, 8),
            1 => {
                let Some(ext) = remaining.get(8..16) else {
                    break;
                };
                (u64::from_be_bytes(ext.try_into().unwrap()), 16)
            }
            n => (u64::from(n), 8),
        };
        if len < offset as u64 || len > remaining.len() as u64 {
            break;
        }
        let len = len as usize;
        visit(kind, &remaining[offset..len]);
        remaining = &remaining[len..];
    }
}

fn primary_associations(mut data: &[u8], primary: u32, indices: &mut Vec<usize>) {
    fn read(data: &mut &[u8], width: usize) -> Option<u32> {
        let field = data.get(..width)?;
        *data = &data[width..];
        Some(field.iter().fold(0, |n, &byte| (n << 8) | u32::from(byte)))
    }

    let Some(version_flags) = read(&mut data, 4) else {
        return;
    };
    let width = match version_flags >> 24 {
        0 => 2,
        1 => 4,
        _ => return,
    };
    let association_width = if version_flags & 1 == 0 { 1 } else { 2 };
    let Some(count) = read(&mut data, 4) else {
        return;
    };
    for _ in 0..count {
        let Some(id) = read(&mut data, width) else {
            return;
        };
        let Some(n) = read(&mut data, 1) else { return };
        for _ in 0..n {
            let Some(raw) = read(&mut data, association_width) else {
                return;
            };
            if id == primary {
                indices.push((raw & if association_width == 1 { 0x7f } else { 0x7fff }) as usize);
            }
        }
    }
}

fn bmff_meta(meta: &[u8]) -> PhotoColor {
    let Some(meta) = meta.get(4..) else {
        return PhotoColor::default();
    };
    let mut primary = None;
    let mut properties = None;
    bmff_children(meta, |kind, payload| match kind {
        b"pitm" => {
            primary = match payload.first() {
                Some(0) => payload
                    .get(4..6)
                    .map(|b| u32::from(u16::from_be_bytes(b.try_into().unwrap()))),
                Some(1) => payload
                    .get(4..8)
                    .map(|b| u32::from_be_bytes(b.try_into().unwrap())),
                _ => None,
            };
        }
        b"iprp" => properties = Some(payload),
        _ => {}
    });
    let (Some(primary), Some(properties)) = (primary, properties) else {
        return PhotoColor::default();
    };
    let mut container = None;
    let mut indices = Vec::new();
    bmff_children(properties, |kind, payload| match kind {
        b"ipco" => container = Some(payload),
        b"ipma" => primary_associations(payload, primary, &mut indices),
        _ => {}
    });
    let Some(container) = container else {
        return PhotoColor::default();
    };
    indices.sort_unstable();
    let mut index = 0;
    let mut color = PhotoColor::default();
    let mut icc = false;
    bmff_children(container, |kind, payload| {
        index += 1;
        if kind != b"colr" || indices.binary_search(&index).is_err() {
            return;
        }
        match payload.get(..4) {
            Some(b"nclx") if payload.len() >= 11 => {
                let primaries = u16::from_be_bytes(payload[4..6].try_into().unwrap());
                let transfer = u16::from_be_bytes(payload[6..8].try_into().unwrap());
                set_cicp(&mut color, primaries, transfer);
            }
            Some(b"prof" | b"rICC") if payload.get(40..44) == Some(b"acsp") => icc = true,
            _ => {}
        }
    });
    if icc {
        color.profile = Some("Embedded ICC".into());
    }
    color
}

fn bmff(r: &mut (impl Read + Seek)) -> io::Result<PhotoColor> {
    let size = r.seek(SeekFrom::End(0))?;
    r.seek(SeekFrom::Start(0))?;
    for _ in 0..1024 {
        let start = r.stream_position()?;
        if size.saturating_sub(start) < 8 {
            break;
        }
        let mut header = [0; 8];
        r.read_exact(&mut header)?;
        let box_size = match u32::from_be_bytes(header[..4].try_into().unwrap()) {
            0 => size - start,
            1 => {
                let mut long_size = [0; 8];
                r.read_exact(&mut long_size)?;
                u64::from_be_bytes(long_size)
            }
            n => u64::from(n),
        };
        let header_size = r.stream_position()? - start;
        if box_size < header_size || box_size > size - start {
            break;
        }
        if &header[4..] == b"meta" {
            let payload_size = box_size - header_size;
            if payload_size > 4 * 1024 * 1024 {
                break;
            }
            let mut payload = vec![0; payload_size as usize];
            r.read_exact(&mut payload)?;
            return Ok(bmff_meta(&payload));
        }
        r.seek(SeekFrom::Start(start + box_size))?;
    }
    Ok(PhotoColor::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn png(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        for (tag, data) in chunks {
            bytes.extend_from_slice(&(data.len() as u32).to_be_bytes());
            bytes.extend_from_slice(*tag);
            bytes.extend_from_slice(data);
            bytes.extend_from_slice(&[0; 4]);
        }
        bytes.extend_from_slice(b"\0\0\0\0IDAT");
        bytes
    }

    fn label(bytes: impl AsRef<[u8]>) -> String {
        inspect(&mut Cursor::new(bytes)).unwrap_or_default().label()
    }

    #[test]
    fn recognizes_png_color_tags_and_cicp_precedence() {
        assert_eq!(label(png(&[(b"sRGB", &[0])])), "sRGB");
        assert_eq!(
            label(png(&[(b"iCCP", b"My profile\0\0x")])),
            "ICC: My profile"
        );
        assert_eq!(
            label(png(&[(b"sRGB", &[0]), (b"cICP", &[9, 16, 0, 1])])),
            "BT.2020 primaries / HDR (PQ)"
        );
        assert_eq!(
            label(png(&[(b"cICP", &[12, 18, 0, 1])])),
            "P3-D65 primaries / HDR (HLG)"
        );
    }

    #[test]
    fn recognizes_jpeg_and_webp_icc_presence() {
        assert_eq!(
            label(b"\xff\xd8\xff\xe2\x00\x10ICC_PROFILE\0\x01\x02"),
            "Embedded ICC"
        );
        assert_eq!(label(b"RIFF\x8c\0\0\0WEBPICCP\x80\0\0\0"), "Embedded ICC");
    }

    #[test]
    fn does_not_assume_untagged_images_are_srgb_or_sdr() {
        assert_eq!(label(png(&[])), "Color profile unknown");
        assert_eq!(label(b"GIF89a      "), "Color profile unknown");
        assert_eq!(label(b"\x89PNG\r\n\x1a\n"), "Color profile unknown");
    }

    fn iso_box(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = ((data.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out
    }

    fn avif(primary_property: Option<u8>, transfer: u8, icc: bool) -> Vec<u8> {
        let mut data = iso_box(b"ftyp", b"avif\0\0\0\0avif");
        let mut meta = vec![0, 0, 0, 0];
        meta.extend(iso_box(b"pitm", &[0, 0, 0, 0, 0, 9]));
        let mut values = iso_box(b"colr", &[b'n', b'c', b'l', b'x', 0, 1, 0, 13, 0, 0, 128]);
        values.extend(iso_box(
            b"colr",
            &[b'n', b'c', b'l', b'x', 0, 9, 0, transfer, 0, 0, 128],
        ));
        if icc {
            let mut tag = vec![0; 132];
            tag[..4].copy_from_slice(b"prof");
            tag[40..44].copy_from_slice(b"acsp");
            values.extend(iso_box(b"colr", &tag));
        }
        let mut properties = iso_box(b"ipco", &values);
        let mut associations = vec![0, 0, 0, 0, 0, 0, 0, 2, 0, 8, 1, 0x81, 0, 9];
        match primary_property {
            Some(property) if icc => associations.extend([2, property | 0x80, 0x83]),
            Some(property) => associations.extend([1, property | 0x80]),
            None => associations.push(0),
        }
        properties.extend(iso_box(b"ipma", &associations));
        meta.extend(iso_box(b"iprp", &properties));
        data.extend(iso_box(b"meta", &meta));
        data
    }

    #[test]
    fn avif_reads_primary_nclx_and_ignores_other_items() {
        assert_eq!(
            label(avif(Some(2), 16, false)),
            "BT.2020 primaries / HDR (PQ)"
        );
        assert_eq!(
            label(avif(Some(2), 18, false)),
            "BT.2020 primaries / HDR (HLG)"
        );
        assert_eq!(label(avif(None, 16, false)), "Color profile unknown");
        assert_eq!(label(avif(Some(2), 16, true)), "Embedded ICC / HDR (PQ)");
    }
}
