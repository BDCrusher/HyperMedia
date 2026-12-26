
use crate::{Frame,Media};
use filmcraft_time::Tick;
use std::sync::Arc;

/// A snapshot of exactly the picture the video view selected for export.
/// Materialize only on the export worker. Merely opening the menu or rendering
/// a native video must not start a second decoder.
#[derive(Clone)]
pub enum FrameCapture {
    Materialized(Arc<Frame>),
    Indexed { source: Media, pts: Tick },
}
impl FrameCapture {
    pub fn resolve(self)->std::io::Result<Arc<Frame>>{
        match self {
            Self::Materialized(frame)=>Ok(frame),
            Self::Indexed{source,pts}=>{
                let frame=source.exact_export_frame_at(pts).map_err(|e|
                    std::io::Error::other(format!("could not read the selected frame: {e}")))?;
                if frame.indexed_pts!=Some(pts){
                    return Err(std::io::Error::other("the selected video timestamp is no longer available"));
                }
                Ok(Arc::new(frame))
            }
        }
    }
}

#[cfg(windows)]
use std::os::windows::io::OwnedHandle;

/// Renderer lease. The producer must not recycle its texture until every lease is gone.
/// GPUI borrows this handle but does not own the decoder or the player's clock.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NativeVideoPlanes {
    pub source_width:u32,
    pub source_height:u32,
    pub bits:u32,
    pub packed:bool,
    pub visible_width:u32,
    pub visible_height:u32,
    pub levels:[f32;4],
    pub coeffs:[f32;4],
}
#[cfg(windows)]
#[derive(Clone, Debug)]
pub enum VideoSurfaceResource {
    Shared(Arc<OwnedHandle>),
    Local(Arc<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>),
}
#[cfg(windows)]
impl VideoSurfaceResource {
    pub fn same(&self,other:&Self)->bool{match(self,other){(Self::Shared(a),Self::Shared(b))=>Arc::ptr_eq(a,b),(Self::Local(a),Self::Local(b))=>Arc::ptr_eq(a,b),_=>false}}
    pub fn strong_count(&self)->usize{match self{Self::Shared(a)=>Arc::strong_count(a),Self::Local(a)=>Arc::strong_count(a)}}
}
#[cfg(windows)]
#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub struct VideoSurface {
    pub resource: VideoSurfaceResource,
    pub adapter: (i32,u32),
    pub ready_key: u64,
    pub width: u32,
    pub height: u32,
    pub pts: Tick,
    pub native_planes: Option<NativeVideoPlanes>,
}
#[cfg(windows)]
impl VideoSurface {
    fn bytes(&self) -> Option<usize> {
        if self.width==0 || self.height==0 || self.width>8192 || self.height>8192 {
            return None;
        }
        (self.width as usize).checked_mul(self.height as usize)?.checked_mul(4)
    }
}

#[derive(Clone, Debug)]
pub enum PresentationFrame {
    Cpu(Arc<Frame>),
    #[cfg(windows)]
    Surface(VideoSurface),
}

#[derive(Clone, Debug)]
pub struct Presentation {
    /// Current requested seek generation may be newer than the held image.
    /// A renderer must not report a held older image as completing that newer seek.
    pub generation: u64,
    pub frame: PresentationFrame,
}

impl PresentationFrame {
    pub(super) fn pts(&self) -> f64 {
        match self {
            Self::Cpu(f)=>f.pts,
            #[cfg(windows)]
            Self::Surface(f)=>f.pts.seconds(),
        }
    }
    pub(super) fn exact(&self) -> Option<Tick> {
        match self {
            Self::Cpu(f)=>f.indexed_pts,
            #[cfg(windows)]
            Self::Surface(f)=>Some(f.pts),
        }
    }
    pub(super) fn bytes(&self) -> usize {
        match self {
            Self::Cpu(f)=>super::player::frame_bytes(f),
            #[cfg(windows)]
            Self::Surface(f)=>f.bytes().unwrap_or(usize::MAX),
        }
    }
    pub(super) fn same(&self, other:&Self) -> bool {
        match (self,other) {
            (Self::Cpu(a),Self::Cpu(b))=>Arc::ptr_eq(a,b),
            #[cfg(windows)]
            (Self::Surface(a),Self::Surface(b))=>a.ready_key==b.ready_key && a.pts==b.pts && a.resource.same(&b.resource),
            #[cfg(windows)]
            _=>false,
        }
    }
}

