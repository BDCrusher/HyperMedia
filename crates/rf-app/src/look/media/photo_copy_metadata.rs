//! Portable descriptive metadata for edited copies. No original metadata packets are copied.
use image::{ImageDecoder, ImageFormat, ImageReader};
use roxmltree::{Document, Node, ParsingOptions};
use std::{io::BufReader, path::Path};

const MAX_PACKET: usize = 64 * 1024;
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const DC: &str = "http://purl.org/dc/elements/1.1/";
const XMP: &str = "http://ns.adobe.com/xap/1.0/";
const PHOTOSHOP: &str = "http://ns.adobe.com/photoshop/1.0/";
const RIGHTS: &str = "http://ns.adobe.com/xap/1.0/rights/";
const XML: &str = "http://www.w3.org/XML/1998/namespace";

#[derive(Clone, Copy)]
enum Kind {
    Simple,
    Alt,
    Bag,
    Seq,
}
#[derive(Clone, Copy)]
struct Property {
    namespace: &'static str,
    prefix: &'static str,
    local: &'static str,
    kind: Kind,
}
const fn dc(local: &'static str, kind: Kind) -> Property {
    Property {
        namespace: DC,
        prefix: "dc",
        local,
        kind,
    }
}
const fn ps(local: &'static str) -> Property {
    Property {
        namespace: PHOTOSHOP,
        prefix: "photoshop",
        local,
        kind: Kind::Simple,
    }
}
const fn xmp(local: &'static str) -> Property {
    Property {
        namespace: XMP,
        prefix: "xmp",
        local,
        kind: Kind::Simple,
    }
}
const fn rights(local: &'static str, kind: Kind) -> Property {
    Property {
        namespace: RIGHTS,
        prefix: "xmpRights",
        local,
        kind,
    }
}
const TITLE: Property = dc("title", Kind::Alt);
const CAPTION: Property = dc("description", Kind::Alt);
const COPYRIGHT: Property = dc("rights", Kind::Alt);
const CREATOR: Property = dc("creator", Kind::Seq);
const KEYWORDS: Property = dc("subject", Kind::Bag);
const CREDIT: Property = ps("Credit");
const HEADLINE: Property = ps("Headline");
const SOURCE: Property = ps("Source");
const FIELDS: &[Property] = &[
    TITLE,
    CAPTION,
    COPYRIGHT,
    CREATOR,
    KEYWORDS,
    CREDIT,
    HEADLINE,
    SOURCE,
    ps("DateCreated"),
    xmp("Rating"),
    xmp("Label"),
    xmp("CreateDate"),
    rights("Marked", Kind::Simple),
    rights("UsageTerms", Kind::Alt),
];

#[derive(Default)]
pub(super) struct Descriptive {
    entries: Vec<(Property, Vec<(Option<String>, String)>)>,
    iptc: Vec<(u8, String)>,
}


