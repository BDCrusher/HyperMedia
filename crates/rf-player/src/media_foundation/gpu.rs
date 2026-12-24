//! The Direct3D 11 side of the Windows decoder: the video-capable device shared by every decoder
//! (with the `IMFDXGIDeviceManager` the decoder MFTs get it through), what DXVA can decode on it,
//! and the readback of a decoded surface into system memory (GPU to staging texture to bytes).
//!
//! FFI module (docs/adr/0001-platform-ffi.md): every `unsafe` block has a `// SAFETY:` comment,
//! the public items are safe and return `Result<_, String>`, no COM pointer leaves this module
//! except as an opaque handle for the MFT wrapper.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use windows::Win32::Foundation::{HMODULE, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIDEO_DECODER_DESC, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, ID3D11VideoDevice,
};

use windows::Win32::Graphics::Direct3D11::{D3D11_CONTEXT_TYPE_VIDEO, D3D11_CONTEXT_TYPE_COMPUTE, D3D11_CONTEXT_TYPE_COPY, D3D11_CONTEXT_TYPE_ALL, ID3D11DeviceContext3};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010};
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice};
use windows::Win32::Media::MediaFoundation::{IMFDXGIBuffer, IMFDXGIDeviceManager, IMFSample};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::{GUID, Interface};

use super::mft::MfApi;
use crate::biplanar::Biplanar;
#[path="exact.rs"]
mod exact;

/// What a surface format holds: 8-bit NV12 or 10-bit P010 (both 4:2:0, chroma interleaved).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceFormat {
    Nv12,
    P010,
}

impl SurfaceFormat {
    pub fn bits(self) -> u32 {
        match self {
            Self::Nv12 => 8,
            Self::P010 => 10,
        }
    }

    fn dxgi(self) -> DXGI_FORMAT {
        match self {
            Self::Nv12 => DXGI_FORMAT_NV12,
            Self::P010 => DXGI_FORMAT_P010,
        }
    }
}

thread_local! {
    /// COM is initialised (multithreaded) once per thread that touches a decoder; decoders move
    /// between frame-worker threads. Never uninitialised: the threads end with the process.
    static COM: Result<(), String> = init_com();
}

fn init_com() -> Result<(), String> {
    // SAFETY: CoInitializeEx has no pointer arguments; calling it again on a thread that already
    // initialised COM (in either apartment model) is allowed and reported through the HRESULT.
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    // A thread already in a single-threaded apartment (the UI thread) keeps it: MF decoders and
    // D3D11 are free-threaded and work from there too.
    if hr.is_ok() || hr == RPC_E_CHANGED_MODE { Ok(()) } else { Err(format!("COM initialisation failed ({hr:?})")) }
}

/// Make sure the calling thread can use COM objects.
pub fn ensure_com() -> Result<(), String> {
    COM.with(Clone::clone)
}

/// A Direct3D 11 device created for video decoding, with its DXGI device manager.
pub struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video: ID3D11VideoDevice,
    manager: IMFDXGIDeviceManager,
    name: String,
    /// Set when the device was removed or reset: new decoders get a new device.
    lost: AtomicBool,
    /// Serialises our use of the immediate context (the device is also multithread protected,
    /// which covers the decoder MFTs' own use of it).
    gate: Mutex<()>,
    shared_mt:Option<ID3D11Multithread>,
}

// SAFETY: the device and its immediate context are used from several threads on purpose: the
// device is created multithread-protected (`ID3D11Multithread::SetMultithreadProtected`), the
// DXGI device manager is a free-threaded object, and our own use of the context is behind `gate`.
unsafe impl Send for Gpu {}
// SAFETY: see above.
unsafe impl Sync for Gpu {}

static SHARED: Mutex<Option<Arc<Gpu>>> = Mutex::new(None);
static REQUESTED_DEVICE:Mutex<Option<ID3D11Device>>=Mutex::new(None);
pub fn configure_test_device(device:Option<ID3D11Device>){*REQUESTED_DEVICE.lock().unwrap_or_else(PoisonError::into_inner)=device;}
struct GpuContextGuard<'a>{_gate:std::sync::MutexGuard<'a,()>,mt:Option<ID3D11Multithread>}
impl Drop for GpuContextGuard<'_>{fn drop(&mut self){if let Some(m)=self.mt.as_ref(){unsafe{m.Leave();}}}}

impl Gpu {
    /// The process-wide device (created on first use, replaced after a device loss).
    pub fn shared(api: &MfApi) -> Result<Arc<Gpu>, String> {
        ensure_com()?;
        let mut slot = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(device)=REQUESTED_DEVICE.lock().unwrap_or_else(PoisonError::into_inner).clone(){
            if let Some(g)=slot.as_ref().filter(|g|g.usable()&&g.device==device){return Ok(g.clone());}
            if let Ok(g)=Self::from_renderer(api,device){
                let g=Arc::new(g);*slot=Some(g.clone());
                if let Some(path)=std::env::var_os("HYPERMEDIA_REAL_TRACE"){
                    use std::io::Write;
                    if let Ok(mut f)=std::fs::OpenOptions::new().create(true).append(true).open(path){let _=writeln!(f,"single_d3d_device,{}",g.name);}
                }
                return Ok(g);
            }
        }        if let Some(g) = slot.as_ref().filter(|g| g.usable()) {
            return Ok(g.clone());
        }
        let g = Arc::new(Gpu::create(api)?);
        log::info!("hardware decoding: Direct3D 11 device on {}", g.name);
        *slot = Some(g.clone());
        Ok(g)
    }

    fn lock_context(&self)->GpuContextGuard<'_>{
        let gate=self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        let mt=self.shared_mt.clone();
        if let Some(m)=mt.as_ref(){unsafe{m.Enter();}}
        GpuContextGuard{_gate:gate,mt}
    }
    fn from_renderer(api:&MfApi,device:ID3D11Device)->Result<Self,String>{
        unsafe{device.GetDeviceRemovedReason()}.map_err(|e|e.to_string())?;
        let mt:ID3D11Multithread=device.cast().map_err(|e|e.to_string())?;
        if !unsafe{mt.GetMultithreadProtected()}.as_bool(){return Err("renderer device not protected".into());}
        let video:ID3D11VideoDevice=device.cast().map_err(|e|e.to_string())?;
        let context=unsafe{device.GetImmediateContext()}.map_err(|e|e.to_string())?;
        let manager=api.create_device_manager(&device)?;
        let name=adapter_name(&device).unwrap_or_else(||"renderer device".into());
        Ok(Self{device,context,video,manager,name,lost:AtomicBool::new(false),gate:Mutex::new(()),shared_mt:Some(mt)})
    }
    fn create(api: &MfApi) -> Result<Gpu, String> {
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let (mut device, mut context) = (None, None);
        // SAFETY: the out-pointers refer to live locals; no adapter is passed (the default one),
        // and the feature level slice outlives the call.
        unsafe {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .map_err(|e| format!("no Direct3D 11 video device: {e}"))?;
        let (device, context) = device.zip(context).ok_or("Direct3D 11 returned no device")?;
        // Decoder MFTs on other threads use this device while we copy surfaces out of it.
        let mt: ID3D11Multithread = device.cast().map_err(|e| format!("no ID3D11Multithread: {e}"))?;
        // SAFETY: a plain COM call on a live interface (it returns the previous setting).
        let _ = unsafe { mt.SetMultithreadProtected(true) };
        let video: ID3D11VideoDevice = device.cast().map_err(|e| format!("the device has no video decoding: {e}"))?;
        let manager = api.create_device_manager(&device)?;
        let name = adapter_name(&device).unwrap_or_else(|| "an unknown adapter".into());
        Ok(Gpu { device, context, video, manager, name, lost: AtomicBool::new(false), gate: Mutex::new(()),shared_mt:None })
    }

    fn usable(&self) -> bool {
        // SAFETY: a plain COM call on a live interface.
        !self.lost.load(Ordering::Relaxed) && unsafe { self.device.GetDeviceRemovedReason() }.is_ok()
    }

    /// The adapter's description (for logs).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The device manager decoder MFTs are given (`MFT_MESSAGE_SET_D3D_MANAGER`), as the integer
    /// that message carries. Valid while this `Gpu` lives.
    pub fn manager_param(&self) -> usize {
        self.manager.as_raw() as usize
    }

    /// A failed call may mean the device is gone: if so, mark it so new decoders get a fresh one.
    pub fn note_failure(&self) {
        if !self.usable() {
            log::warn!("Direct3D 11 device lost ({}); new decoders will create another", self.name);
            self.lost.store(true, Ordering::Relaxed);
        }
    }

    /// Every decoder profile the device's DXVA lists.
    pub fn profiles(&self) -> Vec<GUID> {
        // SAFETY: plain COM calls on a live interface; each index below the count is valid.
        unsafe {
            let n = self.video.GetVideoDecoderProfileCount();
            (0..n).filter_map(|i| self.video.GetVideoDecoderProfile(i).ok()).collect()
        }
    }

    /// Whether DXVA on this device decodes `profile` into `format` at `size` (so a stream is
    /// declined up front instead of failing on its first sample).
    pub fn supports(&self, profile: GUID, format: SurfaceFormat, size: (u32, u32)) -> Result<(), String> {
        // SAFETY: plain COM calls on a live interface with a valid descriptor.
        unsafe {
            let ok = self.video.CheckVideoDecoderFormat(&profile, format.dxgi()).map_err(|e| format!("decoder format check failed: {e}"))?;
            if !ok.as_bool() {
                return Err(format!("the GPU has no DXVA decoder for this profile in {format:?}"));
            }
            let desc = D3D11_VIDEO_DECODER_DESC { Guid: profile, SampleWidth: size.0, SampleHeight: size.1, OutputFormat: format.dxgi() };
            let configs = self.video.GetVideoDecoderConfigCount(&desc).map_err(|e| format!("decoder configuration query failed: {e}"))?;
            if configs == 0 {
                return Err(format!("the GPU's DXVA decoder does not take {}x{} pictures", size.0, size.1));
            }
        }
        Ok(())
    }
}

impl Gpu {
    pub fn probe_video_memory(&self)->Option<(u64,u64)> {
        use windows::Win32::Graphics::Dxgi::{IDXGIAdapter3,DXGI_MEMORY_SEGMENT_GROUP_LOCAL,DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,DXGI_QUERY_VIDEO_MEMORY_INFO};
        let dev:IDXGIDevice=self.device.cast().ok()?;
        // SAFETY: plain synchronous COM queries into local owned descriptors.
        unsafe {
            let adapter:IDXGIAdapter3=dev.GetAdapter().ok()?.cast().ok()?;
            let mut a=DXGI_QUERY_VIDEO_MEMORY_INFO::default();let mut b=a;
            adapter.QueryVideoMemoryInfo(0,DXGI_MEMORY_SEGMENT_GROUP_LOCAL,&mut a).ok()?;
            adapter.QueryVideoMemoryInfo(0,DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,&mut b).ok()?;
            Some((a.CurrentUsage,b.CurrentUsage))
        }
    }
}
fn adapter_name(device: &ID3D11Device) -> Option<String> {
    let dxgi: IDXGIDevice = device.cast().ok()?;
    // SAFETY: plain COM calls on live interfaces; the description is a plain struct filled by DXGI.
    let desc = unsafe { dxgi.GetAdapter().ok()?.GetDesc().ok()? };
    let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
    Some(String::from_utf16_lossy(desc.Description.get(..len)?))
}

/// Reads decoded surfaces back into system memory through a staging texture it keeps between
/// pictures (recreated when the surface format or size changes). This is the GPU to CPU copy of
/// the backend: a zero-copy path would share the surface with the renderer instead.
#[derive(Default)]
pub struct Readback {
    staging: Option<(ID3D11Texture2D, D3D11_TEXTURE2D_DESC)>,
    archive: Vec<(ID3D11Texture2D,D3D11_TEXTURE2D_DESC)>,
    archive_local:Vec<Option<(Arc<ID3D11Texture2D>,(i32,u32))>>,
    packed: Option<PackedArchive>,
    // Only views of the same existing archive slot, never a second texture.
    // Slots are appended and never replaced; geometry/device change drops this Readback.
    archive_views: Vec<Option<exact::HistoryViews>>,
    archive_done: Option<VideoDone>,
    history_query: Option<windows::Win32::Graphics::Direct3D11::ID3D11Query>,
    history_query_left: u8,
    history_batch_remaining:u8,
    history_batch_limit:usize,
    history_batch_pending:Vec<(IMFSample,usize)>,
    history_batch_failed:bool,
    history_verified_map_left:u8,
    painter:Option<exact::Renderer>,
    shared_painters: Vec<exact::Renderer>,
    shared_planes: Vec<SharedPlaneBridge>,
    direct_planes_failed: bool,
    fence: Option<VideoDone>,
    copy_done: Option<VideoDone>,
    compute_done:Option<VideoDone>,
}