#[cfg(windows)]
pub trait VideoSurfaceSource {
    /// Exact heap bytes of the source's decode-order index, not GPU allocations.
    fn diagnostic_index_heap_bytes(&self)->usize{0}
    /// Exact requested PTS in the file's presentation index. Return None to permanently fall back;
    /// drop this producer before starting CPU work so two decoders do not run concurrently.
    fn surface(&mut self, pts:Tick, generation:u64)->Option<VideoSurface>;
}

#[cfg(windows)]
pub(super) fn try_surface(
    source:&mut Option<Box<dyn VideoSurfaceSource>>,
    expected:Option<Tick>,
    generation:u64,
)->Option<PresentationFrame> {
    let answer=expected.and_then(|pts| {
        let frame=source.as_mut()?.surface(pts,generation)?;
        (frame.pts==pts && frame.bytes().is_some()).then_some(PresentationFrame::Surface(frame))
    });
    if answer.is_none(){*source=None;}
    answer
}

#[cfg(all(test,windows))]
mod tests {
    use super::*;
    use std::sync::Mutex;
    struct Probe{
        handle:Arc<OwnedHandle>,
        calls:Arc<Mutex<Vec<(Tick,u64)>>>,
        delta:i64,
        width:u32,
    }
    impl VideoSurfaceSource for Probe{
        fn surface(&mut self, pts:Tick,g:u64)->Option<VideoSurface>{
            self.calls.lock().unwrap().push((pts,g));
            Some(VideoSurface{resource:VideoSurfaceResource::Shared(self.handle.clone()),adapter:(0,1),ready_key:g,width:self.width,height:648,pts:Tick(pts.0+self.delta),native_planes:None})
        }
    }
    #[test]
    fn capture_resolves_exact_vfr_frame_and_refuses_a_neighbor(){
        let dir=std::env::temp_dir().join(format!("hypermedia-point-capture-{}",std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path=dir.join("variable.mp4");
        std::fs::write(&path,include_bytes!("../fixtures/vfr-b-frames.mp4")).unwrap();
        let source=crate::open(&path).unwrap();
        let pts=Tick::from_seconds_f64(0.160);
        let snapshot=FrameCapture::Indexed{source:source.clone(),pts}.resolve().unwrap();
        assert_eq!(snapshot.indexed_pts,Some(pts));
        let crate::Planes::Yuv8{planes,..}=&snapshot.planes else{panic!("expected raw decoded pixels")};
        assert!(planes[0][0].abs_diff(182)<=3);
        assert!(FrameCapture::Indexed{source,pts:Tick(pts.0+1)}.resolve().is_err());
        let _=std::fs::remove_file(&path);
        let _=std::fs::remove_dir(&dir);
    }
    #[test]
    fn exact_surface_or_permanent_cpu_fallback(){
        let f=std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        let handle=Arc::new(OwnedHandle::from(f));
        for (delta,width,accept) in [(0,1152,true),(1,1152,false),(0,0,false),(0,9000,false)]{
            let calls=Arc::new(Mutex::new(Vec::new()));
            let mut source=Some(Box::new(Probe{handle:handle.clone(),calls:calls.clone(),delta,width}) as Box<dyn VideoSurfaceSource>);
            let frame=try_surface(&mut source,Some(Tick(99)),3);
            assert_eq!(frame.is_some(),accept);
            assert_eq!(source.is_some(),accept);
            assert_eq!(*calls.lock().unwrap(),vec![(Tick(99),3)]);
            if !accept{
                assert!(try_surface(&mut source,Some(Tick(99)),4).is_none());
                assert_eq!(calls.lock().unwrap().len(),1);
            }
        }
    }
}



