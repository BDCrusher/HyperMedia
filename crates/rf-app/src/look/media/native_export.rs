//! Local Windows conversion without loading/downloading FFmpeg.
//! The .mp4 route deliberately writes a receiver-friendly video/audio copy, not an archival remux.
use anyhow::{Context, Result, bail, ensure};
use std::{fs, path::{Path, PathBuf}, thread, time::{Duration, Instant}};
use windows::{
    Media::{
        MediaProperties::{AudioEncodingProperties, AudioEncodingQuality, MediaEncodingProfile, VideoEncodingQuality},
        Transcoding::{MediaTranscoder, TranscodeFailureReason},
    },
    Storage::StorageFile,
    Win32::{
        Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG},
        Storage::FileSystem::MoveFileW,
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED},
    },
    core::{HSTRING, PCWSTR},
};

const MAX_OUTPUT: u64 = 8 * 1024 * 1024 * 1024;
const MAX_JOB: Duration = Duration::from_secs(2 * 60 * 60);
const MAX_SETUP: Duration = Duration::from_secs(45);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Format { Mp4, Av1Mp4, M4a, Mp3, Wav, Flac }
impl Format {
    pub(super) fn extension(self) -> &'static str {
        match self { Self::Mp4 | Self::Av1Mp4 => "mp4", Self::M4a => "m4a", Self::Mp3 => "mp3", Self::Wav => "wav", Self::Flac => "flac" }
    }
    pub(super) fn select(is_video: bool, is_audio: bool, ext: &str) -> Option<Self> {
        if !is_video && !is_audio { return None; }
        match ext {
            "mp4" if is_video => Some(Self::Mp4),
            "mp4-av1" if is_video => Some(Self::Av1Mp4),
            "m4a" => Some(Self::M4a),
            "mp3" => Some(Self::Mp3),
            "wav" => Some(Self::Wav),
            "flac" => Some(Self::Flac),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub(super) enum Failure {
    // Retrying with the explicitly installed format pack can help an unsupported decoder.
    Unsupported(anyhow::Error),
    // Access errors, an existing destination, size limits and timeouts are not codec failures.
    Failed(anyhow::Error),
}
impl From<anyhow::Error> for Failure {
    fn from(value: anyhow::Error) -> Self { Self::Failed(value) }
}

struct Apartment;
impl Apartment {
    fn open() -> Result<Self> {
        // A background worker must not wait on operations inside the application's UI apartment.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }.context("Windows media worker could not initialize")?;
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) { unsafe { CoUninitialize() }; }
}

struct Scratch { path: PathBuf, dir: PathBuf }
impl Scratch {
    fn reserve(target: &Path, extension: &str, create_file: bool) -> Result<Self> {
        let base = target.parent().context("No export folder selected")?;
        let mut nonce = [0u8; 16];
        unsafe { BCryptGenRandom(None, &mut nonce, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok()?;
        let unique: String = nonce.iter().map(|n| format!("{n:02x}")).collect();
        let dir = base.join(format!(".directlook-export-{unique}"));
        fs::create_dir(&dir).context("Couldn't create the export folder")?;
        let out = Self { path: dir.join(format!("output.{extension}")), dir };
        if create_file {
            fs::OpenOptions::new().write(true).create_new(true).open(&out.path)
                .context("Couldn't reserve the export file")?;
        }
        Ok(out)
    }

    fn publish(&self, target: &Path, large:bool) -> Result<()> {
        let input = fs::OpenOptions::new().write(true).open(&self.path)?;
        let size = input.metadata()?.len();
        ensure!(size >= 32 && (large || size < MAX_OUTPUT), "The converted file is empty or exceeds the export size limit");
        super::conversion_ui::check_conversion_disk(target)?;
        input.sync_all()?;
        drop(input);
        use std::os::windows::ffi::OsStrExt;
        let wide = |p: &Path| p.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>();
        let from = wide(&self.path);
        let to = wide(target);
        // On the same volume, MoveFileW publishes the finished result without overwriting,
        // even if another process creates the destination after the save dialog.
        unsafe { MoveFileW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr())) }
            .context("Couldn't save export; the destination may already exist")?;
        Ok(())
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(&self.dir);
    }
}

#[derive(Debug)]
struct Limit(&'static str);
impl std::fmt::Display for Limit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.0) }
}
impl std::error::Error for Limit {}
fn media_failure(error: anyhow::Error) -> Failure {
    if error.is::<Limit>() { Failure::Failed(error) }
    else { Failure::Unsupported(error) }
}

