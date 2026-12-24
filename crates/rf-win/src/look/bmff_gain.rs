//! ISO 21496-1 and Apple HEIF/AVIF gain maps, including tiled derived items.
use super::{
    gain_map::{Map, apple_map_metadata, iso_bmff_map, pq16},
    hdr_avif::{
        self, Geometry, Rgba16Image, children, exactly, ffmpeg_path, grid_extent, grid_ids,
        lengths, local,
    },
};
use anyhow::{Context, Result, bail, ensure};
use moxcms::{ColorProfile, Matrix3d};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

const PIXELS: u64 = 24_000_000;

#[derive(Clone, Copy)]
struct Plane {
    id: u32,
    w: u32,
    h: u32,
    depth: u8,
    channels: u8,
    matrix: u8,
    full: bool,
    primaries: u8,
    transfer: u8,
    inferred: bool,
}
struct Raster {
    plane: Plane,
    dimensions: (u32, u32),
    layout: TileLayout,
    geometry: Geometry,
}

enum TileLayout {
    Leaf(Plane),
    Grid {
        cols: u32,
        w: u32,
        h: u32,
        tw: u32,
        th: u32,
        children: Vec<TileLayout>,
    },
}

type BoxList<'a> = [([u8; 4], &'a [u8])];

struct LayoutParser<'a, 'meta> {
    items: &'a std::collections::BTreeMap<u32, [u8; 4]>,
    boxes: &'a BoxList<'meta>,
    defs: &'a BoxList<'meta>,
    associations: &'meta [u8],
    codec: [u8; 4],
    root_props: &'a BoxList<'meta>,
    alpha: bool,
    opacity_aux_names: [&'static [u8]; 2],
    file: &'a mut File,
    file_len: u64,
    stack: Vec<u32>,
    nodes: u32,
    leaves: u32,
    area: u64,
}

impl LayoutParser<'_, '_> {
    fn parse(&mut self, plane: Plane) -> Result<TileLayout> {
        self.nodes += 1;
        self.area += u64::from(plane.w) * u64::from(plane.h);
        ensure!(
            self.nodes <= 128 && self.area <= 72_000_000 && self.stack.len() < 6,
            "Gain-map tile expansion exceeds its resource budget"
        );
        ensure!(
            !self.stack.contains(&plane.id),
            "Cycle in gain-map tile derivation"
        );
        let typ = self
            .items
            .get(&plane.id)
            .context("Missing gain-map tile item")?;
        if typ == &self.codec {
            self.leaves += 1;
            ensure!(self.leaves <= 64, "Too many coded gain-map tiles");
            return Ok(TileLayout::Leaf(plane));
        }
        ensure!(typ == b"grid", "Unsupported gain-map derived tile type");
        let [rows, cols, w, h] = grid_extent(self.boxes, plane.id, self.file, self.file_len)?;
        ensure!(
            (w, h) == (plane.w, plane.h) && rows > 0 && cols > 0 && rows * cols <= 64,
            "Unsupported gain-map grid geometry"
        );
        let ids = grid_ids(self.boxes, plane.id, rows * cols)?;
        self.stack.push(plane.id);
        let mut expected = None;
        let mut children = Vec::new();
        for id in ids {
            let p = lengths(self.associations, id)?
                .into_iter()
                .map(|i| {
                    self.defs
                        .get(i - 1)
                        .copied()
                        .context("Invalid gain-map tile property")
                })
                .collect::<Result<Vec<_>>>()?;
            let mut size = exactly(&p, b"ispe")?;
            ensure!(full(&mut size)? == 0, "Unknown gain-map tile size version");
            let (tw, th) = (n(&mut size, 4)? as u32, n(&mut size, 4)? as u32);
            ensure!(
                size.is_empty()
                    && (1..=8192).contains(&tw)
                    && (1..=8192).contains(&th)
                    && u64::from(tw) * u64::from(th) <= PIXELS
                    && expected.is_none_or(|s| s == (tw, th)),
                "Gain-map tiles have mixed geometry"
            );
            ensure!(
                (cols - 1) * tw < w && cols * tw >= w && (rows - 1) * th < h && rows * th >= h,
                "Gain-map tiles do not cover declared raster"
            );
            expected = Some((tw, th));
            let geom = p
                .iter()
                .filter(|(key, v)| {
                    !self.alpha
                        || key != b"auxC"
                        || !v
                            .strip_prefix(&[0; 4])
                            .is_some_and(|id| self.opacity_aux_names.contains(&id))
                })
                .copied()
                .collect::<Vec<_>>();
            ensure!(
                !p.iter()
                    .any(|(k, _)| matches!(k, b"lsel" | b"a1lx" | b"a1op" | b"pasp"))
                    && Geometry::parse(&geom, tw, th)? == Geometry::default(),
                "Gain-map grid tile has unsupported transformations"
            );
            for (_, c) in p.iter().filter(|(k, _)| k == b"colr") {
                ensure!(
                    self.root_props.iter().any(|(k, v)| k == b"colr" && c == v),
                    "Gain-map grid tile uses conflicting color metadata"
                );
            }
            children.push(self.parse(Plane {
                id,
                w: tw,
                h: th,
                ..plane
            })?);
        }
        self.stack.pop();
        let (tw, th) = expected.context("Empty gain-map grid")?;
        Ok(TileLayout::Grid {
            cols,
            w,
            h,
            tw,
            th,
            children,
        })
    }
}

struct Desc {
    base: Raster,
    gain: Raster,
    alpha: Option<Raster>,
    premultiplied: bool,
    base_icc: Option<ColorProfile>,
    map: Map,
    to_work: Option<[[f64; 3]; 3]>,
    to_2020: [[f64; 3]; 3],
    to_srgb: [[f64; 3]; 3],
    hdr_base: bool,
}

fn take<'a>(b: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (v, tail) = b
        .split_at_checked(n)
        .context("Truncated gain-map container")?;
    *b = tail;
    Ok(v)
}
fn n(b: &mut &[u8], width: usize) -> Result<u64> {
    ensure!(width <= 8, "Invalid item offset width");
    Ok(take(b, width)?
        .iter()
        .fold(0, |v, &x| (v << 8) | u64::from(x)))
}
fn full(b: &mut &[u8]) -> Result<u8> {
    let v = n(b, 1)? as u8;
    ensure!(n(b, 3)? == 0, "Unexpected gain-map box flags");
    Ok(v)
}

