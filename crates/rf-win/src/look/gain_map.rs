//! Android Ultra HDR JPEG with an SDR base and a gain-map JPEG. MPF identifies
//! the auxiliary image; only maps carrying supported ISO or XMP metadata qualify.
use anyhow::{Context, Result, bail, ensure};
use image::{DynamicImage, ImageDecoder, RgbImage, codecs::jpeg::JpegDecoder};
use moxcms::{ColorProfile, DataColorSpace, Matrix3d};
use std::{fs::File, io::{Cursor, Read, Seek, SeekFrom, Write}, path::Path};

const ISO: &[u8] = b"urn:iso:std:iso:ts:21496:-1\0";
const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const GM: &str = "http://ns.adobe.com/hdr-gain-map/1.0/";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const APPLE_MAP: &str = "http://ns.apple.com/HDRGainMap/1.0/";
const APPLE_AUX: &str = "urn:com:apple:photo:2020:aux:hdrgainmap";
const APPLE_PIXEL: &str = "http://ns.apple.com/pixeldatainfo/1.0/";
const MAX_INPUT: u64 = 64 << 20;
const WHITE_NITS: f32 = 203.;

// Only visit pre-scan segments. Offsets are relative to the start of this JPEG.
fn segments<'a>(mut jpg: &'a [u8], mut callback: impl FnMut(u8, usize, &'a [u8]) -> bool) -> Option<()> {
    let len = jpg.len();
    jpg = jpg.strip_prefix(&[0xff, 0xd8])?;
    for _ in 0..4096 {
        jpg = jpg.strip_prefix(&[0xff])?;
        while jpg.first() == Some(&0xff) { jpg = &jpg[1..]; }
        let (&marker, tail) = jpg.split_first()?;
        if matches!(marker, 0xda | 0xd9) { return Some(()); }
        if marker == 0 || matches!(marker, 0xd0..=0xd8) { return None; }
        if marker == 1 { jpg = tail; continue; }
        let n = u16::from_be_bytes(tail.get(..2)?.try_into().ok()?) as usize;
        let payload = tail.get(2..n)?;
        if !callback(marker, len - tail.len() + 2, payload) { return Some(()); }
        jpg = tail.get(n..)?;
    }
    None
}

pub(super) fn hint(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else { return false };
    let mut head = Vec::new();
    if Read::by_ref(&mut file).take(512 << 10).read_to_end(&mut head).is_err() { return false; }
    let mut found = false;
    let mut mpf = None;
    segments(&head, |tag, off, p| {
        found = tag == 0xe2 && p.starts_with(ISO)
            || tag == 0xe1 && p.strip_prefix(XMP).is_some_and(|s|
                s.windows(GM.len()).any(|w| w == GM.as_bytes()));
        if tag == 0xe2 && let Some(table) = p.strip_prefix(b"MPF\0") {
            mpf = Some((table,off+4));
        }
        !found
    });
    if found { return true; }
    let (Some((table,origin)),Ok(meta))=(mpf,file.metadata()) else { return false };
    if meta.len() > MAX_INPUT { return false; }
    let Some(ranges) = mpf_ranges(table,origin,meta.len() as usize) else { return false };
    for (offset,size,early) in ranges {
        if file.seek(SeekFrom::Start((if early {offset-2} else {offset}) as u64)).is_err() { continue; }
        if early {
            let mut end = [0;2];
            if file.read_exact(&mut end).is_err() || end != [0xff,0xd9] { continue; }
        }
        let mut data = Vec::new();
        if Read::by_ref(&mut file).take(size.min(256 << 10) as u64).read_to_end(&mut data).is_err() { continue; }
        segments(&data, |tag,_,p| {
            found = tag == 0xe1 && p.strip_prefix(XMP).is_some_and(|s|
                s.windows(APPLE_MAP.len()).any(|w| w == APPLE_MAP.as_bytes())
                && s.windows(APPLE_AUX.len()).any(|w| w == APPLE_AUX.as_bytes()));
            !found
        });
        if found { return true; }
    }
    false
}

#[derive(Clone, Copy)]
pub(super) struct Map {
    min: [f32; 3],
    max: [f32; 3],
    gamma: [f32; 3],
    offset_base: [f32; 3],
    offset_alt: [f32; 3],
    pub(super) head_base: f32,
    pub(super) head_alt: f32,
    pub(super) use_base_space: bool,
    apple_linear: bool,
}

