use std::{fs::File, io::{BufWriter, Write}, path::Path};
use rf_player::{Frame, Planes};
fn raw(frame: &Frame, out: &mut impl Write) -> anyhow::Result<()> {
    match &frame.planes {
        Planes::Yuv8 { planes, .. } => for p in planes { out.write_all(p)?; },
        Planes::Yuv16 { planes, .. } => for p in planes {
            let mut bytes = Vec::with_capacity(p.len() * 2);
            bytes.extend(p.iter().flat_map(|x| x.to_le_bytes()));
            out.write_all(&bytes)?;
        },
        _ => anyhow::bail!("expected planar YUV output"),
    }
    Ok(())
}
fn main() -> anyhow::Result<()> {
    static SAW_NATIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    filmcraft_codecs::gop::set_streaming_frame_reserve(|name, _| {
        if name == "dav1d AV1" { SAW_NATIVE.store(true, std::sync::atomic::Ordering::Relaxed); }
        None
    });
    let a: Vec<_> = std::env::args().collect();
    let media = rf_player::open(Path::new(&a[1]))?;
    let n: usize = a[3].parse()?;
    let fps = media.info().video.as_ref().unwrap().frame_rate.as_f64();
    let mut out = BufWriter::new(File::create(&a[2])?);
    let at = |i| media.frame_at((i as f64 + 0.5) / fps);
    for i in 0..n { raw(&at(i)?, &mut out)?; }
    let mut seeks = BufWriter::new(File::create(&a[4])?);
    for i in [n - 1, 0, 37, 2, n - 2, 29] {
        let f = at(i)?;
        anyhow::ensure!((f.pts - i as f64 / fps).abs() < 0.0001, "seek {i} PTS was {}", f.pts);
        raw(&f, &mut seeks)?;
    }
    anyhow::ensure!(SAW_NATIVE.load(std::sync::atomic::Ordering::Relaxed), "not dav1d");
    out.flush()?;
    seeks.flush()?;
    println!("frames={n} fps={fps} seek=6 hw_frames={}", filmcraft_codecs::hw::hw_stats().frames);
    Ok(())
}

