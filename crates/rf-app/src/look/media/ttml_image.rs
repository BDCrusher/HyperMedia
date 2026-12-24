//! Bounded, self-contained TTML/IMSC bitmap resources. No URI fetching.
use std::{collections::HashMap, fs::File, io::{Cursor, Read as _}, path::{Path, PathBuf}, sync::Arc};

use roxmltree::Node;

const XML: &str = "http://www.w3.org/XML/1998/namespace";
const MAX_PNG_BYTES: usize = 4 * 1024 * 1024;
const MAX_DECODE_BYTES: usize = 64 * 1024 * 1024;
const MAX_PIXELS: usize = 3840 * 2160;
const MAX_SOURCES: usize = 256;

pub(crate) struct TtmlImage {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) render: Arc<gpui_kit::RenderImage>,
}

impl PartialEq for TtmlImage {
    fn eq(&self, other: &Self) -> bool { Arc::ptr_eq(&self.render, &other.render) }
}
impl std::fmt::Debug for TtmlImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TtmlImage").field("width", &self.width).field("height", &self.height).finish()
    }
}

fn smpte(ns: Option<&str>) -> bool {
    matches!(ns,Some("http://www.smpte-ra.org/schemas/2052-1/2010/smpte-tt" |
        "http://www.smpte-ra.org/schemas/2052-1/2013/smpte-tt"))
}

pub(super) fn background_reference<'a>(node: Node<'a,'_>) -> Option<&'a str> {
    node.attributes().find(|a|a.name()=="backgroundImage" &&
        (smpte(a.namespace()) || a.namespace()==Some("http://www.w3.org/ns/ttml#styling")))
        .map(|a|a.value())
}

fn element(node: Node<'_, '_>, ns: Option<&str>, local: &str) -> bool {
    node.is_element() && node.tag_name().namespace()==ns && node.tag_name().name()==local
}

pub(super) struct ImageBook<'a,'b> {
    definitions: HashMap<&'a str,Node<'a,'b>>,
    cached: HashMap<String,Option<Arc<TtmlImage>>>,
    root: Option<PathBuf>,
    used: usize,
    attempts: usize,
}
impl<'a,'b> ImageBook<'a,'b> {
    pub(super) fn new(parent: Option<&Path>) -> Self {
        Self {definitions:HashMap::new(),cached:HashMap::new(),root:parent.map(Path::to_path_buf),used:0,attempts:0}
    }

    pub(super) fn add(&mut self, node: Node<'a,'b>, ns: Option<&str>) {
        if self.definitions.len()>=MAX_SOURCES {return;}
        if (element(node,ns,"image") || element(node,ns,"data") ||
            (smpte(node.tag_name().namespace()) && node.tag_name().name()=="image"))
            && let Some(id)=node.attribute((XML,"id")).filter(|s|s.len()<=120 && !s.is_empty())
        {
            self.definitions.entry(id).or_insert(node);
        }
    }

    pub(super) fn resolve(&mut self, reference:&str, ns: Option<&str>) -> Option<Arc<TtmlImage>> {
        self.lookup(reference,ns,0)
    }

    pub(super) fn for_element(&mut self, node: Node<'a,'b>, ns: Option<&str>) -> Option<Arc<TtmlImage>> {
        self.read_node(node,ns,0)
    }

    fn lookup(&mut self, reference:&str, ns: Option<&str>, depth:u8) -> Option<Arc<TtmlImage>> {
        let reference=reference.trim();
        if depth>=7 {return None;}
        if let Some(part)=reference.strip_prefix("data:image/png;base64,") {
            return self.from_base64(part);
        }
        if reference.len()>255 {return None;}
        if let Some(found)=self.cached.get(reference) {return found.clone();}
        if self.cached.len()>=MAX_SOURCES {return None;}
        // Insert a miss before recursion to stop self-reference and cycle graphs.
        self.cached.insert(reference.to_owned(),None);
        let result=if let Some(id)=reference.strip_prefix('#') {
            self.definitions.get(id).copied().and_then(|n|self.read_node(n,ns,depth+1))
        } else {
            let bytes=self.local(reference)?;
            self.decode(&bytes)
        };
        self.cached.insert(reference.to_owned(),result.clone());
        result
    }

    fn read_node(&mut self, node:Node<'a,'b>, ns:Option<&str>, depth:u8) -> Option<Arc<TtmlImage>> {
        if depth>=7 || self.used>=MAX_DECODE_BYTES {return None;}
        if smpte(node.tag_name().namespace()) {
            if node.attribute("imagetype").is_some_and(|v|!v.eq_ignore_ascii_case("png"))
                || node.attribute("encoding").is_some_and(|v|!v.eq_ignore_ascii_case("base64"))
            {return None;}
            return self.from_base64(node.text()?);
        }
        if node.attribute("type").is_some_and(|v|!v.eq_ignore_ascii_case("image/png")) {return None;}
        if let Some(src)=node.attribute("src") {return self.lookup(src,ns,depth+1);}
        if element(node,ns,"data") {
            if node.attribute("encoding").is_some_and(|v|!v.eq_ignore_ascii_case("base64")) {return None;}
            if let Some(text)=node.text().filter(|t|!t.trim().is_empty()) {
                return self.from_base64(text);
            }
        }
        node.children().filter(|n|element(*n,ns,"source") || element(*n,ns,"data"))
            .take(8).find_map(|n|self.read_node(n,ns,depth+1))
    }