fn payload(
    f: &mut File,
    file_len: u64,
    boxes: &[([u8; 4], &[u8])],
    item: u32,
    cap: usize,
) -> Result<Vec<u8>> {
    let mut b = exactly(boxes, b"iloc")?;
    let version = full(&mut b)?;
    ensure!(version <= 2, "Unknown item-location version");
    let a = n(&mut b, 1)? as usize;
    let c = n(&mut b, 1)? as usize;
    let (ow, lw, bw, iw) = (a >> 4, a & 15, c >> 4, c & 15);
    ensure!(version != 0 || iw == 0, "Unexpected item location index");
    let idw = if version == 2 { 4 } else { 2 };
    let count = n(&mut b, idw)?;
    ensure!(count <= 4096, "Too many image locations");
    let mut data = None;
    for _ in 0..count {
        let id = n(&mut b, idw)? as u32;
        let method = if version == 0 { 0 } else { n(&mut b, 2)? };
        let reference = n(&mut b, 2)?;
        let origin = n(&mut b, bw)?;
        let count = n(&mut b, 2)?;
        ensure!(count <= 1024, "Too many item extents");
        if id == item {
            ensure!(
                data.is_none() && reference == 0 && method <= 1 && count > 0 && count <= 8,
                "Unsupported tone-map item location"
            );
            data = Some(Vec::new());
        }
        for _ in 0..count {
            let index = n(&mut b, iw)?;
            let off = origin
                .checked_add(n(&mut b, ow)?)
                .context("Item offset overflow")?;
            let len = n(&mut b, lw)?;
            if id == item {
                let dst = data.as_mut().unwrap();
                ensure!(
                    index == 0 && (1..=(cap - dst.len()) as u64).contains(&len),
                    "Invalid tone-map metadata length"
                );
                let end = off.checked_add(len).context("Item extent overflow")?;
                if method == 1 {
                    let idat = exactly(boxes, b"idat")?;
                    ensure!(end <= idat.len() as u64, "Tone-map extent outside idat");
                    dst.extend_from_slice(&idat[off as usize..end as usize]);
                } else {
                    ensure!(end <= file_len, "Tone-map extent outside file");
                    f.seek(SeekFrom::Start(off))?;
                    let start = dst.len();
                    dst.resize(start + len as usize, 0);
                    f.read_exact(&mut dst[start..])?;
                }
            }
        }
    }
    ensure!(b.is_empty(), "Unexpected item-location data");
    data.context("Tone-map item has no location")
}

fn gamut_basis(p: u8) -> Result<Matrix3d> {
    Ok(match p {
        1 => ColorProfile::new_srgb(),
        9 => ColorProfile::new_bt2020(),
        12 => ColorProfile::new_display_p3(),
        _ => bail!("Unsupported gain-map primaries"),
    }
    .colorant_matrix())
}

