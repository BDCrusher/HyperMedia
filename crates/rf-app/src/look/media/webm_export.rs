//! Lossless WebM export for MKV files already using WebM codecs and features.
//! Keep every packet, cluster timestamp and Segment-relative index untouched.
//! Only the EBML header and legacy container bookkeeping are normalized.
use anyhow::{Context as _, Result, bail, ensure};
use filmcraft_matroska::{ByteSource, Codec, OpenOptions, ReadSeekSource, TrackKind};
use std::{
    cell::Cell,
    fs::{File, OpenOptions as FileOptions},
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
    time::{Duration, Instant},
};

const EBML: u32 = 0x1a45dfa3;
const SEGMENT: u32 = 0x18538067;
const VOID: u32 = 0xec;
const CRC: u32 = 0xbf;
const INFO: u32 = 0x1549a966;
const TRACKS: u32 = 0x1654ae6b;
const CLUSTER: u32 = 0x1f43b675;
const BLOCK_GROUP: u32 = 0xa0;
const MAX_SIZE: u64 = 32 * 1024 * 1024 * 1024;
const MAX_NODES: u32 = 8_000_000;
const MAX_PATCHES: usize = 200_000;
const MAX_MASTER_DEPTH: u8 = 12;
// Canonical EBML header: DocType webm, versions 4/2 and full ID/size widths.
const HEADER: &[u8] = &[
    0x1a, 0x45, 0xdf, 0xa3, 0x9f, 0x42, 0x86, 0x81, 0x01, 0x42, 0xf7, 0x81, 0x01,
    0x42, 0xf2, 0x81, 0x04, 0x42, 0xf3, 0x81, 0x08, 0x42, 0x82, 0x84,
    b'w', b'e', b'b', b'm', 0x42, 0x87, 0x81, 0x04, 0x42, 0x85, 0x81, 0x02,
];

#[derive(Clone, Copy)]
pub(super) struct Element { pub id: u32, start: u64, pub body: u64, pub end: u64, pub unknown: bool }
pub(super) fn vint(input: &mut impl Read, id: bool) -> Result<(u64,u64,bool)> {
    let mut first = [0];
    input.read_exact(&mut first)?;
    ensure!(first[0] > 0, "Invalid EBML element.");
    let width = u64::from(first[0].leading_zeros()) + 1;
    ensure!(!id || width <= 4, "Invalid EBML element ID.");
    let mut value = u64::from(first[0] & if id { 255 } else { (0xffu16 >> width) as u8 });
    for _ in 1..width {
        input.read_exact(&mut first)?;
        value = (value << 8) | u64::from(first[0]);
    }
    let unknown = !id && value == (1u64 << (7 * width)) - 1;
    Ok((value,width,unknown))
}
pub(super) fn element(r: &mut (impl Read + Seek), start: u64, limit: u64) -> Result<Element> {
    r.seek(SeekFrom::Start(start))?;
    let (id,iw,_) = vint(r,true)?;
    let (size,sw,unknown) = vint(r,false)?;
    let body=start+iw+sw;
    let end = if unknown { limit } else { body.checked_add(size).context("Invalid EBML length.")? };
    ensure!(body<=end && end<=limit, "An EBML element leaves its parent.");
    Ok(Element{id:id as u32,start,body,end,unknown})
}
pub(super) fn uint(r: &mut (impl Read + Seek), el: Element) -> Result<u64> {
    let n = (el.end-el.body) as usize;
    ensure!((1..=8).contains(&n), "Invalid EBML integer.");
    r.seek(SeekFrom::Start(el.body))?;
    let mut b=[0;8];r.read_exact(&mut b[8-n..])?;Ok(u64::from_be_bytes(b))
}
pub(super) fn start(r: &mut (impl Read + Seek), len: u64) -> Result<(Element,u64)> {
    ensure!(len<=MAX_SIZE, "This video exceeds the native WebM export size limit.");
    let ebml=element(r,0,len)?;
    ensure!(ebml.id==EBML && !ebml.unknown && ebml.end<4096, "Not a supported Matroska header.");
    let mut at=ebml.body;
    let mut doc=false;
    while at<ebml.end {
        let e=element(r,at,ebml.end)?;
        ensure!(!e.unknown,"Invalid EBML header length.");
        match e.id {
            0x4282 => {
                let n=(e.end-e.body) as usize;
                ensure!(!doc && matches!(n,4|8),"Not a Matroska or WebM document.");
                let mut b=[0;8]; r.seek(SeekFrom::Start(e.body))?;r.read_exact(&mut b[..n])?;
                ensure!(matches!(&b[..n],b"matroska"|b"webm"),"Not a Matroska or WebM document.");
                doc=true;
            }
            0x4286|0x42f7 => ensure!(uint(r,e)?==1,"Unsupported EBML version."),
            0x42f2 => ensure!(uint(r,e)?<=4,"Unsupported EBML element ID width."),
            0x42f3 => ensure!(uint(r,e)?<=8,"Unsupported EBML element size width."),
            0x4287 => ensure!(uint(r,e)?<=4,"Unsupported Matroska document version."),
            0x4285 => ensure!(uint(r,e)?<=2,"Unsupported Matroska reader version."),
            VOID|CRC => {},
            _ => bail!("The source uses an unsupported EBML header extension."),
        }
        at=e.end;
    }
    ensure!(doc,"The Matroska header has no document type.");
    at=ebml.end;
    for _ in 0..32 {
        let next=element(r,at,len)?;
        if next.id==SEGMENT {
            ensure!(next.end==len,"Only a single self-contained Matroska segment can be exported.");
            return Ok((next,at));
        }
        ensure!(next.id==VOID && !next.unknown,"The input has unexpected data before its Segment.");
        at=next.end;
    }
    bail!("Missing Matroska Segment.")
}

