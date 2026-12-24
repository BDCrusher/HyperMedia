//! Bounded ISO-BMFF track sniffing. Never decodes media or reads an mdat payload.
use super::FileKind;
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    os::windows::fs::MetadataExt,
    path::Path,
    sync::{OnceLock, RwLock},
};

#[derive(Clone, Copy)]
struct Cached { audio: bool, stamp: Option<(u64,u64)> }
static FILES: OnceLock<RwLock<HashMap<String, Cached>>> = OnceLock::new();

fn key(path: &Path) -> Option<String> {
    (path.is_absolute() && !crate::look::stream::is_network(path)
        && matches!(super::Probe::ext_of(path).as_str(), "mp4" | "m4v" | "webm"))
        .then(|| super::catalog::path_key(path))
}

pub(super) fn cached_music(path: &Path) -> bool {
    let Some(k) = key(path) else { return false; };
    FILES.get().and_then(|c| c.read().ok())
        .and_then(|c| c.get(&k).map(|v| v.audio)).unwrap_or(false)
}

pub(super) fn remember_music(path: &Path) {
    if let Some(k) = key(path) {
        let Ok(mut cache) = FILES.get_or_init(Default::default).write() else { return; };
        if cache.len() < 65_536 { cache.entry(k).or_insert(Cached { audio: true, stamp: None }); }
    }
}

/// Call on a background executor. Unrecognized or inaccessible files aren't promoted to Music.
pub(super) fn refresh_kind(path: &Path) -> Option<FileKind> {
    let k = key(path)?;
    let cache = FILES.get_or_init(Default::default);
    let stamp = std::fs::symlink_metadata(path).ok()
        .filter(|md| md.is_file() && !md.file_type().is_symlink()
            && !rf_win::propcols::is_online_only(md.file_attributes()))
        .map(|md| (md.file_size(),md.last_write_time()));
    if let Some(stamp) = stamp
        && let Some(hit) = cache.read().ok().and_then(|c|c.get(&k).copied())
        && hit.stamp == Some(stamp)
    {
        return Some(if hit.audio {FileKind::Music} else {FileKind::Video});
    }
    let audio = if let Some((size,_)) = stamp {
        File::open(path).ok().and_then(|f| {
            if super::Probe::ext_of(path)=="webm" { probe_webm(f) }
            else { probe(f,size) }
        }).unwrap_or(false)
    } else { false };
    if let Ok(mut cache) = cache.write() {
        if cache.len() >= 65_536 && audio { cache.retain(|_, c| c.audio); }
        if cache.len() < 65_536 || cache.contains_key(&k) {
            cache.insert(k, Cached { audio, stamp });
        }
    }
    Some(if audio {FileKind::Music} else {FileKind::Video})
}

fn probe_webm(file:File)->Option<bool>{
    use filmcraft_matroska::{ByteSource,OpenOptions,ReadSeekSource,TrackKind};
    use std::{cell::Cell,io::{BufReader,Error}};
    struct Bounded { input:ReadSeekSource<BufReader<File>>, remaining:Cell<usize>, calls:Cell<usize> }
    impl ByteSource for Bounded {
        fn len(&self)->u64{self.input.len()}
        fn read_at(&self,offset:u64,data:&mut [u8])->std::io::Result<()>{
            let n=self.remaining.get().checked_sub(data.len()).ok_or_else(||Error::other("WebM track probe byte budget"))?;
            let calls=self.calls.get().checked_sub(1).ok_or_else(||Error::other("WebM track probe request budget"))?;
            self.remaining.set(n);self.calls.set(calls);
            self.input.read_at(offset,data)
        }
    }
    let input=Bounded{input:ReadSeekSource::new(BufReader::new(file)).ok()?,remaining:Cell::new(512*1024),calls:Cell::new(2048)};
    let file=filmcraft_matroska::open_with(&input,&OpenOptions{index:false,verify_crc:false}).ok()?;
    Some(file.tracks.iter().any(|t|t.enabled && t.kind==TrackKind::Audio)
        && !file.tracks.iter().any(|t|t.enabled && t.kind==TrackKind::Video))
}

