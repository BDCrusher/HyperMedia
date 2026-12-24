//! JPEG XL-independent, in-process AV1 item decode for tagged HDR AVIF.
use super::{
    File, Grid, GridTile, Header, Path, Plan, Ranges, Rgba16Image, children, exactly, lengths,
    number, probe_open, wide,
};
use anyhow::{Context, Result, ensure};
use filmcraft_codecs::video::{DecodedFrame, av1_factory};
use filmcraft_color::{Matrix, Range};
use filmcraft_frame::{Chroma, PixelData};
use filmcraft_isobmff::{Av1Config, CodecConfig, FourCc, SampleEntry};
use image::{ImageBuffer, Luma, Rgba};
use std::{
    io::{Read, Seek, SeekFrom},
    sync::Arc,
};

const ITEM_MAX_BYTES: u64 = 32 << 20;
type Gray16 = ImageBuffer<Luma<u16>, Vec<u16>>;

struct Items<'a> {
    boxes: Vec<([u8; 4], &'a [u8])>,
    names: Vec<([u8; 4], &'a [u8])>,
    ipma: &'a [u8],
}

impl<'a> Items<'a> {
    fn new(meta: &'a [u8]) -> Result<Self> {
        let boxes = children(
            meta.strip_prefix(&[0; 4])
                .context("Invalid HDR AVIF meta")?,
        )?;
        let iprp = children(exactly(&boxes, b"iprp")?)?;
        let names = children(exactly(&iprp, b"ipco")?)?;
        let ipma = exactly(&iprp, b"ipma")?;
        Ok(Self { boxes, names, ipma })
    }

    fn config(&self, id: u32, depth: u8, gray: bool) -> Result<Av1Config> {
        let slots = lengths(self.ipma, id)?;
        let props = slots
            .into_iter()
            .map(|n| {
                self.names
                    .get(n - 1)
                    .copied()
                    .context("Bad AVIF property index")
            })
            .collect::<Result<Vec<_>>>()?;
        let bytes = exactly(&props, b"av1C")?;
        ensure!(
            (4..=4096).contains(&bytes.len()) && bytes[0] == 0x81,
            "Unsupported AVIF AV1 configuration"
        );
        let cfg = Av1Config::parse(bytes)?;
        ensure!(
            cfg.monochrome == gray
                && cfg.high_bitdepth
                && cfg.twelve_bit == (depth == 12)
                && cfg.chroma_sample_position < 3,
            "AVIF AV1 configuration contradicts image layout"
        );
        Ok(cfg)
    }

    fn payload(&self, id: u32, f: &mut File, ranges: &Ranges) -> Result<Vec<u8>> {
        let mut b = exactly(&self.boxes, b"iloc")?;
        let version = number(&mut b, 4)? >> 24;
        ensure!(version <= 2, "Unsupported AVIF item location version");
        let sizes = number(&mut b, 2)? as usize;
        let (off, len, base, idx) = (
            (sizes >> 12) & 15,
            (sizes >> 8) & 15,
            (sizes >> 4) & 15,
            if version == 0 { 0 } else { sizes & 15 },
        );
        let id_width = if version == 2 { 4 } else { 2 };
        let entries = number(&mut b, id_width)?;
        ensure!(entries <= 4096, "Too many AVIF item locations");
        let mut data = None;
        for _ in 0..entries {
            let item = number(&mut b, id_width)?;
            let method = if version == 0 { 0 } else { number(&mut b, 2)? };
            let ref_index = number(&mut b, 2)?;
            let start = wide(&mut b, base)?;
            let count = number(&mut b, 2)?;
            if item == id {
                ensure!(
                    data.is_none() && (1..=64).contains(&count) && method <= 1 && ref_index == 0,
                    "Invalid native AVIF item location"
                );
                data = Some(Vec::<u8>::new());
            }
            for _ in 0..count {
                let n = wide(&mut b, idx)?;
                let offset = wide(&mut b, off)?;
                let length = wide(&mut b, len)?;
                if item != id {
                    continue;
                }
                let bytes = data.as_mut().unwrap();
                ensure!(
                    n == 0 && length != 0 && length <= ITEM_MAX_BYTES - bytes.len() as u64,
                    "Invalid or excessive native AVIF sample extent"
                );
                let first = start
                    .checked_add(offset)
                    .context("AVIF item location overflow")?;
                let end = first
                    .checked_add(length)
                    .context("AVIF item location overflow")?;
                if method == 0 {
                    ensure!(
                        ranges.iter().any(|r| first >= r.start && end <= r.end),
                        "AVIF item data outside mdat"
                    );
                    let written = bytes.len();
                    bytes.try_reserve_exact(length as usize)?;
                    bytes.resize(written + length as usize, 0);
                    f.seek(SeekFrom::Start(first))?;
                    f.read_exact(&mut bytes[written..])?;
                } else {
                    let idat = exactly(&self.boxes, b"idat")?;
                    ensure!(end <= idat.len() as u64, "AVIF item data outside idat");
                    bytes.extend_from_slice(&idat[first as usize..end as usize]);
                }
            }
        }
        ensure!(b.is_empty(), "Trailing native AVIF item locations");
        data.context("Missing native AVIF AV1 location")
    }
}

fn check_items(
    items: &Items<'_>,
    id: u32,
    grid: Option<&Grid>,
    depth: u8,
    gray: bool,
) -> Result<()> {
    if let Some(g) = grid {
        for t in &g.tiles {
            match t {
                GridTile::Derived(sub) => check_items(items, 0, Some(sub), depth, gray)?,
                GridTile::Coded { id, .. } => check_items(items, *id, None, depth, gray)?,
            }
        }
    } else {
        let _ = items.config(id, depth, gray)?;
    }
    Ok(())
}
fn eligible(items: &Items<'_>, plan: &Plan) -> Result<()> {
    check_items(
        items,
        plan.primary,
        plan.grid.as_ref(),
        plan.header.depth,
        false,
    )?;
    if let Some(a) = &plan.alpha {
        check_items(items, a.id, a.grid.as_ref(), a.depth, true)?;
    }
    Ok(())
}
pub(super) fn hint(path: &Path) -> bool {
    let Ok((plan, true, _, meta, _)) = probe_open(path) else {
        return false;
    };
    Items::new(&meta).and_then(|i| eligible(&i, &plan)).is_ok()
}

fn decode(sample: &[u8], mut cfg: Av1Config, w: u32, h: u32, depth: u8) -> Result<DecodedFrame> {
    // AVIF item data is self-contained and its single sequence header was
    // validated above. Do not pass any unneeded av1C config OBUs to the
    // decoder: they have no bearing on an item's verified layout.
    cfg.config_obus.clear();
    let entry = SampleEntry {
        format: FourCc(*b"av01"),
        data_reference_index: 1,
        codec: CodecConfig::Av1(cfg),
        video: None,
        audio: None,
        bitrate: None,
    };
    let mut decoder = av1_factory(&entry).context("Bundled AV1 decoder unavailable")??;
    let mut frames = decoder.decode(sample, 0)?;
    frames.extend(decoder.flush());
    ensure!(
        frames.len() == 1,
        "AVIF still item did not decode to exactly one displayed frame"
    );
    let frame = frames.pop().unwrap();
    ensure!(
        !frame.draft
            && frame.frame.width == w
            && frame.frame.height == h
            && matches!(&frame.frame.data,PixelData::Yuv16{bits,..} if *bits==u32::from(depth)),
        "Native AVIF decoder did not preserve source dimensions and bit depth"
    );
    Ok(frame)
}

fn sequence(mut data: &[u8]) -> Result<filmcraft_av1::SequenceHeader> {
    let mut found = None;
    for _ in 0..1024 {
        if data.is_empty() {
            return found.context("Missing AV1 sequence header in image item");
        }
        let head = number(&mut data, 1)?;
        ensure!(
            head & 0x81 == 0 && head & 2 != 0,
            "Unbounded or invalid AV1 OBU header"
        );
        if head & 4 != 0 {
            let _ = number(&mut data, 1)?;
        }
        let mut size = 0u64;
        let mut end = false;
        for shift in (0..56).step_by(7) {
            let v = u64::from(number(&mut data, 1)?);
            size |= (v & 127) << shift;
            if v < 128 {
                end = true;
                break;
            }
        }
        ensure!(end && size <= data.len() as u64, "Invalid AV1 OBU size");
        let (obu, rest) = data.split_at(size as usize);
        data = rest;
        if (head >> 3) & 15 == 1 {
            ensure!(
                found.is_none() && obu.len() <= 4096,
                "Ambiguous or excessive AV1 sequence header"
            );
            found = Some(filmcraft_av1::SequenceHeader::parse(obu)?);
        }
    }
    anyhow::bail!("Too many AVIF item OBUs")
}

fn check_sequence(
    s: &filmcraft_av1::SequenceHeader,
    cfg: &Av1Config,
    h: Header,
    gray: bool,
) -> Result<()> {
    let c = &s.color;
    ensure!(
        s.operating_points_cnt_minus_1 == 0
            && s.op_idc == 0
            && s.profile == cfg.seq_profile
            && (h.width..=8192).contains(&s.max_frame_width)
            && (h.height..=8192).contains(&s.max_frame_height)
            && u64::from(s.max_frame_width) * u64::from(s.max_frame_height) <= super::MAX_PIXELS
            && c.bit_depth == h.depth
            && c.mono_chrome == gray
            && cfg.chroma_subsampling_x == (c.subsampling_x != 0)
            && cfg.chroma_subsampling_y == (c.subsampling_y != 0)
            && cfg.chroma_sample_position == c.chroma_sample_position,
        "Unsupported or contradictory AV1 still sequence layout"
    );
    if gray {
        ensure!(c.color_range, "AV1 alpha needs full range");
    } else {
        // ISO BMFF supplies the chromaticities/transfer when an AV1 header
        // leaves them unspecified (code 2). Never silently ignore conflicts.
        let matches = |obu, tag| obu == 2 || obu == tag;
        ensure!(
            matches(c.color_primaries, h.primaries)
                && matches(c.transfer_characteristics, h.transfer)
                && matches(c.matrix_coefficients, h.matrix)
                && c.color_range == h.full,
            "AVIF codestream color contradicts nclx tags"
        );
    }
    Ok(())
}

fn sample_chroma(plane: &[u16], w: u32, h: u32, x: f32, y: f32) -> f32 {
    let x = x.clamp(0., (w - 1) as f32);
    let y = y.clamp(0., (h - 1) as f32);
    let x0 = x as u32;
    let y0 = y as u32;
    let at = |x: u32, y: u32| f32::from(plane[(y * w + x) as usize]);
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let mix = |a, b, t| a + (b - a) * t;
    mix(
        mix(at(x0, y0), at(x1, y0), x.fract()),
        mix(at(x0, y1), at(x1, y1), x.fract()),
        y.fract(),
    )
}

struct Planes {
    p: [Arc<Vec<u16>>; 3],
    sx: u32,
    sy: u32,
    cw: u32,
    ch: u32,
    chroma: Chroma,
}
fn checked_planes(f: DecodedFrame, w: u32, h: u32, depth: u8, gray: bool) -> Result<Planes> {
    let PixelData::Yuv16 {
        planes: p,
        chroma,
        alpha,
        bits,
    } = f.frame.data
    else {
        anyhow::bail!("Unexpected native AVIF plane data")
    };
    let (sx, sy) = chroma.shifts();
    let (cw, ch) = (w.div_ceil(1 << sx), h.div_ceil(1 << sy));
    let max = (1 << depth) - 1;
    ensure!(
        alpha.is_none()
            && bits == u32::from(depth)
            && p[0].len() == (w * h) as usize
            && p[0].iter().all(|&v| v <= max),
        "Invalid native AVIF luma plane"
    );
    if !gray {
        ensure!(
            p[1..]
                .iter()
                .all(|plane| plane.len() == (cw * ch) as usize && plane.iter().all(|&v| v <= max)),
            "Invalid native AVIF chroma planes"
        );
    }
    Ok(Planes {
        p,
        sx,
        sy,
        cw,
        ch,
        chroma,
    })
}

fn rgb(f: DecodedFrame, h: Header, pos: u8) -> Result<Rgba16Image> {
    let p = checked_planes(f, h.width, h.height, h.depth, false)?;
    let max = (1u32 << h.depth) as f32 - 1.;
    let scale = (1u32 << (h.depth - 8)) as f32;
    let quant = |v: f32| (v.clamp(0., 1.) * 65535.).round() as u16;
    if h.matrix == 0 {
        ensure!(
            h.full && p.chroma == Chroma::C444,
            "AVIF identity matrix requires full-range 4:4:4"
        );
        return Ok(ImageBuffer::from_fn(h.width, h.height, |x, y| {
            let i = (y * h.width + x) as usize;
            Rgba([
                quant(p.p[2][i] as f32 / max),
                quant(p.p[0][i] as f32 / max),
                quant(p.p[1][i] as f32 / max),
                u16::MAX,
            ])
        }));
    }
    let (kr, kb) = Matrix::from_code(h.matrix)
        .context("Unknown AVIF matrix")?
        .kr_kb();
    let kg = 1. - kr - kb;
    let (yb, yr, cr) = if h.full {
        (0., max, max)
    } else {
        (16. * scale, 219. * scale, 224. * scale)
    };
    let cb = (1u32 << (h.depth - 1)) as f32;
    let center_x = if p.sx == 1 && pos == 0 { 0.5 } else { 0. };
    let center_y = if p.sy == 1 && pos != 2 { 0.5 } else { 0. };
    Ok(ImageBuffer::from_fn(h.width, h.height, |x, y| {
        let i = (y * h.width + x) as usize;
        let yv = (p.p[0][i] as f32 - yb) / yr;
        let cx = (x as f32 - center_x) / (1 << p.sx) as f32;
        let cy = (y as f32 - center_y) / (1 << p.sy) as f32;
        let u = (sample_chroma(&p.p[1], p.cw, p.ch, cx, cy) - cb) / cr;
        let v = (sample_chroma(&p.p[2], p.cw, p.ch, cx, cy) - cb) / cr;
        let r = yv + 2. * (1. - kr) * v;
        let b = yv + 2. * (1. - kb) * u;
        let g = (yv - kr * r - kb * b) / kg;
        Rgba([quant(r), quant(g), quant(b), u16::MAX])
    }))
}

fn gray(f: DecodedFrame, w: u32, h: u32, depth: u8) -> Result<Gray16> {
    ensure!(
        f.frame.color.range == Range::Full,
        "AVIF alpha must use full range"
    );
    let p = checked_planes(f, w, h, depth, true)?;
    let max = (1u32 << depth) - 1;
    Ok(ImageBuffer::from_fn(w, h, |x, y| {
        let v = u32::from(p.p[0][(y * w + x) as usize]);
        Luma([((v * 65535 + max / 2) / max) as u16])
    }))
}

fn grid_image<P: image::Pixel<Subpixel = u16> + 'static>(
    grid: &Grid,
    fn_tile: &mut impl FnMut(u32, u32, u32) -> Result<ImageBuffer<P, Vec<u16>>>,
) -> Result<ImageBuffer<P, Vec<u16>>> {
    let mut out = ImageBuffer::new(grid.width, grid.height);
    for (i, t) in grid.tiles.iter().enumerate() {
        let tile = match t {
            GridTile::Derived(sub) => grid_image(sub, fn_tile)?,
            GridTile::Coded { id, width, height } => fn_tile(*id, *width, *height)?,
        };
        let x0 = (i as u32 % grid.cols) * tile.width();
        let y0 = (i as u32 / grid.cols) * tile.height();
        for y in 0..tile.height().min(grid.height - y0) {
            for x in 0..tile.width().min(grid.width - x0) {
                out.put_pixel(x0 + x, y0 + y, *tile.get_pixel(x, y));
            }
        }
    }
    Ok(out)
}

