//! Small, local-only JPEG previews for interactive browsing. Originals remain on disk.
use super::*;
use rf_win::look::decode::{Decoded, decode_jpeg_view_preview};
use std::{
    fs::Metadata,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime},
};

const MAX_SIDE: u32 = 1920;
const PREFETCH_PAUSE: Duration = Duration::from_millis(20);
const CACHE_BYTES: usize = 2 * MAX_SIDE as usize * MAX_SIDE as usize * 4;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    bytes: u64,
    time: SystemTime,
}
fn stamp(meta: &Metadata) -> Option<Stamp> {
    Some(Stamp {
        bytes: meta.len(),
        time: meta.modified().ok()?,
    })
}

pub(super) fn eligible(path: &Path) -> bool {
    path.is_absolute()
        && !crate::look::stream::is_network(path)
        && path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("jpg") || s.eq_ignore_ascii_case("jpeg"))
}

#[derive(Clone)]
pub(super) struct Preview {
    path: PathBuf,
    stamp: Stamp,
    image: Arc<RenderImage>,
    width: u32,
    height: u32,
    byte_cost: usize,
    exif: Vec<(String, String)>,
    color: photo_metadata::PhotoColor,
    motion: bool,
}

impl Preview {
    pub(super) fn decode(path: &Path, meta: &Metadata) -> Option<Self> {
        if !eligible(path) {
            return None;
        }
        let expected = stamp(meta)?;
        let Decoded {
            mut frames,
            width,
            height,
            exif,
            ..
        } = decode_jpeg_view_preview(path, MAX_SIDE).ok()?;
        let (b, _) = frames.pop()?;
        let byte_cost = b.data.len();
        let frame = ::image::RgbaImage::from_raw(b.width, b.height, b.data)?;
        let image = Arc::new(RenderImage::new(vec![::image::Frame::new(frame)]));
        let color = photo_metadata::PhotoColor::read(path);
        let motion = photo_view::motion_photo_candidate(path);
        if stamp(&std::fs::metadata(path).ok()?)? != expected {
            return None;
        }
        Some(Self {
            path: path.to_owned(),
            stamp: expected,
            image,
            width,
            height,
            byte_cost,
            exif,
            color,
            motion,
        })
    }
}

pub(super) struct Still {
    path: PathBuf,
    stamp: Stamp,
    pub(super) decoded: Decoded,
    pub(super) sizes: Vec<(u32,u32)>,
    pub(super) color: photo_metadata::PhotoColor,
    pub(super) motion: bool,
    cost: usize,
}
impl Still {
    fn eligible(path:&Path)->bool {
        path.is_absolute() && !crate::look::stream::is_network(path)
            && path.extension().and_then(|s|s.to_str()).is_some_and(|s|matches!(s.to_ascii_lowercase().as_str(),"png"|"bmp"|"webp"|"tif"|"tiff"|"ico"|"qoi"))
    }
    fn decode(path:&Path,meta:&Metadata)->Option<Self>{
        if !Self::eligible(path) || rf_player::available_memory()<(2<<30){return None;}
        let expected=stamp(meta)?;
        // Follow the same still decode path; never replace an animated stream.
        if photo_animation::open(path,1920).is_some(){return None;}
        let(decoded,sizes)=rf_win::look::decode::decode_picture_with_page_sizes(path,4096).ok()?;
        if decoded.frames.len()!=1{return None;}
        let cost=decoded.frames[0].0.data.len();
        let color=photo_metadata::PhotoColor::read(path);
        let motion=photo_view::motion_photo_candidate(path);
        if stamp(&std::fs::metadata(path).ok()?)?!=expected{return None;}
        Some(Self{path:path.to_owned(),stamp:expected,decoded,sizes,color,motion,cost})
    }
}
enum Prefetched { Jpeg(Preview), Still(Still) }

#[derive(Default)]
pub(super) struct JpegBrowsing {
    cache: Vec<Preview>,
    stills: Vec<Still>,
    high: bool,
    visible: Option<Preview>,
    prefetch: Option<Task<()>>,
    detail: Option<Task<()>>,
    neighbors: Vec<PathBuf>,
    requested: bool,
    generation: u64,
}

