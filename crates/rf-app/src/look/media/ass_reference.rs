//! libass reference rendering for ASS/SSA. Never does raster work on the UI thread.
use std::{ffi::{c_char,c_int,c_void}, sync::{Arc,Mutex}};
use super::subtitles::{AssScript, AssSource};
use gpui_kit::RenderImage;

pub(super) struct Overlay {
    pub image: Arc<RenderImage>,
    // Position and size as fractions of the actual rendered video rectangle.
    pub rect: [f32; 4],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Raster {
    pub size: [i32; 2],
    pub storage: [i32; 2],
}
impl Raster {
    pub fn for_video(logical: [f32; 2], dpi: f32, storage: [f32; 2]) -> Self {
        let [w,h]=logical.map(|x|(x*dpi).max(1.));
        let scale=1_f32.min(3840./w).min(2160./h);
        Self { size:[(w*scale).round().max(1.) as i32,(h*scale).round().max(1.) as i32],
            storage:storage.map(|x| x.clamp(1.,65535.).round() as i32) }
    }
}
pub(super) enum Update { Unchanged, Empty, Ready(Overlay), Unavailable }
pub(super) type Shared = Arc<Mutex<Session>>;

#[cfg(directlook_libass)]
mod bundle {
    use std::{fs, io::{Read,Write}, path::{Path,PathBuf}, os::windows::{ffi::OsStrExt,fs::MetadataExt}};
    use anyhow::{Context,ensure};
    use windows::{core::{PCSTR,PCWSTR}, Win32::{Foundation::HMODULE, System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    }}};

    // The executable owns the compressed runtime, including the package provenance and license notices.
    // Names are fixed at build time. Each cache file must match its embedded bytes, even on warm starts.
    const PAYLOAD:&[u8]=include_bytes!(env!("DIRECTLOOK_LIBASS_ARCHIVE"));
    const DIR:&str="libass-0.17.5-85c272591b15";
    pub struct Module(HMODULE);
    // Win32 module handle is immutable and retained globally; GetProcAddress is thread-safe.
    unsafe impl Send for Module {}
    unsafe impl Sync for Module {}

    fn regular_dir(path:&Path)->anyhow::Result<()> {
        fs::create_dir_all(path)?;
        let meta=fs::symlink_metadata(path)?;
        ensure!(meta.is_dir() && meta.file_attributes() & 0x400 == 0,"Subtitle runtime path must be a regular directory");
        Ok(())
    }

