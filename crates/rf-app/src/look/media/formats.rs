use std::{fs, io::{self, Read, Write}, path::{Path, PathBuf}, process::{Command, Stdio}, sync::atomic::{AtomicU64, Ordering}, thread, time::{Duration, Instant}};
use std::os::windows::process::CommandExt;

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use super::FileKind;

const VERSION: &str = "9.1";
const JXL_VERSION: &str = "0.13.0";
const FFMPEG_URL: &str = "https://github.com/GyanD/codexffmpeg/releases/download/9.1/ffmpeg-9.1-full_build.7z";
const FFMPEG_SHA: &str = "1a86f2c8b51b4990ae9a0b0f8bd4f345f5c79389d293ac3fda128a58ec507b16";
const FFMPEG_BYTES: u64 = 75_452_955;
#[cfg(directlook_offline_codecs)]
const JXL: &[u8] = include_bytes!(env!("DIRECTLOOK_JXL_PAYLOAD"));
pub(super) const JXL_LABEL: &str = "JPEG XL";
const JXL_DLLS: &[&str] = &[
    "brotlicommon.dll", "brotlidec.dll", "brotlienc.dll", "gif.dll", "jpeg62.dll",
    "jxl.dll", "jxl_cms.dll", "jxl_threads.dll", "libpng16.dll", "libsharpyuv.dll",
    "libwebp.dll", "zlib1.dll",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Pack { Jxl, Extra }

impl Pack {
    pub(super) fn for_label(label: &str) -> Self {
        if label == JXL_LABEL { Self::Jxl } else { Self::Extra }
    }
    pub(super) fn name(self) -> &'static str {
        match self { Self::Jxl => JXL_LABEL, Self::Extra => "FFmpeg" }
    }
}
const LIMIT: u64 = 536_870_912;
// A user export must not lock out fallback playback, and vice versa.
static PLAYBACK_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static EXPORT_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static NONCE: AtomicU64 = AtomicU64::new(0);

pub(super) fn additional(ext: &str) -> Option<(FileKind, &'static str)> {
    use FileKind::*;
    Some(match ext {
        "jxl" => (Image, JXL_LABEL),
        "jp2" | "j2k" | "jpf" | "jpx" | "j2c" => (Image, "JPEG 2000"),
        "hevc" | "h265" | "265" => (Video, "Raw H.265 / HEVC"),
        "flv" | "f4v" => (Video, "Flash Video"),
        "rm" | "rmvb" => (Video, "RealVideo"),
        "ogv" => (Video, "Ogg video"),
        "dv" | "dif" => (Video, "DV video"),
        "asf" => (Video, "ASF video"),
        "3g2" => (Video, "3G2 video"),
        "mjpeg" | "mjpg" => (Video, "Motion JPEG"),
        "eac3" | "ec3" => (Music, "Dolby Digital Plus"),
        "dts" | "dtshd" => (Music, "DTS audio"),
        "ape" => (Music, "Monkey’s Audio"),
        "wv" => (Music, "WavPack"),
        "caf" => (Music, "CAF audio"),
        "tta" => (Music, "True Audio"),
        "amr" => (Music, "AMR audio"),
        "au" | "snd" => (Music, "AU audio"),
        _ => return None,
    })
}

pub(super) fn label(path: &Path) -> String {
    let ext = super::Probe::ext_of(path);
    if let Some((_, name)) = additional(&ext) { return name.into(); }
    match ext.as_str() {

        "heif" | "heic" => "HEIC / HEIF".into(),
        "avif" => "AVIF".into(),
        "" => "Unrecognized format".into(),
        _ => format!("{} file", ext.to_ascii_uppercase()),
    }
}

fn root() -> Result<PathBuf> {
    crate::settings::app_dir().map(|p| p.join("format-support")).context("No DirectLook settings folder")
}

fn exe_name() -> String { format!("ffmpeg-{VERSION}.exe") }

fn jxl_dir(base: &Path) -> PathBuf { base.join(format!("jpeg-xl-{JXL_VERSION}")) }

fn codec_cache() -> Result<PathBuf> { Ok(root()?.join("embedded-v2")) }

fn jxl_ready(exe: &Path) -> bool {
    exe.is_file() && exe.parent().is_some_and(|bin| JXL_DLLS.iter().all(|name| bin.join(name).is_file()))
}

pub(super) fn installed() -> Option<PathBuf> {
    let base = root().ok()?;
    let staged = base.join(format!("ffmpeg-{VERSION}")).join(exe_name());
    if staged.is_file() { return Some(staged); }
    let legacy = base.join(exe_name());
    legacy.is_file().then_some(legacy)
}

pub(super) fn installed_jxl() -> Option<PathBuf> {
    if cfg!(directlook_offline_codecs) {
        Some(jxl_dir(&codec_cache().ok()?).join("bin/djxl.exe"))
    } else {
        let exe = jxl_dir(&root().ok()?).join("bin/djxl.exe");
        jxl_ready(&exe).then_some(exe)
    }
}

fn ready(exe: &Path, pack: Pack) -> bool {
    match pack { Pack::Jxl => jxl_ready(exe), Pack::Extra => exe.is_file() }
}

