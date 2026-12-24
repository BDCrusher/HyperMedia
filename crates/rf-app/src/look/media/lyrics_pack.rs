//! The optional embedded-lyrics reader is a separately verified DLL, never an
//! embedded payload. This module only installs/verifies bytes; it never loads code.
use anyhow::{Context as _, Result, ensure};
use sha2::{Digest, Sha256};
use std::{fs, io::{Read, Write}, path::{Path, PathBuf}, sync::{Mutex, atomic::{AtomicBool, AtomicU64, Ordering}}, time::{Duration, SystemTime}};

#[cfg(not(target_arch = "aarch64"))]
const PACK_DIR: &str = "embedded-lyrics-v1";
#[cfg(target_arch = "aarch64")]
const PACK_DIR: &str = "embedded-lyrics-v1-arm64";
const DLL: &str = "hypermedia_lyrics.dll";
const MAX_BYTES: u64 = 32 * 1024 * 1024;
const PACK_SHA: Option<&str> = option_env!("HYPERMEDIA_LYRICS_PACK_SHA256");
const PACK_BYTES: Option<&str> = option_env!("HYPERMEDIA_LYRICS_PACK_BYTES");
const PACK_URL: Option<&str> = option_env!("HYPERMEDIA_LYRICS_PACK_URL");
static NONCE: AtomicU64 = AtomicU64::new(0);
static AVAILABLE: AtomicBool = AtomicBool::new(false);
static VERIFIED: Mutex<Option<Verified>> = Mutex::new(None);

#[derive(Clone, Copy)]
struct Pin<'a> { bytes: u64, sha: &'a str }
fn pin() -> Option<Pin<'static>> {
    let sha = PACK_SHA?;
    let bytes = PACK_BYTES?.parse().ok()?;
    (bytes > 0 && bytes <= MAX_BYTES && sha.len() == 64
        && sha.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        .then_some(Pin { bytes, sha })
}

fn root() -> Result<PathBuf> {
    crate::settings::app_dir().context("No HyperMedia settings folder")
        .map(|p| p.join("format-support").join(PACK_DIR))
}

pub(super) fn local_install_configured() -> bool { cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) && pin().is_some() }
fn download_url() -> Option<&'static str> { PACK_URL.filter(|s| s.starts_with("https://") && s.len() > 8) }
pub(super) fn download_configured() -> bool { local_install_configured() && download_url().is_some() }
/// Separate local release payload. It is never loaded in place, only copied by
/// the same explicit, pinned installation flow used by the file picker.
pub(super) fn adjacent_pack() -> Option<PathBuf> {
    if !local_install_configured() { return None; }
    let exe = std::env::current_exe().ok()?;
    let path = exe.parent()?.join("Optional packs").join(DLL);
    path.is_file().then_some(path)
}
pub(super) fn candidate_exists() -> bool { local_install_configured() && root().is_ok_and(|p| p.join(DLL).is_file()) }
pub(super) fn available_cached() -> bool { AVAILABLE.load(Ordering::Acquire) }

#[derive(Clone, PartialEq, Eq)]
struct Verified { path: PathBuf, size: u64, modified: SystemTime, created: Option<SystemTime> }
fn identity(root: &Path, pin: Pin<'_>) -> Result<Verified> {
    let base = root.canonicalize()?;
    let name = root.join(DLL);
    let metadata = fs::symlink_metadata(&name)?;
    ensure!(metadata.is_file() && !metadata.file_type().is_symlink(), "Lyrics pack is not an ordinary file");
    let path = name.canonicalize()?;
    ensure!(path.is_absolute() && path.parent() == Some(base.as_path()), "Lyrics pack escaped its directory");
    ensure!(metadata.len() == pin.bytes, "Lyrics pack size verification failed");
    Ok(Verified { path, size: metadata.len(), modified: metadata.modified()?, created: metadata.created().ok() })
}

fn check_bytes(mut reader: impl Read, mut output: impl Write, pin: Pin<'_>) -> Result<()> {
    let mut sha = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 { break; }
        total = total.checked_add(n as u64).context("Lyrics pack size overflow")?;
        ensure!(total <= pin.bytes, "Unexpected lyrics pack size");
        sha.update(&buffer[..n]);
        output.write_all(&buffer[..n])?;
    }
    ensure!(total == pin.bytes && format!("{:x}", sha.finalize()) == pin.sha, "Lyrics pack verification failed");
    Ok(())
}

fn verify(root: &Path, pin: Pin<'_>, cached: &mut Option<Verified>) -> Result<PathBuf> {
    let before = identity(root, pin)?;
    if cached.as_ref() != Some(&before) {
        check_bytes(fs::File::open(&before.path)?, std::io::sink(), pin)?;
        ensure!(identity(root, pin)? == before, "Lyrics pack changed during verification");
        *cached = Some(before.clone());
    }
    Ok(before.path)
}