impl Map {
    fn check(self) -> Result<Self> {
        self.check_direction(false)
    }
    fn check_direction(self, allow_reverse: bool) -> Result<Self> {
        ensure!(self.head_base.is_finite() && self.head_alt.is_finite()
            && (0. ..=16.).contains(&self.head_base) && (0. ..=16.).contains(&self.head_alt) && (allow_reverse || self.head_base <= self.head_alt),
            "Invalid HDR headroom");
        for i in 0..3 {
            ensure!((-16. ..=16.).contains(&self.min[i]) && (self.min[i]..=16.).contains(&self.max[i])
                && (0.0001..=100.).contains(&self.gamma[i])
                && (-2. ..=2.).contains(&self.offset_base[i])
                && (-2. ..=2.).contains(&self.offset_alt[i]), "Invalid HDR gain-map parameters");
        }
        Ok(self)
    }
    pub(super) fn weight(self, display_nits: f32) -> f32 {
        let log = (display_nits / WHITE_NITS).max(1.).log2();
        if self.head_alt == self.head_base {
            return if log > self.head_base { 1. } else { 0. };
        }
        ((log - self.head_base) / (self.head_alt - self.head_base)).clamp(0.,1.)
    }
    pub(super) fn apply(self, base: [f32; 3], map: [f32; 3], weight: f32) -> [f32; 3] {
        if weight == 0. || self.apple_linear && weight < 0. { return base; }
        if self.apple_linear {
            // Apple stores one Rec.709-encoded gain channel, not a log gain.
            let v = map[0].clamp(0., 1.);
            let gain = if v < 0.081 { v / 4.5 } else { ((v + 0.099) / 1.099).powf(1./0.45) };
            let headroom = (self.head_alt * weight).exp2();
            return base.map(|x| x * (1. + (headroom-1.) * gain));
        }
        std::array::from_fn(|c| {
            let t = map[c].clamp(0.,1.).powf(1. / self.gamma[c]);
            let boost = self.min[c] + t * (self.max[c] - self.min[c]);
            ((base[c] + self.offset_base[c]) * (boost * weight).exp2() - self.offset_alt[c]).max(0.)
        })
    }
}

fn iso_map(b: &[u8]) -> Result<Map> {
    iso_map_direction(b,false)
}

pub(super) fn iso_bmff_map(b: &[u8]) -> Result<Map> {
    iso_map_direction(b,true)
}

fn iso_map_direction(mut b: &[u8], allow_reverse:bool) -> Result<Map> {
    fn u32b(b: &mut &[u8]) -> Result<u32> {
        let (n, tail) = b.split_first_chunk::<4>().context("Truncated ISO gain-map metadata")?;
        *b = tail;
        Ok(u32::from_be_bytes(*n))
    }
    fn ratio(b: &mut &[u8], common: Option<u32>, signed: bool) -> Result<f32> {
        let n = u32b(b)?;
        let d = match common { Some(n) => n, None => u32b(b)? };
        ensure!(d != 0, "Zero denominator in ISO gain map");
        let n = if signed { n as i32 as f64 } else { f64::from(n) };
        Ok((n / f64::from(d)) as f32)
    }
    ensure!(b.get(..2) == Some(&[0,0]), "Unsupported minimum ISO gain map version");
    let flags = *b.get(4).context("Missing ISO gain map flags")?;
    ensure!(flags & !0xc8 == 0, "Unsupported ISO gain map direction or flags");
    b = &b[5..];
    // A common denominator is legacy but appears in existing cameras.
    let common = if flags & 8 != 0 { Some(u32b(&mut b)?) } else { None };
    let head_base = ratio(&mut b, common, false)?;
    let head_alt = ratio(&mut b, common, false)?;
    let mut m = Map { min:[0.;3],max:[0.;3],gamma:[0.;3],offset_base:[0.;3],offset_alt:[0.;3],
        head_base,head_alt,use_base_space: flags & 64 != 0,apple_linear:false };
    for c in 0..if flags & 128 != 0 { 3 } else { 1 } {
        m.min[c] = ratio(&mut b, common, true)?;
        m.max[c] = ratio(&mut b, common, true)?;
        m.gamma[c] = ratio(&mut b, common, false)?;
        m.offset_base[c] = ratio(&mut b, common, true)?;
        m.offset_alt[c] = ratio(&mut b, common, true)?;
    }
    if flags & 128 == 0 {
        for arr in [&mut m.min,&mut m.max,&mut m.gamma,&mut m.offset_base,&mut m.offset_alt] {
            *arr = [arr[0];3];
        }
    }
    m.check_direction(allow_reverse)
}