// SAFETY: the staging texture belongs to the device `Gpu` makes thread-safe; a `Readback` is used
// by one thread at a time (`&mut self`) and every use of the context is behind the `Gpu` gate.
unsafe impl Send for Readback {}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateEventW(attributes: *const c_void, manual: i32, state: i32, name: *const u16) -> isize;
    fn WaitForSingleObject(handle: isize, timeout_ms: u32) -> u32;
    fn CloseHandle(handle: isize) -> i32;
}
struct VideoDone { event: isize, context: ID3D11DeviceContext3, unusable: bool }
impl Drop for VideoDone {
    fn drop(&mut self) {
        // The probe owns this event handle. Never reuse an event after a timed-out wait.
        // SAFETY: an event created by CreateEventW is owned by this struct.
        unsafe { CloseHandle(self.event); }
    }
}

struct PackedSharing {
    handle:Arc<std::os::windows::io::OwnedHandle>,
    mutex:windows::Win32::Graphics::Dxgi::IDXGIKeyedMutex,
    adapter:(i32,u32),
    sent:bool,
}
struct PackedReadLease<'a> {
    mutex:&'a windows::Win32::Graphics::Dxgi::IDXGIKeyedMutex,
    context:&'a ID3D11DeviceContext,
}
impl Drop for PackedReadLease<'_>{
    fn drop(&mut self){
        // SAFETY: this guard holds the keyed mutex; flush the reader before returning it.
        unsafe{self.context.Flush();let _=self.mutex.ReleaseSync(1);}
    }
}
struct PackedSlot {
    texture:ID3D11Texture2D,
    views:exact::HistoryViews,
    uav:windows::Win32::Graphics::Direct3D11::ID3D11UnorderedAccessView,
    sharing:Option<PackedSharing>,
    local:Option<(Arc<ID3D11Texture2D>,(i32,u32))>,
}
impl PackedSlot {
    fn create(gpu:&Gpu,desc:&D3D11_TEXTURE2D_DESC,shared:bool)->Result<Self,String>{
        use windows::Win32::Graphics::{Direct3D11::*,Dxgi::{IDXGIAdapter1,IDXGIResource1,IDXGIKeyedMutex,DXGI_SHARED_RESOURCE_READ,DXGI_SHARED_RESOURCE_WRITE}};
        use windows::core::PCWSTR;
        use std::os::windows::io::{OwnedHandle,FromRawHandle};
        let d=D3D11_TEXTURE2D_DESC{MiscFlags:if shared{(D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0|D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0) as u32}else{0},..*desc};
        let(mut tex,mut srv,mut uav)=(None,None,None);
        // SAFETY: same-device R32_UINT UAV and SRV, owned output interfaces.
        unsafe{
            gpu.device.CreateTexture2D(&d,None,Some(&mut tex)).map_err(|e|e.to_string())?;
            let tex=tex.as_ref().ok_or("missing packed slot")?;
            gpu.device.CreateShaderResourceView(tex,None,Some(&mut srv)).map_err(|e|e.to_string())?;
            gpu.device.CreateUnorderedAccessView(tex,None,Some(&mut uav)).map_err(|e|e.to_string())?;
        }
        let texture=tex.ok_or("missing packed slot texture")?;
        let sharing=if shared{
            let resource:IDXGIResource1=texture.cast().map_err(|e|e.to_string())?;
            let mutex:IDXGIKeyedMutex=texture.cast().map_err(|e|e.to_string())?;
            let dx:IDXGIDevice=gpu.device.cast().map_err(|e|e.to_string())?;
            let a:IDXGIAdapter1=unsafe{dx.GetAdapter().and_then(|a|a.cast())}.map_err(|e|e.to_string())?;
            let l=unsafe{a.GetDesc1()}.map_err(|e|e.to_string())?.AdapterLuid;
            // SAFETY: unnamed handle references this exact owned resource.
            let handle=unsafe{resource.CreateSharedHandle(None,DXGI_SHARED_RESOURCE_READ.0|DXGI_SHARED_RESOURCE_WRITE.0,PCWSTR::null())}.map_err(|e|e.to_string())?;
            Some(PackedSharing{handle:Arc::new(unsafe{OwnedHandle::from_raw_handle(handle.0)}),mutex,adapter:(l.HighPart,l.LowPart),sent:false})
        }else{None};
        let local=if !shared && gpu.shared_mt.is_some() && std::env::var("HYPERMEDIA_TEST_SAME_DEVICE_LOCAL_LEASE").as_deref()!=Ok("0") && std::env::var("HYPERMEDIA_TEST_LOCAL_PACKED_ARCHIVE").as_deref()!=Ok("0"){
            let dx:IDXGIDevice=gpu.device.cast().map_err(|e|e.to_string())?;
            let a:IDXGIAdapter1=unsafe{dx.GetAdapter().and_then(|a|a.cast())}.map_err(|e|e.to_string())?;
            let l=unsafe{a.GetDesc1()}.map_err(|e|e.to_string())?.AdapterLuid;
            Some((Arc::new(texture.clone()),(l.HighPart,l.LowPart)))
        }else{None};
        Ok(Self{texture,views:[Some(srv.ok_or("missing packed SRV")?),None],uav:uav.ok_or("missing packed UAV")?,sharing,local})
    }
    fn read_lease<'a>(&'a self,gpu:&'a Gpu)->Result<Option<PackedReadLease<'a>>,String>{
        let Some(s)=&self.sharing else{return Ok(None)};
        if !s.sent{return Err("unpublished packed slot".into())}
        // SAFETY: only S_OK grants a lease. Worker is bounded; this does not wait on the UI thread.
        let hr=unsafe{(Interface::vtable(&s.mutex).AcquireSync)(Interface::as_raw(&s.mutex),1,40)};
        if hr.0!=0{return Err(format!("packed history read lease {:x}",hr.0))}
        Ok(Some(PackedReadLease{mutex:&s.mutex,context:&gpu.context}))
    }
}
struct PackedArchive {
    original:D3D11_TEXTURE2D_DESC,
    desc:D3D11_TEXTURE2D_DESC,
    pack:windows::Win32::Graphics::Direct3D11::ID3D11ComputeShader,
    pack_two:bool,
    // The reference renderer creates integer native plane views on source samples.
    views:exact::Renderer,
    source_view_cache:Vec<(usize,exact::HistoryViews)>,
    slots:Vec<PackedSlot>,
    staging:Option<ID3D11Texture2D>,
    shared:bool,
    post_reset_left:u8,
    recovered_this_reset:u8,
    completion_probe:Option<ID3D11Texture2D>,
    retired_done:Vec<VideoDone>,
    done:VideoDone,
}
impl PackedArchive {
    fn new(gpu:&Gpu,original:D3D11_TEXTURE2D_DESC)->Result<Self,String>{
        use windows::Win32::Graphics::{Direct3D::ID3DBlob, Direct3D::Fxc::*,Direct3D11::*,Dxgi::Common::*};
        use windows::core::PCSTR;
        let shader=r#"
Texture2D<uint> Y:register(t0);
Texture2D<uint2> UV:register(t1);
RWTexture2D<uint> Packed:register(u0);
uint read_component(uint x,uint y,uint w,uint h) {
    if(x>=w) return 0;
    if(y<h) return (Y.Load(int3(int2(x,y),0))>>6)&1023;
    uint2 v=UV.Load(int3(int2(x/2,y-h),0))>>6;
    return ((x&1)==0?v.x:v.y)&1023;
}
[numthreads(16,8,1)]
void main(uint3 p:SV_DispatchThreadID) {
    uint w,h,pw,ph;
    Y.GetDimensions(w,h); Packed.GetDimensions(pw,ph);
    if(p.x>=pw || p.y>=ph) return;
    uint x=p.x*3;
    Packed[p.xy]=read_component(x,p.y,w,h)
        |(read_component(x+1,p.y,w,h)<<10)
        |(read_component(x+2,p.y,w,h)<<20);
}
"#;
        let pack_two=std::env::var_os("HYPERMEDIA_TEST_PACK_KERNEL_TWO").as_deref()==Some(std::ffi::OsStr::new("1"));
        // Each thread handles six adjacent components, producing two exact R32 words.
        // Chroma now loads each UV pair once, not twice. Padded edge samples remain zero.
        let shader=if pack_two {r#"
Texture2D<uint> Y:register(t0);
Texture2D<uint2> UV:register(t1);
RWTexture2D<uint> Packed:register(u0);
uint luma(uint x,uint y,uint w) {return x<w ? ((Y.Load(int3(x,y,0))>>6)&1023) : 0;}
uint2 chroma(uint x,uint y,uint w) {return x<w ? ((UV.Load(int3(x/2,y,0))>>6)&1023) : uint2(0,0);}
[numthreads(16,8,1)]
void main(uint3 p:SV_DispatchThreadID) {
    uint w,h,pw,ph;
    Y.GetDimensions(w,h); Packed.GetDimensions(pw,ph);
    uint outx=p.x*2;
    if(outx>=pw || p.y>=ph)return;
    uint x=p.x*6;
    uint a,b,c,d,e,f;
    if(p.y<h){
        a=luma(x,p.y,w);b=luma(x+1,p.y,w);c=luma(x+2,p.y,w);
        d=luma(x+3,p.y,w);e=luma(x+4,p.y,w);f=luma(x+5,p.y,w);
    } else {
        uint2 uv0=chroma(x,p.y-h,w),uv1=chroma(x+2,p.y-h,w),uv2=chroma(x+4,p.y-h,w);
        a=uv0.x;b=uv0.y;c=uv1.x;d=uv1.y;e=uv2.x;f=uv2.y;
    }
    Packed[uint2(outx,p.y)]=a|(b<<10)|(c<<20);
    if(outx+1<pw)Packed[uint2(outx+1,p.y)]=d|(e<<10)|(f<<20);
}
"#}else{shader};
        let (mut blob,mut errors):(Option<ID3DBlob>,Option<ID3DBlob>)=(None,None);
        // SAFETY: source bytes and owned output pointers are live.
        unsafe{D3DCompile(shader.as_ptr().cast(),shader.len(),PCSTR::null(),None,None,
            PCSTR(b"main\0".as_ptr()),PCSTR(b"cs_5_0\0".as_ptr()),
            D3DCOMPILE_ENABLE_STRICTNESS|D3DCOMPILE_OPTIMIZATION_LEVEL3,0,&mut blob,Some(&mut errors))}
            .map_err(|e|format!("packed kernel: {e}"))?;
        let blob=blob.ok_or("missing packed shader")?;
        let mut pack=None;
        // SAFETY: live compiled blob and instance-owned compute shader.
        unsafe{gpu.device.CreateComputeShader(std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(),blob.GetBufferSize()),None,Some(&mut pack))}.map_err(|e|e.to_string())?;
        let context=gpu.context.cast::<ID3D11DeviceContext3>().map_err(|e|e.to_string())?;
        // SAFETY: creates private unnamed event.
        let event=unsafe{CreateEventW(std::ptr::null(),0,0,std::ptr::null())};
        if event==0{return Err("packed history event unavailable".into())}
        let done=VideoDone{context,event,unusable:false};
        let desc=D3D11_TEXTURE2D_DESC{Width:original.Width.div_ceil(3),Height:original.Height+original.Height/2,MipLevels:1,
            ArraySize:1,Format:DXGI_FORMAT_R32_UINT,SampleDesc:DXGI_SAMPLE_DESC{Count:1,Quality:0},
            Usage:D3D11_USAGE_DEFAULT,BindFlags:(D3D11_BIND_UNORDERED_ACCESS.0|D3D11_BIND_SHADER_RESOURCE.0) as u32,..Default::default()};
        Ok(Self{original,desc,pack:pack.ok_or("missing pack compute")?,pack_two,views:exact::Renderer::new(&gpu.device)?,source_view_cache:Vec::new(),slots:Vec::new(),staging:None,shared:std::env::var_os("HYPERMEDIA_TEST_PACKED_DIRECT_SHARED_ARCHIVE").as_deref()==Some(std::ffi::OsStr::new("1")),post_reset_left:0,recovered_this_reset:0,completion_probe:None,retired_done:Vec::new(),done})
    }
    fn write(&mut self,gpu:&Gpu,source:&ID3D11Texture2D,index:u32,d:&D3D11_TEXTURE2D_DESC,slot:usize)->Result<(),String>{
        use windows::Win32::Graphics::Direct3D11::*;
        if index!=0 || d.ArraySize!=1 || d.Format!=DXGI_FORMAT_P010 ||
            d.BindFlags&D3D11_BIND_SHADER_RESOURCE.0 as u32==0 || (d.Width,d.Height)!=(self.original.Width,self.original.Height)
            ||slot>self.slots.len()||slot>=16{return Err("unsupported packed history geometry or source flags".into())}
        if self.done.unusable{return Err("packed history completion unavailable".into())}
        if slot==self.slots.len(){
            self.slots.push(PackedSlot::create(gpu,&self.desc,self.shared)?);
            crate::diagnostics::gauge("video.native_history_texture_bytes",u64::from(self.desc.Width)*u64::from(self.desc.Height)*4*self.slots.len() as u64);
            crate::diagnostics::gauge("video.native_history_texture_count",self.slots.len() as u64);
        }else if self.slots[slot].sharing.as_ref().is_some_and(|s|Arc::strong_count(&s.handle)>1) || self.slots[slot].local.as_ref().is_some_and(|(t,_)|Arc::strong_count(t)>1){
            // A published scene may survive a reset. Replace only the leased slot;
            // never modify the texture the UI is still permitted to sample.
            self.slots[slot]=PackedSlot::create(gpu,&self.desc,self.shared)?;
            crate::diagnostics::count("video.packed_leased_slot_replaced",1);
        }
        static CACHE:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
        let views=if *CACHE.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_PACKED_SOURCE_VIEWS").as_deref()==Some(std::ffi::OsStr::new("1"))){
            let id=Interface::as_raw(source) as usize;
            if let Some(i)=self.source_view_cache.iter().position(|(key,_)|*key==id){
                // An SRV owns its texture, therefore the COM identity cannot be reused
                // for an unrelated object while the cached view still exists.
                let entry=self.source_view_cache.remove(i);
                let result=entry.1.clone();
                self.source_view_cache.push(entry);
                crate::diagnostics::count("video.packed_source_view_cache_hit",1);
                result
            }else{
                let result=self.views.history_views(source)?;
                if self.source_view_cache.len()>=4{self.source_view_cache.remove(0);}
                self.source_view_cache.push((id,result.clone()));
                crate::diagnostics::count("video.packed_source_view_cache_miss",1);
                result
            }
        }else{self.views.history_views(source)?};
        let current=&mut self.slots[slot];
        if let Some(sharing)=current.sharing.as_ref(){
            let key=if sharing.sent{1}else{0};
            // SAFETY: no scene token holds this slot; only S_OK grants producer ownership.
            let hr=unsafe{(Interface::vtable(&sharing.mutex).AcquireSync)(Interface::as_raw(&sharing.mutex),key,40)};
            if hr.0!=0{return Err(format!("packed history write lease {:x}",hr.0))}
        }
        {
            let _gate=gpu.lock_context();
            // SAFETY: same device, source sample held by caller until the completion fence;
            // output is only the owned history slot, never the live decoder texture.
            unsafe{
                gpu.context.CSSetShader(&self.pack,None);
                gpu.context.CSSetShaderResources(0,Some(&views));
                gpu.context.CSSetUnorderedAccessViews(0,1,Some([Some(current.uav.clone())].as_ptr()),None);
                gpu.context.Dispatch(self.desc.Width.div_ceil(if self.pack_two {32}else{16}),self.desc.Height.div_ceil(8),1);
                gpu.context.CSSetUnorderedAccessViews(0,1,Some([None].as_ptr()),None);
                gpu.context.CSSetShaderResources(0,Some(&[None,None]));
                let all=self.post_reset_left!=0 && std::env::var_os("HYPERMEDIA_TEST_PACKED_FLUSH_ALL").as_deref()==Some(std::ffi::OsStr::new("1")); self.done.context.Flush1(if all{D3D11_CONTEXT_TYPE_ALL}else{D3D11_CONTEXT_TYPE_COMPUTE},Some(HANDLE(self.done.event as *mut c_void)));
            }
        }
        // SAFETY: private event, caller still owns actual IMF sample. Fail closed.
        let wait_start=crate::diagnostics::timer();
        let waited=unsafe{WaitForSingleObject(self.done.event,40)};
        #[cfg(test)] let waited={
            static FORCE_ONCE:AtomicBool=AtomicBool::new(false);
            if waited==0 && self.post_reset_left!=0 && std::env::var_os("HYPERMEDIA_TEST_FORCE_PACKED_VERIFY_ONCE").is_some() && !FORCE_ONCE.swap(true,Ordering::Relaxed){println!("forced one packed verification branch after completed fence");258}else{waited}
        };
        if let Some(t)=wait_start{crate::diagnostics::since("video.packed_compute_wait",t);}
        if self.post_reset_left!=0{if std::env::var_os("HYPERMEDIA_TEST_PACKED_FLUSH_ALL").as_deref()==Some(std::ffi::OsStr::new("1")){crate::diagnostics::count("video.packed_all_flushes",1);}self.post_reset_left-=1;}
        if let Some(sharing)=current.sharing.as_mut(){
            // SAFETY: producer acquired this key above. The source sample still lives.
            unsafe{sharing.mutex.ReleaseSync(1)}.map_err(|e|e.to_string())?;
            sharing.sent=true;
        }
        if waited!=0{
            crate::diagnostics::gauge("video.packed_wait_failure_code",u64::from(waited));
            self.done.unusable=true;
            // Only an actual timeout, a healthy device, and unshared owned history can
            // recover. A tiny dependent Copy+blocking Map verifies the preceding UAV write
            // has completed while the caller still pins the decoder sample. Never unpack
            // or transfer the entire history frame merely to prove command completion.
            let recover=waited==258 && !self.shared && self.recovered_this_reset<2 &&
                std::env::var("HYPERMEDIA_TEST_PACKED_MAP_VERIFY").as_deref()!=Ok("0") &&
                gpu.usable();
            if recover {
                let at=std::time::Instant::now();
                if self.verify_packed_completion(gpu,slot).is_ok(){
                    // Keep old unsignaled handles alive; never reuse a timed-out event.
                    self.retired_done.retain(|d|{
                        // SAFETY: each retained event is still owned and not reused.
                        (unsafe{WaitForSingleObject(d.event,0)})!=0
                    });
                    if self.retired_done.len()<4{
                        // SAFETY: fresh private unnamed auto-reset event.
                        let event=unsafe{CreateEventW(std::ptr::null(),0,0,std::ptr::null())};
                        if event!=0{
                            let fresh=VideoDone{context:self.done.context.clone(),event,unusable:false};
                            self.retired_done.push(std::mem::replace(&mut self.done,fresh));
                            self.recovered_this_reset+=1;
                            crate::diagnostics::count("video.packed_map_verified_recovery",1);
                            crate::diagnostics::since("video.packed_map_verified_wall",at);
                            crate::diagnostics::count("video.packed_history_writes",1);
                            return Ok(())
                        }
                    }
                }
            }
            // Drain submitted work while decoder sample is still live. Do not publish
            // any unverified history slot when completion cannot be established.
            let _=self.recall(gpu,slot,|_|Ok(()));
            return Err(format!("packed history compute event failed ({waited})"))
        }
        crate::diagnostics::count("video.packed_history_writes",1);
        Ok(())
    }
    fn verify_packed_completion(&mut self,gpu:&Gpu,slot:usize)->Result<(),String>{
        use windows::Win32::Graphics::Direct3D11::{D3D11_BOX,D3D11_TEXTURE2D_DESC};
        let texture=self.slots.get(slot).ok_or("missing packed completion texture")?.texture.clone();
        if self.completion_probe.is_none(){
            let d=D3D11_TEXTURE2D_DESC{
                Width:1,Height:1,Usage:D3D11_USAGE_STAGING,BindFlags:0,
                CPUAccessFlags:D3D11_CPU_ACCESS_READ.0 as u32,MiscFlags:0,..self.desc};
            let mut probe=None;
            // SAFETY: same-device small compatible staging resource.
            unsafe{gpu.device.CreateTexture2D(&d,None,Some(&mut probe))}.map_err(|e|e.to_string())?;
            self.completion_probe=probe;
        }
        let probe=self.completion_probe.as_ref().ok_or("missing packed completion probe")?;
        let region=D3D11_BOX{left:0,top:0,front:0,right:1,bottom:1,back:1};
        let _gate=gpu.lock_context();
        let mut map=D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: resource-order dependency on the same packed UAV, valid 1x1 box,
        // and blocking Map; original decoder sample remains alive in caller.
        unsafe{
            gpu.context.CopySubresourceRegion(probe,0,0,0,0,&texture,0,Some(&region));
            gpu.context.Map(probe,0,D3D11_MAP_READ,0,Some(&mut map)).map_err(|e|e.to_string())?;
            gpu.context.Unmap(probe,0);
        }
        if map.pData.is_null(){return Err("packed completion probe returned null".into())}
        Ok(())
    }
    fn recall<R>(&mut self,gpu:&Gpu,slot:usize,f:impl FnOnce(&Biplanar)->Result<R,String>)->Result<R,String>{
        let texture=self.slots.get(slot).ok_or("missing packed recall slot")?.texture.clone();
        if self.staging.is_none(){
            let d=D3D11_TEXTURE2D_DESC{Usage:D3D11_USAGE_STAGING,BindFlags:0,MiscFlags:0,
              CPUAccessFlags:D3D11_CPU_ACCESS_READ.0 as u32,..self.desc};
            let mut staging=None;
            // SAFETY: same-device staging texture with CPU read access.
            unsafe{gpu.device.CreateTexture2D(&d,None,Some(&mut staging))}.map_err(|e|e.to_string())?;
            self.staging=staging;
        }
        let staging=self.staging.as_ref().ok_or("missing packed recall staging")?;
        let _gate=gpu.lock_context();
        let _lease=self.slots[slot].read_lease(gpu)?;
        let mut map=D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: same device and synchronized context. Map blocks until data is valid.
        unsafe{gpu.context.CopyResource(staging,&texture);
            gpu.context.Map(staging,0,D3D11_MAP_READ,0,Some(&mut map)).map_err(|e|e.to_string())?;}
        let result=(||{
            if map.pData.is_null()||map.RowPitch<self.desc.Width*4{return Err("invalid packed recall pitch".into())}
            let w=self.original.Width as usize;
            let stride=w*2;
            let rows=self.original.Height as usize;
            let mut bytes=vec![0u8;stride*(rows+rows/2)];
            for y in 0..rows+rows/2{
                // SAFETY: mapped staging contains each row, and its width is checked.
                let packed=unsafe{std::slice::from_raw_parts(map.pData.cast::<u8>().add(y*map.RowPitch as usize),self.desc.Width as usize*4)};
                let row=&mut bytes[y*stride..(y+1)*stride];
                for (i,chunk) in packed.chunks_exact(4).enumerate(){
                    let word=u32::from_le_bytes(chunk.try_into().unwrap());
                    for n in 0..3{
                        let x=i*3+n;if x>=w{break}
                        let v=(((word>>(n*10))&1023) as u16)<<6;
                        row[x*2..x*2+2].copy_from_slice(&v.to_le_bytes());
                    }
                }
            }
            let (luma,chroma)=bytes.split_at(stride*rows);
            f(&Biplanar{luma,chroma,stride,rows})
        })();
        // SAFETY: Map succeeded, caller cannot borrow the local decoded bytes.
        unsafe{gpu.context.Unmap(staging,0);}
        result
    }
}
struct SharedPlaneBridge {
    texture:ID3D11Texture2D,
    mutex:windows::Win32::Graphics::Dxgi::IDXGIKeyedMutex,
    token:crate::VideoSurface,
    sent:bool,
}
impl SharedPlaneBridge {
    fn new(gpu:&Gpu,desc:&D3D11_TEXTURE2D_DESC,planes:crate::NativeVideoPlanes,w:u32,h:u32)->Result<Self,String>{
        use windows::Win32::Graphics::{Direct3D11::*,Dxgi::{IDXGIAdapter1,IDXGIResource1,IDXGIKeyedMutex,DXGI_SHARED_RESOURCE_READ,DXGI_SHARED_RESOURCE_WRITE}};
        use std::os::windows::io::{OwnedHandle,FromRawHandle};
        use windows::core::PCWSTR;
        let d=D3D11_TEXTURE2D_DESC{BindFlags:D3D11_BIND_SHADER_RESOURCE.0 as u32,
            MiscFlags:(D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0|D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0) as u32,..*desc};
        let mut tex=None;
        // SAFETY: compatible single texture descriptor on this device.
        unsafe{gpu.device.CreateTexture2D(&d,None,Some(&mut tex))}.map_err(|e|e.to_string())?;
        let texture=tex.ok_or("no shared plane bridge")?;
        let resource:IDXGIResource1=texture.cast().map_err(|e|e.to_string())?;
        let mutex:IDXGIKeyedMutex=texture.cast().map_err(|e|e.to_string())?;
        let dx:IDXGIDevice=gpu.device.cast().map_err(|e|e.to_string())?;
        let adapter:IDXGIAdapter1=unsafe{dx.GetAdapter()}.and_then(|a|a.cast()).map_err(|e|e.to_string())?;
        let luid=unsafe{adapter.GetDesc1()}.map_err(|e|e.to_string())?.AdapterLuid;
        let handle=unsafe{resource.CreateSharedHandle(None,DXGI_SHARED_RESOURCE_READ.0|DXGI_SHARED_RESOURCE_WRITE.0,PCWSTR::null())}.map_err(|e|e.to_string())?;
        let token=crate::VideoSurface{resource:crate::VideoSurfaceResource::Shared(Arc::new(unsafe{OwnedHandle::from_raw_handle(handle.0)})),
            width:w,height:h,adapter:(luid.HighPart,luid.LowPart),ready_key:1,pts:filmcraft_time::Tick::ZERO,native_planes:Some(planes)};
        Ok(Self{texture,mutex,token,sent:false})
    }
}
impl Readback {
    pub fn sync_video_probe(&mut self, gpu: &Gpu) -> Result<std::time::Duration, String> {
        if self.fence.is_none() {
            let context = gpu.context.cast::<ID3D11DeviceContext3>().map_err(|e| e.to_string())?;
            // SAFETY: no external pointers; create an unnamed, unsignaled auto-reset event.
            let event = unsafe { CreateEventW(std::ptr::null(),0,0,std::ptr::null()) };
            if event == 0 { return Err("create video event failed".into()); }
            self.fence = Some(VideoDone{event, context, unusable:false});
        }
        let fence = self.fence.as_mut().unwrap();
        if fence.unusable { return Err("video fence previously timed out".into()); }
        let start = std::time::Instant::now();
        {
            let _gate = gpu.lock_context();
            // SAFETY: this live immediate context belongs to the same device as the decoder.
            // The live event is retained by this probe and not concurrently reused.
            unsafe { fence.context.Flush1(D3D11_CONTEXT_TYPE_VIDEO, Some(HANDLE(fence.event as *mut c_void))); }
        }
        // SAFETY: only the probe owns the handle; a timeout is finite.
        let ret = unsafe { WaitForSingleObject(fence.event, 40) };
        if ret == 0 { Ok(start.elapsed()) } else {
            fence.unusable = true;
            Err(format!("video event wait failed ({ret})"))
        }
    }

