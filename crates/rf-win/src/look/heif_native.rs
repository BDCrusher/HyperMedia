//! Isolated built-in HEVC still decoder. The application, not the helper,
//! owns color conversion, HDR reconstruction and all user-facing exports.
use std::path::Path;
use anyhow::{Context, Result, ensure};
use super::{decode::{Decoded, DecodedSource, color, shrink, to_bgra}, hdr_avif::Rgba16Image};

pub fn supports(path: &Path) -> bool {
    cfg!(directlook_heif) && path.extension().is_some_and(|e|
        ["heic","heif","hif"].iter().any(|x|e.eq_ignore_ascii_case(x)))
}

pub(super) struct Image {
    pub pixels:Rgba16Image,
    pub depth:u8,
    pub tags:Option<(u8,u8)>,
    pub alpha:bool,
    icc:Vec<u8>,
    exif:Vec<u8>,
}

#[cfg(not(directlook_heif))]
pub(super) fn read(_: &Path, _:u32) -> Result<Image> { anyhow::bail!("Native HEIF is not bundled") }

#[cfg(directlook_heif)]
pub(super) fn read(path:&Path, item:u32) -> Result<Image> {
    use std::{fs,os::windows::{io::AsRawHandle,process::CommandExt},
        path::PathBuf,process::{Command,Stdio},sync::atomic::{AtomicU64,Ordering},time::{Duration,Instant}};
    use windows::{core::PCWSTR, Win32::{
        Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, INVALID_HANDLE_VALUE},
        System::{Com::CoCreateGuid, Memory::{CreateFileMappingW, MapViewOfFile,
            UnmapViewOfFile, VirtualQuery, FILE_MAP_READ, MEMORY_BASIC_INFORMATION,
            MEMORY_MAPPED_VIEW_ADDRESS, MEM_COMMIT, PAGE_READONLY, PAGE_READWRITE, SEC_RESERVE},
            ProcessStatus::{GetProcessMemoryInfo,PROCESS_MEMORY_COUNTERS}},
    }};
    const MAX_PIXELS:u64=50_000_000;
    const MAX_OUTPUT:u64=MAX_PIXELS*8+(5<<20)+41;
    static HELPER:&[u8]=include_bytes!(env!("DIRECTLOOK_HEIF_HELPER"));
    static SERIAL:AtomicU64=AtomicU64::new(0);
    static WORKERS:std::sync::Mutex<()>=std::sync::Mutex::new(());
    ensure!(supports(path) && super::hdr_avif::local(path),"Not a local HEIF photo");
    let meta=fs::metadata(path)?;
    ensure!(meta.is_file() && (32..=128<<20).contains(&meta.len()),"HEIF input exceeds the decode limit");
    let _slot=WORKERS.lock().map_err(|_|anyhow::anyhow!("HEIF decoder unavailable"))?;
    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _=fs::remove_file(self.0.join("heif.exe"));
            let _=fs::remove_dir(&self.0);
        }
    }
    let scratch=(0..32).find_map(|_|{
        let dir=std::env::temp_dir().join(format!("directlook-heif-{}-{}",std::process::id(),SERIAL.fetch_add(1,Ordering::Relaxed)));
        match fs::create_dir(&dir) {
            Ok(())=>Some(Ok(Scratch(dir))),
            Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>None,
            Err(e)=>Some(Err(e)),
        }
    }).context("Could not stage the bundled HEIF decoder")??;
    let exe=scratch.0.join("heif.exe");
    fs::write(&exe,HELPER)?;
    // Reserve address space, not RAM. The isolated helper commits only the
    // validated header/metadata/raster it needs. No decoded pixels hit disk.
    struct Section(HANDLE);
    impl Drop for Section {
        fn drop(&mut self) { let _ = unsafe { CloseHandle(self.0) }; }
    }
    struct View(MEMORY_MAPPED_VIEW_ADDRESS);
    impl Drop for View {
        fn drop(&mut self) { let _ = unsafe { UnmapViewOfFile(self.0) }; }
    }
    let guid = unsafe { CoCreateGuid()? };
    let name = format!("Local\\DirectLook-HEIF-{guid:?}");
    let wide_name: Vec<_> = name.encode_utf16().chain([0]).collect();
    let section = unsafe {
        let handle = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE | SEC_RESERVE,
            0, MAX_OUTPUT as u32, PCWSTR(wide_name.as_ptr()))?;
        let already_exists = GetLastError() == ERROR_ALREADY_EXISTS;
        let section = Section(handle);
        ensure!(!already_exists, "HEIF shared buffer already exists");
        section
    };
    rf_core::diagnostics::count("image.heif_worker_launches",1);
    let _span = rf_core::diagnostics::Span::new("image.heif_worker_and_transfer");
    let mut child=Command::new(&exe).creation_flags(0x08000000|0x00004000)
        .current_dir(&scratch.0).arg(path).arg(&name).arg(item.to_string())
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    let handle=HANDLE(child.as_raw_handle().cast());
    let start=Instant::now();
    let size=std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    loop {
        match child.try_wait() {
            Ok(Some(status))=>{
                ensure!(status.success(),"Bundled HEIF decoder could not open this image");
                break;
            }
            Ok(None)=>{
                let mut m=PROCESS_MEMORY_COUNTERS{cb:size,..Default::default()};
                let known=unsafe{GetProcessMemoryInfo(handle,&mut m,size)}.is_ok();
                if start.elapsed()<Duration::from_secs(20) && (!known || m.PagefileUsage<=1200<<20)
                {
                    std::thread::sleep(Duration::from_millis(8));
                    continue;
                }
            }
            Err(_)=>(),
        }
        let _=child.kill();
        let _=child.wait();
        anyhow::bail!("HEIF decoder hit a resource limit");
    }
    let address = unsafe { MapViewOfFile(section.0, FILE_MAP_READ,0,0,0) };
    ensure!(!address.Value.is_null(), "Could not read the decoded HEIF buffer");
    let view = View(address);
    let mut info = MEMORY_BASIC_INFORMATION::default();
    let queried = unsafe { VirtualQuery(Some(view.0.Value), &mut info, std::mem::size_of_val(&info)) };
    ensure!(queried != 0 && info.State == MEM_COMMIT && info.BaseAddress == view.0.Value
        && (info.Protect == PAGE_READONLY || info.Protect == PAGE_READWRITE) && info.RegionSize >= 40,
        "HEIF helper did not publish a readable raster");
    // The child is finished and the mapped region is committed. Check its
    // extent and declared dimensions before copying any samples from it.
    let bytes = unsafe { std::slice::from_raw_parts(view.0.Value.cast::<u8>(), info.RegionSize.min(MAX_OUTPUT as usize)) };
    let header = &bytes[..40];
    ensure!(&header[..8]==b"DLHF2\0\0\0","Invalid HEIF decoder output");
    let word=|i:usize|u32::from_le_bytes(header[i..i+4].try_into().unwrap());
    let (w,h,depth)=(word(8),word(12),word(16));
    let (p,t,alpha)=(word(20),word(24),word(28));
    let (l_icc,l_exif)=(word(32),word(36));
    let area=u64::from(w)*u64::from(h);
    let offset=(40+u64::from(l_icc)+u64::from(l_exif)+1)&!1;
    ensure!((1..=16384).contains(&w) && (1..=16384).contains(&h) && area<=MAX_PIXELS
        && (8..=16).contains(&depth) && p<=255 && t<=255 && alpha<=1
        && l_icc<=4<<20 && l_exif<=1<<20 && (bytes.len() as u64)>=offset+area*8,
        "Invalid raster dimensions or metadata from the HEIF decoder");
    let e_icc=40+l_icc as usize;
    let icc=bytes[40..e_icc].to_vec();
    let exif=bytes[e_icc..e_icc+l_exif as usize].to_vec();
    let mut samples=Vec::<u16>::new();
    let count=area as usize*4;
    samples.try_reserve_exact(count)?;
    // Windows is little-endian; offset and mapping base are both u16-aligned.
    // All u16 values are valid; initialize the reserved storage in one copy.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr().add(offset as usize).cast::<u16>(),
            samples.as_mut_ptr(), count);
        samples.set_len(count);
    }
    let pixels=Rgba16Image::from_raw(w,h,samples).context("Invalid HEIF RGBA buffer")?;
    Ok(Image{pixels,depth:depth as u8,tags:(p!=0 && t!=0 && p!=2 && t!=2).then_some((p as u8,t as u8)),alpha:alpha!=0,icc,exif})
}

pub(super) fn preview(path:&Path,max_side:u32) -> Result<Decoded>{
    use image::DynamicImage;
    let result=read(path,0)?;
    let (width,height)=result.pixels.dimensions();
    let img=DynamicImage::ImageRgba16(result.pixels);
    // In HEIF a valid ICC profile can coexist with NCLX describing the coding.
    // PQ/HLG describes display luminance, so do not let an SDR ICC override it.
    let tags=result.tags.filter(|&(_,t)|matches!(t,16|18) || result.icc.is_empty());
    let rgba=color::convert(&img,Some(&result.icc),tags).unwrap_or_else(|| img.into_rgba8());
    let exif=result.exif.get(..4).and_then(|v|{
        let n=u32::from_be_bytes(v.try_into().ok()?) as usize;
        let tiff=result.exif.get(4+n..)?;
        Some(super::decode::exif_fields(tiff,1).1)
    }).unwrap_or_default();
    rf_core::diagnostics::label("image.codec","Bundled libheif and libde265");
    Ok(Decoded{source:DecodedSource::Image,frames:vec![(to_bgra(shrink(rgba,max_side)),0)],
        orientation:1,exif,width,height})
}
