//! Bounded OpenEXR deep-sample reader and scene-linear flattening.
use super::{AlphaPlane, ColorChannels, ColorInfo, Selection, channel, choose_channels};
use anyhow::{Context, Result, bail, ensure};
use exr::{
    compression::Compression,
    io::{PeekRead, Tracking},
    math::Vec2,
    meta::{BlockDescription, Requirements, attribute::SampleType, header::Header},
    prelude::f16,
};
use image::{Luma, Rgb, Rgb32FImage};
use std::{
    borrow::Cow,
    io::{Cursor, Read},
};

const MAX_HEADER: usize = 4 * 1024 * 1024;
const MAX_CHUNK_BYTES: usize = 64 * 1024 * 1024;
const MAX_TOTAL_SAMPLES: usize = 32 * 1024 * 1024;
const MAX_PIXEL_SAMPLES: usize = 4096;
const MAX_OVERLAP_SAMPLES: usize = 128;
const MAX_OVERLAP_WORK: usize = 16 * 1024 * 1024;

fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (a, b) = input
        .split_at_checked(n)
        .context("Truncated deep OpenEXR data")?;
    *input = b;
    Ok(a)
}
fn read_i32(input: &mut &[u8]) -> Result<i32> {
    Ok(i32::from_le_bytes(take(input, 4)?.try_into()?))
}
fn read_size(input: &mut &[u8]) -> Result<usize> {
    Ok(usize::try_from(u64::from_le_bytes(
        take(input, 8)?.try_into()?,
    ))?)
}

// Bound the unvalidated upstream header reader before handing it any bytes.
fn preflight(mut input: &[u8], multipart: bool) -> Result<usize> {
    let initial = input.len();
    let mut parts = 0;
    let skip_text = |input: &mut &[u8]| -> Result<usize> {
        let i = input
            .iter()
            .take(256)
            .position(|&b| b == 0)
            .context("Invalid deep EXR attribute name")?;
        take(input, i + 1)?;
        Ok(i)
    };
    loop {
        if multipart && input.first() == Some(&0) {
            take(&mut input, 1)?;
            return Ok(initial - input.len());
        }
        parts += 1;
        ensure!(parts <= 32, "Too many deep EXR parts");
        let mut attrs = 0;
        loop {
            ensure!(
                initial - input.len() <= MAX_HEADER,
                "Deep EXR header exceeds budget"
            );
            let name = input;
            let len = skip_text(&mut input)?;
            if len == 0 {
                break;
            }
            attrs += 1;
            ensure!(attrs <= 256, "Too many deep EXR part attributes");
            ensure!(
                skip_text(&mut input)? > 0,
                "Missing deep EXR attribute type"
            );
            let n = usize::try_from(read_i32(&mut input)?)?;
            ensure!(
                n <= MAX_HEADER && (initial - input.len()).saturating_add(n) <= MAX_HEADER,
                "Deep EXR attribute exceeds budget"
            );
            let val = take(&mut input, n)?;
            if &name[..len] == b"tiles" {
                let mut v = val;
                let x = read_i32(&mut v)?;
                let y = read_i32(&mut v)?;
                ensure!(
                    (1..=1_048_576).contains(&x) && (1..=1_048_576).contains(&y),
                    "Invalid deep EXR tile dimensions"
                );
            }
            if matches!(&name[..len], b"dataWindow" | b"displayWindow") {
                let mut v = val;
                let x0 = i64::from(read_i32(&mut v)?);
                let y0 = i64::from(read_i32(&mut v)?);
                let x1 = i64::from(read_i32(&mut v)?);
                let y1 = i64::from(read_i32(&mut v)?);
                ensure!(
                    (0..1_048_576).contains(&(x1 - x0)) && (0..1_048_576).contains(&(y1 - y0)),
                    "Deep EXR dimensions are outside parser bounds"
                );
            }
        }
        if !multipart {
            return Ok(initial - input.len());
        }
    }
}

