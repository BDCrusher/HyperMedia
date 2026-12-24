//! Optional build-time embedded LibRaw helper, invoked only for camera sensor decoding.
//! Separate process protects the UI from a native decoder fault and permits hard timeout.
use super::Decoded;
use std::path::Path;

#[cfg(not(directlook_libraw))]
pub(super) fn decode(_: &Path, _:u32) -> anyhow::Result<Decoded> {
    anyhow::bail!("LibRaw is not embedded in this build")
}

#[cfg(directlook_libraw)]
pub(super) fn decode(path:&Path,max_side:u32)->anyhow::Result<Decoded>{
    use super::{Bgra,DecodedSource};
    use anyhow::{Context,ensure};
    use std::fs;
    use std::io::Read;
    use std::os::windows::{io::AsRawHandle,process::CommandExt};
    use std::path::PathBuf;
    use std::process::{Command,Stdio};
    use std::sync::atomic::{AtomicU64,Ordering};
    use std::time::{Duration,Instant};
    use windows::Win32::{Foundation::HANDLE,System::ProcessStatus::{GetProcessMemoryInfo,PROCESS_MEMORY_COUNTERS}};
    static NONCE:AtomicU64=AtomicU64::new(0);
    static ONE:std::sync::Mutex<()>=std::sync::Mutex::new(());
    static HELPER:&[u8]=include_bytes!(env!("DIRECTLOOK_RAW_HELPER"));
    let path=std::path::absolute(path)?;
    let meta=fs::metadata(&path)?;
    ensure!(meta.is_file() && (32..=256*1024*1024).contains(&meta.len()),"RAW input is outside the supported size");
    let _one=ONE.try_lock().map_err(|_|anyhow::anyhow!("The RAW decoder is busy"))?;

    struct Scratch { dir:PathBuf, exe:PathBuf, out:PathBuf }
    impl Drop for Scratch{
        fn drop(&mut self){
            let _=fs::remove_file(&self.exe);
            let _=fs::remove_file(&self.out);
            let _=fs::remove_dir(&self.dir);
        }
    }
    let scratch=(0..32).find_map(|_|{
        let dir=std::env::temp_dir().join(format!("directlook-raw-{}-{}",std::process::id(),NONCE.fetch_add(1,Ordering::Relaxed)));
        match fs::create_dir(&dir) {
            Ok(()) => Some(Ok(Scratch{exe:dir.join("directlook-raw.exe"),out:dir.join("image.bgra"),dir})),
            Err(err) if err.kind()!=std::io::ErrorKind::AlreadyExists => Some(Err(err)),
            Err(_) => None,
        }
    }).context("No RAW decoder scratch directory")??;
    fs::write(&scratch.exe,HELPER)?;
    let target=max_side.clamp(1,4096);
    let size=std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let max_frame=u64::from(target)*u64::from(target)*4;
    let start=Instant::now();
    let mut worker=Command::new(&scratch.exe).current_dir(&scratch.dir).creation_flags(0x08000000|0x00004000)
        .arg(&path).arg(&scratch.out).arg(target.to_string())
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    let handle=HANDLE(worker.as_raw_handle().cast());
    loop {
        match worker.try_wait() {
            Ok(Some(s)) => {ensure!(s.success(),"LibRaw did not decode this sensor file");break;},
            Ok(None) => {
                let mut m=PROCESS_MEMORY_COUNTERS{cb:size,..Default::default()};
                let known=unsafe{GetProcessMemoryInfo(handle,&mut m,size)}.is_ok();
                if start.elapsed()<Duration::from_secs(20)
                    && (!known || m.PagefileUsage<=640*1024*1024)
                    && fs::metadata(&scratch.out).map_or(true,|m|m.len()<=max_frame+24)
                {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
            }
            Err(_) => (),
        }
        let _=worker.kill();
        let _=worker.wait();
        anyhow::bail!("LibRaw exceeded the decode limit");
    }
    let meta=fs::metadata(&scratch.out)?;
    ensure!(meta.len()>=24 && meta.len()<=max_frame+24,"Invalid RAW decoder output length");
    let mut fd=fs::File::open(&scratch.out)?;
    let mut head=[0;24];
    fd.read_exact(&mut head)?;
    ensure!(&head[..8]==b"DLRW1\0\0\0","Invalid RAW decoder output header");
    let at=|i|u32::from_le_bytes(head[i..i+4].try_into().unwrap());
    let (ow,oh,w,h)=(at(8),at(12),at(16),at(20));
    let pixels=u64::from(w)*u64::from(h)*4;
    ensure!((1..=target).contains(&w) && (1..=target).contains(&h) && ow!=0 && oh!=0 &&
        u64::from(ow)*u64::from(oh)<=70_000_000 && pixels+24==meta.len(),"Invalid RAW decoder image bounds");
    let mut data=vec![0;pixels as usize];
    fd.read_exact(&mut data)?;
    drop(fd);
    Ok(Decoded{source:DecodedSource::RawSensor,frames:vec![(Bgra{width:w,height:h,data},0)],orientation:1,exif:Vec::new(),width:ow,height:oh})
}