fn xmp_map(raw: &[u8]) -> Result<Map> {
    let xml = std::str::from_utf8(raw)?.trim_matches('\0');
    let doc = roxmltree::Document::parse(xml)?;
    let mut nodes = doc.descendants().filter(|n| n.has_tag_name((RDF, "Description"))
        && (n.attribute((GM,"Version")).is_some() || n.children().any(|p| p.has_tag_name((GM,"Version")))));
    let n = nodes.next().context("No XMP gain map description")?;
    ensure!(nodes.next().is_none(), "Ambiguous XMP gain maps");
    let values = |key| -> Result<Option<Vec<&str>>> {
        let text = n.attribute((GM, key));
        let mut children = n.children().filter(|p| p.has_tag_name((GM, key)));
        let child = children.next();
        ensure!(children.next().is_none() && !(text.is_some() && child.is_some()), "Duplicate gain map field");
        if let Some(value) = text { return Ok(Some(vec![value.trim()])); }
        let Some(child) = child else { return Ok(None) };
        if let Some(seq) = child.children().find(|p| p.has_tag_name((RDF,"Seq"))) {
            let fields: Vec<_> = seq.children().filter(|p| p.has_tag_name((RDF,"li")))
                .take(4).map(|p| p.text().unwrap_or("").trim()).collect();
            return Ok(Some(fields));
        }
        Ok(Some(vec![child.text().unwrap_or("").trim()]))
    };
    ensure!(values("Version")?.as_deref() == Some(&["1.0"]), "Unsupported XMP gain map version");
    if let Some(v) = values("BaseRenditionIsHDR")? {
        ensure!(v.len() == 1 && (v[0].eq_ignore_ascii_case("false") || v[0] == "0"),
            "HDR-base XMP gain map is unsupported");
    }
    let triple = |key, default: Option<f32>| -> Result<[f32;3]> {
        Ok(match values(key)? {
            None => [default.context("Required gain map field missing")?;3],
            Some(v) => match v.as_slice() {
                [x] => [x.parse()?;3],
                [x,y,z] => [x.parse()?,y.parse()?,z.parse()?],
                _ => bail!("Invalid gain map array length"),
            }
        })
    };
    let scalar = |key, default: Option<f32>| -> Result<f32> {
        match values(key)? {
            None => default.context("Required gain map headroom missing"),
            Some(v) if v.len() == 1 => Ok(v[0].parse()?),
            _ => bail!("Invalid gain map headroom"),
        }
    };
    let m = Map { min:triple("GainMapMin",Some(0.))?,max:triple("GainMapMax",None)?,
        gamma:triple("Gamma",Some(1.))?,offset_base:triple("OffsetSDR",Some(1./64.))?,
        offset_alt:triple("OffsetHDR",Some(1./64.))?,head_base:scalar("HDRCapacityMin",Some(0.))?,
        head_alt:scalar("HDRCapacityMax",None)?,use_base_space:true,apple_linear:false };
    ensure!(m.head_alt > m.head_base && m.offset_base.iter().chain(&m.offset_alt).all(|x| *x >= 0.),
        "Invalid XMP gain map limits");
    m.check()
}

