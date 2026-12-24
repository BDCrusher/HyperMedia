//! Select and decode a flat OpenEXR color part without reading render passes.
use anyhow::{Context, ensure};
use exr::{
    block::{self, reader::ChunksReader},
    math::Vec2,
    meta::{
        attribute::{Chromaticities, SampleType, Text},
        header::Header,
    },
    prelude::f16,
};
use image::Rgb32FImage;
use std::io::Cursor;

#[path = "exr_deep.rs"]
mod exr_deep;

enum ColorChannels {
    Rgb([usize; 3]),
    Luma(usize),
}

struct Selection {
    rank: u8,
    color: ColorChannels,
    alpha: Option<usize>,
    colored_alpha: bool,
}

fn channel(header: &Header, name: &[u8]) -> Option<usize> {
    header
        .channels
        .find_index_of_channel(&Text::from_slice_unchecked(name))
}

fn choose_channels(header: &Header) -> Option<Selection> {
    let valid = |index: usize| {
        header
            .channels
            .list
            .get(index)
            .is_some_and(|c| matches!(c.sample_type, SampleType::F16 | SampleType::F32))
    };
    // The exr block iterator does not support chroma subsampling. Do not
    // accidentally render luminance alone when RY/BY are actually present.
    if header
        .channels
        .list
        .iter()
        .any(|c| c.sampling != Vec2(1, 1))
    {
        return None;
    }
    let mut best = None;
    for entry in &header.channels.list {
        let name = entry.name.as_slice();
        let (prefix, suffix) = match name.iter().rposition(|&b| b == b'.') {
            Some(i) => (&name[..=i], &name[i + 1..]),
            None => (&b""[..], name),
        };
        let peer = |suffix: &[u8]| {
            let mut full = prefix.to_vec();
            full.extend_from_slice(suffix);
            channel(header, &full)
        };
        let color = match suffix {
            b"R" => match (peer(b"R"), peer(b"G"), peer(b"B")) {
                (Some(r), Some(g), Some(b)) if [r, g, b].into_iter().all(valid) => {
                    ColorChannels::Rgb([r, g, b])
                }
                _ => continue,
            },
            b"Y" if peer(b"RY").is_none() && peer(b"BY").is_none() => {
                // An arbitrary utility pass named foo.Y is not a grayscale
                // image, so only accept the standard unqualified Y channel.
                if !prefix.is_empty() {
                    continue;
                }
                match peer(b"Y") {
                    Some(y) if valid(y) => ColorChannels::Luma(y),
                    _ => continue,
                }
            }
            _ => continue,
        };
        let alpha = peer(b"A");
        if alpha.is_some_and(|index| !valid(index)) {
            continue;
        }
        let colored_alpha = [b"AR", b"AG", b"AB", b"RA", b"GA", b"BA"]
            .into_iter()
            .any(|name| peer(name).is_some());
        let rank = if matches!(color, ColorChannels::Luma(_)) {
            3
        } else if prefix.is_empty() {
            0
        } else if [b"beauty.".as_slice(), b"rgba.", b"rgb.", b"main."]
            .iter()
            .any(|p| prefix.eq_ignore_ascii_case(p))
        {
            1
        } else {
            2
        };
        match &best {
            Some((previous, _)) if rank > *previous => {}
            Some((previous, _)) if rank == *previous => best = Some((rank, None)),
            _ => {
                best = Some((
                    rank,
                    Some(Selection {
                        rank,
                        color,
                        alpha,
                        colored_alpha,
                    }),
                ))
            }
        }
    }
    best.and_then(|(_, selection)| selection)
}

/// Optional EXR color interpretation captured from the selected image part.
pub(in crate::look) struct ColorInfo {
    pub(super) chromaticities: Option<Chromaticities>,
    pub(super) white_luminance: Option<f32>,
    pub(super) adopted_neutral: Option<Vec2<f32>>,
}

pub(in crate::look) type AlphaPlane = image::ImageBuffer<image::Luma<f32>, Vec<f32>>;

