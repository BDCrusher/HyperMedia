//! Windows integration gate for JPEG XL progressive and display HDR routes.
//! Run with the output folder from make-viewing-fixtures.py.
use anyhow::{Context, Result, ensure};
use rf_win::look::{decode, hdr_viewer};
use std::path::{Path,PathBuf};

fn pq_decode(u: f64) -> f64 {
    let x=u.powf(32./2523.);
    10_000.*((x-3424./4096.).max(0.)/(2413./128.-2392./128.*x)).powf(16384./2610.)
}
fn hlg_decode(u: f64) -> f64 {
    let scene=if u<=0.5 { u*u/3. } else {(((u-0.559_910_7)/0.178_832_77).exp()+0.284_668_92)/12.};
    1_000.*scene.powf(1.2)
}
fn sdr_code(lin: f64) -> u8 {
    let lin=lin.clamp(0.,1.);
    ((if lin<=0.0031308 {12.92*lin} else {1.055*lin.powf(1./2.4)-0.055})*255.).round() as u8
}

fn hdr_png(src: &Path) -> Result<image::ImageBuffer<image::Rgba<u16>,Vec<u16>>> {
    let out=src.with_extension(format!("qa-{}.png",std::process::id()));
    hdr_viewer::save_reconstructed_hdr_png(src,&out)?;
    let bytes=std::fs::read(&out)?;
    std::fs::remove_file(out)?;
    ensure!(bytes.windows(8).any(|w|w==b"cICP\x09\x10\x00\x01"),"expected 16-bit Rec.2020 PQ PNG");
    Ok(image::load_from_memory(&bytes)?.into_rgba16())
}


fn boxes(data:&[u8]) -> impl Iterator<Item=([u8;4],&[u8])> {
    let mut tail=&data[12..];
    std::iter::from_fn(move || {
        if tail.len()<8 { return None; }
        let size=u32::from_be_bytes(tail[..4].try_into().ok()?) as usize;
        if !(8..=tail.len()).contains(&size) { return None; }
        let tag=tail[4..8].try_into().ok()?;
        let payload=&tail[8..size];
        tail=&tail[size..];
        Some((tag,payload))
    })
}