fn probe(path: &Path) -> Result<Desc> {
    ensure!(local(path), "Gain maps require a local image");
    let mut f = File::open(path)?;
    let size = f.metadata()?.len();
    ensure!((8..=64 << 20).contains(&size), "Invalid gain-map file size");
    let (mut tmap, mut codec, mut meta) = (false, None, None);
    let mut off = 0;
    for _ in 0..1024 {
        if off == size {
            break;
        }
        let mut h = [0; 8];
        f.read_exact(&mut h)?;
        let len = u32::from_be_bytes(h[..4].try_into()?) as u64;
        let (len, head) = match len {
            0 => (size - off, 8),
            1 => {
                let mut ext = [0; 8];
                f.read_exact(&mut ext)?;
                (u64::from_be_bytes(ext), 16)
            }
            v => (v, 8),
        };
        ensure!(
            (head..=size - off).contains(&len),
            "Invalid gain-map file box"
        );
        match &h[4..] {
            b"ftyp" => {
                ensure!(
                    off == 0 && (8..=4096).contains(&(len - head)) && (len - head) % 4 == 0,
                    "Invalid gain-map file type"
                );
                let mut v = vec![0; (len - head) as usize];
                f.read_exact(&mut v)?;
                let brands = v[..4]
                    .chunks_exact(4)
                    .chain(v[8..].chunks_exact(4))
                    .collect::<Vec<_>>();
                ensure!(
                    !brands
                        .iter()
                        .any(|x| matches!(*x, b"avis" | b"msf1" | b"hevc" | b"hevx")),
                    "Sequences cannot use still gain-map reconstruction"
                );
                tmap = brands.contains(&b"tmap".as_slice());

                codec = if brands.contains(&b"avif".as_slice()) {
                    Some(*b"av01")
                } else if brands
                    .iter()
                    .any(|x| matches!(*x, b"heic" | b"heix" | b"mif1"))
                {
                    Some(*b"hvc1")
                } else {
                    None
                };
            }
            b"meta" => {
                ensure!(
                    meta.is_none() && (8..=4 << 20).contains(&(len - head)),
                    "Invalid gain-map metadata box size"
                );
                let mut v = vec![0; (len - head) as usize];
                f.read_exact(&mut v)?;
                meta = Some(v);
            }
            b"moov" => bail!("Mixed sequences and stills are not supported"),
            _ => {}
        }
        off += len;
        f.seek(SeekFrom::Start(off))?;
    }
    ensure!(
        off == size && (tmap || codec == Some(*b"hvc1")),
        "No supported gain-map still container"
    );
    let codec = codec.context("Unknown gain-map base codec")?;
    let raw = meta.context("Missing gain-map container metadata")?;
    let boxes = children(
        raw.strip_prefix(&[0; 4])
            .context("Unknown gain-map metadata version")?,
    )?;
    let mut pitm = exactly(&boxes, b"pitm")?;
    let base_id = match full(&mut pitm)? {
        0 => n(&mut pitm, 2)?,
        1 => n(&mut pitm, 4)?,
        _ => bail!("Unknown primary item version"),
    } as u32;
    ensure!(base_id != 0 && pitm.is_empty(), "Invalid primary item ID");
    let mut iinf = exactly(&boxes, b"iinf")?;
    let width = match full(&mut iinf)? {
        0 => 2,
        1 => 4,
        _ => bail!("Unknown item table version"),
    };
    let count = n(&mut iinf, width)?;
    let items = children(iinf)?;
    ensure!(
        count == items.len() as u64,
        "Incorrect ISO gain-map item count"
    );
    let mut types = std::collections::BTreeMap::new();
    let mut tone_id = None;
    for (kind, mut row) in items {
        ensure!(&kind == b"infe", "Invalid gain-map item table");
        let flags = n(&mut row, 4)?;
        let id = n(
            &mut row,
            match flags >> 24 {
                2 => 2,
                3 => 4,
                _ => bail!("Unknown item entry version"),
            },
        )? as u32;
        let protect = n(&mut row, 2)?;
        let typ: [u8; 4] = take(&mut row, 4)?.try_into()?;
        ensure!(
            protect == 0 && id != 0 && types.insert(id, typ).is_none(),
            "Invalid or duplicate gain-map item"
        );
        if &typ == b"tmap" {
            ensure!(tone_id.replace(id).is_none(), "Ambiguous tone-map item");
        }
    }
    let tone_id = if tmap {
        Some(tone_id.context("Missing tone-map item")?)
    } else {
        ensure!(
            tone_id.is_none(),
            "An ISO tone-map item without its brand cannot be used"
        );
        None
    };
    let mut refs = exactly(&boxes, b"iref")?;
    let ref_width = match full(&mut refs)? {
        0 => 2,
        1 => 4,
        _ => bail!("Unknown item references version"),
    };
    let mut aux = None;
    if let Some(tone_id) = tone_id {
        for (kind, mut p) in children(refs)? {
            if &kind != b"dimg" || n(&mut p, ref_width)? != u64::from(tone_id) {
                continue;
            }
            ensure!(
                n(&mut p, 2)? == 2 && n(&mut p, ref_width)? == u64::from(base_id),
                "Incorrect tone-map base reference"
            );
            let id = n(&mut p, ref_width)? as u32;
            ensure!(
                p.is_empty() && id != base_id && aux.replace(id).is_none(),
                "Incorrect tone-map gain reference"
            );
        }

        let groups = children(exactly(&boxes, b"grpl")?)?;
        let mut is_preferred = false;
        for (kind, mut row) in groups {
            if &kind != b"altr" {
                continue;
            }
            ensure!(full(&mut row)? == 0, "Unsupported alternatives group");
            n(&mut row, 4)?;
            let count = n(&mut row, 4)?;
            ensure!(
                count * 4 == row.len() as u64,
                "Malformed alternatives group"
            );
            let ids = (0..count)
                .map(|_| n(&mut row, 4))
                .collect::<Result<Vec<_>>>()?;
            if ids.contains(&u64::from(tone_id)) {
                ensure!(
                    !is_preferred
                        && ids.first() == Some(&u64::from(tone_id))
                        && ids.contains(&u64::from(base_id)),
                    "Tone-map item is not the preferred rendition"
                );
                is_preferred = true;
            }
        }
        ensure!(is_preferred, "Missing preferred HDR rendition");
    }
    let props = children(exactly(&boxes, b"iprp")?)?;
    let defs = children(exactly(&props, b"ipco")?)?;
    let assoc = exactly(&props, b"ipma")?;
    let for_id = |id| -> Result<Vec<([u8; 4], &[u8])>> {
        lengths(assoc, id)?
            .into_iter()
            .map(|i| {
                defs.get(i - 1)
                    .copied()
                    .context("Bad gain-map property index")
            })
            .collect()
    };
    const APPLE_AUX: &[u8] = b"urn:com:apple:photo:2020:aux:hdrgainmap";
    if tone_id.is_none() {
        for (kind, mut p) in children(refs)? {
            if &kind != b"auxl" {
                continue;
            }
            let id = n(&mut p, ref_width)? as u32;
            let count = n(&mut p, 2)?;
            if count != 1 || n(&mut p, ref_width)? != u64::from(base_id) || !p.is_empty() {
                continue;
            }
            let prop = for_id(id)?;
            let aux_type = exactly(&prop, b"auxC")?
                .strip_prefix(&[0; 4])
                .context("Unknown auxiliary type")?;
            if aux_type
                .strip_prefix(APPLE_AUX)
                .is_some_and(|rest| rest.first() == Some(&0))
            {
                ensure!(aux.replace(id).is_none(), "Ambiguous Apple HEIF gain maps");
            }
        }
    }
    let aux = aux.context("Missing gain-map reference")?;
    // Alpha belongs to the main image. The same straight-opacity samples
    // are used for its alternate rendition; never apply the gain to alpha.
    const ALPHA_AVIF: &[u8] = b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha\0";
    const ALPHA_HEIF: &[u8] = b"urn:mpeg:hevc:2015:auxid:1\0";
    let mut alpha_id = None;
    let mut base_alpha_id = None;
    let mut prem_alpha_id = None;
    for (kind, mut p) in children(refs)? {
        if &kind == b"prem" {
            let src = n(&mut p, ref_width)? as u32;
            if src == base_id {
                ensure!(
                    n(&mut p, ref_width)? == 1,
                    "Invalid premultiplied opacity reference count"
                );
                let dst = n(&mut p, ref_width)? as u32;
                ensure!(
                    p.is_empty() && prem_alpha_id.replace(dst).is_none(),
                    "Ambiguous premultiplied opacity reference"
                );
            } else {
                ensure!(
                    Some(src) != tone_id && src != aux,
                    "Premultiplied gain/derived items require their own compositor"
                );
            }
            continue;
        }
        if &kind != b"auxl" {
            continue;
        }
        let id = n(&mut p, ref_width)? as u32;
        let count = n(&mut p, 2)?;
        for _ in 0..count {
            let target = n(&mut p, ref_width)? as u32;
            if target != base_id && Some(target) != tone_id && target != aux {
                continue;
            }
            let prop = for_id(id)?;
            let aux_type = exactly(&prop, b"auxC")?
                .strip_prefix(&[0; 4])
                .context("Unknown auxiliary type")?;
            if aux_type == ALPHA_AVIF || codec == *b"hvc1" && aux_type == ALPHA_HEIF {
                ensure!(
                    target != aux
                        && id != base_id
                        && id != aux
                        && alpha_id.is_none_or(|old| old == id),
                    "Conflicting gain-map opacity items"
                );
                alpha_id = Some(id);
                if target == base_id {
                    ensure!(
                        base_alpha_id.replace(id).is_none(),
                        "Duplicate base alpha reference"
                    );
                }
                continue;
            }
            let kind = aux_type.split(|&x| x == 0).next().unwrap_or_default();
            ensure!(
                matches!(
                    kind,
                    b"urn:com:apple:photo:2020:aux:hdrgainmap"
                        | b"urn:com:apple:photo:2018:aux:portraiteffectsmatte"
                        | b"urn:com:apple:photo:2020:aux:depth"
                ),
                "Unsupported auxiliary image in gain-map rendition"
            );
        }
        ensure!(p.is_empty(), "Unexpected auxiliary reference data");
    }
    if let Some(prem) = prem_alpha_id {
        ensure!(
            base_alpha_id == Some(prem) && alpha_id == Some(prem),
            "Premultiplication must refer to the base image's alpha item"
        );
    }
    let premultiplied = prem_alpha_id.is_some();
    let mut parse_raster = |id, base, alpha| -> Result<(Raster, Option<ColorProfile>)> {
        let p = for_id(id)?;
        ensure!(
            !p.iter()
                .any(|(k, _)| matches!(k, b"lsel" | b"a1lx" | b"a1op" | b"pasp")
                    || base && k == b"auxC"),
            "Unsupported gain-map item properties"
        );
        let raster_size = |p: &[([u8; 4], &[u8])]| -> Result<(u32, u32)> {
            let mut sz = exactly(p, b"ispe")?;
            ensure!(full(&mut sz)? == 0, "Unknown gain-map raster version");
            let (w, h) = (n(&mut sz, 4)? as u32, n(&mut sz, 4)? as u32);
            let cap = if base || alpha { PIXELS } else { 12_000_000 };
            ensure!(
                (1..=8192).contains(&w)
                    && (1..=8192).contains(&h)
                    && u64::from(w) * u64::from(h) <= cap
                    && sz.is_empty(),
                "Gain-map raster exceeds budget"
            );
            Ok((w, h))
        };
        let (w, h) = raster_size(&p)?;
        let mut pix = exactly(&p, b"pixi")?;
        ensure!(
            full(&mut pix)? == 0,
            "Unknown gain-map pixel layout version"
        );
        let channels = n(&mut pix, 1)? as u8;
        ensure!(
            (if alpha {
                channels == 1
            } else {
                channels == 3 || !base && channels == 1
            }) && pix.len() == channels as usize,
            "Unsupported gain-map pixel layout"
        );
        let depth = pix[0];
        ensure!(
            matches!(depth, 8 | 10 | 12) && pix.iter().all(|&d| d == depth),
            "Unsupported gain-map pixel depth"
        );
        let mut icc = None;
        let mut signal = None;
        for (k, c) in &p {
            if k != b"colr" {
                continue;
            }
            match c {
                [b'p', b'r', b'o', b'f', bytes @ ..] | [b'r', b'I', b'C', b'C', bytes @ ..]
                    if base =>
                {
                    ensure!(
                        icc.is_none() && bytes.len() <= 1 << 20,
                        "Duplicate or oversized gain-map ICC profile"
                    );
                    let profile = ColorProfile::new_from_slice(bytes)?;
                    super::gain_map::basis(&profile)?;
                    icc = Some(profile);
                }
                [b'n', b'c', b'l', b'x', 0, pr, 0, tr, 0, m, range] => {
                    ensure!(
                        signal.replace((*pr, *tr, *m, *range)).is_none(),
                        "Duplicate gain-map color signaling"
                    );
                }
                _ => bail!("Unsupported gain-map color profile"),
            }
        }
        let inferred = signal.is_none();
        let (primaries, transfer, matrix, range) =
            signal.unwrap_or((1, 13, if channels == 1 { 1 } else { 6 }, 128));
        let matrix = if channels == 1 && matrix == 2 {
            1
        } else {
            matrix
        };
        ensure!(
            !inferred || icc.is_some() || !base && channels == 1,
            "Missing gain-map color encoding"
        );
        ensure!(
            matches!(range, 0 | 128)
                && matches!(matrix, 0 | 1 | 5 | 6 | 9)
                && (!base
                    || icc.is_some()
                    || matches!(primaries, 1 | 9 | 12)
                        && matches!(transfer, 1 | 13 | 14 | 15 | 16 | 18)),
            "Unsupported gain-map base color or transfer"
        );
        ensure!(
            matrix != 0 || channels == 3,
            "Unsupported identity mono gain map"
        );
        let geometry = Geometry::parse(
            &p.iter()
                .filter(|(k, _)| k != b"auxC")
                .copied()
                .collect::<Vec<_>>(),
            w,
            h,
        )?;
        let plane = Plane {
            id,
            w,
            h,
            depth,
            channels,
            matrix,
            full: range == 128,
            primaries,
            transfer,
            inferred,
        };
        let mut parser = LayoutParser {
            items: &types,
            boxes: &boxes,
            defs: &defs,
            associations: assoc,
            codec,
            root_props: &p,
            alpha,
            opacity_aux_names: [
                ALPHA_AVIF,
                if codec == *b"hvc1" {
                    ALPHA_HEIF
                } else {
                    ALPHA_AVIF
                },
            ],
            file: &mut f,
            file_len: size,
            stack: Vec::new(),
            nodes: 0,
            leaves: 0,
            area: 0,
        };
        let layout = parser.parse(plane)?;
        Ok((
            Raster {
                plane,
                dimensions: (w, h),
                layout,
                geometry,
            },
            icc,
        ))
    };
    let (base, base_icc) = parse_raster(base_id, true, false)?;
    let (gain, _) = parse_raster(aux, false, false)?;
    let alpha = alpha_id
        .map(|id| parse_raster(id, false, true).map(|v| v.0))
        .transpose()?;
    if let Some(alpha) = &alpha {
        ensure!(
            alpha.dimensions == base.dimensions
                && alpha.plane.full
                && (codec != *b"av01" || alpha.plane.depth == base.plane.depth)
                && (alpha.geometry == Geometry::default() || alpha.geometry == base.geometry),
            "Gain-map opacity differs in size, precision, range, or geometry"
        );
    }
    let hdr_base = matches!(base.plane.transfer, 16 | 18);
    if hdr_base {
        ensure!(
            tone_id.is_some()
                && base_icc.is_none()
                && matches!(base.plane.depth, 10 | 12)
                && matches!(base.plane.primaries, 1 | 9 | 12),
            "HDR-base gain maps need explicit PQ/HLG and known primaries"
        );
    }
    ensure!(
        gain.geometry == Geometry::default() || gain.geometry == base.geometry,
        "Gain map and base have differing transforms"
    );
    let (map, alternate) = if let Some(tone_id) = tone_id {
        let tone = payload(&mut f, size, &boxes, tone_id, 512)?;
        ensure!(
            matches!(tone.as_slice(), [0, 0, 0, 0, 0, _, ..]),
            "Unsupported gain-map version"
        );
        let expect = if tone[5] & 128 == 0 { 62 } else { 142 };
        ensure!(
            tone[5] & !0xc0 == 0 && tone.len() == expect,
            "Malformed ISO 21496-1 tone-map metadata"
        );
        let map = iso_bmff_map(&tone[1..])?;
        ensure!(
            if hdr_base {
                map.head_base > 0. && map.head_alt == 0.
            } else {
                map.head_base == 0. && map.head_alt > 0.
            },
            "Gain-map headroom does not match the base transfer"
        );
        let hdr = for_id(tone_id)?;
        let mut alt_icc = None;
        let mut alt_rgb = None;
        for (_, colr) in hdr.into_iter().filter(|(k, _)| k == b"colr") {
            match colr {
                [
                    b'n',
                    b'c',
                    b'l',
                    b'x',
                    0,
                    primaries,
                    0,
                    transfer,
                    0,
                    _,
                    0 | 128,
                ] => {
                    ensure!(
                        if hdr_base {
                            matches!(transfer, 1 | 13 | 14 | 15)
                        } else {
                            matches!(transfer, 16 | 18)
                        },
                        "Alternate rendition transfer does not match gain-map direction"
                    );
                    ensure!(
                        alt_rgb.replace(*primaries).is_none(),
                        "Duplicate alternate nclx"
                    );
                }
                [b'p', b'r', b'o', b'f', bytes @ ..] | [b'r', b'I', b'C', b'C', bytes @ ..] => {
                    ensure!(
                        alt_icc.is_none() && bytes.len() <= 1 << 20,
                        "Duplicate or oversized alternate ICC"
                    );
                    let p = ColorProfile::new_from_slice(bytes)?;
                    alt_icc = Some(super::gain_map::basis(&p)?);
                }
                _ => bail!("Unsupported HDR alternate color signaling"),
            }
        }
        let alt_rgb = alt_rgb.context("Explicit alternate color signaling is required")?;
        let alt = alt_icc.map(Ok).unwrap_or_else(|| gamut_basis(alt_rgb))?;
        (map, Some(alt))
    } else {
        ensure!(
            gain.plane.channels == 1,
            "Apple HEIF gain maps must be grayscale"
        );
        let (mut exif_id, mut xmp_id) = (None, None);
        for (kind, mut p) in children(refs)? {
            if &kind != b"cdsc" {
                continue;
            }
            let id = n(&mut p, ref_width)? as u32;
            let count = n(&mut p, 2)?;
            for _ in 0..count {
                let target = n(&mut p, ref_width)? as u32;
                if types.get(&id) == Some(b"Exif") && target == base_id {
                    ensure!(exif_id.replace(id).is_none(), "Ambiguous Apple EXIF data");
                }
                if types.get(&id) == Some(b"mime") && target == aux {
                    ensure!(xmp_id.replace(id).is_none(), "Ambiguous Apple gain-map XML");
                }
            }
            ensure!(p.is_empty(), "Unexpected metadata reference data");
        }
        let xml = payload(
            &mut f,
            size,
            &boxes,
            xmp_id.context("Missing Apple HEIF gain-map XML")?,
            256 << 10,
        )?;
        let exif = exif_id
            .map(|id| payload(&mut f, size, &boxes, id, 256 << 10))
            .transpose()?;
        let tiff = if let Some(exif) = exif.as_deref() {
            let mut p = exif;
            let off = n(&mut p, 4)? as usize;
            Some(
                p.get(off..)
                    .context("Invalid Apple HEIF EXIF TIFF offset")?,
            )
        } else {
            None
        };
        (apple_map_metadata(&xml, tiff, false)?, None)
    };
    let base_basis = if let Some(profile) = &base_icc {
        super::gain_map::basis(profile)?
    } else {
        gamut_basis(base.plane.primaries)?
    };
    let work = if map.use_base_space {
        base_basis
    } else {
        alternate.context("Missing alternate gamut")?
    };
    let to_2020 = (gamut_basis(9)?.inverse() * work).v;
    let to_srgb = (gamut_basis(1)?.inverse() * work).v;
    let to_work = if map.use_base_space || work.v == base_basis.v {
        None
    } else {
        Some((work.inverse() * base_basis).v)
    };
    Ok(Desc {
        base,
        gain,
        alpha,
        premultiplied,
        base_icc,
        map,
        to_work,
        to_2020,
        to_srgb,
        hdr_base,
    })
}