pub(super) fn png_crc(parts: &[&[u8]]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in parts.iter().flat_map(|part| part.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

fn read_png_xmp(mut input: impl std::io::Read + std::io::Seek) -> Option<Vec<u8>> {
    use std::io::{Read as _, SeekFrom};
    const KEYWORD: &[u8] = b"XML:com.adobe.xmp\0";
    const MAX_CHUNK: usize = 2 * MAX_PACKET;
    // Bound loops as well as packet input and expansion. Seek across IDAT;
    // finding readable metadata should not decode or allocate the photo.
    input.rewind().ok()?;
    let mut signature = [0u8; 8];
    input.read_exact(&mut signature).ok()?;
    if &signature != b"\x89PNG\r\n\x1a\n" { return None; }
    for _ in 0..1_000_000 {
        let mut hdr = [0u8; 8];
        input.read_exact(&mut hdr).ok()?;
        let len = u32::from_be_bytes(hdr[..4].try_into().ok()?) as usize;
        let kind = &hdr[4..];
        if kind == b"IEND" { break; }
        if kind != b"iTXt" || len > MAX_CHUNK {
            input.seek(SeekFrom::Current(len as i64 + 4)).ok()?;
            continue;
        }
        let mut data = vec![0u8; len];
        input.read_exact(&mut data).ok()?;
        let mut expected_crc = [0u8; 4];
        input.read_exact(&mut expected_crc).ok()?;
        let Some(tail) = data.strip_prefix(KEYWORD) else { continue; };
        if u32::from_be_bytes(expected_crc) != png_crc(&[kind,&data]) { continue; }
        let Some(&flag) = tail.first() else { continue; };
        if flag > 1 || tail.get(1) != Some(&0) { continue; }
        let mut fields = tail[2..].splitn(3, |&byte| byte == 0);
        let (Some(_lang), Some(_translated), Some(text)) = (fields.next(),fields.next(),fields.next()) else { continue; };
        if flag == 0 {
            if text.len() <= MAX_PACKET { return Some(text.to_vec()); }
        } else {
            let mut packet = Vec::new();
            let rdr = flate2::read::ZlibDecoder::new(text);
            if std::io::Read::take(rdr, (MAX_PACKET+1) as u64).read_to_end(&mut packet).is_ok()
                && packet.len() <= MAX_PACKET
            { return Some(packet); }
        }
    }
    None
}

impl Descriptive {
    pub(super) fn read(path: &Path) -> Self {
        let Some(mut reader) = std::fs::File::open(path).ok().and_then(|file| {
            ImageReader::new(BufReader::new(file))
                .with_guessed_format()
                .ok()
        }) else {
            return Self::default();
        };
        if reader.format() == Some(ImageFormat::Tiff) {
            return Self::from_packets(read_tiff_xmp(reader.into_inner()).as_deref(), None);
        }
        if reader.format() == Some(ImageFormat::Png) {
            // PNG permits iTXt records after IDAT. Decoder metadata inspection
            // alone stops at image data and therefore misses those valid records.
            return Self::from_packets(read_png_xmp(reader.into_inner()).as_deref(), None);
        }
        if !matches!(
            reader.format(),
            Some(ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif)
        ) {
            return Self::default();
        }
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(64 * 1024 * 1024);
        reader.limits(limits);
        let Ok(mut decoder) = reader.into_decoder() else {
            return Self::default();
        };
        Self::from_packets(
            decoder.xmp_metadata().ok().flatten().as_deref(),
            decoder.iptc_metadata().ok().flatten().as_deref(),
        )
    }

    fn from_packets(xmp: Option<&[u8]>, iptc: Option<&[u8]>) -> Self {
        let mut out = Self::default();
        if let Some(text) = xmp
            .filter(|p| p.len() <= MAX_PACKET)
            .and_then(|p| std::str::from_utf8(p).ok())
            && let Ok(xml) = Document::parse_with_options(
                text.trim_matches('\0'),
                ParsingOptions {
                    allow_dtd: false,
                    nodes_limit: 4096,
                },
            )
        {
            for p in FIELDS {
                if let Some(values) = read_property(&xml, *p) {
                    out.entries.push((*p, values));
                }
            }
        }
        if let Some(iptc) = iptc.filter(|p| p.len() <= MAX_PACKET) {
            out.iptc = read_iptc(iptc);
            for (tag, property) in [
                (5, TITLE),
                (120, CAPTION),
                (116, COPYRIGHT),
                (80, CREATOR),
                (25, KEYWORDS),
                (110, CREDIT),
                (105, HEADLINE),
                (115, SOURCE),
            ] {
                if out
                    .entries
                    .iter()
                    .any(|(p, _)| p.namespace == property.namespace && p.local == property.local)
                {
                    continue;
                }
                let cap = if matches!(property.kind, Kind::Simple | Kind::Alt) {
                    1
                } else {
                    32
                };
                let values: Vec<_> = out
                    .iptc
                    .iter()
                    .filter(|(t, _)| *t == tag)
                    .take(cap)
                    .map(|(_, v)| (None, v.clone()))
                    .collect();
                if !values.is_empty() {
                    out.entries.push((property, values));
                }
            }
        }
        out
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.iptc.is_empty()
    }

    pub(super) fn baseline_caption(&self) -> Option<&str> {
        self.ascii_property(CAPTION)
            .or_else(|| self.ascii_property(TITLE))
    }
    pub(super) fn baseline_artist(&self) -> Option<&str> {
        self.ascii_property(CREATOR)
    }
    pub(super) fn baseline_copyright(&self) -> Option<&str> {
        self.ascii_property(COPYRIGHT)
    }
    fn ascii_property(&self, wanted: Property) -> Option<&str> {
        self.entries
            .iter()
            .find(|(p, _)| p.namespace == wanted.namespace && p.local == wanted.local)?
            .1
            .iter()
            .find(|(lang, text)| {
                text.is_ascii() && (lang.is_none() || lang.as_deref() == Some("x-default"))
            })
            .map(|(_, text)| text.as_str())
    }

    pub(super) fn xmp(&self, width: u32, height: u32) -> Option<Vec<u8>> {
        if self.entries.is_empty() {
            return None;
        }
        use std::fmt::Write as _;
        let mut xml = format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="{RDF}"><rdf:Description rdf:about="" xmlns:dc="{DC}" xmlns:xmp="{XMP}" xmlns:photoshop="{PHOTOSHOP}" xmlns:xmpRights="{RIGHTS}" xmlns:tiff="http://ns.adobe.com/tiff/1.0/" xmlns:exif="http://ns.adobe.com/exif/1.0/" tiff:Orientation="1" tiff:ImageWidth="{width}" tiff:ImageLength="{height}" exif:PixelXDimension="{width}" exif:PixelYDimension="{height}" exif:ColorSpace="1">"#
        );
        let mut property = String::new();
        for (p, values) in &self.entries {
            property.clear();
            let _ = write!(property, "<{}:{}>", p.prefix, p.local);
            let list = match p.kind {
                Kind::Simple => None,
                Kind::Alt => Some("Alt"),
                Kind::Seq => Some("Seq"),
                Kind::Bag => Some("Bag"),
            };
            if let Some(list) = list {
                let _ = write!(property, "<rdf:{list}>");
                for (lang, text) in values {
                    if matches!(p.kind, Kind::Alt) {
                        let _ = write!(
                            property,
                            "<rdf:li xml:lang=\"{}\">",
                            lang.as_deref().unwrap_or("x-default")
                        );
                    } else {
                        property.push_str("<rdf:li>");
                    }
                    escape(&mut property, text);
                    property.push_str("</rdf:li>");
                }
                let _ = write!(property, "</rdf:{list}>");
            } else if let Some((_, text)) = values.first() {
                escape(&mut property, text);
            }
            let _ = write!(property, "</{}:{}>", p.prefix, p.local);
            if xml.len() + property.len() <= 48 * 1024 {
                xml.push_str(&property);
            }
        }
        xml.push_str("</rdf:Description></rdf:RDF></x:xmpmeta>");
        Some(xml.into_bytes())
    }

    /// Photoshop APP13 value with just the regenerated safe IPTC resource.
    pub(super) fn iptc_app13(&self) -> Option<Vec<u8>> {
        if self.iptc.is_empty() {
            return None;
        }
        let mut iim = Vec::from(b"\x1c\x01\x5a\x00\x03\x1b%G\x1c\x02\x00\x00\x02\x00\x04");
        for (data_set, text) in &self.iptc {
            iim.extend_from_slice(&[0x1c, 2, *data_set]);
            iim.extend_from_slice(&(text.len() as u16).to_be_bytes());
            iim.extend_from_slice(text.as_bytes());
        }
        let mut app = Vec::from(b"Photoshop 3.0\0\x38BIM\x04\x04\0\0");
        app.extend_from_slice(&(iim.len() as u32).to_be_bytes());
        app.extend_from_slice(&iim);
        if iim.len() % 2 != 0 {
            app.push(0);
        }
        Some(app)
    }
}

pub(super) fn read_tiff_xmp(reader: impl std::io::Read + std::io::Seek) -> Option<Vec<u8>> {
    // Metadata has its own bounded allocation; the image crate's tiny-image
    // pixel allocation budget can otherwise reject perfectly valid XMP.
    let tag = tiff::tags::Tag::Unknown(700);
    let mut tiff = tiff::decoder::Decoder::new(reader).ok()?;
    let mut dir = tiff.image_ifd();
    let entry = dir.find_entry(tag)?;
    if !matches!(
        entry.field_type(),
        tiff::tags::Type::BYTE | tiff::tags::Type::UNDEFINED
    ) || !(1..=MAX_PACKET as u64).contains(&entry.count())
    {
        return None;
    }
    let mut bytes = vec![0; entry.count() as usize];
    let n = dir.find_tag_bytes(tag, &mut bytes, 0).ok()??;
    (n == bytes.len()).then_some(bytes)
}

fn read_property(doc: &Document<'_>, p: Property) -> Option<Vec<(Option<String>, String)>> {
    let mut out = Vec::new();
    for node in doc
        .descendants()
        .filter(|n| n.has_tag_name((RDF, "Description")))
    {
        if let Some(value) = node.attribute((p.namespace, p.local)).and_then(clean_text) {
            out.push((None, value));
            break;
        }
        for child in node
            .children()
            .filter(|n| n.has_tag_name((p.namespace, p.local)))
        {
            let list = match p.kind {
                Kind::Simple => None,
                Kind::Alt => Some("Alt"),
                Kind::Seq => Some("Seq"),
                Kind::Bag => Some("Bag"),
            };
            if let Some(kind) = list {
                if let Some(container) = child.children().find(|n| n.has_tag_name((RDF, kind))) {
                    for item in container
                        .children()
                        .filter(|n| n.has_tag_name((RDF, "li")))
                        .take(32)
                    {
                        if let Some(value) = leaf_text(item) {
                            let lang = item
                                .attribute((XML, "lang"))
                                .filter(|l| {
                                    !l.is_empty()
                                        && l.len() <= 24
                                        && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                                })
                                .map(str::to_owned);
                            if !matches!(p.kind, Kind::Alt)
                                || !out.iter().any(|(previous, _)| *previous == lang)
                            {
                                out.push((lang, value));
                            }
                        }
                    }
                } else if let Some(value) = leaf_text(child) {
                    out.push((None, value));
                }
            } else if let Some(value) = leaf_text(child) {
                out.push((None, value));
            }
            if !out.is_empty() {
                break;
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    (!out.is_empty()).then_some(out)
}

fn leaf_text(node: Node<'_, '_>) -> Option<String> {
    if node.children().any(|n| n.is_element()) {
        return None;
    }
    let text = node
        .children()
        .filter(|n| n.is_text())
        .filter_map(|n| n.text())
        .collect::<String>();
    clean_text(&text)
}

fn clean_text(s: &str) -> Option<String> {
    let s = s.trim();
    if s.is_empty() || s.len()>1024 || !s.chars().all(|c| matches!(c,'\t'|'\n'|'\r'|'\u{20}'..='\u{d7ff}'|'\u{e000}'..='\u{fffd}'|'\u{10000}'..='\u{10ffff}')) {return None}
    Some(s.to_owned())
}

fn escape(xml: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => xml.push_str("&amp;"),
            '<' => xml.push_str("&lt;"),
            '>' => xml.push_str("&gt;"),
            '"' => xml.push_str("&quot;"),
            _ => xml.push(c),
        }
    }
}

fn locate_iptc(raw: &[u8]) -> Option<&[u8]> {
    let mut raw = raw.strip_prefix(b"Photoshop 3.0\0").unwrap_or(raw);
    if raw.first() == Some(&0x1c) {
        return Some(raw);
    }
    for _ in 0..128 {
        if raw.get(..4) != Some(b"8BIM") {
            return None;
        }
        let id = u16::from_be_bytes(raw.get(4..6)?.try_into().ok()?);
        let name_len = 1 + usize::from(*raw.get(6)?);
        let len_off = 6 + name_len.next_multiple_of(2);
        let size = u32::from_be_bytes(raw.get(len_off..len_off + 4)?.try_into().ok()?) as usize;
        let start = len_off + 4;
        let data = raw.get(start..start.checked_add(size)?)?;
        if id == 0x0404 {
            return Some(data);
        }
        raw = raw.get(start.checked_add(size.checked_add(size % 2)?)?..)?;
    }
    None
}

fn read_iptc(raw: &[u8]) -> Vec<(u8, String)> {
    let Some(mut raw) = locate_iptc(raw) else {
        return Vec::new();
    };
    let mut utf8 = false;
    let mut fields = Vec::new();
    for _ in 0..256 {
        if raw.len() < 5 || raw[0] != 0x1c {
            break;
        }
        let (record, dataset) = (raw[1], raw[2]);
        let len = u16::from_be_bytes([raw[3], raw[4]]);
        raw = &raw[5..];
        let n = if len & 0x8000 == 0 {
            usize::from(len)
        } else {
            let bytes = usize::from(len & 0x7fff);
            if !(1..=4).contains(&bytes) || raw.len() < bytes {
                break;
            }
            let n = raw[..bytes]
                .iter()
                .fold(0usize, |n, &b| (n << 8) | usize::from(b));
            raw = &raw[bytes..];
            n
        };
        let Some(value) = raw.get(..n) else { break };
        raw = &raw[n..];
        if (record, dataset) == (1, 90) {
            utf8 = value == b"\x1b%G";
            continue;
        }
        if record != 2
            || !matches!(
                dataset,
                5 | 25 | 55 | 60 | 80 | 85 | 105 | 110 | 115 | 116 | 120 | 122
            )
            || (!utf8 && !value.is_ascii())
        {
            continue;
        }
        if let Some(text) = std::str::from_utf8(value).ok().and_then(clean_text) {
            if fields.len() >= 48 {
                break;
            }
            fields.push((dataset, text));
        }
    }
    fields
}

#[cfg(test)]
mod png_xmp_tests {
    use super::*;
    use std::io::{Cursor, Write};

    fn png_chunk(out: &mut Vec<u8>, kind: &[u8;4], bytes: &[u8]) {
        out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(bytes);
        out.extend_from_slice(&png_crc(&[kind, bytes]).to_be_bytes());
    }

    #[test]
    fn reads_post_image_xmp_and_checks_crc() {
        let mut png=b"\x89PNG\r\n\x1a\n".to_vec();
        png_chunk(&mut png,b"IDAT",&[1;33]);
        let mut x=b"XML:com.adobe.xmp\0\0\0\0\0".to_vec();
        x.extend_from_slice(b"<test/>");
        png_chunk(&mut png,b"iTXt",&x);
        assert_eq!(read_png_xmp(Cursor::new(&png)).as_deref(),Some(b"<test/>".as_slice()));
        *png.last_mut().unwrap() ^= 1;
        assert!(read_png_xmp(Cursor::new(&png)).is_none());
    }

    #[test]
    fn bounds_compressed_xmp_expansion() {
        for len in [2048, MAX_PACKET+1] {
            let mut png=b"\x89PNG\r\n\x1a\n".to_vec();
            let mut x=b"XML:com.adobe.xmp\0\x01\0\0\0".to_vec();
            let mut compressor=flate2::write::ZlibEncoder::new(Vec::new(),flate2::Compression::fast());
            compressor.write_all(&vec![b'x';len]).unwrap();
            x.extend_from_slice(&compressor.finish().unwrap());
            png_chunk(&mut png,b"iTXt",&x);
            assert_eq!(read_png_xmp(Cursor::new(&png)).map(|x| x.len()),(len<=MAX_PACKET).then_some(len));
        }
    }
}
