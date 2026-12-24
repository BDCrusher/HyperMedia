//! Pixel- and layer-preserving JPEG XL rotations/reflections. No frame is re-encoded.
use super::*;
use jxl_bitstream::Bitstream;
use jxl_image::{ImageHeader, SizeHeader};
use jxl_oxide_common::Bundle;
use std::os::windows::fs::OpenOptionsExt;

const CONTAINER: &[u8; 12] = b"\0\0\0\x0cJXL \r\n\x87\n";
const PREFIX_LIMIT: usize = 512 << 10;
const MAP_PREFIX: usize = 16;

struct Prefix {
    bytes: Vec<u8>,
    offsets: [usize; MAP_PREFIX],
}
impl Prefix {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            offsets: [usize::MAX; MAP_PREFIX],
        }
    }
    fn extend(&mut self, data: &[u8], start: usize, end: usize) {
        let original = self.bytes.len();
        if original == PREFIX_LIMIT {
            return;
        }
        let amount = (end - start).min(PREFIX_LIMIT - original);
        for k in original..(original + amount).min(MAP_PREFIX) {
            self.offsets[k] = start + k - original;
        }
        self.bytes.extend_from_slice(&data[start..start + amount]);
    }
}

fn locate_prefix(data: &[u8]) -> Result<Prefix> {
    let mut prefix = Prefix::new();
    if data.starts_with(b"\xff\x0a") {
        prefix.extend(data, 0, data.len());
        return Ok(prefix);
    }
    ensure!(
        data.starts_with(CONTAINER),
        "Not a JPEG XL codestream or container"
    );
    let mut at = CONTAINER.len();
    let mut full = false;
    let mut count = 0u32;
    let mut last = false;
    let mut ftyp = false;
    for index in 0..16384 {
        if at == data.len() {
            break;
        }
        let h = data.get(at..at + 8).context("Truncated JPEG XL box")?;
        let mut length = u64::from(u32::from_be_bytes(h[..4].try_into()?));
        let kind = &h[4..8];
        let mut start = at + 8;
        if length == 1 {
            length = u64::from_be_bytes(
                data.get(start..start + 8)
                    .context("Truncated JPEG XL extended box")?
                    .try_into()?,
            );
            start += 8;
        } else if length == 0 {
            length = (data.len() - at) as u64;
        }
        let end = at
            .checked_add(usize::try_from(length)?)
            .filter(|end| *end >= start && *end <= data.len())
            .context("Invalid JPEG XL box size")?;
        if index == 0 {
            ensure!(
                kind == b"ftyp" && end - start >= 8 && &data[start..start + 4] == b"jxl ",
                "Invalid JPEG XL file-type box"
            );
            ftyp = true;
        }
        match kind {
            b"jxlc" => {
                ensure!(
                    !full && count == 0 && end > start,
                    "Ambiguous JPEG XL codestream boxes"
                );
                full = true;
                prefix.extend(data, start, end);
            }
            b"jxlp" => {
                ensure!(
                    !full && !last && end - start >= 4,
                    "Ambiguous JPEG XL codestream fragments"
                );
                let num = u32::from_be_bytes(data[start..start + 4].try_into()?);
                ensure!(num & 0x7fff_ffff == count, "Misordered JPEG XL fragments");
                count += 1;
                last = num >> 31 != 0;
                prefix.extend(data, start + 4, end);
            }
            _ => {}
        }
        at = end;
    }
    ensure!(
        at == data.len() && ftyp && (full || count != 0 && last),
        "Incomplete JPEG XL codestream boxes"
    );
    Ok(prefix)
}

fn orient(code: u32, (x, y): (u8, u8)) -> (u8, u8) {
    match code {
        1 => (x, y),
        2 => (1 - x, y),
        3 => (1 - x, 1 - y),
        4 => (x, 1 - y),
        5 => (y, x),
        6 => (1 - y, x),
        7 => (1 - y, 1 - x),
        8 => (y, 1 - x),
        _ => unreachable!("validated JPEG XL orientation"),
    }
}

pub(in crate::look) fn compose_orientation(source: u32, edits: JxlAnimationTransform) -> Result<u32> {
    ensure!(
        edits.crop.is_none(),
        "A crop needs pixel recomposition, not JPEG XL orientation"
    );
    ensure!(
        edits.clockwise_turns < 4 && (1..=8).contains(&source),
        "Invalid JPEG XL orientation"
    );
    let wanted = |p| {
        let (mut x, mut y) = orient(source, p);
        for _ in 0..edits.clockwise_turns {
            (x, y) = (1 - y, x);
        }
        (
            x ^ u8::from(edits.flip_horizontal),
            y ^ u8::from(edits.flip_vertical),
        )
    };
    (1..=8)
        .find(|&candidate| {
            [(0, 0), (1, 0), (0, 1)]
                .into_iter()
                .all(|p| orient(candidate, p) == wanted(p))
        })
        .context("Invalid combined JPEG XL orientation")
}