pub(in crate::look) fn decode(
    bytes: &[u8],
    read_alpha: bool,
    pixel_limit: usize,
) -> anyhow::Result<(Rgb32FImage, ColorInfo, Option<AlphaPlane>)> {
    if bytes.starts_with(&[0x76, 0x2f, 0x31, 0x01]) && bytes.get(5).is_some_and(|b| b & 8 != 0) {
        return exr_deep::decode(bytes, read_alpha, pixel_limit);
    }
    let reader =
        block::read(Cursor::new(bytes), false).context("Could not read OpenEXR HDR metadata")?;
    let headers = reader.headers();
    // Offset tables are allocated for all parts, including the unselected ones.
    // Bound the aggregate before asking the decoder to read any of them.
    let chunks = headers
        .iter()
        .try_fold(0usize, |total, h| total.checked_add(h.chunk_count));
    ensure!(
        chunks.is_some_and(|n| n > 0 && n <= pixel_limit && n <= bytes.len() / 8),
        "OpenEXR exceeds the HDR chunk budget"
    );
    // Include even skipped parts in this check: a damaged selected-part
    // offset could point to a flat chunk that names a different part.
    ensure!(
        headers.iter().filter(|header| !header.deep).all(|header| {
            let max = header.max_block_pixel_size();
            max.width()
                .checked_mul(max.height())
                .and_then(|n| n.checked_mul(header.channels.bytes_per_pixel))
                .is_some_and(|n| n <= 128 * 1024 * 1024)
        }),
        "OpenEXR exceeds the HDR expanded block byte budget"
    );
    let (part, selection) = headers
        .iter()
        .enumerate()
        .filter(|(_, h)| !h.deep)
        .filter_map(|(index, h)| choose_channels(h).map(|selection| (index, selection)))
        .min_by_key(|(_, selection)| selection.rank)
        .context("OpenEXR contains no supported flat RGB or grayscale image part")?;
    ensure!(
        !read_alpha || !selection.colored_alpha,
        "OpenEXR contains per-channel opacity not representable as a single PNG alpha"
    );
    let header = &headers[part];
    let display = header.shared_attributes.display_window;
    let (width, height) = (display.size.width(), display.size.height());
    let within_budget =
        |w: usize, h: usize| w > 0 && h > 0 && w.checked_mul(h).is_some_and(|n| n <= pixel_limit);
    ensure!(
        within_budget(width, height)
            && within_budget(header.layer_size.width(), header.layer_size.height()),
        "OpenEXR exceeds the HDR preview pixel budget"
    );
    ensure!(
        (header.shared_attributes.pixel_aspect - 1.).abs() <= 0.001,
        "Native HDR preview currently requires square OpenEXR pixels"
    );
    let color = ColorInfo {
        chromaticities: header.shared_attributes.chromaticities,
        white_luminance: header.own_attributes.white_luminance,
        adopted_neutral: header.own_attributes.adopted_neutral,
    };
    let data = header.data_window();
    let offset_x = i64::from(data.position.x()) - i64::from(display.position.x());
    let offset_y = i64::from(data.position.y()) - i64::from(display.position.y());
    // Pixels outside the EXR data window are transparent black when there is
    // alpha. Initialize that padding explicitly.
    let mut alpha = selection
        .alpha
        .filter(|_| read_alpha)
        .map(|_| AlphaPlane::new(width as u32, height as u32));
    // Decode only the chosen part at full resolution, leaving mip/rip levels and
    // unrelated depth/normal layers alone. Ignore pixels outside the display window.
    let mut image = Rgb32FImage::new(width as u32, height as u32);
    let mut channel_targets = vec![None; header.channels.list.len()];
    match selection.color {
        ColorChannels::Rgb(indices) => {
            for (target, i) in indices.into_iter().enumerate() {
                channel_targets[i] = Some(target);
            }
        }
        ColorChannels::Luma(i) => channel_targets[i] = Some(3),
    }
    if let Some(alpha) = selection.alpha.filter(|_| read_alpha) {
        channel_targets[alpha] = Some(4);
    }
    let chunks = reader
        .filter_chunks(true, |_, tile, block| {
            block.layer == part && tile.is_largest_resolution_level()
        })
        .context("Could not select OpenEXR color part")?;
    let mut copied = [0usize; 5];
    let mut seen = vec![0u64; data.size.area().div_ceil(64)];
    chunks
        .decompress_sequential(true, |meta, block| {
            let invalid = || exr::error::Error::Invalid("invalid OpenEXR color block".into());
            if block.index.layer != part || block.index.level != Vec2(0, 0) {
                return Err(invalid());
            }
            let Vec2(x, y) = block.index.pixel_position;
            if x >= data.size.width() || y >= data.size.height() {
                return Err(invalid());
            }
            let index = y * data.size.width() + x;
            let bit = 1u64 << (index % 64);
            if seen[index / 64] & bit != 0 {
                return Err(invalid());
            }
            seen[index / 64] |= bit;
            let header = &meta.headers[part];
            let byte_count = block
                .index
                .pixel_size
                .area()
                .checked_mul(header.channels.bytes_per_pixel);
            if byte_count != Some(block.data.len()) {
                return Err(invalid());
            }
            for line in block.lines(&header.channels) {
                let Some(target) = channel_targets[line.location.channel] else {
                    continue;
                };
                let y = line.location.position.y() as i64 + offset_y;
                if y < 0 || y >= height as i64 {
                    continue;
                }
                let x = line.location.position.x() as i64 + offset_x;
                let start = (-x).max(0) as usize;
                let end = (width as i64 - x).clamp(0, line.location.sample_count as i64) as usize;
                if start >= end {
                    continue;
                }
                let mut put = |index: usize, value: f32| {
                    let xx = (x + index as i64) as u32;
                    let yy = y as u32;
                    match target {
                        0..=2 => image.get_pixel_mut(xx, yy).0[target] = value,
                        3 => image.get_pixel_mut(xx, yy).0 = [value; 3],
                        _ => {
                            if let Some(alpha) = alpha.as_mut() {
                                alpha.get_pixel_mut(xx, yy).0[0] = value;
                            }
                        }
                    }
                };
                match header.channels.list[line.location.channel].sample_type {
                    SampleType::F16 => {
                        for (i, value) in
                            line.read_samples::<f16>().enumerate().take(end).skip(start)
                        {
                            put(i, value?.to_f32());
                        }
                    }
                    SampleType::F32 => {
                        for (i, value) in
                            line.read_samples::<f32>().enumerate().take(end).skip(start)
                        {
                            put(i, value?);
                        }
                    }
                    SampleType::U32 => return Err(invalid()),
                }
                copied[target] += end - start;
            }
            Ok(())
        })
        .context("Could not decode OpenEXR color samples")?;
    let overlap_width = (offset_x + data.size.width() as i64).min(width as i64) - offset_x.max(0);
    let overlap_height =
        (offset_y + data.size.height() as i64).min(height as i64) - offset_y.max(0);
    let expected = overlap_width.max(0) as usize * overlap_height.max(0) as usize;
    ensure!(
        expected > 0
            && channel_targets
                .into_iter()
                .flatten()
                .all(|target| copied[target] == expected),
        "OpenEXR color samples do not cover the selected image part"
    );
    Ok((image, color, alpha))
}