pub(super) fn prepare(exe: &Path, pack: Pack) -> Result<()> {
    if ready(exe, pack) { return Ok(()); }
    if pack == Pack::Extra { anyhow::bail!("Optional FFmpeg is not installed"); }
    #[cfg(directlook_offline_codecs)]
    {
        static JXL_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = JXL_GATE.lock().map_err(|_| anyhow::anyhow!("Codec preparation was interrupted"))?;
        if ready(exe, pack) { return Ok(()); }
        let cache = codec_cache()?;
        let tmp = scratch(&cache)?;
        let archive = tmp.0.join("embedded.7z");
        fs::write(&archive, JXL)?;
        let prefix = "x64-windows/";
        let mut files = vec![format!("{prefix}bin/djxl.exe"), format!("{prefix}bin/cjxl.exe")];
        files.extend(JXL_DLLS.iter().map(|name| format!("{prefix}bin/{name}")));
        files.extend(["brotli", "giflib", "highway", "libjpeg-turbo", "libjxl", "libpng", "libwebp", "sjpeg", "skcms", "zlib"]
            .map(|name| format!("{prefix}licenses/LICENSE.{name}")));
        let options = rf_archive::Options { only: files, max_bytes: Some(32 * 1024 * 1024), ..Default::default() };
        rf_archive::extract_with(&archive, &tmp.0, &options, &mut |_| {}, &|| false)?;
        let source = tmp.0.join("x64-windows");
        ensure!(jxl_ready(&source.join("bin/djxl.exe")) && source.join("bin/cjxl.exe").is_file(), "Bundled JPEG XL files are incomplete");
        match fs::rename(source, jxl_dir(&cache)) {
            Ok(()) => (),
            Err(e) if !ready(exe, pack) => return Err(e).context("Could not unpack bundled JPEG XL"),
            Err(_) => (),
        }
        ensure!(ready(exe, pack), "Bundled JPEG XL files are unavailable");
        return Ok(());
    }
    #[cfg(not(directlook_offline_codecs))]
    anyhow::bail!("JPEG XL fallback is unavailable in this build")
}

pub(super) fn download_ffmpeg() -> Result<()> {
    ensure!(cfg!(target_arch = "x86_64"), "The FFmpeg download supports Windows x64");
    if installed().is_some() { return Ok(()); }
    let base = root()?;
    let tmp = scratch(&base)?;
    let archive = tmp.0.join("ffmpeg.7z");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(240))).build().into();
    let mut body = agent.get(FFMPEG_URL).call()?.into_body();
    let mut source = body.as_reader().take(FFMPEG_BYTES + 1);
    {
        let mut output = fs::File::create(&archive)?;
        let mut sha = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut bytes = 0;
        loop {
            let n = source.read(&mut buf)?;
            if n == 0 { break; }
            bytes += n as u64;
            ensure!(bytes <= FFMPEG_BYTES, "Unexpected FFmpeg download size");
            sha.update(&buf[..n]);
            output.write_all(&buf[..n])?;
        }
        ensure!(bytes == FFMPEG_BYTES && format!("{:x}", sha.finalize()) == FFMPEG_SHA,
            "FFmpeg download verification failed");
    }
    let prefix = format!("ffmpeg-{VERSION}-full_build");
    let files = [format!("{prefix}/LICENSE"), format!("{prefix}/bin/ffmpeg.exe")];
    let options = rf_archive::Options { only: files.to_vec(), max_bytes: Some(256 * 1024 * 1024), ..Default::default() };
    rf_archive::extract_with(&archive, &tmp.0, &options, &mut |_| {}, &|| false)?;
    let unpacked = tmp.0.join("verified-ffmpeg");
    fs::create_dir(&unpacked)?;
    fs::rename(tmp.0.join(&files[1]), unpacked.join(exe_name()))?;
    fs::rename(tmp.0.join(&files[0]), unpacked.join("FFmpeg-LICENSE.txt"))?;
    match fs::rename(unpacked, base.join(format!("ffmpeg-{VERSION}"))) {
        Ok(()) => Ok(()),
        Err(_) if installed().is_some() => Ok(()),
        Err(e) => Err(e).context("Could not install optional FFmpeg"),
    }
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        // Only a uniquely created private working directory, never a library path.
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn scratch(base: &Path) -> Result<Scratch> {
    fs::create_dir_all(base)?;
    for _ in 0..32 {
        let id = NONCE.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("work-{}-{id}", std::process::id()));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(Scratch(path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!("Temporary folder unavailable")
}

pub(super) struct Converted {
    pub(super) path: PathBuf,
    _temp: Scratch,
}

pub(super) fn convert_jxl(exe: &Path, path: &Path) -> Result<Converted> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{Foundation::HANDLE, System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS}};
    // Keep the compatibility preview reachable for advanced crop inputs.
    // The subprocess still independently caps execution time, private bytes,
    // and rendered output size; raising the compressed limit does not raise them.
    let source = fs::metadata(path)?;
    ensure!(
        super::Probe::ext_of(path) == "jxl"
            && source.is_file()
            && (2..=256 * 1024 * 1024).contains(&source.len()),
        "Unsupported JPEG XL input size (preview limit: 256 MiB)"
    );
    prepare(exe, Pack::Jxl)?;
    let tmp = scratch(&root()?.join("playback"))?;
    let output = tmp.0.join("image.apng");
    let mut child = Command::new(exe).creation_flags(0x08000000).current_dir(&tmp.0)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .arg(path).arg(&output).args(["--quiet", "--num_threads=2", "--bits_per_sample=8", "--output_frames"]).spawn()?;
    let started = Instant::now();
    let limit = 256 * 1024 * 1024;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                ensure!(status.success(), "JPEG XL decoder could not open this file");
                let size = fs::metadata(&output)?.len();
                ensure!(size > 0 && size < limit, "JPEG XL output is too large");
                return Ok(Converted { path: output, _temp: tmp });
            }
            Ok(None) => {
                let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
                let mut memory = PROCESS_MEMORY_COUNTERS { cb: size, ..Default::default() };
                let handle = HANDLE(child.as_raw_handle().cast());
                let queried = unsafe { GetProcessMemoryInfo(handle, &mut memory, size) }.is_ok();
                if started.elapsed() < Duration::from_secs(30)
                    && (!queried || memory.PagefileUsage <= 768 * 1024 * 1024)
                    && fs::metadata(&output).map_or(true, |data| data.len() < limit)
                {
                    thread::sleep(Duration::from_millis(25));
                    continue;
                }
            }
            Err(_) => {}
        }
        let _ = child.kill();
        let _ = child.wait();
        anyhow::bail!("JPEG XL decode exceeded its limits");
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum JxlExport { Lossless, Timed, Progressive, Custom(JxlEncode), RecoverJpeg, Exact, Exif, Xmp, Jumbf, Icc, Preview, PreviewFloat, CreatePreview }