pub(super) fn source(path:&Path)->Result<File> {
    let mut o=FileOptions::new();
    o.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut o,1); // allow concurrent readers only
    let f=o.open(path)?;
    let meta=f.metadata()?;
    ensure!(meta.is_file() && (36..=MAX_SIZE).contains(&meta.len()),"Choose a regular MKV or WebM video up to 32 GiB.");
    Ok(f)
}


struct TrackInfoSource {
    inner: ReadSeekSource<BufReader<File>>,
    remaining: Cell<usize>,
    calls: Cell<u32>,
    expires: Instant,
}
impl ByteSource for TrackInfoSource {
    fn len(&self) -> u64 { self.inner.len() }
    fn read_at(&self, offset: u64, data: &mut [u8]) -> std::io::Result<()> {
        let used=self.remaining.get();
        let calls=self.calls.get();
        if data.len()>8*1024*1024 || data.len()>used || calls==0 || Instant::now()>=self.expires {
            return Err(std::io::Error::other("Matroska metadata exceeded the native WebM inspection budget."));
        }
        self.remaining.set(used-data.len());
        self.calls.set(calls-1);
        self.inner.read_at(offset,data)
    }
}

pub(super) fn read_metadata(f: &mut File)->Result<filmcraft_matroska::MkvFile> {
    f.seek(SeekFrom::Start(0))?;
    let input=TrackInfoSource {
        inner:ReadSeekSource::new(BufReader::new(f.try_clone()?))?,
        remaining:Cell::new(32*1024*1024), calls:Cell::new(125_000),
        expires:Instant::now()+Duration::from_secs(8),
    };
    Ok(filmcraft_matroska::open_with(&input,&OpenOptions{index:false,verify_crc:false})?)
}

