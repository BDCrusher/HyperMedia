//! Bounded FilmCraft fallback for lossless-JPEG (SOF3) DNG sensor files.
use anyhow::{Context, Result, ensure};
use filmcraft_dng::{Dng,raw,tiff::{Tiff,Ifd,tags}};
use image::{RgbaImage,Rgba};

const MAX_IN:usize=128*1024*1024;
const MAX_PIXELS:usize=24_000_000;
const MAX_CODED_SAMPLES:usize=32_000_000;
const MAX_CHUNKS:usize=16_384;
static ACTIVE:std::sync::Mutex<()>=std::sync::Mutex::new(());

fn guard_ifds(tiff:&Tiff<'_>, first:u64)->Result<()> {
    let mut work=vec![(first,0usize)];
    let mut seen=std::collections::BTreeSet::new();
    while let Some((offset,depth))=work.pop() {
        if offset==0 || !seen.insert(offset){continue;}
        ensure!(seen.len()<=64 && depth<=4,"DNG directory traversal limit");
        let (ifd,next)=tiff.read_ifd(offset,depth)?;
        for e in &ifd.entries {
            // Bound every vector the third-party parser could materialize.
            let limit=if e.tag==tags::SUB_IFDS {64} else {131_072};
            ensure!(e.count<=limit,"DNG metadata count limit");
        }
        if let Some(sub)=ifd.get(tags::SUB_IFDS) {
            work.extend(tiff.uints(sub)?.into_iter().map(|n|(n,depth+1)));
        }
        work.push((next,depth));
        ensure!(work.len()<=512,"DNG directory reference limit");
    }
    Ok(())
}

fn sample_budget(tiff:&Tiff<'_>, ifd:&Ifd, l:&raw::RawLayout)->Result<()> {
    let exists=|tag|ifd.get(tag).is_some();
    let tag=|tag|->Result<usize>{
        let e=ifd.get(tag).context("Missing DNG layout tag")?;
        Ok(usize::try_from(tiff.uint(e)?)?)
    };
    ensure!(l.compression==7,"Not a lossless-JPEG DNG");
    ensure!(l.width.saturating_mul(l.height)<=MAX_PIXELS && l.samples_per_pixel<=3,"DNG sensor allocation limit");
    let (n,samples)=if exists(tags::TILE_OFFSETS) && exists(tags::TILE_BYTE_COUNTS) {
        let w=tag(tags::TILE_WIDTH)?;
        let h=tag(tags::TILE_LENGTH)?;
        ensure!((1..=8192).contains(&w) && (1..=8192).contains(&h),"DNG tile dimension limit");
        let n=l.width.div_ceil(w).saturating_mul(l.height.div_ceil(h));
        (n,n.saturating_mul(w).saturating_mul(h))
    }else{
        ensure!(!exists(tags::TILE_OFFSETS) && exists(tags::STRIP_OFFSETS) && exists(tags::STRIP_BYTE_COUNTS),"Invalid DNG strips");
        let rows=if exists(tags::ROWS_PER_STRIP){tag(tags::ROWS_PER_STRIP)?.clamp(1,l.height)}else{l.height};
        (l.height.div_ceil(rows),l.width.saturating_mul(l.height))
    };
    ensure!(n<=MAX_CHUNKS && samples.saturating_mul(l.samples_per_pixel)<=MAX_CODED_SAMPLES,"DNG coded allocation limit");
    Ok(())
}

pub(super) fn decode(bytes:&[u8], max_side:u32)->Result<(RgbaImage,u32,u32,u8)> {
    ensure!(bytes.len()<=MAX_IN,"DNG input exceeds the native compressed decoder limit");
    let (tiff,first)=Tiff::new(bytes)?;
    guard_ifds(&tiff,first)?;
    let ifds=tiff.all_ifds(first)?;
    let raw_ifd=raw::find_raw_ifd(&tiff,&ifds)?;
    let layout=raw::layout(&tiff,raw_ifd)?;
    sample_budget(&tiff,raw_ifd,&layout)?;
    let orientation=ifds.first().and_then(|d|d.get(274)).or_else(||raw_ifd.get(274))
        .and_then(|e|tiff.uint(e).ok()).filter(|n|(1..=8).contains(n)).unwrap_or(1)as u8;
    // A speculative gallery thumbnail may already be developing this or a nearby DNG.
    // A full viewer request must wait rather than failing to open a valid RAW file.
    let _active=if max_side>=1024 {
        ACTIVE.lock().map_err(|_|anyhow::anyhow!("Native compressed DNG worker was interrupted"))?
    } else {
        ACTIVE.try_lock().map_err(|_|anyhow::anyhow!("Native compressed DNG worker is busy"))?
    };
    let parsed=Dng::parse(bytes)?;
    let d=parsed.develop()?;
    ensure!(d.width>0 && d.height>0 && d.width<=layout.width && d.height<=layout.height
        && d.rgba.len()==d.width*d.height*4,"Invalid developed DNG dimensions");
    let width=d.width as u32;
    let height=d.height as u32;
    let (w,h)=super::fit(width,height,max_side.clamp(1,4096));
    let channel=|v:f32| {
        let v=v.clamp(0.,1.);
        ((if v<=0.0031308 {12.92*v}else{1.055*v.powf(1./2.4)-0.055})*255.).round()as u8
    };
    let img=RgbaImage::from_fn(w,h,|x,y|{
        let x=((2*x as usize+1)*d.width/(2*w as usize)).min(d.width-1);
        let y=((2*y as usize+1)*d.height/(2*h as usize)).min(d.height-1);
        let i=(y*d.width+x)*4;
        Rgba([channel(d.rgba[i]),channel(d.rgba[i+1]),channel(d.rgba[i+2]),255])
    });
    Ok((img,width,height,orientation))
}