/// Store integer hundredths for the command line and exact equality, rather
/// than allowing raw command arguments or non-finite floating point values.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct JxlEncode {
    amount: u16,
    quality: bool,
    effort: u8,
    progressive: bool,
}

impl JxlEncode {
    pub(super) fn parse(text: &str, progressive: bool) -> Result<Self> {
        let (value, effort) = text.split_once(',').context("Enter distance, effort (for example 1.00, 5 or q90, 5)")?;
        let value = value.trim().to_ascii_lowercase();
        let (quality, value) = value.strip_prefix('q').map_or((false,value.as_str()), |v|(true,v.trim()));
        let effort = effort.trim().parse::<u8>().ok().filter(|v|(1..=10).contains(v))
            .context("Effort must be a whole number from 1 to 10")?;
        let (whole, fraction) = value.split_once('.').unwrap_or((value,""));
        ensure!(!whole.is_empty() && whole.len() <= 3 && fraction.len() <= 2
            && whole.bytes().chain(fraction.bytes()).all(|b|b.is_ascii_digit()),
            "Enter a distance or quality with up to two decimal places");
        let mut amount = whole.parse::<u16>()? * 100;
        if !fraction.is_empty() { amount += fraction.parse::<u16>()? * if fraction.len() == 1 {10} else {1}; }
        ensure!(amount <= if quality {10_000} else {2_500},
            "Distance must be 0 to 25, or use q0 to q100");
        Ok(Self{amount,quality,effort,progressive})
    }

    fn lossless(self) -> bool { if self.quality { self.amount == 10_000 } else { self.amount == 0 } }

    fn args(self, cmd: &mut Command, jpeg: bool) {
        cmd.arg(if self.quality {"--quality"} else {"--distance"})
            .arg(format!("{}.{:02}",self.amount/100,self.amount%100))
            .arg("--effort").arg(self.effort.to_string())
            .arg("--alpha_distance=0").arg("--strip_alpha=0").arg("--keep_invisible=1");
        if self.progressive { cmd.arg("--progressive"); }
        if jpeg {
            if self.lossless() { cmd.args(["--lossless_jpeg=1","--allow_jpeg_reconstruction=1"]); }
            else { cmd.arg("--lossless_jpeg=0"); }
        }
    }

    pub(super) fn notice(self) -> &'static str {
        if self.lossless() { "Saved a lossless JPEG XL copy with the chosen encoder settings. Original unchanged." }
        else { "Saved a lossy JPEG XL copy with the chosen encoder settings. Original unchanged." }
    }
}

impl JxlExport {
    pub(super) fn source_supported(self, path: &Path) -> bool {
        let ext = super::Probe::ext_of(path);
        let staged = rf_win::look::jxl_still_input::supported_extension(&ext);
        match self {
            Self::Exact | Self::RecoverJpeg | Self::Exif | Self::Xmp | Self::Jumbf | Self::Icc | Self::Preview | Self::PreviewFloat | Self::CreatePreview => ext == "jxl",
            Self::Lossless => ext == "exr" || staged || matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "apng" | "gif" | "ppm" | "pgm" | "pnm" | "pfm" | "pam" | "pgx"),
            Self::Timed => matches!(ext.as_str(), "gif" | "png" | "apng" | "webp"),
            Self::Progressive | Self::Custom(_) => staged || matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "apng" | "ppm" | "pgm" | "pnm" | "pfm" | "pam" | "pgx"),
        }
    }
}

/// Use the bundled reference tools rather than routing through an 8-bit preview or FFmpeg.
pub(super) fn export_composed_jxl(exe:&Path, source:&Path, target:&Path,
    transform:rf_win::look::jxl_animation_export::JxlAnimationTransform, animated:bool) -> Result<usize>
{
    let _slot=Conversion::Export.slot()?;
    prepare(exe,Pack::Jxl)?;
    let bin=exe.parent().context("Bundled JPEG XL tools folder is missing")?;
    if animated {
        rf_win::look::jxl_animation_export::save_composed_jxl(source,target,bin,transform)
    } else {
        rf_win::look::jxl_animation_export::save_composed_jxl_still(source,target,bin,transform)?;
        Ok(1)
    }
}

pub(super) fn export_resized_jxl(exe:&Path,source:&Path,target:&Path,
    transform:rf_win::look::jxl_animation_export::JxlAnimationTransform,size:(u32,u32))->Result<()> {
    let _slot=Conversion::Export.slot()?;
    prepare(exe,Pack::Jxl)?;
    let bin=exe.parent().context("Bundled JPEG XL tools folder is missing")?;
    rf_win::look::jxl_animation_export::save_resized_jxl_still(source,target,bin,transform,size)
}