impl JpegBrowsing {
    pub(super) fn detail_pending(&self) -> bool {
        self.detail.is_some()
    }
    pub(super) fn displays_jpeg(&self) -> bool {
        self.visible.is_some()
    }
    pub(super) fn generation(&self) -> u64 {
        self.generation
    }
    fn retain(&mut self) {
        self.cache.retain(|v| self.neighbors.contains(&v.path));
        let limit=if self.high{8}else{2};
        let budget=if self.high{CACHE_BYTES.saturating_mul(4)}else{CACHE_BYTES};
        self.stills.retain(|v|self.high && self.neighbors.contains(&v.path));
        while self.stills.len()>8 || self.stills.iter().map(|s|s.cost).sum::<usize>()>budget.saturating_mul(3){self.stills.remove(0);}
        while self.cache.len() > limit
            || self.cache.iter().map(|p| p.byte_cost).sum::<usize>() > budget
        {
            self.cache.remove(0);
        }
    }
    fn put(&mut self, v: Preview) {
        self.cache.retain(|p| p.path != v.path);
        self.cache.push(v);
        self.retain();
    }
    pub(super) fn begin(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.prefetch = None;
        self.detail = None;
        self.requested = false;
        self.neighbors.clear();
        // The caller keeps the old preview and uses it only if it is a neighbor
        // in the new gallery. Never carry full-resolution tiles between photos.
        if let Some(before) = self.visible.take() {
            self.cache.retain(|p| p.path != before.path);
            self.cache.push(before);
        }
    }
    pub(super) fn take_still(&mut self,path:&Path)->Option<(Still,Metadata)>{let i=self.stills.iter().position(|s|s.path==path)?;let cached=self.stills.remove(i);let meta=std::fs::metadata(path).ok()?;(stamp(&meta)?==cached.stamp).then_some((cached,meta))}
    pub(super) fn take(&mut self, path: &Path) -> Option<Preview> {
        let i = self.cache.iter().position(|p| p.path == path)?;
        let cached = self.cache.remove(i);
        (stamp(&std::fs::metadata(path).ok()?)? == cached.stamp).then_some(cached)
    }
    pub(super) fn clear(&mut self) {
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }
    pub(super) fn forget(&mut self, path: &Path) {
        self.cache.retain(|p| p.path != path);
        self.stills.retain(|p|p.path!=path);
        if self.visible.as_ref().is_some_and(|p| p.path == path) {
            self.visible = None;
        }
    }
}

static PREFETCH_BUSY: AtomicBool = AtomicBool::new(false);
struct ReleasePrefetch;
impl Drop for ReleasePrefetch {
    fn drop(&mut self) {
        PREFETCH_BUSY.store(false, Ordering::Release);
    }
}

impl MediaApp {
    pub(super) fn accept_jpeg_preview(&mut self, preview: Preview, cx: &mut Context<Self>) {
        if !self
            .photo
            .as_ref()
            .is_some_and(|(path, _)| path == &preview.path)
        {
            return;
        }
        let path = preview.path.clone();
        self.photo_view.metadata = Some((preview.width, preview.height, Some(preview.stamp.bytes)));
        self.photo_view.set_modified(Some(preview.stamp.time));
        self.photo_view.color = Some(preview.color.clone());
        self.photo_view.exif = preview.exif.clone();
        self.photo_view.frames = 1;
        self.photo_view.motion_candidate = preview.motion;
        self.photo = Some((path.clone(), Photo::Ready(preview.image.clone())));
        self.jpeg_browsing.visible = Some(preview);
        self.remember_photo_folder(&path);
        self.remember(&path);
        if self.missing_format.as_ref() == Some(&path) {
            self.missing_format = None;
        }
        self.prefetch_jpeg_neighbors(cx);
        cx.notify();
    }