// The WinRT operations share the same status convention. Poll on the worker, not on the UI.
// GetResults returns driver/decoder errors on completion, and cancellation stops writes before
// the temporary output is discarded. All handles are released while COM is still initialized.
macro_rules! wait {
    ($op:expr, $limit:expr, $check:expr) => {{
        let op = $op?;
        let deadline = Instant::now().checked_add($limit);
        loop {
            if op.Status()?.0 != 0 { break op.GetResults().map_err(anyhow::Error::from); }
            if let Err(error) = ($check)() {
                let _ = op.Cancel();
                break Err(error);
            }
            if deadline.is_some_and(|end| Instant::now()>=end) {
                let _ = op.Cancel();
                break Err(Limit("Windows conversion exceeded its time limit").into());
            }
            thread::sleep(Duration::from_millis(50));
        }
    }};
}

fn no_check() -> Result<()> { Ok(()) }

fn scaled_dimensions(w: u32, h: u32, aspect: Option<(u32, u32)>) -> Result<(u32, u32)> {
    ensure!((2..=16384).contains(&w) && (2..=16384).contains(&h), "Invalid source video dimensions");
    let (n, d) = aspect.filter(|&(n,d)| n > 0 && d > 0 && n <= 65535 && d <= 65535).unwrap_or((1,1));
    let (w, h) = (f64::from(w) * f64::from(n) / f64::from(d), f64::from(h));
    let (mw, mh) = if h > w { (1080.0, 1920.0) } else { (1920.0, 1080.0) };
    let scale = 1.0_f64.min(mw / w).min(mh / h);
    let even = |x:f64| (x.mul_add(scale/2.0,0.0).floor() as u32 * 2).max(2);
    Ok((even(w), even(h)))
}

// Windows can report exactly half the encoded rate for MKV/WebM (including
// progressive NTSC-rate video). Prefer the declared Matroska picture duration
// when available, using the demuxer already built into DirectLook.
fn matroska_rate(path: &Path) -> Option<(u32, u32)> {
    use filmcraft_matroska::{OpenOptions, ReadSeekSource, TrackKind};
    if !path.extension().is_some_and(|e| ["mkv","mk3d","webm"].iter().any(|ext|e.eq_ignore_ascii_case(ext))) {
        return None;
    }
    let input=ReadSeekSource::new(std::io::BufReader::new(fs::File::open(path).ok()?)).ok()?;
    let file=filmcraft_matroska::open_with(&input,&OpenOptions{index:false,verify_crc:false}).ok()?;
    let duration=file.tracks.iter().find(|track|track.kind==TrackKind::Video && track.enabled)?.default_duration_ns?;
    let d=u32::try_from(duration).ok().filter(|d|*d>0)?;
    const NS:u32=1_000_000_000;
    for (n,den) in [(24000,1001),(30000,1001),(60000,1001)] {
        let nominal=(u64::from(NS)*den/u64::from(n)) as u32;
        if d.abs_diff(nominal)<=2 {return Some((n,den as u32));}
    }
    let mut a=NS;let mut b=d;
    while b!=0 {(a,b)=(b,a%b);}
    Some((NS/a,d/a))
}

