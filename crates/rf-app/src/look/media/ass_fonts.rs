//! Isolate Matroska fonts by rewriting the standalone SFNT name table. This
//! keeps untrusted media from replacing an existing UI font by family name.
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use super::subtitles::Cue;

pub(super) const FILE_LIMIT: usize = 4 * 1024 * 1024;
pub(super) const CLIP_LIMIT: usize = 12 * 1024 * 1024;
const SESSION_LIMIT: usize = 32 * 1024 * 1024;

pub(super) struct Face {
    pub(super) alias: String,
    pub(super) key: [u8;32],
    pub(super) names: Vec<String>,
    pub(super) bytes: Vec<u8>,
}
#[derive(Default)]
pub(super) struct Registry {
    used: usize,
    loaded: HashSet<[u8;32]>,
}
impl Registry {
    pub(super) fn apply(&mut self, faces: Vec<Face>, cues: &mut [Cue], mut add: impl FnMut(Vec<u8>)->bool) {
        let mut aliases = HashMap::new();
        for face in faces {
            let n = face.bytes.len();
            if !self.loaded.contains(&face.key) {
                if n > SESSION_LIMIT.saturating_sub(self.used) { continue; }
                // Count even rejected additions; Windows retains references in
                // the app font builder for the duration of the process.
                self.used += n;
                if !add(face.bytes) { continue; }
                self.loaded.insert(face.key);
            }
            for name in face.names { aliases.entry(name).or_insert_with(|| face.alias.clone()); }
        }
        for cue in cues {
            let Some(look) = &mut cue.look else { continue; };
            if let Some(alias)=aliases.get(&normalize(&look.font)) { look.font.clone_from(alias); }
            for run in &mut look.runs {
                if let Some(font)=&mut run.font && let Some(alias)=aliases.get(&normalize(font)) {
                    font.clone_from(alias);
                }
            }
        }
    }
}

pub(super) fn referenced(cues: &[Cue]) -> HashSet<String> {
    cues.iter().filter_map(|cue| cue.look.as_ref()).flat_map(|look|
        std::iter::once(&look.font).chain(look.runs.iter().filter_map(|r|r.font.as_ref())))
        .map(|name|normalize(name)).collect()
}
fn normalize(s: &str) -> String { s.trim().trim_start_matches('@').to_lowercase() }
fn short(bytes: &[u8]) -> String { bytes.iter().take(10).map(|b|format!("{b:02x}")).collect() }
fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at+2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at+4)?.try_into().ok()?))
}
fn sum(bytes: &[u8]) -> u32 {
    bytes.chunks(4).fold(0u32,|total,chunk|{
        let mut b=[0;4]; b[..chunk.len()].copy_from_slice(chunk);
        total.wrapping_add(u32::from_be_bytes(b))
    })
}
fn table_names(map: &BTreeMap<u16,String>) -> Option<Vec<u8>> {
    let base = 6+map.len()*12;
    let mut out=vec![0; base];
    out[2..4].copy_from_slice(&(map.len() as u16).to_be_bytes());
    out[4..6].copy_from_slice(&u16::try_from(base).ok()?.to_be_bytes());
    for (i,(&tag,name)) in map.iter().enumerate() {
        let start=u16::try_from(out.len()-base).ok()?;
        out.extend(name.encode_utf16().flat_map(u16::to_be_bytes));
        let bytes=u16::try_from(out.len()-base).ok()?.checked_sub(start)?;
        let at=6+i*12;
        let fields=[3u16,1,0x409,tag,bytes,start];
        for (j,n) in fields.into_iter().enumerate() {out[at+j*2..at+j*2+2].copy_from_slice(&n.to_be_bytes());}
    }
    Some(out)
}