fn set_orientation(data: &mut [u8], edits: JxlAnimationTransform) -> Result<bool> {
    let prefix = locate_prefix(data)?;
    let header = ImageHeader::parse(&mut Bitstream::new(&prefix.bytes), ())
        .context("Invalid or oversized JPEG XL image header")?;
    let mut cursor = Bitstream::new(&prefix.bytes);
    ensure!(cursor.read_bits(16)? == 0x0aff, "Invalid JPEG XL signature");
    SizeHeader::parse(&mut cursor, ())?;
    let code = compose_orientation(header.metadata.orientation, edits)?;
    if code == header.metadata.orientation {
        return Ok(true);
    }
    ensure!(header.metadata.preview.is_none(),
        "This JPEG XL has an authored preview. Re-encode the rotation to avoid a stale preview.");
    if cursor.read_bool()? || !cursor.read_bool()? { return Ok(false); }
    let offset = cursor.num_read_bits();
    ensure!(
        cursor.read_bits(3)? + 1 == header.metadata.orientation,
        "Inconsistent JPEG XL orientation"
    );
    for i in 0..3 {
        let bit = offset + i;
        let index = *prefix
            .offsets
            .get(bit / 8)
            .context("JPEG XL orientation field out of range")?;
        let byte = data
            .get_mut(index)
            .context("JPEG XL orientation byte missing")?;
        let mask = 1 << (bit % 8);
        *byte = (*byte & !mask) | if (code - 1) & (1 << i) != 0 { mask } else { 0 };
    }
    Ok(true)
}

/// Change the display orientation without decoding any raster or frame layer.
/// Rebuild portable EXIF/XMP and keep only a verified, aligned orientation
/// gain map. A missing orientation field is inserted without touching coded
/// frame bytes; an authored preview must use the pixel-edit path instead.
pub fn save_jxl_orientation_edit(
    source: &Path,
    target: &Path,
    edits: JxlAnimationTransform,
) -> Result<()> {
    ensure!(
        source.is_absolute()
            && target.is_absolute()
            && source
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("jxl"))
            && target
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("jxl"))
            && target.symlink_metadata().is_err(),
        "Invalid JPEG XL source or destination"
    );
    let file = OpenOptions::new().read(true).share_mode(1).open(source)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && (2..=MAX_FILE).contains(&meta.len()),
        "JPEG XL exceeds the input limit"
    );
    let mut data = Vec::new();
    data.try_reserve_exact(meta.len() as usize)?;
    file.take(MAX_FILE + 1).read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 <= MAX_FILE,
        "JPEG XL exceeds the input limit"
    );
    if !set_orientation(&mut data, edits)? {
        let stream = crate::look::jxl_uint_tiff::canvas::codestream(source)?;
        let header = crate::look::jxl_uint_tiff::canvas::Header::parse(&stream)?;
        ensure!(header.image.metadata.preview.is_none(), "Cannot rotate an authored JPEG XL preview without re-encoding");
        let w = header.image.size.width as usize;
        let h = header.image.size.height as usize;
        let new_orientation = compose_orientation(header.image.metadata.orientation, edits)?;
        let mut inserted = header.replace_with_axes(&stream, w, h, new_orientation, false)?;
        inserted.extend_from_slice(&stream[header.first_frame..]);
        let validated = crate::look::jxl_uint_tiff::canvas::image_header(&inserted)?;
        ensure!(validated.metadata.orientation == new_orientation && validated.size.width as usize == w
            && validated.size.height as usize == h, "Edited JPEG XL orientation failed readback");
        data = inserted;
    }
    let (stage, mut file) = Stage::new(target)?;
    crate::look::jxl_edited_metadata::rewrite_orientation(source, std::io::Cursor::new(&data), &mut file)?;
    file.sync_all()?;
    drop(file);
    crate::fileops::rename_no_replace(&stage.0, target)
        .context("Could not save oriented JPEG XL without overwriting")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compose_relative_to_existing_orientation() {
        let cw = JxlAnimationTransform {
            clockwise_turns: 1,
            ..Default::default()
        };
        assert_eq!(compose_orientation(1, cw).unwrap(), 6);
        assert_eq!(compose_orientation(6, cw).unwrap(), 3);
        assert_eq!(compose_orientation(8, cw).unwrap(), 1);
        let horizontal = JxlAnimationTransform {
            flip_horizontal: true,
            ..Default::default()
        };
        assert_eq!(compose_orientation(7, horizontal).unwrap(), 8);
    }
}