pub(super) fn export_jxl(exe: &Path, source: &Path, target: &Path, mode: JxlExport, large:bool) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{Foundation::HANDLE, System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS}};
    ensure!(mode.source_supported(source) && source.is_absolute() && target.is_absolute(), "Unsupported JPEG XL export");
    ensure!(!target.exists(), "Destination already exists");
    if mode == JxlExport::Exact {
        return rf_win::look::jxl_inspect::copy_exact(source, target);
    }
    if matches!(mode, JxlExport::Icc | JxlExport::Exif | JxlExport::Xmp | JxlExport::Jumbf) {
        use rf_win::look::jxl_inspect::{SourceSidecar, save_embedded_icc, save_source_sidecar};
        let _slot = Conversion::Export.slot()?;
        return match mode {
            JxlExport::Icc => save_embedded_icc(source, target),
            JxlExport::Exif => save_source_sidecar(source, target, SourceSidecar::Exif),
            JxlExport::Xmp => save_source_sidecar(source, target, SourceSidecar::Xmp),
            JxlExport::Jumbf => save_source_sidecar(source, target, SourceSidecar::Jumbf),
            _ => unreachable!(),
        };
    }
    if mode == JxlExport::CreatePreview {
        return rf_win::look::jxl_uint_tiff::save_authored_preview(source, target);
    }
    ensure!(matches!(mode,JxlExport::Timed) || fs::metadata(source)?.len() <= 128 * 1024 * 1024, "Input exceeds the 128 MiB JPEG XL export limit");
    let _slot = Conversion::Export.slot()?;
    prepare(exe, Pack::Jxl)?;
    if mode==JxlExport::Lossless && super::Probe::ext_of(source)=="exr" {
        let bin=exe.parent().context("Bundled JPEG XL tools folder is missing")?;
        return rf_win::look::jxl_animation_export::save_flat_exr_jxl(source,target,bin);
    }
    if matches!(mode, JxlExport::Preview | JxlExport::PreviewFloat) {
        let bin = exe.parent().context("Bundled JPEG XL tools folder is missing")?;
        return if mode == JxlExport::PreviewFloat {
            rf_win::look::jxl_animation_export::save_embedded_preview_float(source, target, bin)
        } else {
            rf_win::look::jxl_animation_export::save_embedded_preview_sdr(source, target, bin)
        };
    }
    if mode == JxlExport::Timed {
        use rf_win::look::jxl_animation_export::{AnimationCompression, try_export_with_options};
        let bin = exe.parent().context("Bundled JPEG XL tools folder is missing")?;
        let preference = super::conversion_preferences::profile("jxl-animation");
        let quality = preference.quality(85,99);
        let compression = match preference.lossless {
            Some(true) => AnimationCompression::Lossless,
            Some(false) => AnimationCompression::Lossy { quality },
            None => AnimationCompression::MatchSource { quality },
        };
        ensure!(try_export_with_options(source, target, bin, large, compression, preference.effort)?,
            "Source no longer contains a supported animation");
        return Ok(());
    }
    let mode = if matches!(mode,JxlExport::Lossless|JxlExport::Progressive) {
        let progressive = mode == JxlExport::Progressive;
        let preference = super::conversion_preferences::profile(if progressive {"jxl-progressive"} else {"jxl-still"});
        if JxlExport::Custom(JxlEncode {amount:0,quality:false,effort:5,progressive:false}).source_supported(source) {
            let lossless = preference.prefers_lossless(source);
            JxlExport::Custom(JxlEncode {
                amount: if lossless {0} else {u16::from(preference.quality(90,99))*100},
                quality: !lossless, effort: preference.effort.unwrap_or(5).clamp(1,10),
                progressive: progressive && !lossless,
            })
        } else {
            ensure!(preference.lossless != Some(false),
                "This source requires the dedicated lossless JPEG XL encoder");
            mode
        }
    } else {mode};
    let temp = scratch(&root()?.join("playback"))?;
    let recovering = mode == JxlExport::RecoverJpeg;
    let output = temp.0.join(if recovering { "export.jpg" } else { "export.jxl" });
    let tool = if recovering { exe.to_path_buf() } else { exe.with_file_name("cjxl.exe") };
    let staged_path=temp.0.join("input-native.png");
    let needs_stage=!recovering && rf_win::look::jxl_still_input::supported_extension(&super::Probe::ext_of(source));
    let encoder_input=if needs_stage {
        rf_win::look::jxl_still_input::prepare(source,&staged_path)?;
        staged_path.as_path()
    } else {source};
    let high_effort=matches!(mode,JxlExport::Custom(JxlEncode{effort:8..=10,..}));
    let (thread_count,commit_limit,timeout) = still_jxl_budget(high_effort,recovering)?;
    let mut cmd = Command::new(tool);
    cmd.creation_flags(Conversion::Export.flags()).current_dir(&temp.0)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .arg(encoder_input).arg("--quiet").arg("--num_threads").arg(thread_count.to_string());
    cmd.arg(&output);
    match mode {
        JxlExport::RecoverJpeg => { cmd.arg("--reconstruct_jpeg"); }
        JxlExport::Lossless => {
            cmd.args(["-d", "0", "-e", "5", "--keep_invisible=1"]);
            if matches!(super::Probe::ext_of(source).as_str(), "jpg" | "jpeg") {
                cmd.args(["--lossless_jpeg=1", "--allow_jpeg_reconstruction=1"]);
            }
        }
        JxlExport::Progressive => {
            cmd.args(["-d", "1", "-e", "5", "--lossless_jpeg=0", "--progressive"]);
        }
        JxlExport::Custom(opts) => opts.args(&mut cmd, matches!(super::Probe::ext_of(source).as_str(), "jpg" | "jpeg")),
        JxlExport::Exact | JxlExport::Timed | JxlExport::Exif | JxlExport::Xmp
        | JxlExport::Jumbf | JxlExport::Icc | JxlExport::Preview | JxlExport::PreviewFloat | JxlExport::CreatePreview => unreachable!(),
    }
    struct Reap(std::process::Child);
    impl Drop for Reap {
        fn drop(&mut self) {
            if !matches!(self.0.try_wait(), Ok(Some(_))) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }
    let mut child = Reap(cmd.spawn().context("Could not start bundled JPEG XL tool")?);
    let started = Instant::now();
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut memory = PROCESS_MEMORY_COUNTERS { cb: size, ..Default::default() };
    let handle = HANDLE(child.0.as_raw_handle().cast());
    loop {
        if let Some(status) = child.0.try_wait()? {
            if recovering { ensure!(status.success(), "No original JPEG could be reconstructed; nothing was saved"); }
            else { ensure!(status.success(), "Bundled JPEG XL encoder could not read or encode this source"); }
            break;
        }
        ensure!(started.elapsed() < timeout, "JPEG XL export took too long");
        ensure!(fs::metadata(&output).map_or(true, |m| m.len() < LIMIT), "JPEG XL export exceeds the 512 MiB output limit");
        if unsafe { GetProcessMemoryInfo(handle, &mut memory, size) }.is_ok() {
            ensure!(memory.PagefileUsage <= commit_limit, "JPEG XL export exceeded its memory limit");
        }
        if high_effort && jxl_available_ram().is_some_and(|bytes|bytes < 512<<20) {
            anyhow::bail!("Windows is running low on available RAM; try lower JPEG XL effort");

        }
        thread::sleep(Duration::from_millis(25));
    }
    let mut input = fs::File::open(output).context("JPEG XL tool produced no file")?;
    ensure!((1..LIMIT).contains(&input.metadata()?.len()), "JPEG XL export is empty or exceeds the output size limit");
    let mut signature = [0; 12];
    input.read_exact(&mut signature)?;
    ensure!(if recovering { signature.starts_with(&[0xff, 0xd8, 0xff]) }
        else { signature.starts_with(&[0xff, 0x0a]) || signature == *b"\0\0\0\x0cJXL \r\n\x87\n" },
        "Unexpected JPEG XL output");
    use io::{Seek, SeekFrom};
    input.seek(SeekFrom::Start(0))?;
    let mut out = fs::OpenOptions::new().write(true).create_new(true).open(target)?;
    let result = io::copy(&mut input, &mut out).and_then(|_| out.sync_all());
    drop(out);
    if result.is_err() { let _ = fs::remove_file(target); }
    result?;
    Ok(())
}

