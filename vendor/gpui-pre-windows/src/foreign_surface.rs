use std::{ffi::c_void,os::windows::io::AsRawHandle,sync::OnceLock};
use gpui::{PaintSurface,WinGpuSurfaceResource};
use windows::Win32::Foundation::{HANDLE,RECT,WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,ID3DBlob};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile,D3DCOMPILE_IEEE_STRICTNESS,D3DCOMPILE_ENABLE_STRICTNESS,D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::{IDXGIKeyedMutex,Common::*};
use windows::core::{Interface,PCSTR};
use super::DirectXRendererDevices;

pub(super) fn probe_log(s:&str){
    use std::io::Write;
    if let Some(path)=std::env::var_os("HYPERMEDIA_SURFACE_TRACE"){
        if let Ok(mut f)=std::fs::OpenOptions::new().create(true).append(true).open(path){let _=writeln!(f,"{s}");}
    }
}

enum TextureToken{Shared(std::sync::Weak<std::os::windows::io::OwnedHandle>),Local(std::sync::Weak<ID3D11Texture2D>)}
impl TextureToken{
    fn new(t:&WinGpuSurfaceResource)->Self{match t{WinGpuSurfaceResource::Shared(h)=>Self::Shared(std::sync::Arc::downgrade(h)),WinGpuSurfaceResource::Local(t)=>Self::Local(std::sync::Arc::downgrade(t))}}
    fn alive(&self)->bool{match self{Self::Shared(h)=>h.strong_count()!=0,Self::Local(t)=>t.strong_count()!=0}}
    fn same(&self,b:&Self)->bool{match(self,b){(Self::Shared(a),Self::Shared(b))=>std::sync::Weak::ptr_eq(a,b),(Self::Local(a),Self::Local(b))=>std::sync::Weak::ptr_eq(a,b),_=>false}}
}
struct Entry{
    token:TextureToken,
    dims:(u32,u32),
    srv:ID3D11ShaderResourceView,
    chroma:Option<ID3D11ShaderResourceView>,
    mutex:Option<IDXGIKeyedMutex>,
}
#[path = "hm_gpu_stage_trace.rs"]
mod stage_trace;