fn mpf_ranges(tiff: &[u8], origin: usize, file_len: usize) -> Option<Vec<(usize,usize,bool)>> {
    let little = match tiff.get(..4)? { b"II*\0" => true, b"MM\0*" => false, _ => return None };
    let u16at = |i: usize| -> Option<u16> {
        let v = tiff.get(i..i.checked_add(2)?)?.try_into().ok()?;
        Some(if little { u16::from_le_bytes(v) } else { u16::from_be_bytes(v) })
    };
    let u32at = |i: usize| -> Option<u32> {
        let v = tiff.get(i..i.checked_add(4)?)?.try_into().ok()?;
        Some(if little { u32::from_le_bytes(v) } else { u32::from_be_bytes(v) })
    };
    let ifd = usize::try_from(u32at(4)?).ok()?;
    let entries = usize::from(u16at(ifd)?);
    if entries > 128 { return None; }
    let mut index = None;
    for i in 0..entries {
        let pos = ifd.checked_add(2+i*12)?;
        if u16at(pos)? == 0xb002 && u16at(pos+2)? == 7 {
            if index.is_some() { return None; }
            index = Some((usize::try_from(u32at(pos+4)?).ok()?,usize::try_from(u32at(pos+8)?).ok()?));
        }
    }
    let (size, start) = index?;
    if !(32..=16*16).contains(&size) || size % 16 != 0 { return None; }
    tiff.get(start..start.checked_add(size)?)?;
    let boundary = usize::try_from(u32at(start+4)?).ok()?;
    if u32at(start+8)? != 0 || boundary < 4 || boundary > file_len { return None; }
    let mut images = vec![];
    for i in 1..size/16 {
        let pos = start+i*16;
        let len = usize::try_from(u32at(pos+4)?).ok()?;
        let off = origin.checked_add(usize::try_from(u32at(pos+8)?).ok()?)?;
        // Some Apple files have a stale MPF primary length. Only allow a
        // short discrepancy, and require the actual primary EOI at the split.
        if off < 4 || boundary.saturating_sub(off) > 4096 { continue; }
        if len >= 4 && off.checked_add(len)? <= file_len { images.push((off,len,off < boundary)); }
    }
    Some(images)
}

fn apple_legacy_headroom(exif_data: &[u8]) -> Result<f32> {
    let exif = exif::Reader::new().read_raw(exif_data.to_vec())?;
    let note = exif.get_field(exif::Tag::MakerNote,exif::In::PRIMARY).context("Missing Apple MakerNote")?;
    let exif::Value::Undefined(buf,_) = &note.value else { bail!("Invalid Apple MakerNote"); };
    ensure!(buf.starts_with(b"Apple iOS\0\0\x01"), "Unsupported Apple MakerNote header");
    let little = match buf.get(12..14) {Some(b"MM")=>false,Some(b"II")=>true,_=>bail!("Invalid Apple MakerNote byte order")};
    let read16 = |at:usize| -> Option<u16> {
        let b = buf.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {u16::from_le_bytes(b)} else {u16::from_be_bytes(b)})
    };
    let read32 = |at:usize| -> Option<u32> {
        let b = buf.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if little {u32::from_le_bytes(b)} else {u32::from_be_bytes(b)})
    };
    let mut values = [None;2];
    let count = read16(14).context("Missing Apple MakerNote entries")? as usize;
    ensure!(count <= 512, "Apple MakerNote has too many entries");
    for i in 0..count {
        let at = 16 + 12*i;
        let slot = match read16(at) {Some(33)=>0,Some(48)=>1,_=>continue};
        ensure!(values[slot].is_none() && read32(at+4)==Some(1),"Invalid Apple gain-map maker value");
        let data = read32(at+8).context("Truncated Apple maker value")?;
        let v = match read16(at+2) {
            Some(11) => f32::from_bits(data),
            kind @ Some(5|10) => {
                let num = read32(data as usize).context("Truncated Apple maker numerator")?;
                let den = read32(data as usize+4).context("Truncated Apple maker denominator")?;
                ensure!(den != 0,"Invalid Apple maker denominator");
                if kind==Some(10) {num as i32 as f32 / den as i32 as f32} else {num as f32 / den as f32}
            }
            _ => bail!("Unsupported Apple gain-map maker value"),
        };
        ensure!(v.is_finite(), "Non-finite Apple gain-map maker value");
        values[slot] = Some(v);
    }
    let [Some(a),Some(b)] = values else { bail!("Apple gain-map maker values not present"); };
    let stops = match (a<1., b<=0.01) {
        (true,true) => 1.8-20.*b,
        (true,false) => 1.601-0.101*b,
        (false,true) => 3.-70.*b,
        (false,false) => 2.303-0.303*b,
    };
    Ok(stops.max(0.).exp2())
}

fn apple_map(text: &[u8], exif_data: Option<&[u8]>) -> Result<Map> {
    apple_map_metadata(text,exif_data,true)
}