fn jxl_available_ram()->Option<u64> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx,MEMORYSTATUSEX};
    let mut stats=MEMORYSTATUSEX{dwLength:std::mem::size_of::<MEMORYSTATUSEX>() as u32,..Default::default()};
    unsafe { GlobalMemoryStatusEx(&mut stats) }.ok().map(|_|stats.ullAvailPhys)
}

fn still_jxl_budget(high:bool,recovering:bool)->Result<(usize,usize,Duration)> {
    if !high {
        return Ok((2,if recovering {1<<30} else {2<<30}, Duration::from_secs(120)));
    }
    // Opt-in high effort can use more of an idle machine while its UI stays
    // responsive. Leave physical headroom and cap CPU/commit on large hosts.
    let free=jxl_available_ram().unwrap_or(4<<30);
    ensure!(free >= 1024<<20,"Not enough available RAM for high JPEG XL effort; try a lower setting");
    let budget=(free/2).min(16<<30) as usize;
    let available=std::thread::available_parallelism().map_or(2,|n|n.get());
    let lanes=(budget/(512<<20)).clamp(1,16);
    Ok((available.min(lanes),budget,Duration::from_secs(1800)))
}

pub(super) fn convert(exe: &Path, path: &Path, kind: FileKind) -> Result<Converted> {
    let animated = kind == FileKind::Image && super::Probe::ext_of(path) == "jxl";
    let ext = match kind { FileKind::Image if animated => "apng", FileKind::Image => "png", FileKind::Music => "flac", FileKind::Video => "mp4" };
    let _slot = Conversion::Playback.slot()?;
    convert_as(exe, path, kind, ext, Conversion::Playback,false,None,None)
}

#[derive(Clone, Copy)]
enum Conversion { Playback, Export }

impl Conversion {
    fn slot(self) -> Result<Slot> {
        let (slot, warning) = match self {
            Self::Playback => (&PLAYBACK_BUSY, "Another compatibility job is running"),
            Self::Export => (&EXPORT_BUSY, "Another export is running"),
        };
        ensure!(slot.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok(), "{warning}");
        Ok(Slot(slot))
    }
    fn timeout(self) -> Duration {
        // Export may legitimately take longer than bounded fallback playback.
        Duration::from_secs(match self { Self::Playback => 120, Self::Export => 600 })
    }
    fn flags(self) -> u32 {
        use windows::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};
        CREATE_NO_WINDOW.0 | match self {
            Self::Playback => 0,
            Self::Export => BELOW_NORMAL_PRIORITY_CLASS.0,
        }
    }
}

struct Slot(&'static std::sync::atomic::AtomicBool);
impl Drop for Slot {
    fn drop(&mut self) { self.0.store(false, Ordering::Release); }
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MkvIssue { SubtitleCodec, BitmapSubtitle, DataTrack }

impl std::fmt::Display for MkvIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::SubtitleCodec => "A subtitle track cannot be copied to MKV as-is.",
            Self::BitmapSubtitle => "An image-based subtitle cannot be converted to ASS text.",
            Self::DataTrack => "MKV cannot carry a data track from this file.",
        })
    }
}
impl std::error::Error for MkvIssue {}

fn mkv_issue(stderr: &[u8]) -> Option<MkvIssue> {
    std::str::from_utf8(stderr).ok()?.lines().find_map(|line| {
        if line.starts_with("[matroska @ ") && line.contains("] Subtitle codec ") && line.contains(" is not supported") {
            Some(MkvIssue::SubtitleCodec)
        } else if line.starts_with("[matroska @ ") && line.contains("] Only audio, video, and subtitles are supported for Matroska") {
            Some(MkvIssue::DataTrack)
        } else if line.starts_with("[sost#") && line.contains("] Subtitle encoding currently only possible") {
            Some(MkvIssue::BitmapSubtitle)
        } else {
            None
        }
    })
}

fn mkv_variant(ext: &str) -> bool {
    matches!(ext, "mkv-copy" | "mkv-text" | "mkv-text-nodata" | "mkv-av" | "mkv-subs" | "mkv-subs-copy")
}

fn format_suffix(ext: &str) -> &str {
    match ext {
        "mp4-av1" => "mp4",
        "mkv-subs" | "mkv-subs-copy" => "mks",
        _ if mkv_variant(ext) => "mkv",
        _ => ext,
    }
}

fn export_extension(kind: FileKind, ext: &str) -> bool {
    match kind {
        FileKind::Image => matches!(ext, "png" | "jpg" | "webp" | "jxl"),
        FileKind::Music => matches!(ext, "flac" | "opus" | "mp3" | "wav" | "m4a"),
        FileKind::Video => matches!(ext, "mp4" | "webm" | "mp4-av1") || mkv_variant(ext),
    }
}