    /// Copy the picture in `sample` (a decoder output sample backed by a Direct3D 11 texture) into
    /// system memory and hand it to `f` as a mapped biplanar surface. Errors when the sample is
    /// not texture-backed, which means the decoder did not use the GPU.
    pub fn read<R>(&mut self, gpu: &Gpu, sample: &IMFSample, format: SurfaceFormat, f: impl FnOnce(&Biplanar) -> Result<R, String>) -> Result<R, String> {
        let r = self.read_inner(gpu, sample, format, f);
        if r.is_err() {
            gpu.note_failure();
        }
        r
    }

    fn read_inner<R>(&mut self, gpu: &Gpu, sample: &IMFSample, format: SurfaceFormat, f: impl FnOnce(&Biplanar) -> Result<R, String>) -> Result<R, String> {
        let (tex,index,desc)=Self::texture(sample,format)?;
        self.read_texture(gpu,&tex,index,&desc,f)
    }
    fn texture(sample:&IMFSample,format:SurfaceFormat)->Result<(ID3D11Texture2D,u32,D3D11_TEXTURE2D_DESC),String> {
        // SAFETY: plain COM calls on live interfaces; `GetResource` writes one interface pointer
        // (a new reference) into `tex`, which `Option<ID3D11Texture2D>` owns and releases.
        let (tex, index) = unsafe {
            let buffer = sample.GetBufferByIndex(0).map_err(|e| format!("decoder output has no buffer: {e}"))?;
            let dxgi: IMFDXGIBuffer = buffer.cast().map_err(|_| "decoder output is in system memory: the decoder is not using the GPU".to_string())?;
            let mut tex: Option<ID3D11Texture2D> = None;
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut tex as *mut Option<ID3D11Texture2D> as *mut *mut c_void)
                .map_err(|e| format!("decoder output is not a 2D texture: {e}"))?;
            (tex.ok_or("decoder output has no texture")?, dxgi.GetSubresourceIndex().map_err(|e| format!("no subresource index: {e}"))?)
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: a plain COM call writing a descriptor struct.
        unsafe { tex.GetDesc(&mut desc) };
        if desc.Format != format.dxgi() {
            return Err(format!("decoded surface has DXGI format {} instead of {format:?}", desc.Format.0));
        }
        if desc.Width == 0 || desc.Height == 0 || desc.Width > 16384 || desc.Height > 16384 {
            return Err(format!("decoded surface is {}x{}", desc.Width, desc.Height));
        }
        Ok((tex,index,desc))
    }
    pub fn history_after_reset(&mut self){
        self.history_batch_limit=std::env::var("HYPERMEDIA_TEST_SEEK_COPY_BATCH").ok().and_then(|s|s.parse::<usize>().ok()).filter(|v|(2..=4).contains(v)).unwrap_or(0);
        self.history_batch_remaining=if self.history_batch_limit!=0{16}else{0};
        if let Some(packed)=self.packed.as_mut(){packed.source_view_cache.clear();packed.post_reset_left=16;packed.recovered_this_reset=0;}
        // Only after an explicit decoder reset. Steady playback keeps the already
        // measured COPY-event path. This is an opt-in proof, not a shipped mode.
        static ENABLED:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
        if *ENABLED.get_or_init(||std::env::var("HYPERMEDIA_HISTORY_QUERY_AFTER_RESET").as_deref()!=Ok("0")){
            self.history_query_left=16;
        }
        self.history_verified_map_left=if std::env::var("HYPERMEDIA_HISTORY_MAP_RECOVERY").as_deref()!=Ok("0") {2}else{0};
    }
    pub fn finish_history_batch(&mut self,gpu:&Gpu)->Result<(),String>{
        if self.history_batch_pending.is_empty(){
            return if self.history_batch_failed{Err("history batch previously failed".into())}else{Ok(())};
        }
        let started=std::time::Instant::now();
        let last=self.history_batch_pending.last().ok_or("missing history batch")?.1;
        let done=self.archive_done.as_mut().ok_or("missing history batch event")?;
        let completed=if done.unusable {false}else{
            {
                let _gate=gpu.lock_context();
                // SAFETY: all queued samples remain owned in history_batch_pending until GPU completion.
                unsafe{done.context.Flush1(D3D11_CONTEXT_TYPE_COPY,Some(HANDLE(done.event as *mut c_void)));}
            }
            // SAFETY: decoder-owned auto-reset event, only this thread waits.
            (unsafe{WaitForSingleObject(done.event,40)})==0
        };
        if !completed{
            done.unusable=true;
            self.history_batch_failed=true;
            // A blocking Map of the final destination verifies ordered copies are drained.
            // If Map itself fails, retain all sample owners until decoder destruction.
            let (dst,desc)=self.archive[last].clone();
            if self.read_texture(gpu,&dst,0,&desc,|_|Ok(())).is_ok(){self.history_batch_pending.clear();}
            return Err("history batch completion failed".into())
        }
        crate::diagnostics::count("video.history_batch_samples",self.history_batch_pending.len() as u64);
        crate::diagnostics::count("video.history_batch_waits",1);
        crate::diagnostics::since("video.history_batch_wait_wall",started);
        self.history_batch_pending.clear();
        Ok(())
    }
    pub fn history_batch_usable(&self)->bool{!self.history_batch_failed}
    fn copy_with_history_query(&mut self,gpu:&Gpu,src:&ID3D11Texture2D,index:u32,slot:usize)->Result<(),String>{
        use windows::Win32::Graphics::Direct3D11::{D3D11_ASYNC_GETDATA_DONOTFLUSH,D3D11_QUERY_DESC,D3D11_QUERY_EVENT};
        if self.history_query.is_none(){
            let desc=D3D11_QUERY_DESC{Query:D3D11_QUERY_EVENT,MiscFlags:0};
            let mut q=None;
            // SAFETY: live device with a valid D3D11 descriptor and owned output.
            unsafe{gpu.device.CreateQuery(&desc,Some(&mut q))}.map_err(|e|format!("create copy-completion query: {e}"))?;
            self.history_query=q;
        }
        let q=self.history_query.as_ref().ok_or("no copy completion query")?.clone();
        let (dst,desc)=self.archive[slot].clone();
        {
            let _gate=gpu.lock_context();
            // SAFETY: the context, D3D query, input and output textures belong to this device; the
            // actual IMF sample remains alive through this call and the completion check below.
            unsafe {
                gpu.context.CopySubresourceRegion(&dst,0,0,0,0,src,index,None);
                gpu.context.End(&q);
                gpu.context.Flush();
            }
        }
        let started=std::time::Instant::now();
        let mut pending_ms=55;
        if self.history_verified_map_left==2 && self.history_query_left==16{
            pending_ms=5;
        }
        let until=started+std::time::Duration::from_millis(pending_ms);
        loop{
            let hr={
                let _gate=gpu.lock_context();
                // SAFETY: live immediate context and query, with zero output bytes. Raw HRESULT
                // distinguishes S_FALSE (pending) from S_OK (completion); Result<()> would not.
                unsafe{(Interface::vtable(&gpu.context).GetData)(
                    Interface::as_raw(&gpu.context),Interface::as_raw(&q),
                    std::ptr::null_mut(),0,D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32)}
            };
            if hr.0==0{
                self.history_query_left=self.history_query_left.saturating_sub(1);
                crate::diagnostics::count("video.history_query_completed",1);
                crate::diagnostics::since("video.history_query_wait",started);
                return Ok(())
            }
            if hr.0!=1||std::time::Instant::now()>=until{
                // Preserve the original fail-closed synchronous drain while the source is alive.
                // No query timeout can publish an unverified history picture.
                self.history_query=None;
                let drain=std::time::Instant::now();
                let verified=self.read_texture(gpu,&dst,0,&desc,|_|Ok(()));
                // GPU command ordering plus successful blocking Map on a direct copy of
                // this exact destination guarantees its queued copy has completed.
                // No CPU frame is generated; the staging bytes are never read.
                // Per seek, limit acceptance of this slower synchronization to two
                // non-error pending queries. Driver error still declines immediately.
                if self.history_verified_map_left!=0 && hr.0==1 && verified.is_ok(){
                    self.history_verified_map_left-=1;
                    self.history_query_left=self.history_query_left.saturating_sub(1);
                    crate::diagnostics::count("video.history_verified_map_recovery",1);
                    crate::diagnostics::since("video.history_verified_map_wait",drain);
                    // This allocation is not part of steady native video.
                    self.staging=None;
                    return Ok(());
                }
                return Err(format!("native copy completion query did not finish ({:#x}); staging copy {}",hr.0,
                    if verified.is_ok(){"completed"}else{"failed"}))
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    fn raw_local_lease(gpu:&Gpu,texture:&ID3D11Texture2D)->Result<Option<(Arc<ID3D11Texture2D>,(i32,u32))>,String>{
        static ENABLED:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
        if gpu.shared_mt.is_none() || !*ENABLED.get_or_init(||std::env::var("HYPERMEDIA_TEST_SAME_DEVICE_LOCAL_LEASE").as_deref()!=Ok("0") && std::env::var_os("HYPERMEDIA_TEST_LOCAL_RAW_ARCHIVE").as_deref()==Some(std::ffi::OsStr::new("1"))){return Ok(None)};
        use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;
        let dx:IDXGIDevice=gpu.device.cast().map_err(|e|e.to_string())?;
        let a:IDXGIAdapter1=unsafe{dx.GetAdapter().and_then(|a|a.cast())}.map_err(|e|e.to_string())?;
        let l=unsafe{a.GetDesc1()}.map_err(|e|e.to_string())?.AdapterLuid;
        Ok(Some((Arc::new(texture.clone()),(l.HighPart,l.LowPart))))
    }
    pub fn copy_history(&mut self,gpu:&Gpu,sample:&IMFSample,format:SurfaceFormat,slot:usize)
        ->Result<(),String> {
        let (src,index,desc)=Self::texture(sample,format)?;
        #[cfg(test)]
        {
            use windows::Win32::Graphics::Direct3D11::*;
            static ONCE:std::sync::Once=std::sync::Once::new();
            ONCE.call_once(||{
                println!("decoder texture: {}x{} array={} index={} bind={:x} flags={:x}",desc.Width,desc.Height,desc.ArraySize,index,desc.BindFlags,desc.MiscFlags);
                if desc.Format==DXGI_FORMAT_P010 && desc.ArraySize>1 {
                    let try_views=(||->Result<(),String>{
                        use windows::Win32::Graphics::{Direct3D::D3D_SRV_DIMENSION_TEXTURE2DARRAY,Dxgi::Common::*};
                        let dev:ID3D11Device3=gpu.device.cast().map_err(|e|e.to_string())?;
                        for (plane,format) in [(0,DXGI_FORMAT_R16_UINT),(1,DXGI_FORMAT_R16G16_UINT)] {
                            let d=D3D11_SHADER_RESOURCE_VIEW_DESC1{Format:format,ViewDimension:D3D_SRV_DIMENSION_TEXTURE2DARRAY,
                                Anonymous:D3D11_SHADER_RESOURCE_VIEW_DESC1_0{Texture2DArray:D3D11_TEX2D_ARRAY_SRV1{MostDetailedMip:0,MipLevels:1,FirstArraySlice:index,ArraySize:1,PlaneSlice:plane}}};
                            let mut view=None;
                            // SAFETY: query only; no draw or write to decoder output.
                            unsafe{dev.CreateShaderResourceView1(&src,Some(&d),Some(&mut view))}.map_err(|e|format!("plane {plane}: {e}"))?;
                        }
                        Ok(())
                    })();
                    println!("decoder texture direct array SRV: {try_views:?}");
                }else if desc.Format==DXGI_FORMAT_P010 && desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 != 0 {
                    let try_views=exact::Renderer::new(&gpu.device).and_then(|p|p.history_views(&src));
                    println!("decoder texture direct single SRV: {}",try_views.is_ok());
                }
            });
        }
        let uhd=(3840..=4096).contains(&desc.Width) && (2160..=2240).contains(&desc.Height);
        let fhd=(1920..=2048).contains(&desc.Width) && (1080..=1152).contains(&desc.Height);
        let hd=(1280..=1344).contains(&desc.Width)&&(720..=768).contains(&desc.Height);
        let allowed=match format {
            SurfaceFormat::P010=>uhd || (hd && std::env::var("HYPERMEDIA_TEST_LOCAL_P010_HD").as_deref()!=Ok("0")) || fhd && std::env::var("HYPERMEDIA_TEST_LOCAL_P010_FHD").as_deref()!=Ok("0") || ((2560..=2688).contains(&desc.Width) && (1440..=1536).contains(&desc.Height) && std::env::var("HYPERMEDIA_TEST_LOCAL_P010_QHD").as_deref()==Ok("1")),
            SurfaceFormat::Nv12=>(fhd || hd && std::env::var_os("HYPERMEDIA_TEST_LOCAL_NV12_HD").as_deref()==Some(std::ffi::OsStr::new("1"))) && (std::env::var("HYPERMEDIA_TEST_LOCAL_NV12_H264").as_deref()==Ok("1") || std::env::var("HYPERMEDIA_TEST_LOCAL_NV12_AV1").as_deref()==Ok("1") || std::env::var("HYPERMEDIA_TEST_LOCAL_NV12_VP9").as_deref()==Ok("1")),
        };
        if !allowed
            || desc.MipLevels!=1 || desc.SampleDesc.Count!=1 || slot>=16
        {return Err(format!("unsupported history surface {}x{} {:?}, mip {}, samples {}, slot {}",desc.Width,desc.Height,format,desc.MipLevels,desc.SampleDesc.Count,slot))}
        static PACKED:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
        if self.packed.is_some() || (*PACKED.get_or_init(||std::env::var("HYPERMEDIA_TEST_PACKED_HISTORY").as_deref()!=Ok("0")) &&
            format==SurfaceFormat::P010 && desc.ArraySize==1 && index==0 && desc.Width%2==0 && desc.Height%2==0 &&
            desc.BindFlags&windows::Win32::Graphics::Direct3D11::D3D11_BIND_SHADER_RESOURCE.0 as u32!=0 && self.archive.is_empty()) {
            if self.packed.is_none(){self.packed=Some(PackedArchive::new(gpu,desc)?);}
            return self.packed.as_mut().unwrap().write(gpu,&src,index,&desc,slot);
        }
        if slot>self.archive.len(){return Err("nonsequential initial slot".into())}
        if slot==self.archive.len(){
            let owned_desc=D3D11_TEXTURE2D_DESC{
                Width:desc.Width,Height:desc.Height,MipLevels:1,ArraySize:1,Format:desc.Format,
                SampleDesc:desc.SampleDesc,Usage:D3D11_USAGE_DEFAULT,BindFlags:windows::Win32::Graphics::Direct3D11::D3D11_BIND_SHADER_RESOURCE.0 as u32,CPUAccessFlags:0,MiscFlags:0,
            };
            let mut tex=None;
            // SAFETY: same-device descriptor, no source pointers, owned output interface.
            unsafe{gpu.device.CreateTexture2D(&owned_desc,None,Some(&mut tex))}
                .map_err(|e|format!("create history texture: {e}"))?;
            let tex=tex.ok_or("no native texture")?;
            self.archive_local.push(Self::raw_local_lease(gpu,&tex)?);
            self.archive.push((tex,owned_desc));
            // Logical texture footprints only: allocation padding, driver pool
            // duplication and residency are measured separately by Windows.
            if crate::diagnostics::enabled(){
                let area=u64::from(desc.Width)*u64::from(desc.Height);
                let bytes=area*if format==SurfaceFormat::Nv12{3}else{6}/2;
                crate::diagnostics::gauge("video.native_decoder_surface_array_bytes",bytes*u64::from(desc.ArraySize));
                crate::diagnostics::gauge("video.native_history_texture_bytes",bytes*self.archive.len() as u64);
                crate::diagnostics::gauge("video.native_history_texture_count",self.archive.len() as u64);
            }
        }
        // A paused or replaced scene may retain the old exact raw frame across a seek.
        // Allocate a replacement for that slot only; never overwrite a live local lease.
        if self.archive_local.get(slot).and_then(Option::as_ref).is_some_and(|(t,_)|Arc::strong_count(t)>1){
            let desc=self.archive[slot].1;
            let mut tex=None;
            unsafe{gpu.device.CreateTexture2D(&desc,None,Some(&mut tex))}.map_err(|e|e.to_string())?;
            let tex=tex.ok_or("missing raw replacement slot")?;
            self.archive_local[slot]=Self::raw_local_lease(gpu,&tex)?;
            self.archive[slot]=(tex,desc);
            if let Some(view)=self.archive_views.get_mut(slot){*view=None;}
            crate::diagnostics::count("video.raw_leased_slot_replaced",1);
        }
        if self.history_query_left!=0{
            let d=&self.archive[slot].1;
            if (d.Width,d.Height,d.Format)!=(desc.Width,desc.Height,desc.Format){
                return Err("source surface geometry changed across history writes".into())
            }
            return self.copy_with_history_query(gpu,&src,index,slot)
        }
        if self.archive_done.is_none(){
            let context=gpu.context.cast::<ID3D11DeviceContext3>().map_err(|e|e.to_string())?;
            // SAFETY: owned, unnamed, auto-reset initially unsignaled event.
            let event=unsafe{CreateEventW(std::ptr::null(),0,0,std::ptr::null())};
            if event==0{return Err("history event creation failed".into())}
            self.archive_done=Some(VideoDone{event,context,unusable:false});
        }
        let (dst,prev)=&self.archive[slot];
        if (prev.Width,prev.Height,prev.Format)!=(desc.Width,desc.Height,desc.Format) {
            return Err("source surface geometry changed across history writes".into())
        }
        let done=self.archive_done.as_mut().unwrap();
        if done.unusable{return Err("history event unavailable".into())}
        let batch=self.history_batch_remaining!=0 && format==SurfaceFormat::Nv12 && gpu.shared_mt.is_some() && self.history_query_left==0;
        if self.history_batch_failed{return Err("failed history batch".into())}
        if batch {
            // Keep no more source samples than the bounded per-format allowance.
            let limit=if desc.ArraySize>=6{self.history_batch_limit}else{self.history_batch_limit.min(2)};
            if self.history_batch_pending.len()>=limit || self.history_batch_pending.iter().any(|(_,s)|*s==slot){return Err("invalid history batch occupancy".into());}
            self.history_batch_remaining-=1;
            self.history_batch_pending.push((sample.clone(),slot));
            {
                let _gate=gpu.lock_context();
                // Exact IMF sample owners remain pinned until this batch's GPU completion.
                unsafe{gpu.context.CopySubresourceRegion(dst,0,0,0,0,&src,index,None);}
            }
            if self.history_batch_pending.len()==limit || self.history_batch_remaining==0{self.finish_history_batch(gpu)?;}
            return Ok(());
        }
        // Keep the actual IMF sample alive until COPY completes, so the MFT cannot recycle
        // its source while the copy is in flight. Bounded wait, abort this probe on failure.
        {
            let _gate=gpu.lock_context();
            // SAFETY: same-device live interfaces, compatible subresources and owned handle.
            unsafe{
                gpu.context.CopySubresourceRegion(dst,0,0,0,0,&src,index,None);
                done.context.Flush1(D3D11_CONTEXT_TYPE_COPY,Some(HANDLE(done.event as *mut c_void)));
            }
        }
        // SAFETY: event is valid and owned, waited by this thread only.
        if unsafe{WaitForSingleObject(done.event,40)} !=0 {
            done.unusable=true;
            // Synchronous Map on the same context consumes queued work before the
            // sample can be released. Never treat a failed fence or Map as valid history.
            let (dst,desc)=self.archive[slot].clone();
            let _=self.read_texture(gpu,&dst,0,&desc,|_|Ok(()));
            return Err("history event missed its deadline".into())
        }
        Ok(())
    }
    fn shared_plane_bridge(&mut self,gpu:&Gpu,slot:usize,g:&crate::biplanar::Geometry,w:u32,h:u32)
        ->Result<Option<crate::VideoSurface>,String>{
        use filmcraft_color::Range;
        let (source,desc)=self.archive.get(slot).ok_or("missing direct-plane source")?;
        let unit=if g.bits==10 {4.0f32/1023.0}else{1.0f32/255.0};
        let (kr,kb)=g.color.matrix.kr_kb();
        let kg=1.0-kr-kb;
        let levels=match g.color.range{Range::Limited=>[16.0*unit,1.0/(219.0*unit),128.0*unit,1.0/(224.0*unit)],Range::Full=>[0.,1.,128.*unit,1.]};
        let planes=crate::NativeVideoPlanes{source_width:desc.Width,source_height:desc.Height,bits:g.bits,packed:false,visible_width:w,visible_height:h,levels,
            coeffs:[2.0*(1.0-kb),-2.0*kb*(1.0-kb)/kg,-2.0*kr*(1.0-kr)/kg,2.0*(1.0-kr)]};
        let mut n=self.shared_planes.iter().position(|p| p.token.resource.strong_count()==1);
        if n.is_none(){
            if self.shared_planes.len()>=3{return Ok(None);}
            n=Some(self.shared_planes.len());
            self.shared_planes.push(SharedPlaneBridge::new(gpu,desc,planes,w,h)?);
        }
        let bridge_count=self.shared_planes.len() as u64;
        let bridge=&mut self.shared_planes[n.unwrap()];
        if bridge.token.native_planes!=Some(planes)||bridge.token.width!=w||bridge.token.height!=h{
            *bridge=SharedPlaneBridge::new(gpu,desc,planes,w,h)?;
        }
        let _gate=gpu.lock_context();
        // Only S_OK grants ownership; never rewrite a leased texture.
        // Source history transfer already completed before publication.
        let hr=unsafe{(Interface::vtable(&bridge.mutex).AcquireSync)(Interface::as_raw(&bridge.mutex),if bridge.sent{1}else{0},0)};
        if hr.0==0x102{return Ok(None);}
        if hr.0!=0{return Err(format!("direct plane lease {:x}",hr.0));}
        unsafe{gpu.context.CopyResource(&bridge.texture,source);gpu.context.Flush();bridge.mutex.ReleaseSync(1)}.map_err(|e|e.to_string())?;
        bridge.sent=true;
        let bytes=u64::from(desc.Width)*u64::from(desc.Height)*if g.bits==10{6}else{3}/2*bridge_count;
        let token=bridge.token.clone();
        crate::diagnostics::gauge("video.native_bridge_texture_bytes",bytes);
        crate::diagnostics::gauge("video.native_bridge_texture_count",bridge_count);
        crate::diagnostics::count("video.direct_plane_publications",1);
        Ok(Some(token))
    }
    pub fn paint_shared(&mut self,gpu:&Gpu,slot:usize,g:&crate::biplanar::Geometry,w:u32,h:u32)
        ->Result<Option<crate::VideoSurface>,String>{
        let local_output=gpu.shared_mt.is_some() && std::env::var("HYPERMEDIA_TEST_SAME_DEVICE_LOCAL_LEASE").as_deref()!=Ok("0");
        if let Some(packed)=self.packed.as_ref(){
            let source=packed.slots.get(slot).ok_or("missing packed paint slot")?;
            // Same-device local packed archive needs neither a display copy nor an RGB compute
            // output. The render shader performs the same exact integer unpack/scale/convert.
            // A leased archive slot is replaced on write, never overwritten in place.
            if local_output && g.color==filmcraft_color::ColorInfo::REC709 && g.bits==10
                && g.crop.0==0 && g.crop.1==0 && g.crop.2<=packed.original.Width && g.crop.3<=packed.original.Height
                && let Some((texture,adapter))=source.local.as_ref(){
                use filmcraft_color::Range;
                let unit=4.0f32/1023.0;
                let (kr,kb)=g.color.matrix.kr_kb();let kg=1.0-kr-kb;
                let levels=match g.color.range{Range::Limited=>[16.*unit,1./(219.*unit),128.*unit,1./(224.*unit)],Range::Full=>[0.,1.,128.*unit,1.]};
                let planes=crate::NativeVideoPlanes{source_width:packed.original.Width,source_height:packed.original.Height,bits:10,packed:true,
                    visible_width:g.crop.2,visible_height:g.crop.3,levels,coeffs:[2.*(1.-kb),-2.*kb*(1.-kb)/kg,-2.*kr*(1.-kr)/kg,2.*(1.-kr)]};
                for r in &mut self.shared_painters{r.release_output();}
                crate::diagnostics::gauge("video.native_bridge_texture_bytes",0);
                crate::diagnostics::gauge("video.native_bridge_texture_count",0);
                crate::diagnostics::count("video.native_local_archive_publications",1);
                return Ok(Some(crate::VideoSurface{resource:crate::VideoSurfaceResource::Local(texture.clone()),adapter:*adapter,ready_key:1,width:w,height:h,pts:filmcraft_time::Tick::ZERO,native_planes:Some(planes)}));
            }
            static PACKED_DIRECT:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
            if !local_output && *PACKED_DIRECT.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_PACKED_DIRECT").as_deref()==Some(std::ffi::OsStr::new("1"))) &&
                g.color==filmcraft_color::ColorInfo::REC709 && g.crop==(0,0,w,h) && w<=2048 &&
                g.crop.2<=packed.original.Width && g.crop.3<=packed.original.Height && g.bits==10 {
                use filmcraft_color::Range;
                let unit=4.0f32/1023.0;
                let (kr,kb)=g.color.matrix.kr_kb();let kg=1.0-kr-kb;
                let levels=match g.color.range{Range::Limited=>[16.*unit,1./(219.*unit),128.*unit,1./(224.*unit)],Range::Full=>[0.,1.,128.*unit,1.]};
                let planes=crate::NativeVideoPlanes{source_width:packed.original.Width,source_height:packed.original.Height,bits:10,packed:true,
                    visible_width:g.crop.2,visible_height:g.crop.3,levels,coeffs:[2.*(1.-kb),-2.*kb*(1.-kb)/kg,-2.*kr*(1.-kr)/kg,2.*(1.-kr)]};
                // Keep the sixteen rewind slots private. Sharing every archive slot
                // raised WDDM residency considerably, despite removing the copy.
                // Only the display ring needs cross-device handles.
                let mut n=self.shared_planes.iter().position(|p|p.token.resource.strong_count()==1);
                if n.is_none(){
                    if self.shared_planes.len()>=3{return Ok(None)}
                    n=Some(self.shared_planes.len());
                    self.shared_planes.push(SharedPlaneBridge::new(gpu,&packed.desc,planes,w,h)?);
                }
                let count=self.shared_planes.len();
                let bridge=&mut self.shared_planes[n.unwrap()];
                if bridge.token.native_planes!=Some(planes)||bridge.token.width!=w||bridge.token.height!=h {
                    *bridge=SharedPlaneBridge::new(gpu,&packed.desc,planes,w,h)?;
                }
                let _gate=gpu.lock_context();
                let _lease=source.read_lease(gpu)?;
                let key=if bridge.sent{1}else{0};
                // SAFETY: the owned display ring texture is no longer referenced by a scene.
                let hr=unsafe{(Interface::vtable(&bridge.mutex).AcquireSync)(Interface::as_raw(&bridge.mutex),key,0)};
                if hr.0==0x102{return Ok(None)}
                if hr.0!=0{return Err(format!("packed bridge lease {:x}",hr.0))}
                // SAFETY: same-device compatible R32_UINT textures; release only after submission.
                unsafe{gpu.context.CopyResource(&bridge.texture,&source.texture);gpu.context.Flush();bridge.mutex.ReleaseSync(1)}.map_err(|e|e.to_string())?;
                bridge.sent=true;
                for renderer in &mut self.shared_painters{renderer.release_output();}
                crate::diagnostics::gauge("video.native_bridge_texture_bytes",u64::from(packed.desc.Width)*u64::from(packed.desc.Height)*4*count as u64);
                crate::diagnostics::gauge("video.native_bridge_texture_count",count as u64);
                crate::diagnostics::count("video.packed_direct_publications",1);
                return Ok(Some(bridge.token.clone()));
            }
            if let Some(sharing)=source.sharing.as_ref(){
                if sharing.sent && g.color==filmcraft_color::ColorInfo::REC709 && g.crop.0==0 && g.crop.1==0 &&
                    g.crop.2<=packed.original.Width && g.crop.3<=packed.original.Height && g.bits==10{
                    use filmcraft_color::Range;
                    let unit=4.0f32/1023.0;
                    let (kr,kb)=g.color.matrix.kr_kb();let kg=1.0-kr-kb;
                    let levels=match g.color.range{Range::Limited=>[16.*unit,1./(219.*unit),128.*unit,1./(224.*unit)],Range::Full=>[0.,1.,128.*unit,1.]};
                    let planes=crate::NativeVideoPlanes{source_width:packed.original.Width,source_height:packed.original.Height,bits:10,packed:true,
                        visible_width:g.crop.2,visible_height:g.crop.3,levels,coeffs:[2.*(1.-kb),-2.*kb*(1.-kb)/kg,-2.*kr*(1.-kr)/kg,2.*(1.-kr)]};
                    crate::diagnostics::count("video.packed_direct_publications",1);
                    return Ok(Some(crate::VideoSurface{resource:crate::VideoSurfaceResource::Shared(sharing.handle.clone()),adapter:sharing.adapter,ready_key:1,width:w,height:h,pts:filmcraft_time::Tick::ZERO,native_planes:Some(planes)}));
                }
            }
            self.shared_planes.clear();
            let mut n=self.shared_painters.iter().position(exact::Renderer::is_available);
            if n.is_none(){
                if self.shared_painters.len()>=3{return Ok(None)}
                n=Some(self.shared_painters.len());
                self.shared_painters.push(if local_output{exact::Renderer::new_local_packed(&gpu.device)?}else{exact::Renderer::new_shared_packed(&gpu.device)?});
            }
            let p=&mut self.shared_painters[n.unwrap()];
            let before=p.output_bytes();
            let _gate=gpu.lock_context();
            let _lease=source.read_lease(gpu)?;
            match p.go_packed(&gpu.context,&source.texture,&packed.original,g,w,h,false,&source.views){
                Ok(_)=>{}, Err(e) if e=="producer acquire failed 0x102"=>return Ok(None), Err(e)=>return Err(e),
            }
            let token=p.token();
            if before!=p.output_bytes() && crate::diagnostics::enabled(){
                let bytes=self.shared_painters.iter().filter_map(exact::Renderer::output_bytes).sum::<u64>();
                crate::diagnostics::gauge("video.native_bridge_texture_bytes",bytes);
                crate::diagnostics::gauge("video.native_bridge_texture_count",self.shared_painters.len() as u64);
            }
            return Ok(token)
        }
        if local_output && g.color==filmcraft_color::ColorInfo::REC709 && matches!(g.bits,8|10) && g.crop.0==0 && g.crop.1==0
            && let Some(Some((texture,adapter)))=self.archive_local.get(slot){
            use filmcraft_color::Range;
            let desc=&self.archive[slot].1;
            if g.crop.2>desc.Width||g.crop.3>desc.Height{return Err("invalid local raw geometry".into());}
            let unit=if g.bits==10 {4.0f32/1023.0}else{1.0f32/255.0};
            let (kr,kb)=g.color.matrix.kr_kb();let kg=1.0-kr-kb;
            let levels=match g.color.range{Range::Limited=>[16.*unit,1./(219.*unit),128.*unit,1./(224.*unit)],Range::Full=>[0.,1.,128.*unit,1.]};
            let planes=crate::NativeVideoPlanes{source_width:desc.Width,source_height:desc.Height,bits:g.bits,packed:false,
                visible_width:g.crop.2,visible_height:g.crop.3,levels,coeffs:[2.*(1.-kb),-2.*kb*(1.-kb)/kg,-2.*kr*(1.-kr)/kg,2.*(1.-kr)]};
            for r in &mut self.shared_painters{r.release_output();}
            crate::diagnostics::gauge("video.native_bridge_texture_bytes",0);
            crate::diagnostics::gauge("video.native_bridge_texture_count",0);
            crate::diagnostics::count("video.native_local_raw_archive_publications",1);
            return Ok(Some(crate::VideoSurface{resource:crate::VideoSurfaceResource::Local(texture.clone()),adapter:*adapter,ready_key:1,width:w,height:h,pts:filmcraft_time::Tick::ZERO,native_planes:Some(planes)}));
        }        static DIRECT:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
        if !local_output && *DIRECT.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_DIRECT_YUV").is_some())
            && !self.direct_planes_failed && g.color==filmcraft_color::ColorInfo::REC709
            && g.crop==(0,0,w,h) && matches!(g.bits,8|10) {
            match self.shared_plane_bridge(gpu,slot,g,w,h){
                Ok(token)=>{
                    for renderer in &mut self.shared_painters{renderer.release_output();}
                    return Ok(token);
                }
                Err(err)=>{
                    log::warn!("Direct plane bridge unavailable: {err}");
                    self.direct_planes_failed=true;
                }
            }
        }
        self.shared_planes.clear();
        let tex=self.archive.get(slot).ok_or("missing shared paint history slot")?.0.clone();
        let mut n=self.shared_painters.iter().position(exact::Renderer::is_available);
        if n.is_none(){
            static TRY_TWO_FHD_NV12:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
            let cap=if g.bits==8 && *TRY_TWO_FHD_NV12.get_or_init(||std::env::var_os("HYPERMEDIA_TEST_NV12_SHARED_TWO").as_deref()==Some(std::ffi::OsStr::new("1"))){2}else{3};
            if self.shared_painters.len()>=cap{return Ok(None);}
            n=Some(self.shared_painters.len());
            self.shared_painters.push(if local_output{exact::Renderer::new_local(&gpu.device)?}else{exact::Renderer::new_shared(&gpu.device)?});
        }
        let p=&mut self.shared_painters[n.unwrap()];
        let prior_output_bytes=p.output_bytes();
        let _gate=gpu.lock_context();
        static CACHE_HISTORY_VIEWS:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
        let cached=if *CACHE_HISTORY_VIEWS.get_or_init(||std::env::var("HYPERMEDIA_GPU_CACHE_HISTORY_VIEWS").as_deref()!=Ok("0")){
            if self.archive_views.len()<=slot{self.archive_views.resize_with(slot+1,|| None);}
            let entry=&mut self.archive_views[slot];
            if entry.is_none() {
                *entry=Some(p.history_views(&tex)?);
                crate::diagnostics::count("video.native_history_view_pair_created",1);
            }
            entry.as_ref()
        }else{None};
        match p.go_with_history_views(&gpu.context,&tex,g,w,h,false,cached){
            Ok(_)=>{},
            Err(e) if e=="producer acquire failed 0x102" => return Ok(None),
            Err(e)=>return Err(e),
        }
        let token=p.token();
        if prior_output_bytes!=p.output_bytes() && crate::diagnostics::enabled(){
            let bytes=self.shared_painters.iter().filter_map(exact::Renderer::output_bytes).sum::<u64>();
            crate::diagnostics::gauge("video.native_bridge_texture_bytes",bytes);
            crate::diagnostics::gauge("video.native_bridge_texture_count",self.shared_painters.len() as u64);
        }
        Ok(token)
    }
    #[cfg(test)]
    pub fn compare_identity_shader(&self,gpu:&Gpu,slot:usize,g:&crate::biplanar::Geometry,
        sizes:&[(u32,u32)])->Result<(),String>{
        let tex=&self.archive.get(slot).ok_or("identity proof missing history")?.0;
        let mut reference=exact::Renderer::new(&gpu.device)?;
        let mut candidate=exact::Renderer::native_identity_test(&gpu.device)?;
        let _gate=gpu.lock_context();
        for &(w,h) in sizes {
            let a=reference.go(&gpu.context,tex,g,w,h,true)?;
            let b=candidate.go(&gpu.context,tex,g,w,h,true)?;
            if a!=b{return Err(format!("identity shader produced different bytes at {w}x{h}"));}
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn compare_shared_yuv_planes(&self,gpu:&Gpu,slot:usize,g:&crate::biplanar::Geometry,
        sizes:&[(u32,u32)])->Result<(),String>{
        use windows::Win32::Graphics::{Direct3D::{D3D_DRIVER_TYPE_UNKNOWN},Direct3D11::*,
            Dxgi::{IDXGIResource1,IDXGIKeyedMutex,DXGI_SHARED_RESOURCE_READ,DXGI_SHARED_RESOURCE_WRITE}};
        use std::os::windows::io::{OwnedHandle,FromRawHandle,AsRawHandle};
        use windows::core::PCWSTR;
        let (source,old_desc)=self.archive.get(slot).ok_or("shared plane proof missing history")?;
        let adapter:IDXGIAdapter=unsafe{gpu.device.cast::<IDXGIDevice>().map_err(|e|e.to_string())?.GetAdapter()}.map_err(|e|e.to_string())?;
        let mut second=None;let mut context=None;
        // SAFETY: explicit same-adapter D3D11 consumer, no user settings changed.
        unsafe { D3D11CreateDevice(Some(&adapter),D3D_DRIVER_TYPE_UNKNOWN,HMODULE::default(),
            D3D11_CREATE_DEVICE_FLAG(0),Some(&[D3D_FEATURE_LEVEL_11_1,D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,Some(&mut second),None,Some(&mut context)) }.map_err(|e|format!("consumer device: {e}"))?;
        let (second,context)=second.zip(context).ok_or("missing consumer device/context")?;
        let desc=D3D11_TEXTURE2D_DESC{BindFlags:D3D11_BIND_SHADER_RESOURCE.0 as u32,
            MiscFlags:(D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0|D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0) as u32,
            ..*old_desc};
        let mut shared=None;
        unsafe{gpu.device.CreateTexture2D(&desc,None,Some(&mut shared))}.map_err(|e|format!("shared YUV texture: {e}"))?;
        let shared=shared.ok_or("no shared plane surface")?;
        let resource:IDXGIResource1=shared.cast().map_err(|e|e.to_string())?;
        let mutex:IDXGIKeyedMutex=shared.cast().map_err(|e|e.to_string())?;
        // SAFETY: valid unnamed handle with owned lifetime; no cross-process handoff.
        let h=unsafe{resource.CreateSharedHandle(None,(DXGI_SHARED_RESOURCE_READ|DXGI_SHARED_RESOURCE_WRITE).0,PCWSTR::null())}.map_err(|e|e.to_string())?;
        let handle=unsafe{OwnedHandle::from_raw_handle(h.0)};
        let device1:ID3D11Device1=second.cast().map_err(|e|e.to_string())?;
        let imported:ID3D11Texture2D=unsafe{device1.OpenSharedResource1(HANDLE(handle.as_raw_handle()))}.map_err(|e|format!("import YUV: {e}"))?;
        let other_mutex:IDXGIKeyedMutex=imported.cast().map_err(|e|e.to_string())?;
        let mut actual=D3D11_TEXTURE2D_DESC::default();
        unsafe{imported.GetDesc(&mut actual)};
        if (actual.Width,actual.Height,actual.Format)!=(desc.Width,desc.Height,desc.Format){return Err("shared YUV descriptor mismatch".into());}
        let mut reference=exact::Renderer::new(&gpu.device)?;
        let mut consumer=exact::Renderer::new(&second)?;
        let _gate=gpu.lock_context();
        // Copy the already-owned decoder history texture through a keyed mutex.
        // Only S_OK means acquired. Keep all source/handle lifetimes live.
        let take=unsafe{(Interface::vtable(&mutex).AcquireSync)(Interface::as_raw(&mutex),0,100)};
        if take.0!=0{return Err(format!("producer acquire failed {:x}",take.0));}
        unsafe{gpu.context.CopyResource(&shared,source);gpu.context.Flush();mutex.ReleaseSync(1)}.map_err(|e|e.to_string())?;
        let take=unsafe{(Interface::vtable(&other_mutex).AcquireSync)(Interface::as_raw(&other_mutex),1,100)};
        if take.0!=0{return Err(format!("consumer acquire failed {:x}",take.0));}
        let result=(||{
            for &(w,h) in sizes{
                let a=reference.go(&gpu.context,source,g,w,h,true)?;
                let b=consumer.go(&context,&imported,g,w,h,true)?;
                if a!=b{return Err(format!("shared planes differ at {w}x{h}"));}
            }
            Ok(())
        })();
        unsafe{context.Flush();other_mutex.ReleaseSync(0)}.map_err(|e|e.to_string())?;
        result
    }

    pub fn paint_history(&mut self,gpu:&Gpu,slot:usize,geometry:&crate::biplanar::Geometry,
        w:u32,h:u32, read:bool)->Result<Vec<u8>,String>{
        if let Some(packed)=self.packed.as_ref(){
            let source=packed.slots.get(slot).ok_or("missing packed paint")?;
            if !read{return Err("packed timing paint unsupported".into())}
            if self.painter.is_none(){self.painter=Some(exact::Renderer::packed_test(&gpu.device)?);}
            let _gate=gpu.lock_context();
            let _lease=source.read_lease(gpu)?;
            return self.painter.as_mut().unwrap().go_packed(&gpu.context,&source.texture,&packed.original,geometry,w,h,read,&source.views)
        }
        let tex=self.archive.get(slot).ok_or("history paint missing slot")?.0.clone();
        if self.painter.is_none(){self.painter=Some(exact::Renderer::new(&gpu.device)?);}
        let _gate=gpu.lock_context();
        let out=self.painter.as_mut().unwrap().go(&gpu.context,&tex,geometry,w,h,read)?;
        // The timing mode dispatches without pulling RGB pixels back to CPU; wait for
        // completion so a queue of unsent commands cannot appear to be throughput.
        if !read{
            if self.compute_done.is_none(){
                let context=gpu.context.cast::<ID3D11DeviceContext3>().map_err(|e|e.to_string())?;
                // SAFETY: owned event.
                let event=unsafe{CreateEventW(std::ptr::null(),0,0,std::ptr::null())};
                if event==0{return Err("compute event creation failed".into())}
                self.compute_done=Some(VideoDone{event,context,unusable:false});
            }
            let done=self.compute_done.as_mut().unwrap();
            if done.unusable{return Err("compute event previously timed out".into())}
            // SAFETY: same device and live event, serialized context.
            unsafe{done.context.Flush1(D3D11_CONTEXT_TYPE_COMPUTE,Some(HANDLE(done.event as *mut c_void)))};
            // SAFETY: owned, active event with finite wait.
            if unsafe{WaitForSingleObject(done.event,40)}!=0{
                done.unusable=true;return Err("compute event timed out".into())
            }
        }
        Ok(out)
    }
    pub fn recall_history<R>(&mut self,gpu:&Gpu,slot:usize,f:impl FnOnce(&Biplanar)->Result<R,String>)
        ->Result<R,String> {
        if let Some(packed)=self.packed.as_mut(){return packed.recall(gpu,slot,f)}
        let (tex,desc)=self.archive.get(slot).ok_or("history slot missing")?.clone();
        self.read_texture(gpu,&tex,0,&desc,f)
    }
    fn read_texture<R>(&mut self,gpu:&Gpu,tex:&ID3D11Texture2D,index:u32,desc:&D3D11_TEXTURE2D_DESC,
        f:impl FnOnce(&Biplanar)->Result<R,String>)->Result<R,String>{
        static MODE: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
        let mode = *MODE.get_or_init(|| match std::env::var("HYPERMEDIA_STEADY_COPY_EVENT").ok().as_deref() {
            Some("copy") => Some(false), Some("all") => Some(true), _ => None,
        });
        if mode.is_some() && self.copy_done.is_none() {
            if let Ok(context) = gpu.context.cast::<ID3D11DeviceContext3>() {
                // SAFETY: creates an unnamed, initially unsignaled event owned by the reader.
                let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
                if event != 0 { self.copy_done = Some(VideoDone { event, context, unusable: false }); }
            }
        }
        let staging = self.staging_for(gpu, desc)?.clone();
        let _gate = gpu.lock_context();
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: both textures belong to this device; the copy and the mapping happen under the
        // context gate. After a successful `Map` the memory at `pData` holds `RowPitch` bytes per
        // row for `Height` luma rows followed by `Height / 2` chroma rows (the NV12 / P010 staging
        // layout), valid until `Unmap`, which runs before this block ends.
        unsafe {
            gpu.context.CopySubresourceRegion(&staging, 0, 0, 0, 0, tex, index, None);
            if let (Some(all), Some(done)) = (mode, self.copy_done.as_mut()) {
                if !done.unusable {
                    done.context.Flush1(if all { D3D11_CONTEXT_TYPE_ALL } else { D3D11_CONTEXT_TYPE_COPY },
                        Some(HANDLE(done.event as *mut c_void)));
                    // Bounded wait. Blocking Map remains the correctness gate and fallback.
                    if WaitForSingleObject(done.event, 40) != 0 {
                        done.unusable = true;
                        eprintln!("copy event timeout (fallback to native Map)");
                    }
                }
            }
            gpu.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(|e| format!("cannot map the decoded surface: {e}"))?;
        }
        let result = (|| {
            let stride = mapped.RowPitch as usize;
            let rows = desc.Height as usize;
            let luma_len = stride.checked_mul(rows).ok_or("surface size overflows")?;
            let chroma_len = stride.checked_mul(rows.div_ceil(2)).ok_or("surface size overflows")?;
            if mapped.pData.is_null() || stride == 0 {
                return Err("the decoded surface is not mapped".to_string());
            }
            // SAFETY: see the `Map` call: `luma_len + chroma_len` bytes are mapped at `pData`.
            let all = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, luma_len + chroma_len) };
            let (luma, chroma) = all.split_at(luma_len);
            f(&Biplanar { luma, chroma, stride, rows })
        })();
        // SAFETY: the subresource was mapped above and nothing borrowed from it outlives `result`.
        unsafe { gpu.context.Unmap(&staging, 0) };
        result
    }

    fn staging_for(&mut self, gpu: &Gpu, src: &D3D11_TEXTURE2D_DESC) -> Result<&ID3D11Texture2D, String> {
        let fits = self.staging.as_ref().is_some_and(|(_, d)| d.Width == src.Width && d.Height == src.Height && d.Format == src.Format);
        if !fits {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: src.Width,
                Height: src.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: src.Format,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut tex: Option<ID3D11Texture2D> = None;
            // SAFETY: a valid descriptor and out-pointer; no initial data.
            unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut tex)) }.map_err(|e| format!("cannot create the readback texture: {e}"))?;
            self.staging = Some((tex.ok_or("no readback texture")?, desc));
        }
        self.staging.as_ref().map(|(t, _)| t).ok_or_else(|| "no readback texture".to_string())
    }
}









#[cfg(test)]
impl Readback {
    // Test only: compare all 10 significant bits of each native 4:2:0
    // component against GPU-packed history, including padded edge columns.
    pub fn prove_packed_p010(&mut self,gpu:&Gpu,slot:usize,g:&crate::biplanar::Geometry)->Result<(),String> {
        use windows::Win32::Graphics::{Direct3D::ID3DBlob, Direct3D::Fxc::*, Direct3D11::*, Dxgi::Common::*};
        use windows::core::PCSTR;
        let (source,d)=self.archive.get(slot).ok_or("missing packed proof history")?.clone();
        if d.Format!=DXGI_FORMAT_P010 || d.Width%2!=0 || d.Height%2!=0{return Err("expected even P010".into());}
        let width=d.Width;
        let height=d.Height;
        let packed_width=width.div_ceil(3);
        let rows=height+height/2;
        let shader=r#"
Texture2D<uint> Y:register(t0);
Texture2D<uint2> UV:register(t1);
RWTexture2D<uint> Packed:register(u0);
uint read_component(uint x,uint y,uint w,uint h) {
    if(x>=w) return 0;
    if(y<h) return (Y.Load(int3(int2(x,y),0))>>6)&1023;
    uint2 v=UV.Load(int3(int2(x/2,y-h),0))>>6;
    return ((x&1)==0?v.x:v.y)&1023;
}
[numthreads(16,8,1)]
void main(uint3 p:SV_DispatchThreadID) {
    uint w,h,pw,ph;
    Y.GetDimensions(w,h); Packed.GetDimensions(pw,ph);
    if(p.x>=pw || p.y>=ph) return;
    uint x=p.x*3;
    Packed[p.xy]=read_component(x,p.y,w,h)
        |(read_component(x+1,p.y,w,h)<<10)
        |(read_component(x+2,p.y,w,h)<<20);
}
"#;
        let(mut blob,mut errors):(Option<ID3DBlob>,Option<ID3DBlob>)=(None,None);
        // SAFETY: static source bytes and initialized out pointers.
        unsafe{D3DCompile(shader.as_ptr().cast(),shader.len(),PCSTR::null(),None,None,
            PCSTR(b"main\0".as_ptr()),PCSTR(b"cs_5_0\0".as_ptr()),
            D3DCOMPILE_ENABLE_STRICTNESS|D3DCOMPILE_OPTIMIZATION_LEVEL3,0,&mut blob,Some(&mut errors))}
            .map_err(|e|{let msg=errors.as_ref().map(|b|unsafe{String::from_utf8_lossy(std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(),b.GetBufferSize())).into_owned()}).unwrap_or_default();format!("{e}: {msg}")})?;
        let blob=blob.ok_or("missing proof bytecode")?;
        let mut cs=None;
        // SAFETY: the blob owns compiled shader bytes.
        unsafe{gpu.device.CreateComputeShader(std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(),blob.GetBufferSize()),None,Some(&mut cs))}.map_err(|e|e.to_string())?;
        let cs=cs.ok_or("missing pack shader")?;
        let desc=D3D11_TEXTURE2D_DESC{Width:packed_width,Height:rows,MipLevels:1,ArraySize:1,
            Format:DXGI_FORMAT_R32_UINT,SampleDesc:DXGI_SAMPLE_DESC{Count:1,Quality:0},Usage:D3D11_USAGE_DEFAULT,
            BindFlags:(D3D11_BIND_UNORDERED_ACCESS.0|D3D11_BIND_SHADER_RESOURCE.0) as u32,..Default::default()};
        let staging_desc=D3D11_TEXTURE2D_DESC{Usage:D3D11_USAGE_STAGING,BindFlags:0,CPUAccessFlags:D3D11_CPU_ACCESS_READ.0 as u32,..desc};
        let (mut output,mut staging,mut uav)=(None,None,None);
        // SAFETY: valid texture descriptors and live owned outputs.
        unsafe {
            gpu.device.CreateTexture2D(&desc,None,Some(&mut output))
                .and_then(|_|gpu.device.CreateTexture2D(&staging_desc,None,Some(&mut staging)))
                .map_err(|e|e.to_string())?;
            gpu.device.CreateUnorderedAccessView(output.as_ref().ok_or("missing packed output")?,None,Some(&mut uav)).map_err(|e|e.to_string())?;
        }
        let output=output.ok_or("missing output")?;
        let staging=staging.ok_or("missing staging")?;
        let views=exact::Renderer::new(&gpu.device)?.history_views(&source)?;
        let packed={
            let _gate=gpu.lock_context();
            let mut map=D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: same device and serialized context; unbind before copying.
            unsafe{
                gpu.context.CSSetShader(&cs,None);
                gpu.context.CSSetShaderResources(0,Some(&views));
                gpu.context.CSSetUnorderedAccessViews(0,1,Some([uav.clone()].as_ptr()),None);
                gpu.context.Dispatch(packed_width.div_ceil(16),rows.div_ceil(8),1);
                gpu.context.CSSetUnorderedAccessViews(0,1,Some([None].as_ptr()),None);
                gpu.context.CSSetShaderResources(0,Some(&[None,None]));
                gpu.context.CopyResource(&staging,&output);
                gpu.context.Map(&staging,0,D3D11_MAP_READ,0,Some(&mut map)).map_err(|e|e.to_string())?;
            }
            let packed=(||{
                if map.pData.is_null()||map.RowPitch<packed_width*4{return Err("invalid packed row pitch".to_string());}
                let mut out=Vec::with_capacity((packed_width*rows) as usize);
                for y in 0..rows as usize {
                    // SAFETY: each row is within the mapped staging allocation.
                    let row=unsafe{std::slice::from_raw_parts(map.pData.cast::<u8>().add(y*map.RowPitch as usize),packed_width as usize*4)};
                    out.extend(row.chunks_exact(4).map(|b|u32::from_le_bytes(b.try_into().unwrap())));
                }
                Ok(out)
            })();
            // SAFETY: successful Map above; no borrowed bytes leave.
            unsafe{gpu.context.Unmap(&staging,0);}
            packed?
        };
        self.recall_history(gpu,slot,|p|{
            for y in 0..rows as usize {
                let m=if y<height as usize {&p.luma[y*p.stride..]}else{&p.chroma[(y-height as usize)*p.stride..]};
                for x in 0..width as usize {
                    let expected=(u16::from_le_bytes([m[x*2],m[x*2+1]])>>6) as u32;
                    let word=packed[y*packed_width as usize+x/3];
                    if expected!=((word>>((x%3)*10))&1023){return Err(format!("packed component mismatch at {x},{y}"));}
                }
            }
            Ok(())
        })?;
        // Render directly from the packed GPU texture; do not unpack into an
        // intermediate P010 surface. Compare literal BGRA output bytes.
        let mut view=None;
        // SAFETY: typed R32_UINT texture and owned out pointer.
        unsafe{gpu.device.CreateShaderResourceView(&output,None,Some(&mut view))}.map_err(|e|e.to_string())?;
        let packed_views=[Some(view.ok_or("missing packed SRV")?),None];
        let mut a=exact::Renderer::new(&gpu.device)?;
        let mut b=exact::Renderer::packed_test(&gpu.device)?;
        let _gate=gpu.lock_context();
        for (w,h) in [(g.crop.2,g.crop.3),(1152,648),(831,469)]{
            let reference=a.go(&gpu.context,&source,g,w,h,true)?;
            let candidate=b.go_with_history_views(&gpu.context,&source,g,w,h,true,Some(&packed_views))?;
            if reference!=candidate{return Err(format!("packed direct render differs at {w}x{h}"))}
        }
        // Isolated GPU timestamps, no CPU wait included in GPU durations.
        // Reusing each allocation tests steady dispatch, not a complete decoder.
        let query=|kind| -> Result<ID3D11Query,String>{
            let mut q=None;
            unsafe{gpu.device.CreateQuery(&D3D11_QUERY_DESC{Query:kind,MiscFlags:0},Some(&mut q))}.map_err(|e|e.to_string())?;
            q.ok_or("missing timestamp query".into())
        };
        let start=query(D3D11_QUERY_TIMESTAMP)?;
        let end=query(D3D11_QUERY_TIMESTAMP)?;
        let disjoint=query(D3D11_QUERY_TIMESTAMP_DISJOINT)?;
        let read=|q:&ID3D11Query,p:*mut c_void,len:u32| -> Result<(),String>{
            let until=std::time::Instant::now()+std::time::Duration::from_millis(2000);
            loop{
                let hr=unsafe{(Interface::vtable(&gpu.context).GetData)(Interface::as_raw(&gpu.context),Interface::as_raw(q),p,len,0)}.0;
                if hr==0{return Ok(())}
                if hr!=1 || std::time::Instant::now()>=until{return Err(format!("GPU query failed {hr}"))}
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        let time=|mut work:Box<dyn FnMut()->Result<(),String>>| -> Result<f64,String>{
            unsafe{gpu.context.Begin(&disjoint);gpu.context.End(&start);}
            for _ in 0..24{work()?;}
            unsafe{gpu.context.End(&end);gpu.context.End(&disjoint);gpu.context.Flush();}
            let mut clock=D3D11_QUERY_DATA_TIMESTAMP_DISJOINT::default();
            let(mut t0,mut t1)=(0u64,0u64);
            read(&disjoint,(&mut clock as *mut D3D11_QUERY_DATA_TIMESTAMP_DISJOINT).cast(),std::mem::size_of_val(&clock) as u32)?;
            read(&start,(&mut t0 as *mut u64).cast(),8)?;
            read(&end,(&mut t1 as *mut u64).cast(),8)?;
            if clock.Disjoint.as_bool()||clock.Frequency==0||t1<t0{return Err("GPU clock disjoint".into())}
            Ok((t1-t0) as f64*1e6/clock.Frequency as f64/24.0)
        };
        let mut copy_target=None;
        unsafe{gpu.device.CreateTexture2D(&d,None,Some(&mut copy_target))}.map_err(|e|e.to_string())?;
        let target=copy_target.ok_or("missing copy reference target")?;
        let copy=time(Box::new(||{unsafe{gpu.context.CopyResource(&target,&source)};Ok(())}))?;
        let pack=time(Box::new(||{
            unsafe{
                gpu.context.CSSetShader(&cs,None);
                gpu.context.CSSetShaderResources(0,Some(&views));
                gpu.context.CSSetUnorderedAccessViews(0,1,Some([uav.clone()].as_ptr()),None);
                gpu.context.Dispatch(packed_width.div_ceil(16),rows.div_ceil(8),1);
                gpu.context.CSSetUnorderedAccessViews(0,1,Some([None].as_ptr()),None);
                gpu.context.CSSetShaderResources(0,Some(&[None,None]));
            }
            Ok(())
        }))?;
        let (w,h)=(g.crop.2,g.crop.3);
        // Prime same-size output allocations before timing.
        a.go(&gpu.context,&source,g,w,h,true)?;
        b.go_with_history_views(&gpu.context,&source,g,w,h,true,Some(&packed_views))?;
        let render_raw=time(Box::new(||{a.go_with_history_views(&gpu.context,&source,g,w,h,false,Some(&views))?;Ok(())}))?;
        let render_packed=time(Box::new(||{b.go_with_history_views(&gpu.context,&source,g,w,h,false,Some(&packed_views))?;Ok(())}))?;
        println!("GPU microseconds: copy={copy:.2} pack={pack:.2} raw_render={render_raw:.2} packed_render={render_packed:.2}");
        println!("{}x{} packed P010: {} -> {} logical bytes, every component exact",width,height,u64::from(width)*u64::from(rows)*2,u64::from(packed_width)*u64::from(rows)*4);
        Ok(())
    }
}