    fn local(&self, name:&str) -> Option<Vec<u8>> {
        // No other directories, UNC, device paths, ADS, URL or escape sequence.
        if name.starts_with('.') || name.bytes().any(|b|matches!(b,b'/'|b'\\'|b':'|b'?'|b'#'|b'%'|0)) {return None;}
        let name=Path::new(name);
        if !name.extension()?.eq_ignore_ascii_case("png") {return None;}
        let base=self.root.as_ref()?.canonicalize().ok()?;
        let target=base.join(name).canonicalize().ok()?;
        if target.parent()!=Some(base.as_path()) {return None;}
        let file=File::open(target).ok()?;
        let meta=file.metadata().ok()?;
        if !meta.is_file() || meta.len()>MAX_PNG_BYTES as u64 {return None;}
        let mut bytes=Vec::new();
        file.take((MAX_PNG_BYTES+1) as u64).read_to_end(&mut bytes).ok()?;
        (bytes.len()<=MAX_PNG_BYTES).then_some(bytes)
    }

    fn from_base64(&mut self, s:&str) -> Option<Arc<TtmlImage>> {
        if self.attempts>=MAX_SOURCES {return None;}
        self.decode(&base64(s)?)
    }

    fn decode(&mut self, raw:&[u8]) -> Option<Arc<TtmlImage>> {
        if self.attempts>=MAX_SOURCES {return None;}
        self.attempts+=1;
        let (width,height,n)=dimensions(raw)?;
        if n*4>MAX_DECODE_BYTES.saturating_sub(self.used) {return None;}
        let mut decoder=png::Decoder::new(Cursor::new(raw));
        decoder.set_limits(png::Limits {bytes: 36 * 1024 * 1024});
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut png=decoder.read_info().ok()?;
        // Image profiles specify a still PNG. Do not let APNG frame bounds
        // unexpectedly differ from the authored subtitle rectangle.
        if png.info().animation_control.is_some() {return None;}
        let mut bytes=vec![0;png.output_buffer_size()?.min(n.checked_mul(4)?)];
        let info=png.next_frame(&mut bytes).ok()?;
        if info.width!=width || info.height!=height || info.bit_depth!=png::BitDepth::Eight {return None;}
        bytes.truncate(info.buffer_size());
        let mut rgba=Vec::new();
        if info.color_type!=png::ColorType::Rgba {rgba.reserve_exact(n*4);}
        match info.color_type {
            png::ColorType::Rgba=>rgba=bytes,
            png::ColorType::Rgb=>for p in bytes.chunks_exact(3) {rgba.extend([p[0],p[1],p[2],255]);},
            png::ColorType::GrayscaleAlpha=>for p in bytes.chunks_exact(2) {rgba.extend([p[0],p[0],p[0],p[1]]);},
            png::ColorType::Grayscale=>for p in bytes {rgba.extend([p,p,p,255]);},
            png::ColorType::Indexed=>return None,
        }
        let pixels=image::RgbaImage::from_raw(width,height,rgba)?;
        let frame=image::Frame::new(pixels);
        self.used+=n*4;
        Some(Arc::new(TtmlImage {width,height,render:Arc::new(gpui_kit::RenderImage::new(vec![frame]))}))
    }
}

fn dimensions(raw:&[u8])->Option<(u32,u32,usize)> {
    if raw.len()>MAX_PNG_BYTES || raw.get(..16)?!=b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR" {return None;}
    let w=u32::from_be_bytes(raw.get(16..20)?.try_into().ok()?);
    let h=u32::from_be_bytes(raw.get(20..24)?.try_into().ok()?);
    let n=(w as usize).checked_mul(h as usize)?;
    (w<=4096 && h<=4096 && (1..=MAX_PIXELS).contains(&n)).then_some((w,h,n))
}

fn base64(text:&str) -> Option<Vec<u8>> {
    // Streaming-size checks avoid a second cleaned Base64-sized allocation.
    if text.len() > MAX_PNG_BYTES*2 {return None;}
    let mut out=Vec::new();
    let mut state=[0;4];
    let mut used=0usize;
    let mut ended=false;
    for c in text.bytes().filter(|x|!x.is_ascii_whitespace()) {
        if ended {return None;}
        state[used]=match c {
            b'A'..=b'Z'=>c-b'A',
            b'a'..=b'z'=>c-b'a'+26,
            b'0'..=b'9'=>c-b'0'+52,
            b'+'=>62,b'/'=>63,b'='=>64,
            _=>return None,
        };
        used+=1;
        if used!=4 {continue;}
        let [a,b,c,d]=state;
        if a>=64 || b>=64 || (c==64 && d!=64) {return None;}
        if out.len()>MAX_PNG_BYTES-3 {return None;}
        out.push((a<<2)|(b>>4));
        if c<64 {out.push((b<<4)|(c>>2));}
        if d<64 {out.push((c<<6)|d);}
        ended=d==64;
        used=0;
    }
    (used==0 && !out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_bad_data_and_limits() {
        assert_eq!(base64(" YW Jj\n ZA== ").unwrap(),b"abcd");
        assert!(base64("ZA=" ).is_none());
        assert!(base64("ZA== YWJj").is_none());
        let mut h=b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        h.extend(4096u32.to_be_bytes()); h.extend(4096u32.to_be_bytes());
        assert!(dimensions(&h).is_none());
    }
}