/// 0 = preparing, 1 through 99 = encoded progress, 100 = publishing.
pub(super) type VideoImageProgress = std::sync::Arc<std::sync::atomic::AtomicU8>;

fn clip_percent(line: &str, duration: f64) -> Option<u8> {
    let micros = line.strip_prefix("out_time_us=")?.parse::<u64>().ok()?;
    if micros == 0 || !duration.is_finite() || duration <= 0. { return None; }
    Some((micros as f64 / 1e4 / duration).floor().clamp(1., 99.) as u8)
}

fn convert_as(exe: &Path, path: &Path, kind: FileKind, ext: &str, operation: Conversion, large:bool, profile:Option<&super::conversion_preferences::Profile>, clip: Option<(super::video_animation_export::Clip, &VideoImageProgress)>) -> Result<Converted> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{Foundation::HANDLE, System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS}};
    ensure!(path.is_file(), "Input is unavailable");
    prepare(exe, Pack::Extra)?;
    let tmp = scratch(&root()?.join("playback"))?;
    let suffix = format_suffix(ext);
    let output = tmp.0.join(format!("media.{suffix}"));
    let exporting=matches!(operation,Conversion::Export);
    let disk=if exporting { super::conversion_ui::conversion_disk_budget(&output)? } else {LIMIT};
    let limit=if exporting && large {disk} else {disk.min(LIMIT)};
    let quality=profile.and_then(|p|p.quality).map(|q|q.clamp(1,100));
    let crf=quality.map_or(28,|q|51-(u32::from(q)*46/100)).to_string();
    let bitrate=profile.and_then(|p|p.bitrate).map(|v|format!("{}k",if ext=="opus" {v.clamp(24,256)} else {v.clamp(32,320)}));
    let mut cmd = Command::new(exe);
    cmd.creation_flags(operation.flags()).current_dir(&tmp.0)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-max_alloc", "268435456",
            "-filter_threads", "2", "-filter_complex_threads", "2", "-protocol_whitelist", "file,pipe",
            "-format_whitelist", "avi,asf,rm,flv,live_flv,ogg,matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,mpeg,mpegts,mpegvideo,dv,ac3,eac3,dts,dtshd,ape,wv,caf,tta,amr,au,aac,mp3,wav,aiff,flac,apng,webp_pipe,jpegxl_pipe,jpegxl_anim,j2k_pipe,jpeg_pipe,png_pipe,gif,bmp_pipe,tiff_pipe,targa_pipe,ico,dds_pipe,exr_pipe,ppm_pipe,pgm_pipe,pbm_pipe,mjpeg,vc1,hevc,image2,image2pipe",
            "-threads", "2", "-max_pixels", "33554432"]);
    if let Some((clip, _)) = clip {
        cmd.args(["-progress", "pipe:1", "-stats_period", "0.25", "-nostats", "-ss", &format!("{:.6}", clip.start)]).stdout(Stdio::piped());
    }
    cmd.arg("-i").arg(path);
    if !mkv_variant(ext) {
        cmd.args(["-map_metadata", "-1", "-map_chapters", "-1", "-sn", "-dn"]);
    }
    if let Some((clip, _)) = clip { clip.output_args(&mut cmd); } else { match (kind, ext) {
        (FileKind::Image, "apng") => { cmd.args(["-map", "0:v:0", "-vf", "scale=min(768\\,iw):min(768\\,ih):force_original_aspect_ratio=decrease", "-threads", "2", "-f", "apng", "-plays", "0"]); }
        (FileKind::Image, _) => {
            cmd.args(["-map", "0:v:0", "-frames:v", "1", "-vf", "scale=min(8192\\,iw):min(8192\\,ih):force_original_aspect_ratio=decrease", "-threads", "2"]);
            if ext == "webp" {
                let prefs=profile.copied().unwrap_or_default();
                let lossless=prefs.prefers_lossless(path);
                cmd.args(["-c:v","libwebp","-lossless",if lossless {"1"} else {"0"}]);
                if !lossless {cmd.arg("-quality").arg(prefs.quality(85,100).to_string());}
            }
            if ext == "jxl" {
                let prefs=profile.copied().unwrap_or_default();
                let distance=if prefs.prefers_lossless(path) {0.} else {((100.-f32::from(prefs.quality(90,99)))/12.).max(0.1)};
                cmd.args(["-c:v","libjxl","-f","image2pipe","-distance"]).arg(distance.to_string());
                if let Some(e)=prefs.effort {cmd.arg("-effort").arg(e.clamp(1,9).to_string());}
            }
            if ext=="jpg" && let Some(q)=quality {
                cmd.arg("-q:v").arg((31-u32::from(q)*29/100).to_string());
            }
            if matches!(ext, "png" | "jpg") { cmd.args(["-update", "1"]); }
        }
        (FileKind::Music, _) => {
            let codec = match ext { "mp3" => "libmp3lame", "m4a" => "aac", "opus" => "libopus", "wav" => "pcm_s16le", _ => "flac" };
            cmd.args(["-map", "0:a:0", "-vn", "-c:a", codec, "-threads", "2"]);
            if ext == "flac" { cmd.args(["-compression_level", "0"]); }
            if ext == "m4a" { cmd.args(["-ac", "2", "-movflags", "+faststart"]); }
            if matches!(ext,"m4a"|"mp3"|"opus") {if let Some(b)=bitrate.as_deref().or((ext=="m4a").then_some("192k")){cmd.args(["-b:a",b]);}}
        }
        (FileKind::Video, _) if mkv_variant(ext) => {
            cmd.args(["-xerror", "-map_metadata", "0", "-map_chapters", "0", "-c", "copy"]);
            match ext {
                "mkv-av" => { cmd.args(["-map", "0:v", "-map", "0:a?"]); }
                "mkv-subs" | "mkv-subs-copy" => { cmd.args(["-map", "0:s", "-map", "0:t?", "-map_chapters", "-1"]); }
                "mkv-text-nodata" => { cmd.args(["-map", "0", "-map", "-0:d?"]); }
                _ => { cmd.args(["-map", "0"]); }
            }
            if matches!(ext, "mkv-text" | "mkv-text-nodata" | "mkv-subs") {
                cmd.args(["-c:s", "ass"]);
                for ordinal in super::mkv_subtitles::remux_copy_ordinals(path)? {
                    cmd.arg(format!("-c:s:{ordinal}")).arg("copy");
                }
            }
            cmd.args(["-f", "matroska"]).stderr(Stdio::piped());
        }
        (FileKind::Video, "mp4-av1") => {
            cmd.args(["-map", "0:v:0", "-map", "0:a:0?",
                "-vf", "scale=w=min(1920\\,iw):h=min(1080\\,ih):force_original_aspect_ratio=decrease:force_divisible_by=2",
                "-pix_fmt", "yuv420p", "-threads", "2", "-c:v", "libsvtav1",
                "-svtav1-params", "lp=2", "-preset", "10", "-crf", &crf,
                "-c:a", "aac", "-b:a", "192k", "-movflags", "+faststart"]);
        }
        (FileKind::Video, _) => {
            cmd.args(["-map", "0:v:0", "-map", "0:a:0?", "-vf", "scale=trunc(iw/2)*2:trunc(ih/2)*2", "-pix_fmt", "yuv420p", "-threads", "2"]);
            if ext == "webm" {
                cmd.args(["-c:v", "libsvtav1", "-svtav1-params", "lp=2", "-preset", "10", "-crf", &crf, "-c:a", "libopus"]);
            } else {
                cmd.args(["-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-c:a", "aac"]);
            }
        }
    }
    }
    let output_limit = limit.to_string();
    // Do not let FFmpeg finish successfully with a truncated export at -fs.
    // Explicit exports fail at the monitored bound instead.
    if matches!(operation, Conversion::Playback) { cmd.args(["-fs", &output_limit]); }
    let child = cmd.arg("-n").arg(&output).spawn()?;
    // The process has one owner. Any early error (including a failed wait) reaps FFmpeg.
    struct Reap(std::process::Child, bool);
    impl Drop for Reap {
        fn drop(&mut self) {
            if !self.1 {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }
    let mut child = Reap(child, false);
    // Drain FFmpeg progress concurrently with the resource watchdog.
    let progress_reader = if let (Some((clip, progress)), Some(pipe)) = (clip, child.0.stdout.take()) {
        use std::io::BufRead;
        let progress = progress.clone();
        Some(thread::Builder::new().name("directlook-animation-progress".into()).spawn(move || {
            for line in io::BufReader::new(pipe).lines().map_while(std::result::Result::ok) {
                if let Some(value) = clip_percent(&line, clip.duration) {
                    progress.fetch_max(value, Ordering::Relaxed);
                }
            }
        })?)
    } else { None };
    // Drain the tool pipe off-thread while enforcing the normal job limits.
    // Retain only bounded diagnostics and never show raw provider text.
    let stderr_reader = child.0.stderr.take().map(|mut pipe| {
        thread::Builder::new().name("directlook-ffmpeg-diagnostics".into()).spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.by_ref().take(32 * 1024).read_to_end(&mut bytes);
            let _ = io::copy(&mut pipe, &mut io::sink());
            bytes
        })
    }).transpose()?;
    let now = Instant::now();
    let handle = HANDLE(child.0.as_raw_handle().cast());
    let memory_size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut memory = PROCESS_MEMORY_COUNTERS { cb: memory_size, ..Default::default() };
    let mut disk_checked=now;
    loop {
        if let Some(status) = child.0.try_wait()? {
            child.1 = true;
            if let Some(reader) = progress_reader { let _ = reader.join(); }
            let diagnostics = stderr_reader.and_then(|r| r.join().ok()).unwrap_or_default();
            if !status.success() && let Some(issue) = mkv_issue(&diagnostics) {
                return Err(issue.into());
            }
            ensure!(status.success(), "{}", if mkv_variant(ext) {
                "Could not save the selected tracks. No file was published."
            } else { "Format pack could not read or convert this file" });
            let size = fs::metadata(&output)?.len();
            ensure!(size > 0 && size < limit, "Output exceeds the conversion limit or destination capacity");
            return Ok(Converted { path: output, _temp: tmp });
        }
        ensure!(large || now.elapsed() < operation.timeout(), "Conversion took too long; try Allow large job.");
        ensure!(fs::metadata(&output).map_or(true, |data| data.len() < limit), "Output exceeds the conversion limit or destination capacity");
        if exporting && disk_checked.elapsed()>=Duration::from_secs(1) { super::conversion_ui::check_conversion_disk(&output)?; disk_checked=Instant::now(); }
        if unsafe { GetProcessMemoryInfo(handle, &mut memory, memory_size) }.is_ok() {
            ensure!(memory.PagefileUsage <= 1536 * 1024 * 1024, "Conversion exceeded the memory limit");
        }
        thread::sleep(Duration::from_millis(80));
    }
}