const HLSL:&str=include_str!("foreign_surface.hlsl");
fn shader(entry:&[u8],profile:&[u8])->Result<Vec<u8>,String>{
    if std::env::var("HYPERMEDIA_TEST_PRECOMPILED_VIDEO_SHADERS").as_deref()!=Ok("0"){
        let bytes:Option<&[u8]>=match (entry,profile){
            (b"vs\0",b"vs_5_0\0")=>Some(include_bytes!("foreign_vs.cso")),
            (b"ps\0",b"ps_5_0\0")=>Some(include_bytes!("foreign_ps.cso")),
            (b"ps_yuv_identity\0",b"ps_5_0\0")=>Some(include_bytes!("foreign_ps_yuv_identity.cso")),
            (b"ps_yuv_scaled\0",b"ps_5_0\0")=>Some(include_bytes!("foreign_ps_yuv_scaled.cso")),
            (b"ps_packed_yuv\0",b"ps_5_0\0")=>Some(include_bytes!("foreign_ps_packed_yuv.cso")),
            _=>None,
        };
        if let Some(bytes)=bytes{return Ok(bytes.to_vec());}
    }
    let mut b:Option<ID3DBlob>=None;let mut err:Option<ID3DBlob>=None;
    // SAFETY: static source bytes, null-terminated names, valid owned result slots.
    unsafe{D3DCompile(HLSL.as_ptr().cast(),HLSL.len(),PCSTR::null(),None,None,
        PCSTR(entry.as_ptr()),PCSTR(profile.as_ptr()),if entry==b"ps_yuv_identity\0"||entry==b"ps_yuv_scaled\0"||entry==b"ps_packed_yuv\0"{D3DCOMPILE_IEEE_STRICTNESS|D3DCOMPILE_ENABLE_STRICTNESS|D3DCOMPILE_OPTIMIZATION_LEVEL3}else{0},0,&mut b,Some(&mut err))}.map_err(|e|{
            if let Some(err)=err{
                // SAFETY: error blob keeps allocated bytes live.
                format!("{e}: {}",String::from_utf8_lossy(unsafe{std::slice::from_raw_parts(err.GetBufferPointer().cast(),err.GetBufferSize())}))
            }else{e.to_string()}
        })?;
    let b=b.ok_or("missing shader bytecode")?;
    // SAFETY: shader blob is still live here.
    Ok(unsafe{std::slice::from_raw_parts(b.GetBufferPointer().cast(),b.GetBufferSize())}.to_vec())
}
type Code=Result<(Vec<u8>,Vec<u8>),String>;
pub(super) struct Pipeline{
    entries:Vec<Entry>,cache:bool,imported:u64,rendered:u64,
    trace:Option<stage_trace::Trace>,
    device:ID3D11Device,vs:ID3D11VertexShader,ps:ID3D11PixelShader,cb:ID3D11Buffer,rast:ID3D11RasterizerState,native_pipeline:Option<(ID3D11PixelShader,ID3D11Buffer)>,
    packed_pipeline:Option<(ID3D11PixelShader,ID3D11Buffer)>,
    scaled_pipeline:Option<(ID3D11PixelShader,ID3D11Buffer)>,
}
impl Pipeline{
    pub fn matches(&self,dev:&ID3D11Device)->bool{Interface::as_raw(&self.device)==Interface::as_raw(dev)}
    pub fn new(dev:&ID3D11Device)->Result<Self,String>{
        static CODE:OnceLock<Code>=OnceLock::new();
        let (v,p)=CODE.get_or_init(||Ok((shader(b"vs\0",b"vs_5_0\0")?,shader(b"ps\0",b"ps_5_0\0")?))).as_ref().map_err(Clone::clone)?;
        let (mut vs,mut ps,mut cb,mut rs)=(None,None,None,None);
        let cd=D3D11_BUFFER_DESC{ByteWidth:16,Usage:D3D11_USAGE_DEFAULT,BindFlags:D3D11_BIND_CONSTANT_BUFFER.0 as u32,..Default::default()};
        let rd=D3D11_RASTERIZER_DESC{FillMode:D3D11_FILL_SOLID,CullMode:D3D11_CULL_NONE,DepthClipEnable:true.into(),ScissorEnable:true.into(),..Default::default()};
        // SAFETY: validated shader bytecode and descriptors; outputs owned.
        unsafe{
            dev.CreateVertexShader(v,None,Some(&mut vs)).map_err(|e|e.to_string())?;
            dev.CreatePixelShader(p,None,Some(&mut ps)).map_err(|e|e.to_string())?;
            dev.CreateBuffer(&cd,None,Some(&mut cb)).map_err(|e|e.to_string())?;
            dev.CreateRasterizerState(&rd,Some(&mut rs)).map_err(|e|e.to_string())?;
        }
        Ok(Self{entries:Vec::new(),cache:true,imported:0,rendered:0,trace:stage_trace::Trace::open(dev,"draw"),device:dev.clone(),vs:vs.ok_or("no vs")?,ps:ps.ok_or("no ps")?,cb:cb.ok_or("no cb")?,rast:rs.ok_or("no raster")?,native_pipeline:None,packed_pipeline:None,scaled_pipeline:None})
    }
    pub fn paint(&mut self,d:&DirectXRendererDevices,s:&PaintSurface,view:D3D11_VIEWPORT,target:Option<&ID3D11Texture2D>,rt:Option<&ID3D11RenderTargetView>)->Result<bool,String>{
        let Some(t)=&s.windows_texture else{return Ok(false)};
        let l=unsafe{d.adapter.GetDesc1()}.map_err(|e|e.to_string())?.AdapterLuid;
        if (l.HighPart,l.LowPart)!=t.adapter{return Err("adapter mismatch".into());}
        let (x,y)=(s.bounds.origin.x.0,s.bounds.origin.y.0);
        // During resize a valid old tile can briefly extend past the top or
        // left of the client. Clip it rather than declaring the GPU unusable.
        if !x.is_finite()||!y.is_finite()||x.abs()>1_000_000.||y.abs()>1_000_000.
            ||x.fract()!=0.||y.fract()!=0.||s.bounds.size.width.0!=t.width as f32||s.bounds.size.height.0!=t.height as f32 {
            return Err(format!("bounds {:?} texture {} by {}",s.bounds,t.width,t.height));
        }
        let clip=&s.content_mask.bounds;
        let rect=RECT{left:x.max(clip.origin.x.0).max(0.).ceil() as i32,top:y.max(clip.origin.y.0).max(0.).ceil() as i32,
            right:(x+t.width as f32).min(clip.origin.x.0+clip.size.width.0).min(view.Width).floor() as i32,
            bottom:(y+t.height as f32).min(clip.origin.y.0+clip.size.height.0).min(view.Height).floor() as i32};
        if rect.left>=rect.right||rect.top>=rect.bottom{probe_log(&format!("empty clip {rect:?}"));return Ok(false);}
        let weak=TextureToken::new(&t.resource);
        let dims=(t.width,t.height);
        self.entries.retain(|e|e.token.alive());
        let cached=self.cache.then(||self.entries.iter().find(|e|weak.same(&e.token)&&e.dims==dims)).flatten();
        let (srv,chroma,mutex)=if let Some(e)=cached{(e.srv.clone(),e.chroma.clone(),e.mutex.clone())}else{
            let (imported,mutex)=match &t.resource{
                WinGpuSurfaceResource::Shared(h)=>{
                    let dev:ID3D11Device1=d.device.cast().map_err(|e|e.to_string())?;
                    let tex:ID3D11Texture2D=unsafe{dev.OpenSharedResource1(HANDLE(h.as_raw_handle()))}.map_err(|e|e.to_string())?;
                    let m:IDXGIKeyedMutex=tex.cast().map_err(|e|e.to_string())?;
                    (tex,Some(m))
                }
                WinGpuSurfaceResource::Local(tex)=>{
                    let owner=unsafe{tex.GetDevice()}.map_err(|e|e.to_string())?;
                    if owner!=d.device || d.shared_context.is_none(){return Err("local video texture device mismatch".into());}
                    if let Some(path)=std::env::var_os("HYPERMEDIA_REAL_TRACE"){
                        use std::io::Write;
                        if let Ok(mut f)=std::fs::OpenOptions::new().create(true).append(true).open(path){let _=writeln!(f,"local_video_texture_import,{},{}",t.width,t.height);}
                    }                    (tex.as_ref().clone(),None)
                }
            };
            let mut desc=D3D11_TEXTURE2D_DESC::default();
            unsafe{imported.GetDesc(&mut desc)};
            if mutex.is_none() && desc.MiscFlags!=0{return Err("unsupported local texture descriptor".into());}
            let (srv,chroma)=if let Some(planes)=&t.native_planes {
                if planes.packed {
                    if planes.bits!=10 || planes.source_width%2!=0 || planes.source_height%2!=0 ||
                        (desc.Width,desc.Height,desc.Format)!=(planes.source_width.div_ceil(3),planes.source_height+planes.source_height/2,DXGI_FORMAT_R32_UINT) ||
                        planes.visible_width==0||planes.visible_height==0||planes.visible_width>planes.source_width||planes.visible_height>planes.source_height {
                        return Err("invalid packed shared texture descriptor".into())
                    }
                    let mut srv=None;
                    // SAFETY: typed R32_UINT shared texture from the producer, owned view.
                    unsafe{d.device.CreateShaderResourceView(&imported,None,Some(&mut srv))}.map_err(|e|e.to_string())?;
                    (srv.ok_or("missing packed shared SRV")?,None)
                }else{
                let (fmt,luma_fmt,uv_fmt)=match planes.bits{
                    10=>(DXGI_FORMAT_P010,DXGI_FORMAT_R16_UINT,DXGI_FORMAT_R16G16_UINT),
                    8=>(DXGI_FORMAT_NV12,DXGI_FORMAT_R8_UINT,DXGI_FORMAT_R8G8_UINT),
                    _=>return Err("unsupported shared plane bit depth".into()),
                };
                if (desc.Width,desc.Height,desc.Format)!=(planes.source_width,planes.source_height,fmt)
                    ||t.width>desc.Width||t.height>desc.Height{return Err("shared plane descriptor mismatch".into());}
                let dev3:ID3D11Device3=d.device.cast().map_err(|e|e.to_string())?;
                let plane_view=|plane,format|->Result<ID3D11ShaderResourceView,String>{
                    let desc=D3D11_SHADER_RESOURCE_VIEW_DESC1{Format:format,ViewDimension:windows::Win32::Graphics::Direct3D::D3D_SRV_DIMENSION_TEXTURE2D,
                        Anonymous:D3D11_SHADER_RESOURCE_VIEW_DESC1_0{Texture2D:D3D11_TEX2D_SRV1{MostDetailedMip:0,MipLevels:1,PlaneSlice:plane}}};
                    let mut srv=None;
                    unsafe{dev3.CreateShaderResourceView1(&imported,Some(&desc),Some(&mut srv))}.map_err(|e|e.to_string())?;
                    srv.ok_or("missing shared plane view")?.cast().map_err(|e|e.to_string())
                };
                (plane_view(0,luma_fmt)?,Some(plane_view(1,uv_fmt)?))
                }
            }else{
                if (desc.Width,desc.Height,desc.Format)!=(t.width,t.height,DXGI_FORMAT_R32_UINT){return Err("texture descriptor mismatch".into());}
                let mut srv=None;
                unsafe{d.device.CreateShaderResourceView(&imported,None,Some(&mut srv))}.map_err(|e|e.to_string())?;
                (srv.ok_or("foreign source view missing")?,None)
            };
            self.imported+=1;
            if self.cache{
                                let packed=t.native_planes.as_ref().is_some_and(|p|p.packed);
                static LOCAL_ARCHIVE_CACHE:OnceLock<bool>=OnceLock::new();
                let local_archive=matches!(&t.resource,WinGpuSurfaceResource::Local(_)) && *LOCAL_ARCHIVE_CACHE.get_or_init(||std::env::var("HYPERMEDIA_TEST_LOCAL_ARCHIVE_VIEW_CACHE").as_deref()!=Ok("0"));
                let cap=if (local_archive&&t.native_planes.is_some()) || (packed&&std::env::var_os("HYPERMEDIA_TEST_PACKED_DIRECT_SHARED_ARCHIVE").as_deref()==Some(std::ffi::OsStr::new("1"))){18}else{3};
                if self.entries.len()>=cap{self.entries.remove(0);}
                self.entries.push(Entry{token:weak,dims,srv:srv.clone(),chroma:chroma.clone(),mutex:mutex.clone()});
            }
            (srv,chroma,mutex)
        };
        #[repr(C)]
        struct NativeConstants { bits:[u32;4],levels:[f32;4],co:[f32;4],shape:[u32;4],ratios:[f32;4] }
        let packed=t.native_planes.as_ref().is_some_and(|p|p.packed);
        let native=t.native_planes.as_ref().map(|v|NativeConstants{
            bits:[if v.bits==10{6}else{0},v.source_height,0,0],levels:v.levels,co:v.coeffs,
            shape:[v.visible_width,v.visible_height,t.width,t.height],
            ratios:[v.visible_width as f32/t.width as f32,v.visible_height as f32/t.height as f32,if v.bits==10{1.0f32/1023.0}else{1.0f32/255.0},0.0]});
        if native.is_some() && !packed && chroma.is_none(){return Err("shared luma has no chroma view".into());}
        let scaled=t.native_planes.as_ref().is_some_and(|p|!p.packed&&(p.visible_width!=t.width||p.visible_height!=t.height));
        let selected=if packed{&mut self.packed_pipeline}else if scaled{&mut self.scaled_pipeline}else{&mut self.native_pipeline};
        if native.is_some() && selected.is_none(){
            static NATIVE_CODE:OnceLock<Result<Vec<u8>,String>>=OnceLock::new();
            static PACKED_CODE:OnceLock<Result<Vec<u8>,String>>=OnceLock::new();
            static SCALED_CODE:OnceLock<Result<Vec<u8>,String>>=OnceLock::new();
            let code=if packed{PACKED_CODE.get_or_init(||shader(b"ps_packed_yuv\0",b"ps_5_0\0"))}else if scaled{SCALED_CODE.get_or_init(||shader(b"ps_yuv_scaled\0",b"ps_5_0\0"))}else{
                NATIVE_CODE.get_or_init(||shader(b"ps_yuv_identity\0",b"ps_5_0\0"))}.as_ref().map_err(Clone::clone)?;
            let mut ps=None;let mut cb=None;
            let cd=D3D11_BUFFER_DESC{ByteWidth:std::mem::size_of::<NativeConstants>() as u32,Usage:D3D11_USAGE_DEFAULT,
                BindFlags:D3D11_BIND_CONSTANT_BUFFER.0 as u32,..Default::default()};
            unsafe{d.device.CreatePixelShader(code,None,Some(&mut ps))}.map_err(|e|e.to_string())?;
            unsafe{d.device.CreateBuffer(&cd,None,Some(&mut cb))}.map_err(|e|e.to_string())?;
            *selected=Some((ps.ok_or("no shared-plane pixel shader")?,cb.ok_or("no shared-plane constants")?));
        }
        let p=[x as i32,y as i32,0,1];let ctx=&d.device_context;
        // SAFETY: only S_OK gives ownership; zero-wait means unavailable video does not block UI.
        if let Some(mutex)=mutex.as_ref(){
            let hr=unsafe{(Interface::vtable(mutex).AcquireSync)(Interface::as_raw(mutex),t.ready_key,0)};
            if hr.0==WAIT_TIMEOUT.0 as i32{probe_log("not ready");return Ok(false);}
            if hr.0!=0{return Err(format!("texture key: {:#x}",hr.0));}
        }
        // SAFETY: currently held texture is read with bounded scissor and exact integer origin.
        // Existing GPUI color target stays bound; subsequent primitive batches may draw above.
        unsafe{
            let old=ctx.RSGetState().ok();
            ctx.OMSetRenderTargets(Some(&[rt.cloned()]),None);
            ctx.OMSetBlendState(None,None,0xffffffff);
            ctx.RSSetViewports(Some(&[view]));
            ctx.RSSetState(&self.rast);ctx.RSSetScissorRects(Some(&[rect]));
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&self.vs,None);
            if let (Some(constants),Some((ps,cb)))=(&native,selected.as_ref()){
                ctx.PSSetShader(ps,None);
                ctx.PSSetConstantBuffers(1,Some(&[Some(cb.clone())]));
                ctx.UpdateSubresource(cb,0,None,(constants as *const NativeConstants).cast::<c_void>(),0,0);
            }else{ctx.PSSetShader(&self.ps,None);}
            ctx.PSSetConstantBuffers(0,Some(&[Some(self.cb.clone())]));
            ctx.PSSetShaderResources(0,Some(&[Some(srv),chroma]));
            ctx.UpdateSubresource(&self.cb,0,None,p.as_ptr().cast::<c_void>(),0,0);
            let measure=self.trace.as_mut().is_some_and(|trace| trace.begin(ctx,t.width,t.height));
            ctx.Draw(3,0);
            if measure && let Some(trace)=self.trace.as_mut(){trace.end(ctx);}
            ctx.PSSetShaderResources(0,Some(&[None,None])); if native.is_some(){ctx.PSSetConstantBuffers(1,Some(&[None]));}
            ctx.RSSetState(old.as_ref());
            // Restore GPUI global constants for every subsequent primitive batch in the caller.
            if let Some(mutex)=mutex.as_ref(){ctx.Flush();mutex.ReleaseSync(t.ready_key).map_err(|e|e.to_string())?;}
        }
        if std::env::var_os("HYPERMEDIA_SURFACE_TRACE").is_some(){
            if let Some(target)=target{
                let v=sample_target(d,target,(rect.left+17) as u32,(rect.top+17) as u32);
                probe_log(&format!("submitted surface rect {rect:?} sample {v:?}"));
            }
        }
        self.rendered+=1;
        if self.rendered==1||self.rendered%120==0{
            if let Some(path)=std::env::var_os("HYPERMEDIA_REAL_TRACE"){
                use std::io::Write;
                if let Ok(mut f)=std::fs::OpenOptions::new().create(true).append(true).open(path){
                    let _=writeln!(f,"gpu_scene,{},{},{},{}",self.cache,self.rendered,self.imported,self.entries.len());
                }
            }
        }
        Ok(true)
    }
}