/// HEIF gets the auxiliary-image role from the container's item reference.
pub(super) fn apple_map_metadata(text: &[u8], exif_data: Option<&[u8]>, require_xmp_role:bool) -> Result<Map> {
    let doc = roxmltree::Document::parse(std::str::from_utf8(text)?.trim_matches('\0'))?;
    let mut descriptions = doc.descendants().filter(|n| n.has_tag_name((RDF,"Description"))
        && (n.attribute((APPLE_MAP,"HDRGainMapVersion")).is_some() || n.children().any(|t|t.has_tag_name((APPLE_MAP,"HDRGainMapVersion"))))
        && (!require_xmp_role || n.attribute((APPLE_PIXEL,"AuxiliaryImageType")) == Some(APPLE_AUX)
            || n.children().any(|t|t.has_tag_name((APPLE_PIXEL,"AuxiliaryImageType")) && t.text().map(str::trim)==Some(APPLE_AUX))));
    let n=descriptions.next().context("Missing Apple HDR auxiliary image version or type")?;
    ensure!(descriptions.next().is_none(),"Ambiguous Apple HDR auxiliary metadata");
    let field = |k| n.attribute((APPLE_MAP,k)).or_else(|| n.children().find(|t|t.has_tag_name((APPLE_MAP,k))).and_then(|t|t.text())).map(str::trim);
    let headroom = match field("HDRGainMapVersion") {
        Some("65536") => apple_legacy_headroom(exif_data.context("Missing Apple gain-map EXIF")?)?,
        Some("131072") => field("HDRGainMapHeadroom").context("Missing Apple gain-map headroom")?.parse()?,
        _ => bail!("Unsupported Apple gain-map version"),
    };
    ensure!((1. ..=128.).contains(&headroom), "Invalid Apple gain-map headroom");
    Map {min:[0.;3],max:[0.;3],gamma:[1.;3],offset_base:[0.;3],offset_alt:[0.;3],
         head_base:0.,head_alt:headroom.log2(),use_base_space:true,apple_linear:true}.check()
}

fn select_gain_map(bytes: &[u8]) -> Result<(&[u8],Map)> {
    let mut candidates = None;
    let mut saw_index = false;
    let mut duplicate_index = false;
    let mut exif_data = None;
    let mut primary_iso = false;
    let mut primary_xmp = false;
    segments(bytes, |tag, off, p| {
        if tag == 0xe2 {
            if p.starts_with(ISO) { primary_iso = true; }
            if let Some(tiff) = p.strip_prefix(b"MPF\0") {
                duplicate_index |= saw_index;
                saw_index = true;
                candidates = mpf_ranges(tiff, off+4, bytes.len());
            }
        } else if tag == 0xe1 && p.strip_prefix(XMP).is_some_and(|s|
            s.windows(GM.len()).any(|w| w == GM.as_bytes())) {
            primary_xmp = true;
        } else if tag == 0xe1 && let Some(exif) = p.strip_prefix(b"Exif\0\0") {
            exif_data = Some(exif);
        }
        true
    }).context("Invalid primary JPEG header")?;
    ensure!(!duplicate_index, "Ambiguous JPEG multi-picture index");
    let mut selected = None;
    for (offset,size,early) in candidates.context("Missing or invalid JPEG multi-picture index")? {
        if early && bytes.get(offset-2..offset) != Some(&[0xff,0xd9]) { continue; }
        let jpeg = &bytes[offset..offset+size];
        if !jpeg.starts_with(&[0xff,0xd8]) || !jpeg.ends_with(&[0xff,0xd9]) { continue; }
        let mut iso = None;
        let mut xmp = None;
        let mut apple = None;
        let mut duplicate = false;
        segments(jpeg, |tag, _, p| {
            if tag == 0xe2 && let Some(v) = p.strip_prefix(ISO) {
                duplicate |= iso.replace(v).is_some();
            } else if tag == 0xe1 && let Some(v) = p.strip_prefix(XMP)
                && v.windows(GM.len()).any(|w| w == GM.as_bytes()) {
                duplicate |= xmp.replace(v).is_some();
            } else if tag == 0xe1 && let Some(v) = p.strip_prefix(XMP)
                && v.windows(APPLE_MAP.len()).any(|w| w == APPLE_MAP.as_bytes())
                && v.windows(APPLE_AUX.len()).any(|w| w == APPLE_AUX.as_bytes()) {
                duplicate |= apple.replace(v).is_some();
            }
            true
        }).context("Invalid auxiliary JPEG header")?;
        ensure!(!duplicate, "Ambiguous gain map metadata");
        let map = match (primary_iso,primary_xmp,iso,xmp) {
            (true,_,Some(v),_) => iso_map(v)?,
            (_,true,None,Some(v)) => xmp_map(v)?,
            (false,false,_,_) if apple.is_some() => apple_map(apple.unwrap(),exif_data)?,
            _ => continue,
        };
        ensure!(selected.replace((jpeg,map)).is_none(), "Multiple HDR gain maps in JPEG");
    }
    selected.context("No supported HDR gain map in JPEG")
}