#[derive(Clone, Copy)]
struct Atom { tag: [u8;4], data: u64, end: u64 }

fn atom(r: &mut (impl Read + Seek), start: u64, end: u64, budget: &mut u32) -> Option<Atom> {
    if *budget == 0 || end.checked_sub(start)? < 8 { return None; }
    *budget -= 1;
    r.seek(SeekFrom::Start(start)).ok()?;
    let mut head=[0;8];
    r.read_exact(&mut head).ok()?;
    let (head_len,len)=match u32::from_be_bytes(head[..4].try_into().ok()?) {
        0 => (8,end.checked_sub(start)?),
        1 => {
            if end.checked_sub(start)? < 16 { return None; }
            let mut long=[0;8];
            r.read_exact(&mut long).ok()?;
            (16,u64::from_be_bytes(long))
        },
        n=>(8,u64::from(n)),
    };
    if !(head_len..=end.checked_sub(start)?).contains(&len) { return None; }
    Some(Atom { tag: head[4..8].try_into().ok()?, data:start+head_len, end:start+len })
}

fn only_handler(r: &mut (impl Read + Seek), trak: Atom, budget: &mut u32) -> Option<[u8;4]> {
    let mut at=trak.data;
    let mut handler=None;
    while at < trak.end {
        let a=atom(r,at,trak.end,budget)?;
        if &a.tag==b"mdia" {
            let mut p=a.data;
            while p < a.end {
                let child=atom(r,p,a.end,budget)?;
                if &child.tag==b"hdlr" {
                    if handler.is_some() || child.end.checked_sub(child.data)? < 12 {return None;}
                    r.seek(SeekFrom::Start(child.data+8)).ok()?;
                    let mut bytes=[0;4];
                    r.read_exact(&mut bytes).ok()?;
                    handler=Some(bytes);
                }
                p=child.end;
            }
        }
        at=a.end;
    }
    handler
}

fn probe(mut r: impl Read + Seek, length:u64) -> Option<bool> {
    let mut budget=4096;
    let mut at=0;
    let mut moov=None;
    let mut ftyp=false;
    while at < length {
        let a=atom(&mut r,at,length,&mut budget)?;
        if &a.tag==b"ftyp" { ftyp=true; }
        if &a.tag==b"moov" {
            if moov.is_some(){ return None; }
            moov=Some(a);
        }
        at=a.end;
    }
    let m=moov.filter(|_|ftyp)?;
    at=m.data;
    let mut audio=false;
    while at < m.end {
        let a=atom(&mut r,at,m.end,&mut budget)?;
        if &a.tag==b"trak" {
            match &only_handler(&mut r,a,&mut budget)? {
                b"soun" => audio=true,
                b"vide" | b"pict" => return Some(false),
                _ => {}
            }
        }
        at=a.end;
    }
    Some(audio)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    fn box_bytes(tag:&[u8;4], payload:&[u8])->Vec<u8> {
        [&((payload.len()+8) as u32).to_be_bytes()[..],tag,payload].concat()
    }
    fn track(kind:&[u8;4])->Vec<u8> {
        box_bytes(b"trak",&box_bytes(b"mdia",&box_bytes(b"hdlr",&[&[0;8][..],kind].concat())))
    }
    fn sample(tags:&[[u8;4]])->Vec<u8> {
        [box_bytes(b"ftyp",b"isom"),box_bytes(b"mdat",&[0;19]),
            box_bytes(b"moov",&tags.iter().flat_map(track).collect::<Vec<_>>())].concat()
    }
    #[test]
    fn sniffs_actual_tracks_and_does_not_trust_extension() {
        for (tags,audio) in [(vec![*b"soun"],true),(vec![*b"soun",*b"text"],true),
            (vec![*b"soun",*b"vide"],false),(vec![*b"vide"],false),(vec![],false)] {
            let data=sample(&tags);
            assert_eq!(probe(Cursor::new(&data),data.len() as u64),Some(audio));
            assert_eq!(probe(Cursor::new(&data),data.len() as u64-1),None);
        }
    }
}