fn profile(input: &MediaEncodingProfile, format: Format, fps_hint:Option<(u32,u32)>, quality:Option<u8>, saved_bitrate:Option<u16>) -> Result<MediaEncodingProfile> {
    let source_audio = input.Audio().ok();
    if matches!(format, Format::Mp4 | Format::Av1Mp4) {
        let v = input.Video().context("No video stream")?;
        let ratio = v.PixelAspectRatio().ok()
            .and_then(|r| Some((r.Numerator().ok()?, r.Denominator().ok()?)));
        let (width,height) = scaled_dimensions(v.Width()?,v.Height()?,ratio)?;
        let fps = fps_hint.or_else(||v.FrameRate().ok().and_then(|r| Some((r.Numerator().ok()?,r.Denominator().ok()?))))
            .filter(|&(n,d)| n>0 && d>0 && f64::from(n)/f64::from(d)>=1.)
            .map(|(n,d)| if f64::from(n)/f64::from(d)>60. { (60,1) } else { (n,d) })
            .unwrap_or((30,1));
        let p = if format == Format::Av1Mp4 {
            MediaEncodingProfile::CreateAv1(VideoEncodingQuality::HD1080p)
                .context("Windows AV1 encoder profile is unavailable")?
        } else {
            MediaEncodingProfile::CreateMp4(VideoEncodingQuality::HD1080p)?
        };
        let new = p.Video()?;
        new.SetWidth(width)?;
        new.SetHeight(height)?;
        new.FrameRate()?.SetNumerator(fps.0)?;
        new.FrameRate()?.SetDenominator(fps.1)?;
        new.PixelAspectRatio()?.SetNumerator(1)?;
        new.PixelAspectRatio()?.SetDenominator(1)?;
        // About 8 Mb/s at 1080p30, bounded for small clips and high frame rates.
        let bitrate = (f64::from(width)*f64::from(height)*f64::from(fps.0)/f64::from(fps.1)*quality.map_or(0.13,|q|0.035+f64::from(q.clamp(1,100))*0.0015))
            .clamp(200_000.0, 15_000_000.0).round() as u32;
        new.SetBitrate(bitrate)?;
        if let Some(a) = source_audio {
            let audio = p.Audio()?;
            let channels = a.ChannelCount()?.clamp(1,2);
            audio.SetChannelCount(channels)?;
            audio.SetSampleRate(48_000)?;
            audio.SetBitrate(if channels==1 { 96_000 } else { 160_000 })?;
        } else {
            p.SetAudio(None::<&AudioEncodingProperties>)?;
        }
        return Ok(p);
    }
    let audio = source_audio.context("No audio stream")?;
    let rate = audio.SampleRate().context("Unknown source sample rate")?;
    let channels = audio.ChannelCount().context("Unknown source channel count")?;
    ensure!((1..=8).contains(&channels) && (8000..=192_000).contains(&rate),"Unsupported sample rate or channel count");
    let bits = audio.BitsPerSample().unwrap_or(0);
    let p = match format {
        Format::M4a => MediaEncodingProfile::CreateM4a(AudioEncodingQuality::High)?,
        Format::Mp3 => MediaEncodingProfile::CreateMp3(AudioEncodingQuality::High)?,
        Format::Flac => MediaEncodingProfile::CreateFlac(AudioEncodingQuality::High)?,
        Format::Wav => MediaEncodingProfile::CreateWav(AudioEncodingQuality::High)?,
        Format::Mp4 | Format::Av1Mp4 => unreachable!(),
    };
    let bitrate=saved_bitrate.map(|v|u32::from(v.clamp(32,320))*1000);
    let native = match format {
        Format::M4a => AudioEncodingProperties::CreateAac(
            if rate == 44_100 { 44_100 } else { 48_000 },
            channels.min(2), bitrate.unwrap_or(if channels == 1 { 96_000 } else { 192_000 }),
        )?,
        Format::Mp3 => AudioEncodingProperties::CreateMp3(
            if rate==44_100 {44_100} else {48_000}, channels.min(2), bitrate.unwrap_or(if channels==1 {128_000} else {256_000}))?,
        Format::Flac => AudioEncodingProperties::CreateFlac(rate, channels, if bits>16 {24} else {16})?,
        Format::Wav => AudioEncodingProperties::CreatePcm(rate, channels, if bits>16 {24} else {16})?,
        Format::Mp4 | Format::Av1Mp4 => unreachable!(),
    };
    p.SetAudio(&native)?;
    Ok(p)
}

fn convert(source: &Path, output: &Path, format: Format,large:bool,quality:Option<u8>,bitrate:Option<u16>) -> Result<()> {
    let _com = Apartment::open()?;
    let fps = matches!(format, Format::Mp4 | Format::Av1Mp4).then(||matroska_rate(source)).flatten();
    let source = wait!(StorageFile::GetFileFromPathAsync(&HSTRING::from(source.as_os_str())), MAX_SETUP, no_check)?;
    let target = wait!(StorageFile::GetFileFromPathAsync(&HSTRING::from(output.as_os_str())), MAX_SETUP, no_check)?;
    let input = wait!(MediaEncodingProfile::CreateFromFileAsync(&source), MAX_SETUP, no_check)
        .context("Windows could not read this source format")?;
    let p = profile(&input, format, fps,quality,bitrate)?;
    let t = MediaTranscoder::new()?;
    t.SetHardwareAccelerationEnabled(true)?;
    t.SetAlwaysReencode(matches!(format, Format::Mp4 | Format::Av1Mp4 | Format::M4a))?;
    let prepare = wait!(t.PrepareFileTranscodeAsync(&source, &target, &p), MAX_SETUP, no_check)?;
    if !prepare.CanTranscode()? {
        let reason = prepare.FailureReason()?;
        if reason == TranscodeFailureReason::CodecNotFound { bail!("Windows is missing a decoder or encoder for this file"); }
        bail!("Windows could not prepare this conversion ({})", reason.0);
    }
    let mut disk_checked=Instant::now();
    wait!(prepare.TranscodeAsync(), if large {Duration::MAX} else {MAX_JOB}, || {
        if disk_checked.elapsed()>=Duration::from_secs(1) {
            disk_checked=Instant::now();
            if super::conversion_ui::check_conversion_disk(output).is_err(){return Err(Limit("Not enough disk space to continue conversion.").into());}
        }
        if !large && fs::metadata(output).is_ok_and(|m| m.len() >= MAX_OUTPUT) {
            return Err(Limit("Export exceeds the 8 GiB limit").into());
        }
        Ok(())
    })
}