pub(super) fn sample_target(d:&DirectXRendererDevices,target:&ID3D11Texture2D,x:u32,y:u32)->Result<u32,String>{
    let mut all=D3D11_TEXTURE2D_DESC::default();
    unsafe{target.GetDesc(&mut all);}
    if x>=all.Width||y>=all.Height||all.Format!=DXGI_FORMAT_B8G8R8A8_UNORM{return Err("outside test backbuffer".into());}
    let desc=D3D11_TEXTURE2D_DESC{Width:1,Height:1,MipLevels:1,ArraySize:1,Format:all.Format,
        SampleDesc:DXGI_SAMPLE_DESC{Count:1,Quality:0},Usage:D3D11_USAGE_STAGING,CPUAccessFlags:D3D11_CPU_ACCESS_READ.0 as u32,..Default::default()};
    let mut staging=None;
    unsafe{d.device.CreateTexture2D(&desc,None,Some(&mut staging))}.map_err(|e|e.to_string())?;
    let st=staging.ok_or("no test staging")?;let ctx=&d.device_context;
    let cut=D3D11_BOX{left:x,top:y,front:0,right:x+1,bottom:y+1,back:1};
    let mut map=D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: 1px verification copy from valid existing render target; no output read in normal mode.
    unsafe{
        ctx.CopySubresourceRegion(&st,0,0,0,0,target,0,Some(&cut));
        ctx.Map(&st,0,D3D11_MAP_READ,0,Some(&mut map)).map_err(|e|e.to_string())?;
        let v=if map.pData.is_null(){Err("test sample null".into())}else{Ok(map.pData.cast::<u32>().read_unaligned())};
        ctx.Unmap(&st,0);v
    }
}