    fn materialize(path:&Path,data:&[u8])->anyhow::Result<()> {
        if let Ok(meta)=fs::symlink_metadata(path) {
            ensure!(meta.is_file() && meta.file_attributes() & 0x400 == 0,"Invalid subtitle runtime cache entry");
            if meta.len()==data.len() as u64 && fs::read(path)?==data {return Ok(());}
        }
        static ID:std::sync::atomic::AtomicUsize=std::sync::atomic::AtomicUsize::new(0);
        use std::sync::atomic::Ordering::Relaxed;
        let tmp=path.with_extension(format!("{}.{}.tmp",std::process::id(),ID.fetch_add(1,Relaxed)));
        let mut file=fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        let wrote=file.write_all(data);
        drop(file);
        let result=wrote.and_then(|()|fs::rename(&tmp,path));
        if result.is_err() {let _=fs::remove_file(&tmp);}
        result?;
        Ok(())
    }
    impl Module {
        pub fn load()->anyhow::Result<Self> {
            let base=PathBuf::from(std::env::var_os("LOCALAPPDATA").context("Windows app data unavailable")?);
            ensure!(base.is_absolute(),"Invalid Windows app data directory");
            let parent=base.join("DirectLook").join("subtitle-runtime");
            regular_dir(&base.join("DirectLook"))?;
            regular_dir(&parent)?;
            let dest=parent.join(DIR);
            regular_dir(&dest)?;
            let mut a=flate2::read::GzDecoder::new(PAYLOAD);
            let mut total=0_usize;
            for _ in 0..128 {
                let mut head=[0;6]; a.read_exact(&mut head)?;
                let n=u16::from_le_bytes(head[..2].try_into()?) as usize;
                let size=u32::from_le_bytes(head[2..].try_into()?) as usize;
                if n==0 && size==0 {
                    let mut extra=[0;1];ensure!(a.read(&mut extra)?==0, "Extra subtitle runtime data");
                    let abs=dest.join("libass-9.dll");
                    let wide:Vec<u16>=abs.as_os_str().encode_wide().chain(Some(0)).collect();
                    let module=unsafe{LoadLibraryExW(PCWSTR(wide.as_ptr()),None,
                        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32)}?;
                    return Ok(Self(module));
                }
                total=total.checked_add(size).context("Subtitle runtime budget")?;
                ensure!((1..=256).contains(&n) && size<=4*1024*1024 && total<=20*1024*1024,"Invalid subtitle runtime entry");
                let mut name=vec![0;n];a.read_exact(&mut name)?;
                let name=std::str::from_utf8(&name)?;
                let mut data=vec![0;size];a.read_exact(&mut data)?;
                let base=if name.starts_with("share/licenses/") {&dest} else {
                    ensure!(!name.contains('/') && (name.ends_with(".dll") || name=="packages.json"),"Invalid subtitle runtime path");
                    &dest
                };
                let mut path=base.clone();
                let mut parts=name.split('/').peekable();
                while let Some(p)=parts.next() {
                    ensure!(p!="." && p!=".." && !p.is_empty() && p.bytes().all(|c|c.is_ascii_alphanumeric()||b"._+-".contains(&c)),"Invalid subtitle runtime path");
                    path.push(p);
                    if parts.peek().is_some() {regular_dir(&path)?;}
                }
                materialize(&path,&data)?;
            }
            anyhow::bail!("Invalid subtitle runtime archive")
        }
        pub fn symbol(&self,name:&'static [u8])->anyhow::Result<unsafe extern "system" fn()->isize> {
            unsafe{GetProcAddress(self.0,PCSTR(name.as_ptr()))}.context("Missing libass function")
        }
    }
    impl Drop for Module {
        fn drop(&mut self) {let _=unsafe{windows::Win32::Foundation::FreeLibrary(self.0)};}
    }
}

#[repr(C)]
struct Image {
    w:c_int,h:c_int,stride:c_int, bitmap:*const u8,color:u32,x:c_int,y:c_int,
    next:*const Image,kind:c_int,
}

#[cfg(directlook_libass)]
macro_rules! api {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?),+ $(,)?) => {
        struct Api {
            _dll: bundle::Module,
            $($name:unsafe extern "C" fn($($arg),*) $(-> $ret)?,)+
        }
        impl Api {
            fn load()->anyhow::Result<Self>{
                let m=bundle::Module::load()?;
                Ok(Self{$($name:unsafe {std::mem::transmute::<_,unsafe extern "C" fn($($arg),*) $(-> $ret)?>(m.symbol(concat!("ass_",stringify!($name),"\0").as_bytes())?)},)+ _dll:m})
            }
        }
    }
}
type Ptr=*mut c_void;
#[cfg(directlook_libass)]
api! {
    library_version:fn()->c_int,
    library_init:fn()->Ptr, library_done:fn(Ptr),
    set_message_cb:fn(Ptr,Option<unsafe extern "C" fn(c_int,*const c_char,Ptr,Ptr)>,Ptr),
    renderer_init:fn(Ptr)->Ptr, renderer_done:fn(Ptr),
    set_extract_fonts:fn(Ptr,c_int), add_font:fn(Ptr,*const c_char,*const c_char,c_int),
    new_track:fn(Ptr)->Ptr, free_track:fn(Ptr),
    read_memory:fn(Ptr,*mut c_char,usize,*mut c_char)->Ptr,
    process_codec_private:fn(Ptr,*mut c_char,c_int),
    process_chunk:fn(Ptr,*mut c_char,c_int,i64,i64),
    set_frame_size:fn(Ptr,c_int,c_int), set_storage_size:fn(Ptr,c_int,c_int),
    set_fonts:fn(Ptr,*const c_char,*const c_char,c_int,*const c_char,c_int),
    set_cache_limits:fn(Ptr,c_int,c_int),
    render_frame:fn(Ptr,Ptr,i64,*mut c_int)->*const Image,
}
#[cfg(directlook_libass)]
unsafe extern "C" fn quiet(_:c_int,_:*const c_char,_:Ptr,_:Ptr) {}