pub(super) fn read(f: &mut File, meta: &[u8], ranges: &Ranges, plan: &Plan) -> Result<Rgba16Image> {
    let items = Items::new(meta)?;
    eligible(&items, plan)?;
    let h = plan.header;
    let mut color_tile = |id, w, hg| -> Result<Rgba16Image> {
        let cfg = items.config(id, h.depth, false)?;
        let pos = cfg.chroma_sample_position;
        let bytes = items.payload(id, f, ranges)?;
        let coded = sequence(&bytes)?;
        check_sequence(
            &coded,
            &cfg,
            Header {
                width: w,
                height: hg,
                ..h
            },
            false,
        )?;
        let f = decode(&bytes, cfg, w, hg, h.depth)?;
        rgb(
            f,
            Header {
                width: w,
                height: hg,
                ..h
            },
            pos,
        )
    };
    let mut color = if let Some(g) = &plan.grid {
        grid_image(g, &mut color_tile)?
    } else {
        color_tile(plan.primary, h.width, h.height)?
    };
    if let Some(a) = &plan.alpha {
        let mut alpha_tile = |id, w, hg| -> Result<Gray16> {
            let cfg = items.config(id, a.depth, true)?;
            let bytes = items.payload(id, f, ranges)?;
            let coded = sequence(&bytes)?;
            check_sequence(
                &coded,
                &cfg,
                Header {
                    width: w,
                    height: hg,
                    depth: a.depth,
                    ..h
                },
                true,
            )?;
            let f = decode(&bytes, cfg, w, hg, a.depth)?;
            gray(f, w, hg, a.depth)
        };
        let alpha = if let Some(g) = &a.grid {
            grid_image(g, &mut alpha_tile)?
        } else {
            alpha_tile(a.id, h.width, h.height)?
        };
        for (color, alpha) in color.pixels_mut().zip(alpha.pixels()) {
            color.0[3] = alpha.0[0];
            if a.premultiplied {
                crate::look::prem_alpha::straighten(&mut color.0, h.depth)?;
            }
        }
    }
    Ok(h.geometry.apply(color))
}