pub(super) fn export(exe: &Path, source: &Path, target: &Path, kind: FileKind, ext: &str, large:bool, profile:&super::conversion_preferences::Profile) -> Result<()> {
    ensure!(export_extension(kind, ext), "Unsupported export type");
    ensure!(!target.exists(), "Destination already exists");
    let _slot = Conversion::Export.slot()?;
    let converted = convert_as(exe, source, kind, ext, Conversion::Export,large,Some(profile),None)?;
    ensure!(fs::metadata(&converted.path)?.len() < super::conversion_ui::conversion_disk_budget(target)?, "Not enough free space to publish this conversion");
    let suffix = format_suffix(ext);
    super::native_export::export_custom_with_limit(source, target, suffix, large, |staged| {
        let mut input = fs::File::open(&converted.path)?;
        let mut output = fs::OpenOptions::new().write(true).create_new(true).open(staged)?;
        io::copy(&mut input, &mut output)?;
        Ok(())
    }).map_err(|e| match e {
        super::native_export::Failure::Failed(e) | super::native_export::Failure::Unsupported(e) => e,
    })
}

pub(super) fn export_video_animation(exe: Option<&Path>, source: &Path, target: &Path,
    clip: super::video_animation_export::Clip, large: bool, progress: &VideoImageProgress) -> Result<()> {
    clip.validate()?;
    ensure!(source.is_absolute() && target.is_absolute(), "Choose a local video and destination");
    ensure!(!target.exists(), "Destination already exists");
    super::conversion_ui::check_conversion_disk(target)?;
    let ext = clip.format.extension();
    let _slot = Conversion::Export.slot()?;
    use super::video_animation_export::AnimationFormat;
    // Independent decoder: export does not seek or pause the visible player.
    let native = rf_player::open(source).and_then(|media| {
        let head = media.frame_at(clip.start)?;
        Ok((media, head))
    });
    let jxl = (clip.format == AnimationFormat::Jxl).then(installed_jxl).flatten();
    if let Ok((media, first)) = native.as_ref()
        && (clip.format != AnimationFormat::Jxl || jxl.is_some())
    {
        let (par_w,par_h) = media.info().video.as_ref().map(|info| info.par).unwrap_or((1,1));
        let display_w = (f64::from(first.width) * f64::from(par_w.max(1)) / f64::from(par_h.max(1))).max(1.);
        let display_h = f64::from(first.height);
        let scale = (f64::from(clip.edge) / display_w.max(display_h)).min(1.);
        let shape = ((display_w * scale).round().max(1.) as u32, (display_h * scale).round().max(1.) as u32);
        let count = clip.frame_count();
        let rgba = |i: u32| -> Result<Vec<u8>> {
            // Keep constant output cadence; sampling fewer pictures never stretches the video.
            let frame = if i == 0 { first.clone() } else {
                media.frame_at(clip.start + (f64::from(i) + 0.0001) / f64::from(clip.fps))?
            };
            let mut rgba = rf_player::to_bgra(&frame, shape.0, shape.1);
            for pixel in rgba.chunks_exact_mut(4) { pixel.swap(0,2); }
            progress.store(((i + 1) * 99 / count).clamp(1,99) as u8, Ordering::Relaxed);
            Ok(rgba)
        };
        if let Some(bin) = jxl {
            prepare(&bin, Pack::Jxl)?;
            rf_win::look::jxl_animation_export::save_video_frames(
                target, bin.parent().context("Missing JPEG XL library folder")?, shape, count, clip.fps, large, rgba)?;
        } else {
            rf_win::look::animation_save::save_video_frames(target, ext, shape, count, clip.fps, large, rgba)?;
        }
        progress.store(100, Ordering::Relaxed);
        return Ok(());
    }
    let exe = exe.context(if clip.format == AnimationFormat::Jxl && jxl.is_none() {
        "The bundled JPEG XL encoder is unavailable. Reopen DirectLook or use another output format."
    } else {
        "The built-in decoder cannot open this video. The optional FFmpeg pack in Settings can export additional video formats."
    })?;
    let converted = convert_as(exe, source, FileKind::Video, ext, Conversion::Export, large, None, Some((clip, progress)))?;
    progress.store(100, Ordering::Relaxed);
    ensure!(fs::metadata(&converted.path)?.len() < super::conversion_ui::conversion_disk_budget(target)?,
        "Not enough free space to publish this animation");
    super::native_export::export_custom_with_limit(source, target, ext, large, |staged| {
        let mut input = fs::File::open(&converted.path)?;
        let mut output = fs::OpenOptions::new().write(true).create_new(true).open(staged)?;
        io::copy(&mut input, &mut output)?;
        Ok(())
    }).map_err(|e| match e {
        super::native_export::Failure::Failed(e) | super::native_export::Failure::Unsupported(e) => e,
    })
}