fn synthesize_gain_cases(root:&Path) -> Result<()> {
    // The reference encoder already compressed the ICC when it created the
    // independent still fixture. Extract exactly that bitfield and repackage it
    // byte-aligned as prescribed by the JPEG XL gain-map bundle.
    use jxl_oxide_common::Bundle;
    let still=std::fs::read(root.join("icc-progressive.jxl"))?;
    let mut stream=Vec::new();
    for (t,p) in boxes(&still) {
        match &t { b"jxlc"=>stream.extend_from_slice(p), b"jxlp"=>stream.extend_from_slice(&p[4..]), _=>{} }
    }
    let mut bits=jxl_bitstream::Bitstream::new(&stream);
    let header=jxl_image::ImageHeader::parse(&mut bits,())?;
    ensure!(header.metadata.colour_encoding.want_icc());
    let start=bits.num_read_bits();
    let coded=jxl_color::icc::read_icc(&mut bits)?;
    let ref_icc=jxl_color::icc::decode_icc(&coded)?;
    let size=bits.num_read_bits()-start;
    let mut compressed=vec![0u8;size.div_ceil(8)];
    for i in 0..size {
        let sb=start+i;
        compressed[i/8]|=((stream[sb/8]>>(sb%8))&1)<<(i%8);
    }
    ensure!(jxl::api::JxlColorProfile::from_raw_bytes(&[],&compressed)?==jxl::api::JxlColorProfile::Icc(ref_icc));
    let source=std::fs::read(root.join("reverse-source.jxl"))?;
    let wrap=|out:&mut Vec<u8>,tag:&[u8;4],p:&[u8]| {
        out.extend_from_slice(&((p.len()+8) as u32).to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(p);
    };
    for (name,profile) in [("reverse-alt-icc",&compressed[..]),("reverse-bad-icc",&[255;17][..])] {
        let mut fixture=source[..12].to_vec();
        for (tag,p) in boxes(&source) {
            if &tag!=b"jhgm" { wrap(&mut fixture,&tag,p);continue; }
            let n=u16::from_be_bytes(p[1..3].try_into()?) as usize;
            let i=3+n;
            let j=i+1+p[i] as usize;
            let old=u32::from_be_bytes(p[j..j+4].try_into()?) as usize;
            let mut gain=p[..i].to_vec();
            gain.push(0);
            gain.extend_from_slice(&(profile.len() as u32).to_be_bytes());
            gain.extend_from_slice(profile);
            gain.extend_from_slice(&p[j+4+old..]);
            wrap(&mut fixture,&tag,&gain);
        }
        std::fs::write(root.join(format!("{name}.jxl")),fixture)?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let root=PathBuf::from(std::env::args_os().nth(1).context("Missing fixture directory")?).canonicalize()?;
    for (name,fast) in [("fast-srgb",true),("pq-progressive",false),("p3-progressive",false),("icc-progressive",false),("animated-preview",false)] {
        let src=root.join(format!("{name}.jxl"));
        let t=std::time::Instant::now();
        let mut first=None;
        let done=decode::decode_progressive_jxl(&src,4096,|p|{
            assert!(first.is_none(),"more than one partial preview");
            first=Some((t.elapsed(),p));
        })?;
        ensure!(done.is_some()==fast,"wrong authoritative path: {name}");
        let (time,p)=first.with_context(||format!("no first preview: {name}"))?;
        ensure!(p.width.max(p.height)<=1024 && p.data.chunks_exact(4).any(|pix|pix[0]>32 && pix[3]>0),"blank preview: {name}");
        let elapsed=t.elapsed();
        if name=="animated-preview" {
            let (stream,result)=decode::JxlStream::open(&src,1920)?.context("no animated timeline")?;
            ensure!(stream.frame_count()==3 && (stream.original_frame_duration_ms(1).unwrap()-120.).abs()<0.01);
            ensure!(result.width==768 && result.height==512);
        } else {
            let native=decode::decode_native_jxl(&src,4096)?;
            ensure!(native.width==1500 && native.height==960);
            if let Some(done)=done {
                let delta=done.frames[0].0.data.iter().zip(native.frames[0].0.data.iter())
                    .map(|(a,b)|a.abs_diff(*b)).max().unwrap();
                ensure!(delta<=2,"fast final changed authoritative SDR pixels by {delta} levels");
            }
        }
        println!("{name} first {:.1}ms, preview stage {:.1}ms, {}x{}",time.as_secs_f64()*1000.,elapsed.as_secs_f64()*1000.,p.width,p.height);
    }

    for (file,convert) in [("gray-pq",pq_decode as fn(f64)->f64),("gray-hlg",hlg_decode)] {
        let image=hdr_png(&root.join(format!("{file}.jxl")))?;
        ensure!(image.dimensions()==(3,1));
        for (i,input) in [32768.,49152.,57344.].into_iter().enumerate(){
            let expected=convert(input/65535.);
            let out=image.get_pixel(i as u32,0).0;
            ensure!(out[3]==65535 && out[..3].iter().all(|&code| (pq_decode(f64::from(code)/65535.)-expected).abs()<=expected*0.0006 + 0.05),
                "{file}: {out:?}, expected {expected} nits");
        }
        println!("{file} independently verified against reference transfer math");
    }

    synthesize_gain_cases(&root)?;
    let good=root.join("reverse-alt-icc.jxl");
    let bad=root.join("reverse-bad-icc.jxl");
    ensure!(hdr_viewer::jxl_gain_map_hint(&good) && !hdr_viewer::jxl_gain_map_hint(&bad),"alternate ICC validation");
    let img=hdr_png(&good)?;
    let sdr=decode::decode_native_jxl(&good,4096)?;
    ensure!(sdr.width==6 && sdr.height==1);
    let rejected_sdr=decode::decode_native_jxl(&bad,4096)?;
    ensure!(rejected_sdr.frames[0].0.data!=sdr.frames[0].0.data);
    for (i,(base,gain)) in [0_u16,8192,20480,32768,49152,57344].into_iter()
        .zip([0_u8,32,64,128,192,255]).enumerate() {
        let pq = img.get_pixel(i as u32,0).0;
        ensure!(pq[..3].iter().all(|&v| v.abs_diff(base)<=2));
        let base=pq_decode(f64::from(base)/65535.) / 203.;
        let stops=1.+3.*(f64::from(gain)/255.).sqrt();
        let lin=((base+0.1)*2_f64.powf(-stops)-0.02).max(0.);
        let want=sdr_code(lin);
        let got=&sdr.frames[0].0.data[i*4..i*4+4];
        ensure!(got[3]==255 && got[..3].iter().all(|v| v.abs_diff(want)<=1),"reverse authored SDR {i}: {got:?} != {want}");
    }
    println!("Valid compressed ICC alternate: authored SDR ±1 code, HDR original ±2; malformed ICC omitted");

    let cropped=root.join(format!("qa-exact-{}.jxl",std::process::id()));
    let rotated=root.join(format!("qa-rotate-{}.jxl",std::process::id()));
    use rf_win::look::jxl_animation_export::JxlAnimationTransform;
    let turns=JxlAnimationTransform{clockwise_turns:1,..Default::default()};
    // Source is 6x1. After rotation, 25..75% rounded outward selects
    // original samples 1,2,3,4 from the middle of the 1x6 oriented canvas.
    rf_win::look::jxl_uint_tiff::save_jxl(&good,&cropped,Some(([0.,0.25,1.,0.75],turns)))?;
    ensure!(hdr_viewer::jxl_gain_map_hint(&cropped),"full-resolution gain crop did not retain its map");
    let cropped_render=decode::decode_native_jxl(&cropped,4096)?;
    ensure!((cropped_render.width,cropped_render.height)==(1,4));
    ensure!(cropped_render.frames[0].0.data==sdr.frames[0].0.data[4..20],"cropped gain map shifted authored SDR pixels");
    let hdr_cropped=hdr_png(&cropped)?;
    for y in 0..4 { ensure!(hdr_cropped.get_pixel(0,y)==img.get_pixel(y+1,0)); }
    rf_win::look::jxl_animation_export::save_jxl_orientation_edit(&good,&rotated,turns)?;
    ensure!(hdr_viewer::jxl_gain_map_hint(&rotated),"orientation-only gain edit lost its map");
    let rotated_render=decode::decode_native_jxl(&rotated,4096)?;
    ensure!((rotated_render.width,rotated_render.height)==(1,6));
    ensure!(rotated_render.frames[0].0.data==sdr.frames[0].0.data);
    std::fs::remove_file(cropped)?;
    std::fs::remove_file(rotated)?;
    println!("Full-resolution gain-map crop and orientation edit stay aligned in SDR and HDR");

    Ok(())
}