pub fn hint(path: &Path) -> bool {
    probe(path).is_ok()
}

fn matrix(v: u8) -> &'static str {
    match v {
        0 => "gbr",
        1 => "709",
        5 => "470bg",
        6 => "170m",
        9 => "2020_ncl",
        _ => unreachable!(),
    }
}

fn plane(exe: &Path, path: &Path, p: Plane) -> Result<Rgba16Image> {
    let range = if p.full { "full" } else { "limited" };
    // Same transfer/primaries in and out. Numerical gain samples are not light.
    let filter = format!(
        "showinfo=checksum=0,zscale=matrixin={}:matrix=gbr:rangein={range}:range=full:transferin=709:transfer=709:primariesin=709:primaries=709,format=gbrp16le",
        matrix(p.matrix)
    );
    let spec = format!("0:i:0x{:x}", p.id);
    let (pixels, log) = hdr_avif::run_ffmpeg(
        exe,
        path,
        &spec,
        &filter,
        u64::from(p.w) * u64::from(p.h) * 6,
    )?;
    verify_plane(&log, "Parsed_showinfo_0", p)?;
    hdr_avif::gbr_to_rgba(&pixels, p.w, p.h)
}

fn verify_plane(log: &str, tag: &str, p: Plane) -> Result<()> {
    let row = log
        .lines()
        .find(|l| l.contains(tag) && l.contains("fmt:") && l.contains("iskey:"))
        .context("Missing gain-map frame information")?;
    let key = |k: &str| row.split_whitespace().find_map(|w| w.strip_prefix(k));
    let depth = if p.depth == 8 {
        "".to_string()
    } else {
        format!("{}le", p.depth)
    };
    let planes = if p.channels == 1 {
        &["gray"][..]
    } else if p.full {
        &[
            "yuv420p", "yuv422p", "yuv444p", "yuvj420p", "yuvj422p", "yuvj444p", "gbrp",
        ][..]
    } else {
        &["yuv420p", "yuv422p", "yuv444p", "gbrp"][..]
    };
    ensure!(
        key("s:") == Some(format!("{}x{}", p.w, p.h).as_str())
            && planes
                .iter()
                .any(|s| key("fmt:") == Some(format!("{s}{depth}").as_str())),
        "Gain-map frame does not match the declared coding"
    );
    if p.inferred {
        let range = if p.full { "pc" } else { "tv" };
        ensure!(
            log.lines().any(|l| l.contains(tag)
                && l.contains(&format!("color_range:{range} "))
                && (p.channels == 1 || l.contains("color_space:smpte170m "))),
            "Cannot verify implicit HEIF sample color coding"
        );
    }
    Ok(())
}

