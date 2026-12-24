//! Gate for the offline HEIF path. Run with a clean DirectLook profile.
use rf_win::look::{decode,heif_native,hdr_viewer,hdr_avif};
use std::{path::PathBuf,time::Instant};

fn main() -> anyhow::Result<()> {
    use anyhow::{Context,ensure};
    let args=std::env::args_os().skip(1).map(PathBuf::from).collect::<Vec<_>>();
    let path=args.first().context("Pass an absolute HEIC path")?;
    ensure!(heif_native::supports(path),"This build has no bundled HEIF decoder");
    ensure!(!hdr_avif::available(),"Use a profile with no FFmpeg");
    let clock=Instant::now();
    let id=rf_core::diagnostics::start();
    let image=decode::decode_picture(path,1024)?;
    let elapsed=clock.elapsed().as_millis();
    ensure!(image.height>0 && image.width>0 && image.frames.len()==1,"Invalid preview");
    let stats=rf_core::diagnostics::snapshot(id).context("No decode metrics")?;
    let native_preview=stats.metrics.get("image.codec").and_then(|v|v.label.as_deref())==Some("Bundled libheif and libde265");
    let native_tagged=stats.metrics.get("image.color_output").and_then(|v|v.label.as_deref())==Some("high precision HDR still to sRGB");
    ensure!(native_preview || native_tagged,"Default image viewer took a system codec fallback");
    println!("DISPLAY {}x{} native={} tagged_hdr={} elapsed_ms={} EXIF={}",image.width,image.height,native_preview,native_tagged,elapsed,image.exif.len());
    if let Some(reference)=args.get(2) {
        let (live,p,t)=hdr_avif::read(path,None)?;
        let (oracle,p2,t2)=hdr_avif::read(path,Some(reference))?;
        ensure!(live.dimensions()==oracle.dimensions() && (p,t)==(p2,t2),"HEIF HDR geometry or tags disagree");
        let mut sum=0u64;
        let mut max=0u16;
        let mut count=0;
        for (live,oracle) in live.pixels().zip(oracle.pixels()) {
            for c in 0..3 {
                let diff=live[c].abs_diff(oracle[c]);
                sum+=u64::from(diff);
                max=max.max(diff);
                count+=1;
            }
        }
        let mean=sum as f64/count as f64;
        println!("HDR vs reference color codes: mean={mean:.2}/65535 max={max}/65535, tags={p}/{t}");
        ensure!(mean<950.,"HEIF HDR color does not match the reference closely enough");
    }
    if let Some(out)=args.get(1) {
        hdr_viewer::save_reconstructed_hdr_png(path,out)?;
        let bytes=std::fs::read(out)?;
        ensure!(bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes[24]==16,"HDR export is not 16-bit PNG");
        ensure!(bytes.windows(4).any(|w|w==b"cICP"),"HDR export omitted cICP");
        println!("EXPORT RGBA16 cICP bytes={}",bytes.len());
    }
    Ok(())
}