fn supported_tracks(f: &mut File)->Result<()> {
    let doc=read_metadata(f)?;
    ensure!(doc.attachments.is_empty() && (1..=16).contains(&doc.tracks.len()),"This MKV has attachments or too many tracks for lossless WebM.");
    let mut video=0;
    for t in &doc.tracks {
        ensure!(t.encodings.is_empty() && t.frames_readable(),"Encrypted or transformed packets cannot be copied to WebM.");
        match (&t.kind,&t.codec) {
            (TrackKind::Video, Codec::Vp8|Codec::Vp9{..}|Codec::Av1{..}) => video+=1,
            (TrackKind::Audio, Codec::Vorbis{headers}) if headers.len()==3 => {}
            (TrackKind::Audio, Codec::Opus{head}) => {
                ensure!(head.starts_with(b"OpusHead") && head.len()>=19,"Invalid Opus header.");
                let skip=u64::from(u16::from_le_bytes([head[10],head[11]]));
                let delay=(skip*1_000_000_000).div_ceil(48_000);
                ensure!(t.codec_delay_ns.abs_diff(delay)<=1 && t.seek_pre_roll_ns>=80_000_000,
                    "The Opus pre-skip and container preroll do not agree.");
            }
            _ => bail!("WebM stream copy requires VP8, VP9 or AV1 video and optional Opus or Vorbis audio. Other tracks are not silently removed."),
        }
    }
    ensure!(video>=1,"No WebM-compatible video track was found.");
    Ok(())
}

// WebM subset from The WebM Project container guidelines and the IETF Matroska
// element registry. Conservative on indexing and extension/encryption; do not
// discard unknown metadata or content to make unsupported files appear valid.
fn master(parent:u32,child:u32)->Option<bool> {
    let nested: &[u32]=match parent {
        SEGMENT => &[0x114d9b74,INFO,CLUSTER,TRACKS,0x1c53bb6b,0x1043a770,0x1254c367],
        0x114d9b74 => &[0x4dbb],
        CLUSTER => &[BLOCK_GROUP],
        TRACKS => &[0xae],
        0x1c53bb6b => &[0xbb],
        0x1043a770 => &[0x45b9],
        0x1254c367 => &[0x7373],
        BLOCK_GROUP => &[0x75a1],
        0xae => &[0xe0,0xe1],
        0xbb => &[0xb7],
        0x45b9 => &[0xb6],
        0x7373 => &[0x63c0,0x67c8],
        0x75a1 => &[0xa6],
        0xe0 => &[0x55b0,0x7670],
        0xb6 => &[0x80,0xb6],
        0x67c8 => &[0x67c8],
        0x55b0 => &[0x55d0],
        _ => &[],
    };
    if nested.contains(&child) {return Some(true);}
    let raw:&[u32]=match parent {
        INFO => &[0x2ad7b1,0x4489,0x4461,0x7ba9,0x4d80,0x5741],
        CLUSTER => &[0xe7,0xab,0xa3,0xa7],
        0x4dbb => &[0x53ab,0x53ac],
        BLOCK_GROUP => &[0xa1,0x9b,0xfb,0x75a2],
        0xae => &[0xd7,0x73c5,0x83,0xb9,0x88,0x55aa,0x9c,0x23e383,0x536e,0x22b59c,
            0x86,0x63a2,0x258688,0x56aa,0x56bb,0x55ee],
        0xbb => &[0xb3],
        0xe0 => &[0x9a,0x53b8,0x53c0,0xb0,0xba,0x54aa,0x54bb,0x54cc,0x54dd,0x54b0,0x54ba,0x54b2,0x54b3],
        0xe1 => &[0xb5,0x78b5,0x9f,0x6264],
        0xb7 => &[0xf7,0xf1,0xf0,0xb2,0x5378],
        0xb6 => &[0x73c4,0x5654,0x91,0x92],
        0x63c0 => &[0x68ca,0x63ca,0x63c5],
        0x67c8 => &[0x45a3,0x447a,0x4484,0x4487,0x4485],
        0xa6 => &[0xa5,0xee],
        0x55b0 => &[0x55b1,0x55b2,0x55b3,0x55b4,0x55b5,0x55b6,0x55b7,0x55b8,0x55b9,0x55ba,0x55bb,0x55bc,0x55bd],
        0x7670 => &[0x7671,0x7672,0x7673,0x7674,0x7675],
        0x80 => &[0x85,0x437c,0x437e],
        0x55d0 => &[0x55d1,0x55d2,0x55d3,0x55d4,0x55d5,0x55d6,0x55d7,0x55d8,0x55d9,0x55da],
        _ => &[],
    };
    raw.contains(&child).then_some(false)
}