    pub(super) fn prefetch_jpeg_neighbors(&mut self, cx: &mut Context<Self>) {
        let Some((path, Photo::Ready(_))) = &self.photo else {
            return;
        };
        let high=self.player_settings.high_resources();
        self.jpeg_browsing.high=high;
        let radius=if high{4}else{1};
        let mut neighbors=Vec::new();
        for forward in [true,false]{
            let mut cursor=path.clone();
            for _ in 0..radius{
                let Some(next)=self.adjacent_photo(&cursor,forward)else{break};
                if next==*path || next==cursor{break;}
                cursor=next.clone();
                if (eligible(&next) || high && Still::eligible(&next)) && !neighbors.contains(&next){neighbors.push(next);}
            }
        }
        if self.jpeg_browsing.neighbors == neighbors && self.jpeg_browsing.prefetch.is_some() {
            return;
        }
        self.jpeg_browsing.neighbors = neighbors.clone();
        self.jpeg_browsing.retain();
        let jobs = neighbors
            .into_iter()
            .filter(|path| !self.jpeg_browsing.cache.iter().any(|p| &p.path == path) && !self.jpeg_browsing.stills.iter().any(|p|&p.path==path))
            .collect::<Vec<_>>();
        if jobs.is_empty() {
            self.jpeg_browsing.prefetch = None;
            return;
        }
        let generation = self.jpeg_browsing.generation;
        self.jpeg_browsing.prefetch = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREFETCH_PAUSE).await;
            for path in jobs {
                let mut attempts = 0;
                loop {
                    let active = matches!(
                        this.update(cx, |a, _| a.jpeg_browsing.generation == generation
                            && a.jpeg_browsing.neighbors.contains(&path)),
                        Ok(true)
                    );
                    if !active {
                        return;
                    }
                    let requested = path.clone();
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            if PREFETCH_BUSY
                                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                                .is_err()
                            {
                                return Err(());
                            }
                            let _guard = ReleasePrefetch;
                            Ok(std::fs::metadata(&requested).ok().and_then(|meta| {
                                if eligible(&requested){Preview::decode(&requested,&meta).map(Prefetched::Jpeg)}
                                else if high{Still::decode(&requested,&meta).map(Prefetched::Still)}
                                else{None}
                            }))
                        })
                        .await;
                    match result {
                        Ok(value) => {
                            if let Some(v) = value {
                                let _ = this.update(cx, |app, _| {
                                    if app.jpeg_browsing.generation == generation {
                                        match v{Prefetched::Jpeg(v)=>app.jpeg_browsing.put(v),Prefetched::Still(v)=>{app.jpeg_browsing.stills.retain(|s|s.path!=v.path);app.jpeg_browsing.stills.push(v);app.jpeg_browsing.retain();}}
                                    }
                                });
                            }
                            break;
                        }
                        Err(()) if attempts < 4 => {
                            attempts += 1;
                            cx.background_executor().timer(PREFETCH_PAUSE).await;
                        }
                        Err(()) => break,
                    }
                }
            }
        }));
    }

    pub(super) fn request_jpeg_detail(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.jpeg_browsing;
        let Some(preview) = state.visible.as_ref() else {
            return;
        };
        if state.requested {
            return;
        }
        let (path, expected, w, h) = (
            preview.path.clone(),
            preview.stamp,
            preview.width,
            preview.height,
        );
        state.requested = true;
        let generation = state.generation;
        let source = path.clone();
        let job = cx.background_spawn(async move {
            let mut decoded = rf_win::look::decode::decode_picture(&source, w.max(h)).ok()?;
            let (frame, _) = decoded.frames.pop()?;
            if (frame.width, frame.height) != (w, h)
                || stamp(&std::fs::metadata(&source).ok()?)? != expected
            {
                return None;
            }
            let raster = ::image::RgbaImage::from_raw(frame.width, frame.height, frame.data)?;
            Some(Arc::new(RenderImage::new(vec![::image::Frame::new(
                raster,
            )])))
        });
        state.detail = Some(cx.spawn(async move |this, cx| {
            let detail = job.await;
            let _ = this.update(cx, |app, cx| {
                if app.jpeg_browsing.generation != generation {
                    return;
                }
                app.jpeg_browsing.detail = None;
                if let Some(image) = detail
                    && let Some((current, Photo::Ready(old))) = &mut app.photo
                    && current == &path
                {
                    cx.drop_image(std::mem::replace(old, image), None);
                    app.photo_view.reset_presentation(cx);
                }
                cx.notify();
            });
        }));
    }
}