fn decode_raster(exe: &Path, path: &Path, r: &Raster) -> Result<Rgba16Image> {
    if let TileLayout::Leaf(p) = &r.layout {
        return plane(exe, path, *p);
    }
    let range = if r.plane.full { "full" } else { "limited" };
    let filter = format!(
        "zscale=matrixin={}:matrix=gbr:rangein={range}:range=full:transferin=709:transfer=709:primariesin=709:primaries=709,format=gbrp16le",
        matrix(r.plane.matrix)
    );
    fn append(
        node: &TileLayout,
        filter: &str,
        graph: &mut String,
        leaves: &mut Vec<Plane>,
        seq: &mut usize,
    ) -> String {
        let label = format!("s{}", *seq);
        *seq += 1;
        match node {
            TileLayout::Leaf(p) => {
                let index = leaves.len();
                leaves.push(*p);
                graph.push_str(&format!(
                    "[0:i:{}]showinfo@tile{index}_=checksum=0,{filter},setsar=1[{label}];",
                    p.id
                ));
            }
            TileLayout::Grid {
                cols,
                w,
                h,
                tw,
                th,
                children,
            } => {
                let pads = children
                    .iter()
                    .map(|v| format!("[{}]", append(v, filter, graph, leaves, seq)))
                    .collect::<String>();
                let layout = (0..children.len() as u32)
                    .map(|i| format!("{}_{}", i % cols * tw, i / cols * th))
                    .collect::<Vec<_>>()
                    .join("|");
                if children.len() == 1 {
                    graph.push_str(&format!("{pads}crop={w}:{h}:0:0[{label}];"));
                } else {
                    graph.push_str(&format!("{pads}xstack=inputs={}:layout={layout}:shortest=1,crop={w}:{h}:0:0[{label}];",children.len()));
                }
            }
        }
        label
    }
    let (mut graph, mut leaves) = (String::new(), Vec::new());
    let label = append(&r.layout, &filter, &mut graph, &mut leaves, &mut 0);
    let (w, h) = r.dimensions;
    graph.push_str(&format!("[{label}]showinfo@final_=checksum=0[z]"));
    let (pixels, log) =
        hdr_avif::run_ffmpeg_graph(exe, path, &graph, u64::from(w) * u64::from(h) * 6)?;
    for (i, p) in leaves.into_iter().enumerate() {
        verify_plane(&log, &format!("showinfo@tile{i}_"), p)?;
    }
    ensure!(
        log.lines().any(|l| l.contains("showinfo@final_")
            && l.contains("fmt:gbrp16le")
            && l.split_whitespace().any(|s| s == format!("s:{w}x{h}"))),
        "Assembled gain-map grid has incorrect geometry"
    );
    hdr_avif::gbr_to_rgba(&pixels, w, h)
}