fn expand(input: &[u8], expected: usize, compression: Compression) -> Result<Cow<'_, [u8]>> {
    ensure!(
        expected <= MAX_CHUNK_BYTES && input.len() <= expected,
        "Invalid deep OpenEXR compressed block size"
    );
    if input.len() == expected {
        return Ok(Cow::Borrowed(input));
    }
    let mut output = match compression {
        Compression::RLE => {
            let mut next = input;
            let mut out = Vec::with_capacity(expected.min(8192));
            while !next.is_empty() {
                let n = take(&mut next, 1)?[0] as i8;
                let count = if n < 0 {
                    (-i16::from(n)) as usize
                } else {
                    n as usize + 1
                };
                ensure!(
                    count <= expected - out.len(),
                    "Deep EXR RLE exceeds declared size"
                );
                if n < 0 {
                    out.extend_from_slice(take(&mut next, count)?);
                } else {
                    out.resize(out.len() + count, take(&mut next, 1)?[0]);
                }
            }
            out
        }
        Compression::ZIP1 | Compression::ZIP16 => {
            let mut out = Vec::with_capacity(expected.min(8192));
            let mut dec = flate2::bufread::ZlibDecoder::new(input);
            (&mut dec).take(expected as u64 + 1).read_to_end(&mut out)?;
            ensure!(
                dec.total_in() == input.len() as u64,
                "Trailing data in deep EXR ZIP block"
            );
            out
        }
        _ => bail!("Unsupported deep EXR compression"),
    };
    ensure!(
        output.len() == expected,
        "Deep EXR block has incorrect expanded size"
    );
    for i in 1..output.len() {
        output[i] = output[i].wrapping_add(output[i - 1]).wrapping_sub(128);
    }
    let mut ordered = vec![0; expected];
    let half = expected.div_ceil(2);
    for i in 0..expected {
        ordered[i] = output[if i % 2 == 0 { i / 2 } else { half + i / 2 }];
    }
    Ok(Cow::Owned(ordered))
}

#[derive(Clone, Copy, Default)]
struct Sample {
    z: f32,
    back: f32,
    rgba: [f64; 4],
}

fn over(out: &mut [f64; 4], rgba: [f64; 4]) {
    let transmit = 1. - out[3];
    for i in 0..4 {
        out[i] += transmit * rgba[i];
    }
}

// Combine samples occupying an identical point or segment. Work in optical
// depth to avoid order-dependent results for overlapping participating media.
fn merge(samples: impl Iterator<Item = (Sample, f64)>) -> [f64; 4] {
    let mut depth = 0.;
    let mut rgb = [0.; 3];
    let mut solid = [0.; 3];
    let mut solid_count = 0;
    for (s, frac) in samples {
        let a = s.rgba[3];
        if a == 1. {
            solid_count += 1;
            for i in 0..3 {
                solid[i] += s.rgba[i];
            }
            continue;
        }
        let d = -(-a).ln_1p() * frac;
        depth += d;
        let scale = if a == 0. { frac } else { d / a };
        for i in 0..3 {
            rgb[i] += scale * s.rgba[i];
        }
    }
    if solid_count != 0 {
        return [
            solid[0] / solid_count as f64,
            solid[1] / solid_count as f64,
            solid[2] / solid_count as f64,
            1.,
        ];
    }
    let a = -(-depth).exp_m1();
    let gain = if depth == 0. { 1. } else { a / depth };
    [rgb[0] * gain, rgb[1] * gain, rgb[2] * gain, a]
}

fn flatten(samples: &mut [Sample], overlap_work: &mut usize) -> Result<[f64; 4]> {
    for s in samples.iter_mut() {
        ensure!(
            s.z.is_finite()
                && s.back.is_finite()
                && s.rgba.iter().all(|v| v.is_finite())
                && (0.0..=1.0).contains(&s.rgba[3]),
            "Invalid deep EXR depth, color, or opacity sample"
        );
        s.back = s.back.max(s.z);
    }
    samples.sort_by(|a, b| a.z.total_cmp(&b.z).then_with(|| a.back.total_cmp(&b.back)));
    let mut out = [0.; 4];
    if samples.windows(2).all(|p| {
        p[0].back <= p[1].z && !(p[0].z == p[0].back && p[1].z == p[1].back && p[0].z == p[1].z)
    }) {
        for s in samples {
            over(&mut out, s.rgba);
        }
        return Ok(out);
    }
    ensure!(
        samples.len() <= MAX_OVERLAP_SAMPLES,
        "Overlapping deep EXR pixel exceeds sample budget"
    );
    *overlap_work = overlap_work.saturating_add(samples.len() * samples.len());
    ensure!(
        *overlap_work <= MAX_OVERLAP_WORK,
        "Deep EXR overlap computation exceeds work budget"
    );
    let mut edges = Vec::with_capacity(samples.len() * 2);
    edges.extend(samples.iter().flat_map(|s| [s.z, s.back]));
    edges.sort_by(f32::total_cmp);
    edges.dedup();
    for (i, &z) in edges.iter().enumerate() {
        if out[3] >= 1. {
            break;
        }
        over(
            &mut out,
            merge(
                samples
                    .iter()
                    .copied()
                    .filter(|s| s.z == z && s.back == z)
                    .map(|s| (s, 1.)),
            ),
        );
        if let Some(&next) = edges.get(i + 1) {
            over(
                &mut out,
                merge(
                    samples
                        .iter()
                        .copied()
                        .filter(|s| s.z <= z && s.back >= next && s.back > s.z)
                        .map(|s| {
                            (
                                s,
                                (f64::from(next) - f64::from(z))
                                    / (f64::from(s.back) - f64::from(s.z)),
                            )
                        }),
                ),
            );
        }
    }
    Ok(out)
}

