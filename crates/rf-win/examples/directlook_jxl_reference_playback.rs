//! Integration probe for the same JPEG XL raster/timeline paths used by DirectLook.
use anyhow::{Context, Result, ensure};
use rf_win::look::decode::{JxlStream, decode_native_jxl_with_cms};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let source = PathBuf::from(args.next().context("input JPEG XL")?);
    let dest = PathBuf::from(args.next().context("scratch output directory")?);
    let codec_dir = args.next().map(PathBuf::from);
    let mut out = BufWriter::new(File::create(dest.join("display.bgra"))?);
    if let Some((mut reader, first)) = JxlStream::open(&source, 4096)? {
        let count = reader.frame_count();
        let mut checksums = Vec::new();
        let mut time = Vec::new();
        let (w, h) = (first.frames[0].0.width, first.frames[0].0.height);
        ensure!((w as u64) * (h as u64) * (count as u64) <= 20_000_000, "QA output limit");
        // Compare every output byte and timing after reversing direction, not only
        // the first frames still in the playback cache.
        let hash = |b: &[u8]| {
            use std::hash::{Hash, Hasher};
            let mut h = std::hash::DefaultHasher::new();
            b.hash(&mut h);
            h.finish()
        };
        for i in 0..count {
            let (frame, delay) = reader.frame(i, || false)?.context("missing frame")?;
            ensure!((frame.width, frame.height) == (w, h));
            if i == 0 {
                ensure!(frame.data == first.frames[0].0.data);
            }
            checksums.push((hash(&frame.data), delay));
            out.write_all(&frame.data)?;
            time.push([reader.original_frame_duration_ms(i).unwrap(), f64::from(delay)]);
        }
        for i in (0..count).rev() {
            let (frame, delay) = reader.frame(i, || false)?.context("seek failed")?;
            ensure!((hash(&frame.data), delay) == checksums[i], "different frame after seeking to {i}");
        }
        println!("{w} {h} {count} {}", reader.original_loop_count());
        println!("{time:?}");
    } else {
        let f = decode_native_jxl_with_cms(&source, 4096, codec_dir.as_deref())?;
        let b = &f.frames.first().context("missing still")?.0;
        ensure!((b.width as u64) * (b.height as u64) <= 12_000_000, "QA output limit");
        out.write_all(&b.data)?;
        println!("{} {} 1 0", b.width, b.height);
        println!("[]");
    }
    out.flush()?;
    Ok(())
}