pub(super) fn isolate(raw: &[u8], scope: &[u8], refs: &HashSet<String>) -> Option<Face> {
    if raw.len() > FILE_LIMIT || !matches!(raw.get(..4)?, b"\0\x01\0\0" | b"OTTO") { return None; }
    let parsed=ttf_parser::Face::parse(raw,0).ok()?;
    let mut map=BTreeMap::new();
    for name in parsed.names().into_iter().take(512) {
        if let Some(s)=name.to_string().filter(|s| !s.trim().is_empty() && s.chars().count()<=255 &&
            !s.chars().any(char::is_control)) {
            if name.language_id==0x409 { map.insert(name.name_id,s); }
            else { map.entry(name.name_id).or_insert(s); }
        }
    }
    let mut names: Vec<_>=parsed.names().into_iter().take(512)
        .filter(|name|matches!(name.name_id,1|4|6|16|21))
        .filter_map(|name|name.to_string()).filter(|n| n.len()<=512).map(|n|normalize(&n))
        .filter(|s|refs.contains(s)).collect();
    if names.is_empty() {return None;}
    names.sort_unstable();
    names.dedup();
    let family=normalize(map.get(&16).or_else(||map.get(&1))?);
    let style=map.get(&17).or_else(||map.get(&2)).map(String::as_str).unwrap_or("Regular").to_owned();
    let mut id=Sha256::new(); id.update(scope); id.update(family.as_bytes());
    let alias=format!("DirectLookSub{}",short(&id.finalize()));
    let mut key=Sha256::new(); key.update(alias.as_bytes()); key.update(raw);
    let key: [u8;32]=key.finalize().into();
    let ps=format!("{alias}-{}",short(&key));
    for id in [1,16,21,25] {map.insert(id,alias.clone());}
    for id in [2,17,22] {map.insert(id,style.clone());}
    for id in [4,18] {map.insert(id,format!("{alias} {style}"));}
    for id in [3,6] {map.insert(id,ps.clone());}
    let names_table=table_names(&map)?;

    let count=usize::from(u16_at(raw,4)?);
    if !(1..=128).contains(&count) || 12+16*count>raw.len(){return None;}
    let mut tables=BTreeMap::new();
    let mut ranges=Vec::new();
    for i in 0..count {
        let pos=12+i*16;
        let tag: [u8;4]=raw[pos..pos+4].try_into().ok()?;
        let start=u32_at(raw,pos+8)? as usize;
        let end=start.checked_add(u32_at(raw,pos+12)? as usize)?;
        if start<12+16*count && start!=end {return None;}
        if start!=end {ranges.push((start,end));}
        let bytes=raw.get(start..end)?;
        if tables.insert(tag,bytes).is_some(){return None;}
    }
    ranges.sort_unstable();
    if ranges.windows(2).any(|r|r[0].1>r[1].0){return None;}
    // The rewritten name table invalidates the original digital signature.
    tables.remove(b"DSIG");
    tables.insert(*b"name",&names_table);
    let count=tables.len();
    let power=1usize << count.ilog2();
    let mut out=vec![0;12+count*16];
    out[..4].copy_from_slice(&raw[..4]);
    for (index,value) in [count,power*16,count.ilog2() as usize,count*16-power*16].into_iter().enumerate(){
        out[4+2*index..6+2*index].copy_from_slice(&(value as u16).to_be_bytes());
    }
    let mut head=None;
    for (i,(tag,data)) in tables.into_iter().enumerate() {
        let at=12+i*16;
        let start=out.len();
        out.extend_from_slice(data);
        if &tag==b"head" {
            out.get_mut(start+8..start+12)?.fill(0);
            head=Some(start);
        }
        let checksum=sum(&out[start..]);
        out[at..at+4].copy_from_slice(&tag);
        for (j,value) in [checksum,start as u32,data.len() as u32].into_iter().enumerate() {
            out[at+4+4*j..at+8+4*j].copy_from_slice(&value.to_be_bytes());
        }
        out.resize(out.len().next_multiple_of(4),0);
        if out.len()>FILE_LIMIT {return None;}
    }
    let head=head?;
    let checksum=0xb1b0afbau32.wrapping_sub(sum(&out));
    out[head+8..head+12].copy_from_slice(&checksum.to_be_bytes());
    ttf_parser::Face::parse(&out,0).ok()?;
    Some(Face {alias,key,names,bytes:out})
}

/// Standalone ASS/SSA can store fonts in its [Fonts] section as 6-bit printable
/// bytes, not standard Base64. Do not treat the supplied filename as a path.
pub(super) fn sidecar(path: &std::path::Path, cues: &[Cue]) -> Vec<Face> {
    use std::io::Read as _;
    if !path.extension().is_some_and(|s|s.eq_ignore_ascii_case("ass")||s.eq_ignore_ascii_case("ssa")) {
        return Vec::new();
    }
    let refs=referenced(cues);
    if refs.is_empty(){return Vec::new();}
    let mut bytes=Vec::new();
    if std::fs::File::open(path).and_then(|f|f.take((super::subtitles::MAX_BYTES+1) as u64).read_to_end(&mut bytes)).is_err()
        || bytes.len()>super::subtitles::MAX_BYTES {return Vec::new();}
    let Ok(text)=super::subtitles::decode_text(&bytes) else{return Vec::new()};
    let mut hash=Sha256::new();
    hash.update(path.as_os_str().as_encoded_bytes());
    hash.update(&bytes);
    let scope=hash.finalize();
    script_fonts(&text).into_iter().filter_map(|raw|isolate(&raw,&scope,&refs)).collect()
}