fn read_base(exe: &Path, path: &Path, desc: &Desc) -> Result<Rgba16Image> {
    let mut base = decode_raster(exe, path, &desc.base)?;
    if let Some(alpha) = &desc.alpha {
        let opacity = decode_raster(exe, path, alpha)?;
        for (rgba, a) in base.pixels_mut().zip(opacity.pixels()) {
            rgba[3] = a[0];
            if desc.premultiplied {
                super::prem_alpha::straighten(&mut rgba.0, desc.base.plane.depth)?;
            }
        }
    }
    Ok(base)
}

fn native_raster(path:&Path, raster:&Raster, alpha:bool, verify_tags:bool)->Result<Rgba16Image> {
    let sample=super::heif_native::read(path,raster.plane.id)?;
    ensure!(sample.pixels.dimensions()==raster.dimensions && sample.depth==raster.plane.depth && sample.alpha==alpha,
        "Native HEIF gain-map plane disagrees with the container");
    if verify_tags && !raster.plane.inferred {
        ensure!(sample.tags.is_none_or(|t|t==(raster.plane.primaries,raster.plane.transfer)),
            "Native HEIF gain-map base colour disagrees with the container");
    }
    Ok(sample.pixels)
}

fn read_map(path:&Path, reverse:bool)->Result<(Rgba16Image,u8,u8)> {
    let desc=probe(path)?;
    if reverse { ensure!(desc.hdr_base,"No HDR-base SDR alternate"); }
    let base = if super::heif_native::supports(path) {
        native_raster(path,&desc.base,desc.alpha.is_some(),true).or_else(|error| {
            let exe=ffmpeg_path().context(error)?;
            read_base(&exe,path,&desc)
        })?
    } else {
        let exe=ffmpeg_path().context("HDR gain-map HEIF/AVIF needs the optional installed FFmpeg")?;
        read_base(&exe,path,&desc)?
    };
    if desc.hdr_base && !reverse {
        return Ok((desc.base.geometry.apply(base),desc.base.plane.primaries,desc.base.plane.transfer));
    }
    let gain = if super::heif_native::supports(path) {
        native_raster(path,&desc.gain,false,false).or_else(|error| {
            let exe=ffmpeg_path().context(error)?;
            decode_raster(&exe,path,&desc.gain)
        })?
    } else {
        let exe=ffmpeg_path().context("HDR gain-map HEIF/AVIF needs the optional installed FFmpeg")?;
        decode_raster(&exe,path,&desc.gain)?
    };
    Ok((apply_gain(desc,base,gain)?,9,16))
}