type Transfer = [[f32;256];3];
#[inline]
fn mul(m: [[f32;3];3], v: [f32;3]) -> [f32;3] {
    m.map(|r| r[0]*v[0]+r[1]*v[1]+r[2]*v[2])
}
pub(super) fn basis(profile: &ColorProfile) -> Result<Matrix3d> {
    let matrix = profile.colorant_matrix();
    ensure!(profile.color_space == DataColorSpace::Rgb && profile.pcs == DataColorSpace::Xyz
        && matrix.determinant().is_some_and(|v| v.is_finite() && v.abs() > 0.001)
        && matrix.v.iter().flatten().all(|&v| (-4. ..=4.).contains(&v)),
        "HDR gain map requires a matrix RGB ICC profile");
    Ok(matrix)
}
fn decode_lut(profile: &ColorProfile) -> Result<Transfer> {
    let mut lut = [[0.;256];3];
    for (out,curve) in lut.iter_mut().zip([&profile.red_trc, &profile.green_trc, &profile.blue_trc]) {
        let eval = curve.as_ref().context("Missing RGB transfer curve")?.make_linear_evaluator()?;
        for (n, v) in out.iter_mut().enumerate() {
            *v = eval.evaluate_value(n as f32/255.);
            ensure!((0. ..=1.01).contains(v), "Unsupported SDR base transfer curve");
        }
    }
    Ok(lut)
}
fn as_f32(m: Matrix3d) -> [[f32;3];3] { m.v.map(|r| r.map(|v| v as f32)) }

pub(super) struct GainImage {
    base: RgbImage,
    gain: RgbImage,
    map: Map,
    lut: Transfer,
    base_to_work: Option<[[f32;3];3]>,
    work_to_709: [[f32;3];3],
    work_to_2020: [[f32;3];3],
}