pub(super) struct Session {
    #[cfg(directlook_libass)] api:&'static Api,
    #[cfg(directlook_libass)] library:Ptr,
    #[cfg(directlook_libass)] renderer:Ptr,
    #[cfg(directlook_libass)] track:Ptr,
    #[cfg(directlook_libass)] raster:Option<Raster>,
}
// Each libass library/track/renderer is private, accessed by one worker at a time
// under the session's mutex, and destroyed only once all workers have released it.
unsafe impl Send for Session {}

impl Session {
    pub(super) fn prepare(script:AssScript)->Option<Shared>{
        #[cfg(not(directlook_libass))]
        { let _=script;None }
        #[cfg(directlook_libass)]
        {
            match Self::open(script) {
                Ok(session)=>Some(Arc::new(Mutex::new(session))),
                Err(e)=>{log::warn!("Reference subtitle renderer unavailable: {e:#}");None}
            }
        }
    }

    #[cfg(directlook_libass)]
    fn open(script:AssScript)->anyhow::Result<Self>{
        use anyhow::{Context,ensure};
        use std::{ptr::null_mut, ptr::null, sync::OnceLock};
        static API:OnceLock<Result<Api,String>>=OnceLock::new();
        let api=API.get_or_init(||Api::load().map_err(|e|format!("{e:#}"))).as_ref().map_err(|e|anyhow::anyhow!("{e}"))?;
        // The Image layout and Windows native font provider are from this ABI.
        ensure!(unsafe{(api.library_version)()}==0x01705000,"Unexpected libass ABI");
        let library=unsafe{(api.library_init)()};
        ensure!(!library.is_null(),"Cannot allocate a subtitle library");
        let mut s=Self{api,library,renderer:null_mut(),track:null_mut(),raster:None};
        unsafe {
            (api.set_message_cb)(library,Some(quiet),null_mut());
            (api.set_extract_fonts)(library,1);
            for (i, bytes) in script.fonts.iter().enumerate() {
                let name=std::ffi::CString::new(format!("embedded-{i}")).unwrap();
                (api.add_font)(library,name.as_ptr(),bytes.as_ptr().cast(),bytes.len() as c_int);
            }
            s.track=match script.source {
                AssSource::File(mut file)=>(api.read_memory)(library,file.as_mut_ptr().cast(),file.len(),null_mut()),
                AssSource::Matroska {mut header,events}=>{
                    let t=(api.new_track)(library);
                    if !t.is_null() {
                        (api.process_codec_private)(t,header.as_mut_ptr().cast(),header.len() as c_int);
                        for mut e in events {
                            (api.process_chunk)(t,e.data.as_mut_ptr().cast(),e.data.len() as c_int,e.start,e.duration);
                        }
                    }
                    t
                }
            };
            ensure!(!s.track.is_null(),"Cannot parse the ASS track");
            s.renderer=(api.renderer_init)(library);
            ensure!(!s.renderer.is_null(),"Cannot allocate a subtitle renderer");
            // DirectWrite provider (4): fontconfig does not scan paths or initialize its caches.
            (api.set_fonts)(s.renderer,null(),c"Arial".as_ptr(),4,null(),0);
            (api.set_cache_limits)(s.renderer,0,32);
        }
        Some(s).context("Subtitle track unavailable")
    }