fn ensure_input(source: &Path, target: &Path, extension:&str) -> Result<()> {
    ensure!(source.is_absolute() && source.is_file(), "Choose an accessible local media file");
    ensure!(target.is_absolute(), "Choose a local export destination");
    ensure!(target.extension().is_some_and(|ext| ext.eq_ignore_ascii_case(extension)), "Invalid export file extension");
    match fs::symlink_metadata(target) {
        Ok(_) => bail!("Destination already exists"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).context("Couldn't check the export destination"),
    }
}

pub(super) fn export(source: &Path, target: &Path, format: Format,large:bool,prefs:&super::conversion_preferences::Profile) -> std::result::Result<(), Failure> {
    super::conversion_ui::check_conversion_disk(target)?;
    let (quality,bitrate)=(prefs.quality,prefs.bitrate);
    ensure_input(source,target,format.extension())?;
    let tmp=Scratch::reserve(target,format.extension(),true)?;
    // GPUI background jobs can reuse a thread that already belongs to a
    // single-threaded apartment. The WinRT transcoder needs its own MTA.
    let input = source.to_owned();
    let output = tmp.path.clone();
    thread::Builder::new().name("directlook-native-export".into())
        .spawn(move || convert(&input, &output, format,large,quality,bitrate))
        .context("Could not start the Windows conversion worker")?
        .join().map_err(|_| anyhow::anyhow!("Windows conversion worker stopped unexpectedly"))?
        .map_err(media_failure)?;
    tmp.publish(target,large)?;
    Ok(())
}

/// A Rust encoder or remuxer writes an exclusive temporary file. Use the
/// same destination/path policy as the Windows encoders before publishing it.
pub(super) fn export_custom(
    source:&Path,target:&Path,ext:&str,write:impl FnOnce(&Path)->Result<()>,
)->std::result::Result<(),Failure>{
    export_custom_with_limit(source,target,ext,false,write)
}

pub(super) fn export_custom_with_limit(source:&Path,target:&Path,ext:&str,large:bool,write:impl FnOnce(&Path)->Result<()>)->std::result::Result<(),Failure>{
    ensure_input(source,target,ext)?;
    super::conversion_ui::check_conversion_disk(target)?;
    if ext=="webm" && !large {
        ensure_webm_cap(source)?;
    }
    let tmp=Scratch::reserve(target,ext,false)?;
    write(&tmp.path).map_err(media_failure)?;
    tmp.publish(target,large)?;
    Ok(())
}

fn ensure_webm_cap(source:&Path)->Result<()> {
    ensure!(fs::metadata(source)?.len()<MAX_OUTPUT-64,"This file exceeds the 8 GiB WebM copy limit");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keeps_aspect_and_avoids_upsizing_normal_sources() {
        assert_eq!(scaled_dimensions(3840,2160,None).unwrap(),(1920,1080));
        assert_eq!(scaled_dimensions(2160,3840,None).unwrap(),(1080,1920));
        assert_eq!(scaled_dimensions(1280,721,None).unwrap(),(1280,720));
        assert_eq!(scaled_dimensions(720,480,Some((40,33))).unwrap(),(872,480));
        assert!(scaled_dimensions(0,999,None).is_err());
    }
    #[test]
    fn never_treats_image_or_webm_export_as_a_windows_profile() {
        assert_eq!(Format::select(false,false,"mp4"),None);
        assert_eq!(Format::select(true,false,"webm"),None);
        assert_eq!(Format::select(false,true,"opus"),None);
        assert_eq!(Format::select(false,false,"m4a"),None);
        assert_eq!(Format::select(true,false,"m4a"),Some(Format::M4a));
        assert_eq!(Format::select(false,true,"m4a"),Some(Format::M4a));
        assert_eq!(Format::select(true,false,"flac"),Some(Format::Flac));
        assert_eq!(Format::select(true,false,"mp4"),Some(Format::Mp4));
    }
}

