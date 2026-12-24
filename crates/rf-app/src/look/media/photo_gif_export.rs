//! GIF saves keep the complete animated canvas, not the small viewer previews.
use super::{Orientation, Pair, copy_rgba};
use anyhow::{Context, Result, ensure};
use image::{
    Delay, Frame, RgbaImage,
    codecs::gif::{GifEncoder, Repeat},
};
use rf_win::look::decode::{AnimationRepeat, visit_timed_animation};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    fs::{File, OpenOptions},
    io::{BufWriter, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub(super) fn supported(path: &Path) -> bool {
    path.extension().is_some_and(|e| {
        ["gif", "png", "apng", "webp", "jxl", "avif", "avifs"]
            .iter()
            .any(|k| e.eq_ignore_ascii_case(k))
    })
}

static SERIAL: AtomicU64 = AtomicU64::new(0);

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
fn temporary(target: &Path) -> Result<(Temp, File)> {
    let parent = target.parent().context("Missing GIF output folder")?;
    for _ in 0..64 {
        let id = SERIAL.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(".directlook-gif-{}-{id}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => return Ok((Temp(path), f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!("Could not create a new GIF export temporary file")
}

pub(super) fn save(
    source: &Path,
    target: &Path,
    orientation: Orientation,
    crop: Option<Pair>,
) -> Result<usize> {
    ensure!(
        supported(source),
        "Animated GIF export supports GIF, APNG, WebP, JPEG XL, and AVIF"
    );
    ensure!(
        target.symlink_metadata().is_err(),
        "Output already exists; choose a new GIF file name"
    );
    let (temp, file) = temporary(target)?;
    let mut out = BufWriter::new(file);
    let count = {
        let mut gif = GifEncoder::new_with_speed(&mut out, 12);
        let mut shape = None;
        visit_timed_animation(source, |idx, frame, delay, repeat| {
            let (mut pixels, w, h) = copy_rgba(
                &frame.data,
                (frame.width as usize, frame.height as usize),
                orientation,
                crop,
            )?;
            ensure!(
                shape.replace((w, h)).is_none_or(|old| old == (w, h)),
                "Animation frame canvas dimensions changed"
            );
            if idx == 0 {
                match repeat {
                    AnimationRepeat::Once => {}
                    AnimationRepeat::Infinite => gif.set_repeat(Repeat::Infinite)?,
                    AnimationRepeat::More(n) => gif.set_repeat(Repeat::Finite(n))?,
                }
            }
            // GIF supports transparent or opaque. Normalize partial alpha
            // before quantization rather than treating any tiny alpha as opaque.
            for p in pixels.chunks_exact_mut(4) {
                if p[3] < 128 {
                    p.fill(0);
                } else {
                    p[3] = 255;
                }
            }
            let (n, d) = delay.numer_denom_ms();
            let d = u64::from(d) * 10;
            let ticks = (u64::from(n) + (d / 2)) / d;
            ensure!(
                ticks <= u64::from(u16::MAX),
                "A frame delay exceeds the GIF time limit"
            );
            let rgba =
                RgbaImage::from_raw(w, h, pixels).context("Invalid animation frame layout")?;
            gif.encode_frame(Frame::from_parts(
                rgba,
                0,
                0,
                Delay::from_numer_denom_ms(ticks as u32 * 10, 1),
            ))?;
            Ok(())
        })?
    }; // Write the GIF trailer before flushing and publishing the file.
    out.flush()?;
    // GifEncoder writes its trailer on Drop. Confirm it was actually written
    // before replacing the temporary filename (Drop cannot report errors).
    out.get_ref().sync_all()?;
    drop(out);
    {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = File::open(&temp.0)?;
        f.seek(SeekFrom::End(-1))?;
        let mut b = [0];
        f.read_exact(&mut b)?;
        ensure!(b == [0x3b], "Animation export did not write a GIF trailer");
    }
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let from = wide(&temp.0);
    let to = wide(target);
    // Without REPLACE_EXISTING this is atomic and will not clobber a file
    // that appears at the same name between Save As and export completion.
    use windows::{
        Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW},
        core::PCWSTR,
    };
    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    }?;
    Ok(count)
}