struct Scan { nodes: u32, patches: Vec<(u64,u64)>, clusters: u32, expires: Instant }
impl Scan {
    fn walk(&mut self, r: &mut (impl Read+Seek), p: Element, depth:u8)->Result<()> {
        ensure!(depth<=MAX_MASTER_DEPTH,"Matroska metadata nesting exceeds its WebM export budget.");
        let mut at=p.body;
        while at<p.end {
            if self.nodes % 256==0 { ensure!(Instant::now()<self.expires,"Matroska structure scan took too long."); }
            ensure!(self.nodes<MAX_NODES,"Matroska structure exceeds its WebM export budget.");
            self.nodes+=1;
            let e=element(r,at,p.end)?;
            ensure!(!e.unknown,"Native WebM export requires finite clusters and metadata.");
            at=e.end;
            if e.id==VOID {continue;}
            // WebM does not keep MKV CRCs or the unlinked SegmentUUID. Replace
            // just these elements with equal-length EBML void padding. All
            // Segment-relative SeekHead/Cue positions and cluster sizes survive.
            if e.id==CRC || (p.id==INFO && e.id==0x73a4) {
                let n=e.end-e.start;
                ensure!(e.end-e.body == if e.id==CRC {4} else {16}, "Invalid Matroska bookkeeping element.");
                ensure!(self.patches.len()<MAX_PATCHES && (2..=127).contains(&n),
                    "Too much Matroska bookkeeping for WebM stream copy.");
                self.patches.push((e.start,n));
                continue;
            }
            let nested=master(p.id,e.id).with_context(||format!("Matroska element 0x{:x} is outside the native WebM subset.",e.id))?;
            if e.id==CLUSTER {self.clusters+=1;}
            if nested {self.walk(r,e,depth+1)?;}
            // Do not mark arbitrary addition mappings as WebM; only the
            // standard WebM alpha BlockAdditional ID is accepted.
            if matches!(e.id,0x55ee|0xee|0x53c0) {ensure!(uint(r,e)?<=1,"This track has unsupported block additions.");}
            if e.id==0x54b2 {ensure!(uint(r,e)?==0,"Only pixel display sizes are supported by native WebM export.");}
            if e.id==0x53b8 {ensure!(matches!(uint(r,e)?,0..=3|11),"This stereo layout is outside the native WebM subset.");}
        }
        Ok(())
    }
}

pub(super) fn export(path:&Path,temp:&Path)->Result<()> {
    let mut file=source(path)?;
    let len=file.metadata()?.len();
    let (segment,from)=start(&mut file,len)?;
    supported_tracks(&mut file)?;
    let mut file=BufReader::with_capacity(64*1024,file);
    let mut scan=Scan{nodes:0,patches:Vec::new(),clusters:0,expires:Instant::now()+Duration::from_secs(30)};
    scan.walk(&mut file,segment,0)?;
    ensure!(scan.clusters>0,"The source does not contain any video clusters.");
    let mut output=BufWriter::with_capacity(256*1024,FileOptions::new().write(true).create_new(true).open(temp)?);
    output.write_all(HEADER)?;
    file.seek(SeekFrom::Start(from))?;
    let mut at=from;
    for (start,size) in scan.patches {
        let copy=start-at;
        ensure!(std::io::copy(&mut (&mut file).take(copy),&mut output)?==copy,"The source changed during WebM export.");
        let padding=[0u8;127];
        output.write_all(&[0xec,0x80 | ((size-2) as u8)])?;
        output.write_all(&padding[..(size-2) as usize])?;
        file.seek(SeekFrom::Start(start+size))?;
        at=start+size;
    }
    let rest=len-at;
    ensure!(std::io::copy(&mut file.take(rest),&mut output)?==rest,"The source changed during WebM export.");
    output.flush()?;
    Ok(())
}