    pub(super) fn render(&mut self,at:i64,raster:Raster)->Update{
        #[cfg(not(directlook_libass))]
        { let _=(at,raster);Update::Unavailable }
        #[cfg(directlook_libass)]
        unsafe {
            let fresh=self.raster!=Some(raster);
            if fresh {
                (self.api.set_frame_size)(self.renderer,raster.size[0],raster.size[1]);
                (self.api.set_storage_size)(self.renderer,raster.storage[0],raster.storage[1]);
                self.raster=Some(raster);
            }
            let mut change=0;
            let images=(self.api.render_frame)(self.renderer,self.track,at,&mut change);
            if !fresh && change==0 {return Update::Unchanged;}
            if images.is_null(){return Update::Empty;}
            match composite(images,raster.size) {
                Ok(Some(overlay))=>Update::Ready(overlay), Ok(None)=>Update::Empty, Err(())=>Update::Unavailable,
            }
        }
    }
}

#[cfg(directlook_libass)]
impl Drop for Session {
    fn drop(&mut self) {
        unsafe{
            if !self.track.is_null(){(self.api.free_track)(self.track);}
            if !self.renderer.is_null(){(self.api.renderer_done)(self.renderer);}
            (self.api.library_done)(self.library);
        }
    }
}

// libass gives an ordered list of coverage masks, with inverted color alpha. Composite only the
// tight union, keep intermediate channels premultiplied, then convert to GPUI's straight BGRA.
#[cfg(directlook_libass)]
unsafe fn composite(mut head:*const Image, [w,h]:[i32;2])->Result<Option<Overlay>,()>{
    let mut union=[w,h,0,0];
    let mut work=0_i64;
    let mut shapes=Vec::new();
    let mut count=0;
    while let Some(i)=unsafe{head.as_ref()} {
        count+=1;
        if count>4096 {return Err(());}
        head=i.next;
        if i.w<=0 || i.h<=0 || i.stride<i.w || i.bitmap.is_null() || i.color & 0xff==255 { continue; }
        let bounds=[i.x.max(0),i.y.max(0),i.x.saturating_add(i.w).min(w),i.y.saturating_add(i.h).min(h)];
        let [l,t,r,b]=bounds;
        if l>=r||t>=b{continue;}
        work+=i64::from(r-l)*i64::from(b-t);
        if work>48*1024*1024{return Err(());}
        union=[union[0].min(l),union[1].min(t),union[2].max(r),union[3].max(b)];
        shapes.push((i,bounds));
    }
    let [l,t,r,b]=union;
    if l>=r||t>=b{return Ok(None);}
    let (uw,uh)=((r-l) as usize,(b-t) as usize);
    let mut pixels=vec![0_u8;uw*uh*4];
    let mul=|x:u32,y:u32|(x*y+127)/255;
    for (i,[x0,y0,x1,y1]) in shapes {
        let color=i.color.to_be_bytes();
        for y in y0..y1 {
            let offset=(y-i.y) as usize * i.stride as usize + (x0-i.x) as usize;
            // libass permits the final row to omit stride padding.
            let from=unsafe{std::slice::from_raw_parts(i.bitmap.add(offset),(x1-x0) as usize)};
            let dst=((y-t) as usize*uw+(x0-l) as usize)*4;
            for (&coverage,p) in from.iter().zip(pixels[dst..].chunks_exact_mut(4)) {
                if coverage==0{continue;}
                let a=mul(u32::from(coverage),255-u32::from(color[3]));
                if a==0{continue;}
                for c in 0..3 {
                    p[c]=(mul(u32::from(color[2-c]),a)+mul(u32::from(p[c]),255-a)).min(255) as u8;
                }
                p[3]=(a+mul(u32::from(p[3]),255-a)).min(255) as u8;
            }
        }
    }
    for p in pixels.chunks_exact_mut(4) {
        let a=u32::from(p[3]);
        if a>0 && a<255 {
            for c in &mut p[..3] {*c=((u32::from(*c)*255+a/2)/a).min(255) as u8;}
        }
    }
    let img=::image::RgbaImage::from_raw(uw as u32,uh as u32,pixels).ok_or(())?;
    Ok(Some(Overlay{
        image:Arc::new(RenderImage::new(vec![::image::Frame::new(img)])),
        rect:[l as f32/w as f32,t as f32/h as f32,uw as f32/w as f32,uh as f32/h as f32],
    }))
}

