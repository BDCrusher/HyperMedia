//! Bounded nearest-neighbor tiles for the image viewer.
use super::*;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in crate::look::media) enum PhotoSampling {
    #[default]
    Smooth,
    Nearest,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DeviceRect {
    l: i32,
    t: i32,
    r: i32,
    b: i32,
}

impl DeviceRect {
    fn from_logical(bounds: Bounds<Pixels>, window: &Window) -> Self {
        let pixel = |v: Pixels| (f32::from(window.pixel_snap(v)) * window.scale_factor()).round() as i32;
        Self { l: pixel(bounds.left()), t: pixel(bounds.top()), r: pixel(bounds.right()), b: pixel(bounds.bottom()) }
    }

    fn logical(self, dpi: f32) -> Bounds<Pixels> {
        Bounds::from_corners(point(px(self.l as f32 / dpi), px(self.t as f32 / dpi)),
            point(px(self.r as f32 / dpi), px(self.b as f32 / dpi)))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Tile {
    id: usize,
    full: DeviceRect,
    visible: DeviceRect,
}

impl Tile {
    pub(super) fn for_view(source: &RenderImage, viewport: Bounds<Pixels>, image: Bounds<Pixels>, window: &Window) -> Option<Self> {
        let visible = DeviceRect::from_logical(viewport.intersect(&image), window);
        let full = DeviceRect::from_logical(image, window);
        let w = visible.r.checked_sub(visible.l)?;
        let h = visible.b.checked_sub(visible.t)?;
        // Render only the visible device pixels, never an offscreen enlarged image.
        // A 4K viewport fits; over-sized display surfaces keep the smooth fallback.
        if w <= 0 || h <= 0 || w > 8192 || h > 8192 || i64::from(w)*i64::from(h) > 8_400_000 {
            return None;
        }
        Some(Self { id: source.id.0, visible, full })
    }

    pub(super) fn bounds(self, dpi: f32) -> Bounds<Pixels> { self.visible.logical(dpi) }

    fn render(self, source: &RenderImage) -> Option<Arc<RenderImage>> {
        let size = source.size(0);
        let frame = nearest(source.as_bytes(0)?, size.width.0.try_into().ok()?, size.height.0.try_into().ok()?, self.full, self.visible)?;
        let (w,h) = (u32::try_from(self.visible.r - self.visible.l).ok()?, u32::try_from(self.visible.b - self.visible.t).ok()?);
        let buffer = image::RgbaImage::from_raw(w,h,frame)?;
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
    }
}

fn nearest(src: &[u8], sw: usize, sh: usize, full: DeviceRect, view: DeviceRect) -> Option<Vec<u8>> {
    let span_x = i64::from(full.r) - i64::from(full.l);
    let span_y = i64::from(full.b) - i64::from(full.t);
    let w = usize::try_from(i64::from(view.r)-i64::from(view.l)).ok()?;
    let h = usize::try_from(i64::from(view.b)-i64::from(view.t)).ok()?;
    if sw == 0 || sh == 0 || span_x <= 0 || span_y <= 0 || w == 0 || h == 0
        || src.len() != sw.checked_mul(sh)?.checked_mul(4)?
        || w.checked_mul(h)? > 8_400_000 {
        return None;
    }
    // Sample each screen-pixel center in a single source texel, including partial clipping.
    let coord = |x: i32, origin: i32, span: i64, n: usize| {
        let x = i64::from(x) - i64::from(origin);
        (((2*x+1) * n as i64).div_euclid(2*span)).clamp(0,n as i64-1) as usize
    };
    let xs = (view.l..view.r).map(|x| coord(x, full.l, span_x, sw)*4).collect::<Vec<_>>();
    let mut output = Vec::with_capacity(w*h*4);
    for y in view.t..view.b {
        let row = coord(y, full.t, span_y, sh)*sw*4;
        for x in &xs { let i = row + x; output.extend_from_slice(&src[i..i+4]); }
    }
    Some(output)
}

#[derive(Default)]
pub(super) struct Sampling {
    pub(super) mode: PhotoSampling,
    pub(super) pending: Option<Tile>,
    // Record failed rasterizations too so a stable paint never spins on them.
    pub(super) cache: Option<(Tile, Option<Arc<RenderImage>>)>,
}

impl MediaApp {
    pub(in crate::look::media) fn photo_sampling(&self) -> PhotoSampling { self.photo_view.sampling.mode }

    pub(super) fn set_photo_sampling(&mut self, mode: PhotoSampling, cx: &mut Context<Self>) {
        let s = &mut self.photo_view.sampling;
        s.mode = mode;
        s.clear(cx);
        cx.notify();
    }

    pub(super) fn request_photo_tile(&mut self, tile: Tile, picture: Arc<RenderImage>, cx: &mut Context<Self>) {
        let s = &mut self.photo_view.sampling;
        if s.mode != PhotoSampling::Nearest || s.pending.is_some() || s.cache.as_ref().is_some_and(|(key,_)| *key == tile) {
            return;
        }
        s.pending = Some(tile);
        let work = cx.background_spawn(async move { tile.render(&picture) });
        cx.spawn(async move |this,cx| {
            let rendered = work.await;
            let _ = this.update(cx, |this,cx| {
                let s = &mut this.photo_view.sampling;
                if s.pending != Some(tile) { return; }
                s.pending = None;
                if s.mode == PhotoSampling::Nearest {
                    if let Some((_,Some(old))) = s.cache.replace((tile,rendered)) { cx.drop_image(old,None); }
                }
                cx.notify();
            });
        }).detach();
    }
}

impl Sampling {
    pub(super) fn clear(&mut self, cx: &mut Context<MediaApp>) {
        // Keep the in-flight token to ensure only one rasterization is scheduled.
        if let Some((_,Some(old))) = self.cache.take() { cx.drop_image(old,None); }
    }
}

#[cfg(test)]
mod nearest_tests {
    use super::*;

    #[test]
    fn clipped_integer_zoom_keeps_source_texels() {
        let src: Vec<_> = [1,2,3,4].into_iter().flat_map(|v| [v,v,v,255]).collect();
        let full = DeviceRect { l: -2,t: -1,r: 4,b: 3 };
        let view = DeviceRect { l: 0,t: 0,r: 4,b: 3 };
        let output = nearest(&src,2,2,full,view).unwrap();
        assert_eq!(output.chunks_exact(4).map(|x| x[0]).collect::<Vec<_>>(), [1,2,2,2,3,4,4,4,3,4,4,4]);
    }

    #[test]
    fn minification_and_allocation_cap() {
        let rect = |r,b| DeviceRect { l:0,t:0,r,b };
        let pixels = [1,0,0,255,2,0,0,255,3,0,0,128,4,0,0,255];
        assert_eq!(nearest(&pixels,4,1,rect(2,1),rect(2,1)).unwrap(), [2,0,0,255,4,0,0,255]);
        assert!(nearest(&pixels,4,1,rect(4_000,3_000),rect(4_000,3_000)).is_none());
        assert!(nearest(&[],4,1,rect(2,1),rect(2,1)).is_none());
    }
}

