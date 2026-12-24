use std::{ffi::c_void,os::windows::io::{OwnedHandle,FromRawHandle},sync::Arc};
use crate::VideoSurface;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice,IDXGIAdapter1,IDXGIKeyedMutex,IDXGIResource1,DXGI_SHARED_RESOURCE_READ,DXGI_SHARED_RESOURCE_WRITE};
use windows::core::PCWSTR;
use windows::core::{PCSTR,Interface};
use windows::Win32::Graphics::Direct3D::{D3D_SRV_DIMENSION_TEXTURE2D,ID3DBlob};
use windows::Win32::Graphics::Direct3D::Fxc::{
    D3DCompile,D3DCOMPILE_IEEE_STRICTNESS,D3DCOMPILE_ENABLE_STRICTNESS,D3DCOMPILE_OPTIMIZATION_LEVEL3,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use filmcraft_color::{Matrix,Range};
use crate::biplanar::Geometry;

#[path = "hm_gpu_stage_trace.rs"]
mod stage_trace;

pub(super) type HistoryViews = [Option<ID3D11ShaderResourceView>;2];

const HLSL:&str=include_str!("exact_p010.hlsl");
#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
struct Params {
    shape:[u32;4],
    crop:[u32;4],
    ratios:[f32;4],
    levels:[f32;4],
    coeffs:[f32;4],
}
struct Output {
    shared:Option<(VideoSurface,Option<IDXGIKeyedMutex>,bool)>,
    size:(u32,u32), target:ID3D11Texture2D, staging:Option<ID3D11Texture2D>, uav:ID3D11UnorderedAccessView,
}
pub struct Renderer {
    device:ID3D11Device3,
    cs:ID3D11ComputeShader,
    constants:ID3D11Buffer,
    reuse_constants: bool,
    prove_constant_uploads: bool,
    uploaded_params: Option<Params>,
    output: Option<Output>,
    use_shared:bool,
    use_local:bool,
    trace:Option<stage_trace::Trace>,
    tile:(u32,u32),
}
impl Renderer {
    pub fn new(device:&ID3D11Device)->Result<Self,String>{
        Self::with_tile(device,b"main\0",(16,8))
    }
    fn with_tile(device:&ID3D11Device,entry:&[u8],tile:(u32,u32))->Result<Self,String>{
        Self::with_source(device,HLSL,entry,tile)
    }
    fn with_source(device:&ID3D11Device,source:&str,entry:&[u8],tile:(u32,u32))->Result<Self,String>{
        let device:ID3D11Device3=device.cast().map_err(|e|e.to_string())?;
        let precompiled:Option<&[u8]>=if source==HLSL && std::env::var("HYPERMEDIA_TEST_PRECOMPILED_VIDEO_SHADERS").as_deref()!=Ok("0") {
            match entry {
                b"main\0"=>Some(include_bytes!("exact_main.cso")),
                b"native_one_to_one\0"=>Some(include_bytes!("exact_native_one_to_one.cso")),
                _=>None,
            }
        } else {None};
        let (mut blob,mut errors):(Option<ID3DBlob>,Option<ID3DBlob>)=(None,None);
        if precompiled.is_none(){
        // SAFETY: HLSL bytes are static; compiler outputs and string arguments are valid.
        if let Err(e)=unsafe{D3DCompile(source.as_ptr().cast(),source.len(),PCSTR::null(),None,None,
            PCSTR(entry.as_ptr()),PCSTR(b"cs_5_0\0".as_ptr()),
            D3DCOMPILE_IEEE_STRICTNESS|D3DCOMPILE_ENABLE_STRICTNESS|D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,&mut blob,Some(&mut errors))} {
            let mut msg=e.to_string();
            if let Some(x)=errors {
                // SAFETY: live compiler error blob for duration of copy.
                msg+=&String::from_utf8_lossy(unsafe{std::slice::from_raw_parts(x.GetBufferPointer().cast(),x.GetBufferSize())});
            }
            return Err(msg)
        }
        }
        let bytes=if let Some(b)=precompiled{b}else{
            let b=blob.as_ref().ok_or("no compute blob")?;
            // SAFETY: blob remains live until after CreateComputeShader.
            unsafe{std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(),b.GetBufferSize())}
        };
        let mut cs=None;let mut constants=None;
        let cb=D3D11_BUFFER_DESC{ByteWidth:std::mem::size_of::<Params>() as u32,Usage:D3D11_USAGE_DEFAULT,
            BindFlags:D3D11_BIND_CONSTANT_BUFFER.0 as u32,..Default::default()};
        // SAFETY: blob owns compiled bytes; descriptor and owned output pointers are valid.
        unsafe{
            device.CreateComputeShader(bytes,None,Some(&mut cs)).map_err(|e|e.to_string())?;
            device.CreateBuffer(&cb,None,Some(&mut constants)).map_err(|e|e.to_string())?;
        }
        Ok(Self{device,cs:cs.ok_or("missing compute shader")?,constants:constants.ok_or("missing constants")?,reuse_constants: std::env::var("HYPERMEDIA_TEST_REUSE_RENDER_CONSTANTS").as_deref() == Ok("1"),prove_constant_uploads: std::env::var("HYPERMEDIA_TEST_COUNT_RENDER_CONSTANTS").as_deref() == Ok("1"),uploaded_params:None,output:None,use_shared:false,use_local:false,trace:None,tile})
    }
    #[cfg(test)]
    pub(super) fn native_identity_test(dev:&ID3D11Device)->Result<Self,String>{
        Self::with_tile(dev,b"native_one_to_one\0",(16,8))
    }
    pub(super) fn packed_test(dev:&ID3D11Device)->Result<Self,String>{
        let code=HLSL.replace("Texture2D<uint> Luma : register(t0);\r\nTexture2D<uint2> Chroma : register(t1);","Texture2D<uint> Luma : register(t0);\nTexture2D<uint2> Chroma : register(t1);");
        let code=code.replace("Texture2D<uint> Luma : register(t0);",r#"Texture2D<uint> Packed : register(t0);
uint component(uint x,uint y) {
   return (Packed.Load(int3(x/3,y,0))>>((x%3)*10))&1023;
}
uint2 packed_chroma(uint2 p) {
    uint packed_w,packed_rows;
    Packed.GetDimensions(packed_w,packed_rows);
    uint y=p.y+(packed_rows/3)*2;
    return uint2(component(p.x*2,y),component(p.x*2+1,y));
}"#)
        .replace("Texture2D<uint2> Chroma : register(t1);","")
        .replace("Luma.Load(int3(int2(p+crop.xy),0)) >> crop.z","component(p.x+crop.x,p.y+crop.y)")
        .replace("Chroma.Load(int3(int2(uvpos),0))>>crop.z","packed_chroma(uvpos)");
        if code.contains("Luma.Load")||code.contains("Chroma.Load"){return Err("packed shader source substitution failed".into())}
        if std::env::var_os("HYPERMEDIA_TEST_PACKED_PAIR_SHADER").as_deref()==Some(std::ffi::OsStr::new("1")){
            // Reuse a common packed word for neighboring samples if they share it.
            // All integer codes, conversions and floating arithmetic retain their order.
            let code=code.replace("uint2 packed_chroma(uint2 p) {",r#"uint2 component_pair(uint x,uint y) {
    uint shift=(x%3)*10;
    uint word=Packed.Load(int3(x/3,y,0));
    uint lo=(word>>shift)&1023;
    uint hi=shift==20 ? component(x+1,y) : ((word>>(shift+10))&1023);
    return uint2(lo,hi);
}
uint2 packed_chroma(uint2 p) {"#)
            .replace("uint y=p.y+(packed_rows/3)*2;","uint y=p.y+crop.w;")
            .replace("return uint2(component(p.x*2,y),component(p.x*2+1,y));","return component_pair(p.x*2,y);")
            .replace("precise float a=L(p), b=L(uint2(p1.x,p.y)), c=L(uint2(p.x,p1.y)), d=L(p1);",
            r#"uint2 row0=component_pair(p.x+crop.x,p.y+crop.y);
               uint2 row1=component_pair(p.x+crop.x,p1.y+crop.y);
               if(p1.x==p.x){row0.y=row0.x;row1.y=row1.x;}
               precise float a=float(row0.x)*ratios.z,b=float(row0.y)*ratios.z,c=float(row1.x)*ratios.z,d=float(row1.y)*ratios.z;"#);
            return Self::with_source(dev,&code,b"native_one_to_one\0",(16,8))
        }
        Self::with_source(dev,&code,b"main\0",(16,8))
    }
    pub(super) fn new_shared_packed(dev:&ID3D11Device)->Result<Self,String>{
        let mut p=Self::packed_test(dev)?;
        p.use_shared=true;
        p.trace=stage_trace::Trace::open(dev,"packed_compute");
        Ok(p)
    }
    pub fn new_shared(dev:&ID3D11Device)->Result<Self,String>{
        let (entry,tile):( &[u8],(u32,u32))=match std::env::var("HYPERMEDIA_GPU_COMPUTE_TILE").as_deref(){
            Ok("8x8")=>(b"tile8x8\0",(8,8)),
            Ok("32x4")=>(b"tile32x4\0",(32,4)),
            Ok("32x8")=>(b"tile32x8\0",(32,8)),
            _ if std::env::var("HYPERMEDIA_TEST_IDENTITY_SHADER").as_deref()==Ok("1")=>(b"native_one_to_one\0",(16,8)), _=>(b"main\0",(16,8)),
        };
        let mut r=Self::with_tile(dev,entry,tile)?;r.use_shared=true;r.trace=stage_trace::Trace::open(dev,"compute");Ok(r)
    }
    pub fn new_local(dev:&ID3D11Device)->Result<Self,String>{let mut r=Self::new_shared(dev)?;r.use_local=true;Ok(r)}
    pub(super) fn new_local_packed(dev:&ID3D11Device)->Result<Self,String>{let mut r=Self::new_shared_packed(dev)?;r.use_local=true;Ok(r)}
    pub fn release_output(&mut self){self.output=None;}
    pub fn is_available(&self)->bool{
        self.output.as_ref().and_then(|o|o.shared.as_ref()).is_none_or(|(token,_,_)|token.resource.strong_count()==1)
    }
    pub(super) fn output_bytes(&self)->Option<u64>{
        self.output.as_ref().map(|o|u64::from(o.size.0)*u64::from(o.size.1)*4)
    }
    pub fn token(&self)->Option<VideoSurface>{
        self.output.as_ref()?.shared.as_ref().and_then(|(t,_,sent)|sent.then(||t.clone()))
    }
    fn srv(&self,tex:&ID3D11Texture2D,plane:u32,format:DXGI_FORMAT)->Result<ID3D11ShaderResourceView,String>{
        let d=D3D11_SHADER_RESOURCE_VIEW_DESC1{Format:format,ViewDimension:D3D_SRV_DIMENSION_TEXTURE2D,
            Anonymous:D3D11_SHADER_RESOURCE_VIEW_DESC1_0{Texture2D:D3D11_TEX2D_SRV1{MostDetailedMip:0,MipLevels:1,PlaneSlice:plane}}};
        let mut view=None;
        // SAFETY: descriptor selects a valid P010 plane, output pointer owns the new view.
        unsafe{self.device.CreateShaderResourceView1(tex,Some(&d),Some(&mut view))}
            .map_err(|e|format!("P010 plane {plane}: {e}"))?;
        view.ok_or("missing P010 SRV")?.cast().map_err(|e|e.to_string())
    }
    pub(super) fn history_views(&self,tex:&ID3D11Texture2D)->Result<HistoryViews,String>{
        let mut desc=D3D11_TEXTURE2D_DESC::default();
        // SAFETY: only reads the descriptor of a live owned texture.
        unsafe { tex.GetDesc(&mut desc) };
        let (y,uv)=match desc.Format {
            DXGI_FORMAT_P010=>(DXGI_FORMAT_R16_UINT,DXGI_FORMAT_R16G16_UINT),
            DXGI_FORMAT_NV12=>(DXGI_FORMAT_R8_UINT,DXGI_FORMAT_R8G8_UINT),
            _=>return Err("unexpected native history plane format".into()),
        };
        Ok([Some(self.srv(tex,0,y)?),Some(self.srv(tex,1,uv)?)])
    }
    pub fn go(&mut self,ctx:&ID3D11DeviceContext,tex:&ID3D11Texture2D,g:&Geometry,w:u32,h:u32,read:bool)->Result<Vec<u8>,String>{
        self.go_with_history_views(ctx,tex,g,w,h,read,None)
    }
    pub(super) fn go_with_history_views(&mut self,ctx:&ID3D11DeviceContext,tex:&ID3D11Texture2D,
        g:&Geometry,w:u32,h:u32,read:bool,cached:Option<&HistoryViews>)->Result<Vec<u8>,String>{
        let mut desc=D3D11_TEXTURE2D_DESC::default();
        // SAFETY: synchronous descriptor query on live texture.
        unsafe{tex.GetDesc(&mut desc)};
        self.go_with_desc(ctx,tex,&desc,g,w,h,read,cached)
    }
    pub(super) fn go_packed(&mut self,ctx:&ID3D11DeviceContext,tex:&ID3D11Texture2D,source_desc:&D3D11_TEXTURE2D_DESC,
        g:&Geometry,w:u32,h:u32,read:bool,views:&HistoryViews)->Result<Vec<u8>,String>{
        self.go_with_desc(ctx,tex,source_desc,g,w,h,read,Some(views))
    }
    fn go_with_desc(&mut self,ctx:&ID3D11DeviceContext,tex:&ID3D11Texture2D,desc:&D3D11_TEXTURE2D_DESC,
        g:&Geometry,w:u32,h:u32,read:bool,cached:Option<&HistoryViews>)->Result<Vec<u8>,String>{
        let (x,y,fw,fh)=g.crop;
        // Narrow probe eligibility, 4:2:0 even crop with bounded dimensions. No HDR presentation claim.
        if !matches!(g.bits,8|10)||x%2!=0||y%2!=0||fw%2!=0||fh%2!=0||w==0||h==0||w>4096||h>2304 {return Err("unsupported probe geometry".into())}
        let (expected,max,shift,unit)=if g.bits==10 {(DXGI_FORMAT_P010,1023.0f32,6,4.0f32/1023.0)}
            else {(DXGI_FORMAT_NV12,255.0f32,0,1.0f32/255.0)};
        if desc.Format!=expected||fw==0||fh==0||x.checked_add(fw).is_none_or(|v|v>desc.Width)||y.checked_add(fh).is_none_or(|v|v>desc.Height){
            return Err("crop outside native P010 texture".into());
        }
        let (kr,kb)=match g.color.matrix{Matrix::Bt601=>Matrix::Bt601.kr_kb(),Matrix::Bt709=>Matrix::Bt709.kr_kb(),Matrix::Bt2020Ncl=>Matrix::Bt2020Ncl.kr_kb()};
        let kg=1.0-kr-kb;
        let levels=match g.color.range{
            Range::Limited=>[16.0*unit,1.0/(219.0*unit),128.0*unit,1.0/(224.0*unit)],
            Range::Full=>[0.0,1.0,128.0*unit,1.0],
        };
        let params=Params{shape:[fw,fh,w,h],crop:[x,y,shift,desc.Height],ratios:[fw as f32/w as f32,fh as f32/h as f32,1.0/max,0.0],
            levels,coeffs:[2.0*(1.0-kb),-2.0*kb*(1.0-kb)/kg,-2.0*kr*(1.0-kr)/kg,2.0*(1.0-kr)]};
        if self.output.as_ref().is_none_or(|o|o.size!=(w,h)){
            let d=D3D11_TEXTURE2D_DESC{Width:w,Height:h,MipLevels:1,ArraySize:1,Format:DXGI_FORMAT_R32_UINT,
                SampleDesc:DXGI_SAMPLE_DESC{Count:1,Quality:0},Usage:D3D11_USAGE_DEFAULT,
                BindFlags:(D3D11_BIND_UNORDERED_ACCESS.0|D3D11_BIND_SHADER_RESOURCE.0) as u32, MiscFlags:if self.use_shared&&!self.use_local{(D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0|D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0) as u32}else{0},..Default::default()};
            let staging_d=D3D11_TEXTURE2D_DESC{Usage:D3D11_USAGE_STAGING,BindFlags:0,MiscFlags:0,CPUAccessFlags:D3D11_CPU_ACCESS_READ.0 as u32,..d};
            let (mut dest,mut staging,mut uav)=(None,None,None);
            // SAFETY: typed uint output and matching readback desc; all out pointers are owned.
            unsafe{
                self.device.CreateTexture2D(&d,None,Some(&mut dest)).map_err(|e|e.to_string())?;
                if !self.use_shared&&read{self.device.CreateTexture2D(&staging_d,None,Some(&mut staging)).map_err(|e|e.to_string())?;}
                self.device.CreateUnorderedAccessView(dest.as_ref().ok_or("no compute target")?,None,Some(&mut uav)).map_err(|e|e.to_string())?;
            }
                        let target=dest.ok_or("no compute image")?;
            let shared=if self.use_shared{
                let dx:IDXGIDevice=self.device.cast().map_err(|e|e.to_string())?;
                let a:IDXGIAdapter1=unsafe{dx.GetAdapter()}.and_then(|a|a.cast()).map_err(|e|e.to_string())?;
                let l=unsafe{a.GetDesc1()}.map_err(|e|e.to_string())?.AdapterLuid;
                let (resource,mutex)=if self.use_local{
                    crate::diagnostics::count("video.native_local_output_allocated",1);
                    (crate::VideoSurfaceResource::Local(Arc::new(target.clone())),None)
                }else{
                    let resource:IDXGIResource1=target.cast().map_err(|e|e.to_string())?;
                    let mutex:IDXGIKeyedMutex=target.cast().map_err(|e|e.to_string())?;
                    let handle=unsafe{resource.CreateSharedHandle(None,DXGI_SHARED_RESOURCE_READ.0|DXGI_SHARED_RESOURCE_WRITE.0,PCWSTR::null())}.map_err(|e|e.to_string())?;
                    (crate::VideoSurfaceResource::Shared(Arc::new(unsafe{OwnedHandle::from_raw_handle(handle.0)})),Some(mutex))
                };
                let token=VideoSurface{resource,width:w,height:h,adapter:(l.HighPart,l.LowPart),ready_key:1,pts:filmcraft_time::Tick::ZERO,native_planes:None};
                Some((token,mutex,false))
            }else{None};
            self.output=Some(Output{size:(w,h),target,staging,uav:uav.ok_or("no UAV")?,shared});
        }

        let transient;
        let views=match cached{
            Some(views)=>views,
            None=>{transient=self.history_views(tex)?;&transient},
        };
        let o=self.output.as_mut().unwrap();
        if let Some((token,mutex,sent))=&o.shared{
            if read||token.resource.strong_count()!=1{return Err("producer output still referenced".into());}
            // SAFETY: UI no longer owns a live reference to this slot. Explicitly require S_OK;
            // never publish after a timeout or failed ownership.
            if let Some(mutex)=mutex {let hr=unsafe{(Interface::vtable(mutex).AcquireSync)(Interface::as_raw(mutex),if *sent{1}else{0},0)};
            if hr.0!=0{return Err(format!("producer acquire failed {:#x}",hr.0));}}
        }
        let unordered=[Some(o.uav.clone())];
        let mut mapped=D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: same device immediate context is serialized by caller. Valid inline constant bytes
        // and live bindings; UAV and source SRVs are unbound before readback or texture reuse.
        unsafe{
            // Each renderer owns this buffer; all parameter changes, including
            // resize and color range, still upload before the next dispatch.
            if !self.reuse_constants || self.uploaded_params != Some(params) {
                ctx.UpdateSubresource(&self.constants,0,None,(&params as *const Params).cast::<c_void>(),0,0);
                self.uploaded_params = Some(params);
                if self.prove_constant_uploads { crate::diagnostics::count("video.native_constant_uploads",1); }
            }
            ctx.CSSetShader(&self.cs,None);ctx.CSSetConstantBuffers(0,Some(&[Some(self.constants.clone())]));
            ctx.CSSetShaderResources(0,Some(views));
            ctx.CSSetUnorderedAccessViews(0,1,Some(unordered.as_ptr()),None);
            let measure=self.trace.as_mut().is_some_and(|trace| trace.begin(ctx,w,h));
            ctx.Dispatch(w.div_ceil(self.tile.0),h.div_ceil(self.tile.1),1);
            if measure && let Some(trace)=self.trace.as_mut(){trace.end(ctx);}
            ctx.CSSetUnorderedAccessViews(0,1,Some([None].as_ptr()),None);
            ctx.CSSetShaderResources(0,Some(&[None,None]));
            if let Some((_,mutex,sent))=&mut o.shared {
                if let Some(mutex)=mutex{ctx.Flush();mutex.ReleaseSync(1).map_err(|e|e.to_string())?;}*sent=true;
                return Ok(Vec::new())
            }
            if !read {return Ok(Vec::new())}
            let staging=o.staging.as_ref().ok_or("no staging")?;
            ctx.CopyResource(staging,&o.target);
            ctx.Map(staging,0,D3D11_MAP_READ,0,Some(&mut mapped)).map_err(|e|e.to_string())?;
        }
        let bytes=(|| {
            let row=w as usize*4;let stride=mapped.RowPitch as usize;
            if mapped.pData.is_null()||stride<row{return Err("invalid compute readback pitch".into())}
            let mut out=Vec::with_capacity(row*h as usize);
            for y in 0..h as usize {
                // SAFETY: successfully mapped staging image, valid row leads and row width.
                let view=unsafe{std::slice::from_raw_parts(mapped.pData.cast::<u8>().add(y*stride),row)};
                out.extend_from_slice(view);
            }
            Ok(out)
        })();
        // SAFETY: mapping succeeded and no staging slice is returned.
        unsafe{ctx.Unmap(o.staging.as_ref().unwrap(),0)}
        bytes
    }
}