impl GainImage {
    pub(super) fn from_bytes(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() as u64 <= MAX_INPUT, "Gain-map JPEG exceeds input budget");
        let (aux, map) = select_gain_map(bytes)?;
        let mut base = JpegDecoder::new(Cursor::new(bytes))?;
        let gain = JpegDecoder::new(Cursor::new(aux))?;
        ensure!(!map.apple_linear || gain.color_type() == image::ColorType::L8, "Apple gain map must be grayscale");
        let within = |(w,h), max| w > 0 && h > 0 && u64::from(w) * u64::from(h) <= max;
        ensure!(within(base.dimensions(), 24_000_000) && within(gain.dimensions(), 8_000_000),
            "Gain-map JPEG exceeds pixel budget");
        let base_profile = match base.icc_profile()? {
            Some(icc) => ColorProfile::new_from_slice(&icc)?,
            None => ColorProfile::new_srgb(),
        };
        let base_basis = basis(&base_profile)?;
        let lut = decode_lut(&base_profile)?;
        let (work, base_to_work) = if map.use_base_space {
            (base_basis, None)
        } else {
            let mut gain_meta = JpegDecoder::new(Cursor::new(aux))?;
            let icc = gain_meta.icc_profile()?.context("Alternate gain-map ICC profile is missing")?;
            let work = basis(&ColorProfile::new_from_slice(&icc)?)?;
            (work, Some(as_f32(work.inverse()*base_basis)))
        };
        let work_to_709 = as_f32(basis(&ColorProfile::new_srgb())?.inverse()*work);
        let work_to_2020 = as_f32(basis(&ColorProfile::new_bt2020())?.inverse()*work);
        let orientation = base.orientation()?;
        let mut base = DynamicImage::from_decoder(base)?;
        let mut gain = DynamicImage::from_decoder(gain)?;
        base.apply_orientation(orientation);
        // Auxiliary EXIF, if any, is not independently applied.
        gain.apply_orientation(orientation);
        Ok(Self {base:base.into_rgb8(),gain:gain.into_rgb8(),map,lut,base_to_work,work_to_709,work_to_2020})
    }
    pub(super) fn dimensions(&self) -> (u32,u32) { self.base.dimensions() }
    pub(super) fn weight(&self, nits: f32) -> f32 { self.map.weight(nits) }
    pub(super) fn rec709_nits(&self,x:u32,y:u32,weight:f32) -> [f32;3] {
        mul(self.work_to_709,self.linear(x,y,weight)).map(|v| v*WHITE_NITS)
    }
    fn sample_gain(&self,x:u32,y:u32) -> [f32;3] {
        let (bw,bh)=self.base.dimensions();
        let (gw,gh)=self.gain.dimensions();
        let gx = (((x as f32+0.5)*gw as f32 / bw as f32)-0.5).clamp(0.,(gw-1) as f32);
        let gy = (((y as f32+0.5)*gh as f32 / bh as f32)-0.5).clamp(0.,(gh-1) as f32);
        let (x0,y0)=(gx as u32,gy as u32);
        let (x1,y1)=((x0+1).min(gw-1),(y0+1).min(gh-1));
        let (fx,fy)=(gx.fract(),gy.fract());
        let [a,b,c,d]=[(x0,y0),(x1,y0),(x0,y1),(x1,y1)].map(|(x,y)| self.gain.get_pixel(x,y).0);
        let lerp=|a:f32,b:f32,t:f32| a+(b-a)*t;
        std::array::from_fn(|i| lerp(lerp(a[i] as f32,b[i] as f32,fx),lerp(c[i] as f32,d[i] as f32,fx),fy)/255.)
    }
    fn linear(&self,x:u32,y:u32,weight:f32) -> [f32;3] {
        let px=self.base.get_pixel(x,y).0;
        let rgb=std::array::from_fn(|c| self.lut[c][px[c] as usize]);
        let rgb=self.base_to_work.map_or(rgb,|m| mul(m,rgb).map(|v|v.max(0.)));
        self.map.apply(rgb,self.sample_gain(x,y),weight)
    }
    fn encode_png(&self) -> Result<Vec<u8>> {
        let (w,h)=self.dimensions();
        let mut out=Vec::new();
        let mut enc=png::Encoder::new(&mut out,w,h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Sixteen);
        enc.set_compression(png::Compression::Fast);
        let mut writer=enc.write_header()?;
        writer.write_chunk(png::chunk::ChunkType(*b"cICP"),&[9,16,0,1])?;
        {
            let mut stream=writer.stream_writer_with_size(32*1024)?;
            let mut row=vec![0;w as usize*6];
            for y in 0..h {
                for (x, dest) in row.chunks_exact_mut(6).enumerate() {
                    let nits=mul(self.work_to_2020,self.linear(x as u32,y,1.)).map(|v|v*WHITE_NITS);
                    for (sample, dst) in nits.into_iter().zip(dest.chunks_exact_mut(2)) {
                        dst.copy_from_slice(&pq16(sample).to_be_bytes());
                    }
                }
                stream.write_all(&row)?;
            }
            stream.finish()?;
        }
        writer.finish()?;
        Ok(out)
    }
}

pub(super) fn pq16(nits:f32) -> u16 {
    let y=(nits.clamp(0.,10_000.)/10_000.).powf(2610./16384.);
    let pq=((3424./4096.+2413./128.*y)/(1.+2392./128.*y)).powf(2523./32.);
    (pq*65535.).round() as u16
}

pub(super) fn save_png(source:&Path,target:&Path) -> Result<()> {
    if target.symlink_metadata().is_ok() {
        bail!("Output already exists; choose a new file name");
    }
    let mut bytes=Vec::new();
    File::open(source)?.take(MAX_INPUT+1).read_to_end(&mut bytes)?;
    let img=GainImage::from_bytes(&bytes)?;
    drop(bytes);
    let encoded=img.encode_png()?;
    std::fs::OpenOptions::new().write(true).create_new(true).open(target)?.write_all(&encoded)?;
    Ok(())
}