pub fn read(path: &Path) -> Result<(Rgba16Image,u8,u8)> {
    read_map(path,false)
}

/// On SDR use the authored low-headroom alternate, not a generic tone map.
pub fn reverse_sdr(path: &Path) -> Result<image::RgbaImage> {
    let (raster,_,_)=read_map(path,true)?;
    Ok(image::DynamicImage::ImageRgba16(raster).into_rgba8())
}

fn apply_gain(desc:Desc,base:Rgba16Image,gain:Rgba16Image) -> Result<Rgba16Image> {
    let (bw, bh) = base.dimensions();
    let (gw, gh) = gain.dimensions();
    let work = if desc.hdr_base {
        desc.to_srgb
    } else {
        desc.to_2020
    };
    let linear = |code: u16| {
        let v = f32::from(code) / 65535.;
        if desc.base.plane.transfer == 13 {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        } else {
            let (a, b) = if desc.base.plane.transfer == 15 {
                (1.0993, 0.0181)
            } else {
                (1.099, 0.018)
            };
            if v < 4.5 * b {
                v / 4.5
            } else {
                ((v + (a - 1.)) / a).powf(1. / 0.45)
            }
        }
    };
    let luts: Vec<Vec<f32>> = if desc.hdr_base {
        vec![] // HLG luminance depends on all channels, so decode per pixel below.
    } else if let Some(icc) = desc.base_icc {
        [&icc.red_trc, &icc.green_trc, &icc.blue_trc]
            .into_iter()
            .map(|trc| -> Result<Vec<f32>> {
                let e = trc
                    .as_ref()
                    .context("Missing base gain-map ICC transfer")?
                    .make_linear_evaluator()?;
                (0..=u16::MAX)
                    .map(|n| {
                        let v = e.evaluate_value(f32::from(n) / 65535.);
                        ensure!((0. ..=1.01).contains(&v), "Invalid gain-map ICC transfer");
                        Ok(v)
                    })
                    .collect()
            })
            .collect::<Result<_>>()?
    } else {
        let lut: Vec<f32> = (0..=u16::MAX).map(linear).collect();
        vec![lut.clone(), lut.clone(), lut]
    };
    let mut base = base;
    for (x, y, p) in base.enumerate_pixels_mut() {
        let gx = ((x as f32 + 0.5) * gw as f32 / bw as f32 - 0.5).clamp(0., (gw - 1) as f32);
        let gy = ((y as f32 + 0.5) * gh as f32 / bh as f32 - 0.5).clamp(0., (gh - 1) as f32);
        let (x0, y0) = (gx as u32, gy as u32);
        let (x1, y1) = ((x0 + 1).min(gw - 1), (y0 + 1).min(gh - 1));
        let [a, b, c, d] =
            [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| gain.get_pixel(x, y).0);
        let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
        let sample = std::array::from_fn(|i| {
            lerp(
                lerp(a[i] as f32, b[i] as f32, gx.fract()),
                lerp(c[i] as f32, d[i] as f32, gx.fract()),
                gy.fract(),
            ) / 65535.
        });
        let rgb = if desc.hdr_base {
            let rgb = [p[0], p[1], p[2]].map(|code| f32::from(code) / 65535.);
            super::decode::color::hdr_source_linear_nits(
                rgb,
                desc.base.plane.primaries,
                desc.base.plane.transfer,
            )
            .map(|nits| nits / 203.)
        } else {
            [
                luts[0][p[0] as usize],
                luts[1][p[1] as usize],
                luts[2][p[2] as usize],
            ]
        };
        let rgb = desc.to_work.map_or(rgb, |m| {
            m.map(|row| {
                row.into_iter()
                    .zip(rgb)
                    .map(|(a, b)| a * f64::from(b))
                    .sum::<f64>() as f32
            })
        });
        let rgb = desc
            .map
            .apply(rgb, sample, if desc.hdr_base { -1. } else { 1. });
        let q = work.map(|row| {
            let v = row
                .into_iter()
                .zip(rgb)
                .map(|(m, c)| m * f64::from(c))
                .sum::<f64>() as f32;
            if desc.hdr_base {
                u16::from(super::decode::color::srgb_byte(v)) * 257
            } else {
                pq16(v * 203.)
            }
        });
        *p = image::Rgba([q[0], q[1], q[2], p[3]]);
    }
    Ok(desc.base.geometry.apply(base))
}
