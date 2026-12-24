//! Exact 8-bit sRGB RGBA still AVIF using the optional, installed FFmpeg pack.
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::HANDLE,
    System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
};

const MAX_SOURCE: u64 = 128 << 20;
const MAX_PIXELS: u64 = 8_388_608;
const MAX_OUTPUT: u64 = 64 << 20;
const MAX_COMMIT: usize = 1 << 30;
static SERIAL: AtomicUsize = AtomicUsize::new(0);
static GATE: Mutex<()> = Mutex::new(());

/// Source must be the app's generated, color-normalized RGBA8 sRGB PNG, not
/// an original user file. It need not have an explicit profile: the caller
/// already provided sRGB samples. No arbitrary source metadata is imported.
pub(super) fn encode(source_png: &Path, target_avif: &Path) -> Result<()> {
    let exe = super::formats::installed()
        .context("Install the optional FFmpeg pack to save lossless AVIF")?;
    encode_with(&exe, source_png, target_avif)
}

/// Memory front end for the photo export path; staging and publication of the
/// final user file stay with the caller.
pub(super) fn encode_png_bytes(input: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        (45..=MAX_SOURCE).contains(&(input.len() as u64)),
        "Invalid or oversized source PNG"
    );
    let scratch = Stage::new(&std::env::temp_dir().join("directlook-avif.tmp"))?;
    let source = scratch.0.join("source.png");
    let mut source_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&source)?;
    source_file.write_all(input)?;
    drop(source_file);
    let target = scratch.output();
    encode(&source, &target)?;
    let file = File::open(&target)?;
    let len = file.metadata()?.len();
    ensure!(
        (16..=MAX_OUTPUT).contains(&len),
        "Invalid lossless AVIF output size"
    );
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len as usize)?;
    file.take(MAX_OUTPUT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == len,
        "Lossless AVIF output changed while reading"
    );
    Ok(bytes)
}

fn encode_with(exe: &Path, source: &Path, target: &Path) -> Result<()> {
    let _slot = GATE
        .try_lock()
        .map_err(|_| anyhow::anyhow!("Another lossless AVIF conversion is running"))?;
    ensure!(
        exe.is_absolute()
            && source.is_absolute()
            && target.is_absolute()
            && target.symlink_metadata().is_err(),
        "Invalid lossless AVIF input or existing destination"
    );
    let mut source_lock = OpenOptions::new().read(true).share_mode(1).open(source)?;
    validate_source(&mut source_lock)?;
    let stage = Stage::new(target)?;
    let staged = stage.output();
    let mut child = Job(
        Command::new(exe)
            .creation_flags(0x0800_0000)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::null())
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-n",
                "-f", "png_pipe", "-protocol_whitelist", "file", "-threads", "1", "-noautorotate", "-i"])
            .arg(source)
            .args([
                "-filter_complex_threads", "1",
                "-filter_complex",
                "[0:v]split[c][a];[c]format=gbrp[c];[a]alphaextract,format=gray,setparams=range=full:color_primaries=2:color_trc=2:colorspace=2[a]",
                "-map", "[c]", "-map", "[a]", "-map_metadata", "-1", "-map_chapters", "-1",
                "-c:v", "libaom-av1", "-aom-params", "lossless=1", "-crf", "0", "-b:v", "0",
                "-still-picture", "1", "-cpu-used", "6", "-threads:v", "2",
                "-color_range:v", "pc", "-color_primaries:v:0", "bt709",
                "-color_trc:v:0", "iec61966-2-1", "-colorspace:v:0", "rgb",
                "-frames:v:0", "1", "-frames:v:1", "1", "-f", "avif",
            ])
            .arg(&staged)
            .spawn()
            .context("Could not start the optional FFmpeg pack")?,
    );
    let started = Instant::now();
    loop {
        if let Some(status) = child.0.try_wait()? {
            ensure!(
                status.success(),
                "The installed FFmpeg pack could not encode exact RGB and alpha as lossless AVIF"
            );
            break;
        }
        ensure!(
            started.elapsed() < Duration::from_secs(90),
            "Lossless AVIF took too long"
        );
        let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let mut memory = PROCESS_MEMORY_COUNTERS {
            cb: size,
            ..Default::default()
        };
        let handle = HANDLE(child.0.as_raw_handle());
        if unsafe { GetProcessMemoryInfo(handle, &mut memory, size) }.is_ok() {
            ensure!(
                memory.PagefileUsage <= MAX_COMMIT,
                "Lossless AVIF exceeded its memory budget"
            );
        }
        if let Ok(output) = fs::metadata(&staged) {
            ensure!(
                output.len() <= MAX_OUTPUT,
                "Lossless AVIF exceeded its output budget"
            );
        }
        thread::sleep(Duration::from_millis(35));
    }
    let mut out = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&staged)
        .context("FFmpeg did not produce lossless AVIF output")?;
    ensure!(
        (16..=MAX_OUTPUT).contains(&out.metadata()?.len()),
        "Invalid lossless AVIF output size"
    );
    let mut magic = [0; 12];
    out.read_exact(&mut magic)?;
    ensure!(
        &magic[4..] == b"ftypavif",
        "FFmpeg output was not a still AVIF"
    );
    out.sync_all()?;
    drop(out);
    rf_win::fileops::rename_no_replace(&staged, target)
        .context("Could not publish lossless AVIF without overwriting")
}

fn validate_source(file: &mut File) -> Result<()> {
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && (45..=MAX_SOURCE).contains(&meta.len()),
        "Invalid or oversized source PNG"
    );
    let mut header = [0; 29];
    file.read_exact(&mut header)?;
    ensure!(
        &header[..16] == b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR" && header[24..] == [8, 6, 0, 0, 0],
        "Lossless AVIF needs the app's RGBA8 sRGB PNG"
    );
    let width = u32::from_be_bytes(header[16..20].try_into()?);
    let height = u32::from_be_bytes(header[20..24].try_into()?);
    ensure!(
        (1..=8192).contains(&width)
            && (1..=8192).contains(&height)
            && u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "Lossless AVIF exceeds its 8.39-megapixel canvas limit"
    );
    Ok(())
}

struct Job(Child);
impl Drop for Job {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Stage(PathBuf);
impl Stage {
    fn new(target: &Path) -> Result<Self> {
        let parent = target.parent().context("Invalid AVIF output folder")?;
        for _ in 0..64 {
            let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(
                ".directlook-avif-{}-{serial}.tmp",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(e) => {
                    return Err(e).context("Could not stage lossless AVIF beside the destination");
                }
            }
        }
        anyhow::bail!("Could not reserve an unused AVIF staging folder")
    }
    fn output(&self) -> PathBuf {
        self.0.join("image.avif")
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.output());
        let _ = fs::remove_file(self.0.join("source.png"));
        let _ = fs::remove_dir(&self.0);
    }
}