#[cfg(test)]
#[test]
fn clip_progress_uses_real_output_time_and_reserves_completion() {
    assert_eq!(clip_percent("out_time_us=2500000", 5.), Some(50));
    assert_eq!(clip_percent("out_time_us=6000000", 5.), Some(99));
    for invalid in ["progress=end", "out_time_us=N/A", "out_time_us=0", "out_time_us=-10"] {
        assert_eq!(clip_percent(invalid, 5.), None);
    }
}

#[cfg(test)]
mod mkv_recovery_tests {
    use super::*;
    #[test]
    fn only_classifies_known_muxer_messages() {
        assert_eq!(mkv_issue(b"[matroska @ 000001] Subtitle codec mov_text (94213) is not supported.\n"), Some(MkvIssue::SubtitleCodec));
        assert_eq!(mkv_issue(b"[matroska @ 000001] Only audio, video, and subtitles are supported for Matroska."), Some(MkvIssue::DataTrack));
        assert_eq!(mkv_issue(b"[sost#0:1/ass @ 00] Subtitle encoding currently only possible from text to text or bitmap to bitmap"), Some(MkvIssue::BitmapSubtitle));
        assert_eq!(mkv_issue(b"file name: Subtitle codec mov_text is not supported, claimed by metadata"), None);
        assert_eq!(format_suffix("mkv-subs-copy"), "mks");
        assert_eq!(format_suffix("mkv-text-nodata"), "mkv");
    }
}

#[cfg(test)]
mod jxl_settings_tests {
    use super::JxlEncode;

    #[test]
    fn explicit_jxl_distance_quality_and_effort() {
        let opts=JxlEncode::parse("1.25, 9",true).unwrap();
        assert!(!opts.lossless());
        assert!(opts.progressive);
        assert_eq!(opts.amount,125);
        assert_eq!(opts.effort,9);
        assert!(JxlEncode::parse("0, 10",false).unwrap().lossless());
        assert!(JxlEncode::parse("Q100.00, 1",false).unwrap().lossless());
        for bad in ["1;whoami,5","NaN,5","2,11","25.01,4","q101,2","1.239,5","-1,5","1,5,9","1,0"] {
            assert!(JxlEncode::parse(bad,false).is_err(),"{bad}");
        }
    }
}