/// Call from the background worker just before loading the absolute DLL path.
/// The file's identity is checked each time; its hash is recomputed only on change.
/// The UI observes only the atomic cached flag and never hashes on a render.
pub(super) fn verified_path() -> Option<PathBuf> {
    let mut state = VERIFIED.lock().unwrap_or_else(|e| e.into_inner());
    let result = root().ok().zip(pin()).and_then(|(root, pin)| {
        // Upgrade only a previously verified v1 reader, only from the locally
        // adjacent release payload pinned by this exact host. Never enable a
        // feature that wasn't installed, and never load an unverified DLL.
        if let Ok(path)=verify(&root,pin,&mut state){return Some(path);}
        let old=Pin{bytes:340480,sha:"7898363915ca11e0e9b5c2bd574bcd9f50ed5fed51ef71b418f0b9d97cfae26b"};
        let mut prior=None;
        if verify(&root,old,&mut prior).is_ok(){
            if let Some(source)=adjacent_pack().and_then(|p|fs::File::open(p).ok()){
                if install_into(&root,pin,source).is_ok(){
                    *state=None;
                    return verify(&root,pin,&mut state).ok();
                }
            }
        }
        None
    });
    if result.is_none() { *state = None; }
    AVAILABLE.store(result.is_some(), Ordering::Release);
    result
}

struct TempFile(PathBuf);
impl Drop for TempFile { fn drop(&mut self) { let _ = fs::remove_file(&self.0); } }
fn install_into(root: &Path, pin: Pin<'_>, reader: impl Read) -> Result<()> {
    fs::create_dir_all(root)?;
    let base = root.canonicalize()?;
    let target = base.join(DLL);
    // Create an exclusively named sibling and never unpack arbitrary archive paths.
    let (tmp, mut file) = (0..32).find_map(|_| {
        let id = NONCE.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!(".lyrics-{}-{id}.tmp", std::process::id()));
        fs::OpenOptions::new().write(true).create_new(true).open(&path).ok().map(|f| (TempFile(path), f))
    }).context("Could not stage lyrics pack")?;
    check_bytes(reader, &mut file, pin)?;
    file.sync_all()?;
    drop(file);
    // Do not follow a link in the destination. A corrupt regular old package
    // may be replaced only after all new bytes have passed their pinned hash.
    if let Ok(meta) = fs::symlink_metadata(&target) {
        ensure!(meta.is_file() && !meta.file_type().is_symlink(), "Lyrics pack destination is not a regular file");
    }
    fs::rename(&tmp.0, &target).context("Could not atomically install lyrics pack")?;
    Ok(())
}

fn install(reader: impl Read) -> Result<()> {
    ensure!(local_install_configured(), "This build has no verified lyrics pack pin");
    let pin = pin().context("Missing lyrics pack pin")?;
    let base = root()?;
    // Avoid using a previous verification result while a repair is being written.
    let mut state = VERIFIED.lock().unwrap_or_else(|e| e.into_inner());
    install_into(&base, pin, reader)?;
    *state = None;
    let checked = verify(&base, pin, &mut state);
    AVAILABLE.store(checked.is_ok(), Ordering::Release);
    checked.map(|_| ())
}

pub(super) fn install_file(path: &Path) -> Result<()> {
    ensure!(path.is_file(), "Choose the separate lyrics-pack DLL");
    install(fs::File::open(path)?)
}

pub(super) fn download() -> Result<()> {
    ensure!(download_configured(), "The verified lyrics pack has no published download URL in this build");
    let url = download_url().context("Missing lyrics download URL")?;
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(120))).build().into();
    let mut body = agent.get(url).call()?.into_body();
    install(body.as_reader().take(MAX_BYTES + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    struct Dir(PathBuf);
    impl Drop for Dir { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
    fn dir() -> Dir {
        let path = std::env::temp_dir().join(format!("hypermedia-lyrics-pack-test-{}-{}", std::process::id(), NONCE.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir(&path).unwrap(); Dir(path)
    }
    #[test]
    fn optional_pack_requires_exact_pinned_bytes_and_keeps_old_on_failure() {
        let base = dir();
        let data = b"example DLL bytes";
        let hash = format!("{:x}", Sha256::digest(data));
        let wanted = Pin { bytes: data.len() as u64, sha: &hash };
        let mut cached = None;
        assert!(verify(&base.0, wanted, &mut cached).is_err());
        install_into(&base.0, wanted, &data[..]).unwrap();
        assert_eq!(verify(&base.0, wanted, &mut cached).unwrap(), base.0.join(DLL).canonicalize().unwrap());
        assert!(install_into(&base.0, wanted, &b"wrong"[..]).is_err());
        assert_eq!(fs::read(base.0.join(DLL)).unwrap(), data);
        assert!(install_into(&base.0, wanted, &b"example DLL byte!"[..]).is_err());
        assert_eq!(fs::read(base.0.join(DLL)).unwrap(), data);
        assert_eq!(fs::read_dir(&base.0).unwrap().count(), 1);
        fs::write(base.0.join(DLL), b"tampered").unwrap();
        assert!(verify(&base.0, wanted, &mut cached).is_err());
    }
    #[test]
    fn pack_cache_only_trusts_unchanged_identity() {
        let base = dir(); let data = b"first";
        let hash = format!("{:x}", Sha256::digest(data));
        let pin = Pin { bytes: data.len() as u64, sha: &hash };
        install_into(&base.0, pin, &data[..]).unwrap();
        let mut cached = None;
        let path = verify(&base.0, pin, &mut cached).unwrap();
        assert_eq!(verify(&base.0, pin, &mut cached).unwrap(), path);
        fs::remove_file(path).unwrap();
        assert!(verify(&base.0, pin, &mut cached).is_err());
    }
}