fn script_fonts(src: &str) -> Vec<Vec<u8>> {
    let mut in_fonts=false;
    let mut collecting=false;
    let mut encoded=Vec::new();
    let mut faces=Vec::new();
    let mut total=0usize;
    let flush=|encoded:&mut Vec<u8>, faces:&mut Vec<Vec<u8>>, total:&mut usize|{
        if faces.len()<16 && let Some(font)=decode_6bit(encoded)
            && font.len()<=CLIP_LIMIT.saturating_sub(*total) {
            *total += font.len();
            faces.push(font);
        }
        encoded.clear();
    };
    for raw in src.lines() {
        let line=raw.trim();
        if line.eq_ignore_ascii_case("[Fonts]"){if collecting{flush(&mut encoded,&mut faces,&mut total);}
            in_fonts=true; collecting=false;continue;}
        if !in_fonts {continue;}
        if ["[Events]","[Graphics]","[Script Info]","[V4+ Styles]","[V4 Styles]"]
            .iter().any(|n|line.eq_ignore_ascii_case(n)) {
            if collecting {flush(&mut encoded,&mut faces,&mut total);}
            in_fonts=false;collecting=false;continue;
        }
        if line.get(..9).is_some_and(|s|s.eq_ignore_ascii_case("fontname:")) {
            if collecting{flush(&mut encoded,&mut faces,&mut total);}
            collecting=true;continue;
        }
        if !collecting || line.is_empty(){continue;}
        if line.as_bytes().iter().any(|b|!(33..=96).contains(b))
            || line.len().saturating_add(encoded.len())>FILE_LIMIT.div_ceil(3)*4 {
            collecting=false;encoded.clear();continue;
        }
        encoded.extend_from_slice(line.as_bytes());
    }
    if collecting {flush(&mut encoded,&mut faces,&mut total);}
    faces
}
fn decode_6bit(input:&[u8])->Option<Vec<u8>> {
    if input.len()<16 || input.len()%4==1{return None;}
    let mut out=Vec::with_capacity(input.len()*3/4);
    for chunk in input.chunks(4) {
        let a=chunk[0]-33;
        let b=chunk[1]-33;
        out.push((a<<2)|(b>>4));
        if let Some(&c)=chunk.get(2) {
            let c=c-33;
            out.push((b<<4)|(c>>2));
            if let Some(&d)=chunk.get(3){out.push((c<<6)|(d-33));}
        }
    }
    (out.len()<=FILE_LIMIT).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    static FONT: &[u8]=include_bytes!("../../../assets/fonts/Doto-Black.ttf");
    #[test]
    fn ass_font_section_decodes_wrapped_data_without_opening_names() {
        let encoded: String = FONT.chunks(3).flat_map(|p|{
            let a=p[0];let b=*p.get(1).unwrap_or(&0);let c=*p.get(2).unwrap_or(&0);
            [a>>2, ((a&3)<<4)|(b>>4), ((b&15)<<2)|(c>>6),c&63]
                .into_iter().take(p.len()+1).map(|v|char::from(v+33))
        }).collect();
        let mut src=String::from("[Fonts]\nfontname: C:/ignored.ttf\n");
        for line in encoded.as_bytes().chunks(80) {src.push_str(std::str::from_utf8(line).unwrap());src.push('\n');}
        src.push_str("[Events]\nFormat: Text\n");
        assert_eq!(script_fonts(&src),vec![FONT.to_vec()]);
        assert!(script_fonts("[Fonts]\nfontname: broken.ttf\nxxxxxxxxxxxxxxxxxxxx").is_empty());
    }
    #[test]
    fn alias_validates_and_does_not_keep_original_family() {
        let source=ttf_parser::Face::parse(FONT,0).unwrap();
        let family=source.names().into_iter().find(|n|n.name_id==1 && n.is_unicode()).unwrap().to_string().unwrap();
        let refs=HashSet::from([normalize(&family)]);
        let face=isolate(FONT,b"film a",&refs).unwrap();
        let other=isolate(FONT,b"film b",&refs).unwrap();
        assert_ne!(face.alias,other.alias);
        assert_eq!(sum(&face.bytes),0xb1b0afba);
        let parsed=ttf_parser::Face::parse(&face.bytes,0).unwrap();
        assert_eq!(parsed.glyph_index('A'),source.glyph_index('A'));
        for n in parsed.names().into_iter().filter(|n| matches!(n.name_id,1|16|21)) {
            assert_eq!(n.to_string().as_deref(),Some(face.alias.as_str()));
        }
        assert!(isolate(FONT,b"film a",&HashSet::new()).is_none());
        assert!(isolate(&FONT[..40],b"film a",&refs).is_none());
    }
}