fn get_samples(
    row: &[u8],
    size: SampleType,
    start: usize,
    count: usize,
) -> Result<impl Iterator<Item = f32> + '_> {
    let stride = size.bytes_per_sample();
    let first = start * stride;
    let data = row
        .get(first..first + count * stride)
        .context("Truncated deep EXR channel")?;
    Ok(data.chunks_exact(stride).map(move |v| match size {
        SampleType::F16 => f16::from_bits(u16::from_le_bytes([v[0], v[1]])).to_f32(),
        SampleType::F32 => f32::from_le_bytes([v[0], v[1], v[2], v[3]]),
        SampleType::U32 => 0.,
    }))
}

fn select<'a>(headers: &'a [Header]) -> Result<(usize, &'a Header, Selection)> {
    // Prefer a deep beauty part over auxiliary depth or masks. If multiple
    // views have equally ranked color, display the first matching file part.
    headers
        .iter()
        .enumerate()
        .filter(|(_, h)| h.deep)
        .filter_map(|(i, h)| choose_channels(h).map(|s| (i, h, s)))
        .min_by_key(|(_, _, s)| s.rank)
        .context("No deep OpenEXR RGB or luminance image part found")
}

pub(super) fn decode(
    bytes: &[u8],
    read_alpha: bool,
    pixel_limit: usize,
) -> Result<(Rgb32FImage, ColorInfo, Option<AlphaPlane>)> {
    let mut cursor = PeekRead::new(Tracking::new(Cursor::new(bytes)));
    let mut magic = [0; 4];
    cursor.read_exact(&mut magic)?;
    ensure!(
        magic == [0x76, 0x2f, 0x31, 0x01],
        "Invalid OpenEXR signature"
    );
    let req = Requirements::read(&mut cursor)?;
    req.validate()?;
    ensure!(req.has_deep_data, "Not a deep OpenEXR image");
    let header_len = preflight(&bytes[8..], req.has_multiple_layers)?;
    let headers = Header::read_all(&mut cursor, &req, false)?;
    ensure!(
        cursor.byte_position() == 8 + header_len,
        "Unexpected deep EXR header boundary"
    );
    let (part, h, selection) = select(&headers)?;
    ensure!(
        h.deep_data_version == Some(1),
        "Unsupported deep OpenEXR sample version"
    );
    ensure!(
        matches!(
            h.compression,
            Compression::Uncompressed | Compression::RLE | Compression::ZIP1 | Compression::ZIP16
        ),
        "Unsupported deep OpenEXR compression"
    );
    ensure!(
        !selection.colored_alpha,
        "Deep EXR per-channel opacity cannot be accurately flattened"
    );
    let win = h.shared_attributes.display_window;
    let Vec2(w, height) = win.size;
    let pixel_budget = |p: Vec2<usize>| {
        p.x() > 0 && p.y() > 0 && p.x().checked_mul(p.y()).is_some_and(|n| n <= pixel_limit)
    };
    ensure!(
        pixel_budget(win.size) && pixel_budget(h.layer_size),
        "Deep OpenEXR exceeds the pixel budget"
    );
    ensure!(
        (h.shared_attributes.pixel_aspect - 1.).abs() <= 0.001,
        "Deep OpenEXR requires square pixels"
    );
    ensure!(
        h.channels.list.len() <= 256,
        "Deep OpenEXR exceeds per-part channel budget"
    );
    let color = ColorInfo {
        chromaticities: h.shared_attributes.chromaticities,
        white_luminance: h.own_attributes.white_luminance,
        adopted_neutral: h.own_attributes.adopted_neutral,
    };
    let rgb_sources = match selection.color {
        ColorChannels::Rgb(indices) => [Some(indices[0]), Some(indices[1]), Some(indices[2])],
        ColorChannels::Luma(i) => [Some(i), None, None],
    };
    let first = h.channels.list[rgb_sources[0].unwrap()].name.as_slice();
    let prefix = first
        .iter()
        .rposition(|&b| b == b'.')
        .map_or(&[][..], |i| &first[..=i]);
    let peer = |n: &[u8]| {
        let mut name = prefix.to_vec();
        name.extend_from_slice(n);
        channel(h, &name).or_else(|| channel(h, n))
    };
    let channels = [
        rgb_sources[0],
        rgb_sources[1],
        rgb_sources[2],
        selection.alpha.or_else(|| peer(b"A")),
        peer(b"Z"),
        peer(b"ZBack"),
    ];
    ensure!(
        channels[3].is_some() && channels[4].is_some(),
        "Deep OpenEXR needs both opacity A and front depth Z"
    );
    ensure!(
        channels.iter().flatten().all(|&i| matches!(
            h.channels.list[i].sample_type,
            SampleType::F16 | SampleType::F32
        )),
        "Deep OpenEXR color, opacity, and depth must use float samples"
    );
    let header_end = cursor.byte_position();
    let chunks_start = headers
        .iter()
        .try_fold(header_end, |acc, h| {
            acc.checked_add(h.chunk_count.checked_mul(8)?)
        })
        .filter(|&n| n <= bytes.len())
        .context("Truncated deep EXR chunk-offset tables")?;
    let table_start = header_end
        + headers[..part]
            .iter()
            .map(|h| h.chunk_count * 8)
            .sum::<usize>();
    let mut table = &bytes[table_start..table_start + h.chunk_count * 8];
    ensure!(
        h.chunk_count > 0 && h.chunk_count <= pixel_limit,
        "Deep EXR chunk count exceeds budget"
    );
    let offset_x = i64::from(h.own_attributes.layer_position.x()) - i64::from(win.position.x());
    let offset_y = i64::from(h.own_attributes.layer_position.y()) - i64::from(win.position.y());
    let mut rgb = Rgb32FImage::new(w as u32, height as u32);
    let mut alpha = read_alpha.then(|| AlphaPlane::new(w as u32, height as u32));
    let mut total_samples = 0usize;
    let mut overlap = 0;
    let mut scratch = Vec::<Sample>::new();
    for tile in h.blocks_increasing_y_order() {
        let offset = read_size(&mut table)?;
        ensure!(
            offset >= chunks_start,
            "Deep EXR chunk points into its headers"
        );
        if !tile.location.is_largest_resolution_level() {
            continue;
        }
        let bounds = h.get_absolute_block_pixel_coordinates(tile.location)?;
        let mut chunk = bytes
            .get(offset..)
            .context("Deep EXR chunk points outside the file")?;
        if req.has_multiple_layers {
            ensure!(
                usize::try_from(read_i32(&mut chunk)?)? == part,
                "Deep EXR chunk belongs to the wrong part"
            );
        }
        if let BlockDescription::Tiles(_) = h.blocks {
            let expected = [
                tile.location.tile_index.x(),
                tile.location.tile_index.y(),
                tile.location.level_index.x(),
                tile.location.level_index.y(),
            ];
            for v in expected {
                ensure!(
                    usize::try_from(read_i32(&mut chunk)?)? == v,
                    "Deep EXR tile offset points to wrong tile"
                );
            }
        } else {
            ensure!(
                i64::from(read_i32(&mut chunk)?)
                    == i64::from(h.own_attributes.layer_position.y())
                        + i64::from(bounds.position.y()),
                "Deep EXR scanline offset points to wrong row"
            );
        }
        let count_size = read_size(&mut chunk)?;
        let data_size = read_size(&mut chunk)?;
        let raw_size = read_size(&mut chunk)?;
        let (bw, bh) = (bounds.size.width(), bounds.size.height());
        let expected_count = bw
            .checked_mul(bh)
            .and_then(|n| n.checked_mul(4))
            .context("Deep EXR count table overflows")?;
        // With no compression, OpenEXR writes a full-sized edge count buffer. Entries
        // for actual pixels are tightly packed at the start (clipped width).
        // The unused tail can contain stale data and must not be interpreted.
        let storage_count = match h.blocks {
            BlockDescription::Tiles(tiles) if h.compression == Compression::Uncompressed => tiles
                .tile_size
                .width()
                .checked_mul(tiles.tile_size.height())
                .and_then(|n| n.checked_mul(4))
                .context("Deep EXR tile count table overflows")?,
            _ => expected_count,
        };
        let owned_counts = expand(take(&mut chunk, count_size)?, storage_count, h.compression)?;
        let counts = owned_counts
            .get(..expected_count)
            .context("Truncated deep EXR edge tile counts")?;
        let packed = take(&mut chunk, data_size)?;
        let mut sum = 0usize;
        for row in counts.chunks_exact(bw * 4) {
            let mut previous = 0;
            let mut row = row;
            while !row.is_empty() {
                let n = usize::try_from(read_i32(&mut row)?)?;
                ensure!(
                    n >= previous && n - previous <= MAX_PIXEL_SAMPLES,
                    "Invalid or over-budget deep EXR pixel sample count"
                );
                previous = n;
            }
            sum = sum
                .checked_add(previous)
                .context("Deep EXR sample count exceeds budget")?;
        }
        total_samples = total_samples.saturating_add(sum);
        ensure!(
            total_samples <= MAX_TOTAL_SAMPLES,
            "Deep OpenEXR exceeds total sample budget"
        );
        ensure!(
            sum.checked_mul(h.channels.bytes_per_pixel) == Some(raw_size),
            "Deep EXR sample byte count disagrees with count table"
        );
        let pixels = expand(packed, raw_size, h.compression)?;
        let mut pixels = pixels.as_ref();
        for (y, count_row) in counts.chunks_exact(bw * 4).enumerate() {
            let n = usize::try_from(i32::from_le_bytes(
                count_row[count_row.len() - 4..].try_into()?,
            ))?;
            let mut rows = [&[][..]; 6];
            for (i, c) in h.channels.list.iter().enumerate() {
                let row = take(&mut pixels, n * c.sample_type.bytes_per_sample())?;
                for (index, channel) in channels.iter().enumerate() {
                    if *channel == Some(i) {
                        rows[index] = row;
                    }
                }
            }
            let py = offset_y + i64::from(bounds.position.y()) + y as i64;
            if !(0..height as i64).contains(&py) {
                continue;
            }
            let mut start = 0;
            let mut count_row = count_row;
            for x in 0..bw {
                let end = usize::try_from(read_i32(&mut count_row)?)?;
                let count = end - start;
                let px = offset_x + i64::from(bounds.position.x()) + x as i64;
                if count != 0 && (0..w as i64).contains(&px) {
                    scratch.clear();
                    scratch.resize(count, Sample::default());
                    for (target, index) in channels.iter().enumerate() {
                        if let Some(ci) = index {
                            let stream = get_samples(
                                rows[target],
                                h.channels.list[*ci].sample_type,
                                start,
                                count,
                            )?;
                            for (sample, v) in scratch.iter_mut().zip(stream) {
                                match target {
                                    0..=3 => sample.rgba[target] = f64::from(v),
                                    4 => sample.z = v,
                                    _ => sample.back = v,
                                }
                            }
                        }
                    }
                    for sample in &mut scratch {
                        if channels[1].is_none() {
                            sample.rgba[1] = sample.rgba[0];
                            sample.rgba[2] = sample.rgba[0];
                        }
                        if channels[5].is_none() {
                            sample.back = sample.z;
                        }
                    }
                    let flat = flatten(&mut scratch, &mut overlap)?;
                    rgb.put_pixel(
                        px as u32,
                        py as u32,
                        Rgb([flat[0] as f32, flat[1] as f32, flat[2] as f32]),
                    );
                    if let Some(a) = &mut alpha {
                        a.put_pixel(px as u32, py as u32, Luma([flat[3].clamp(0., 1.) as f32]));
                    }
                }
                start = end;
            }
        }
        ensure!(pixels.is_empty(), "Trailing deep EXR samples in chunk");
    }
    ensure!(
        table.is_empty(),
        "Deep EXR chunk-offset table count does not match part layout"
    );
    Ok((rgb, color, alpha))
}
