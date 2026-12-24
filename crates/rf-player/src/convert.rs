//! Kareyi istenen boyuta ölçekleyerek BGRA'ya çevirir (CPU, satırlar paralel). Parlaklık çift
//! doğrusal, renk en yakın örnekle; BT.601/709/2020, sınırlı/tam aralık, 8–16 bit.

use filmcraft_color::{Matrix, Range};
use rayon::prelude::*;

use crate::source::{Frame, Planes};

#[cfg(target_arch = "x86_64")]
#[path = "convert_avx2.rs"]
mod avx2;

fn use_avx2() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| std::is_x86_feature_detected!("avx2")
            && std::env::var_os("DIRECTLOOK_SCALAR_VIDEO_CONVERT").is_none())
    }
    #[cfg(not(target_arch = "x86_64"))]
    { false }
}

struct Coeffs {
    y_off: f32,
    y_scale: f32,
    c_off: f32,
    c_scale: f32,
    rv: f32,
    gu: f32,
    gv: f32,
    bu: f32,
}

fn coeffs(frame: &Frame, bits: u32) -> Coeffs {
    let (kr, kb) = match frame.color.matrix {
        Matrix::Bt601 => Matrix::Bt601.kr_kb(),
        Matrix::Bt709 => Matrix::Bt709.kr_kb(),
        Matrix::Bt2020Ncl => Matrix::Bt2020Ncl.kr_kb(),
    };
    let kg = 1.0 - kr - kb;
    let max = ((1u32 << bits.clamp(8, 16)) - 1) as f32;
    let unit = (1u32 << bits.clamp(8, 16).saturating_sub(8)) as f32 / max;
    let (y_off, y_scale, c_off, c_scale) = match frame.color.range {
        Range::Limited => (16.0 * unit, 1.0 / (219.0 * unit), 128.0 * unit, 1.0 / (224.0 * unit)),
        Range::Full => (0.0, 1.0, 128.0 * unit, 1.0),
    };
    Coeffs { y_off, y_scale, c_off, c_scale, rv: 2.0 * (1.0 - kr), gu: -2.0 * kb * (1.0 - kb) / kg, gv: -2.0 * kr * (1.0 - kr) / kg, bu: 2.0 * (1.0 - kb) }
}

#[inline]
fn u8c(v: f32) -> u8 {
    (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

/// Düzlemden normalleştirilmiş örnek okuyucu (boyutlar önceden doğrulanır).
trait Plane: Sync {
    #[cfg(target_arch = "x86_64")]
    const SAMPLE_BYTES: usize;
    #[cfg(target_arch = "x86_64")]
    fn raw_row(&self, start: usize) -> *const i32;
    #[cfg(target_arch = "x86_64")]
    fn normalization(&self) -> f32;
    fn len(&self) -> usize;
    fn at(&self, i: usize) -> f32;
}

struct P8<'a>(&'a [u8]);
struct P16<'a>(&'a [u16], f32);

impl Plane for P8<'_> {
    #[cfg(target_arch = "x86_64")]
    const SAMPLE_BYTES: usize = 1;
    #[cfg(target_arch = "x86_64")]
    fn raw_row(&self, start: usize) -> *const i32 { self.0.as_ptr().wrapping_add(start).cast() }
    #[cfg(target_arch = "x86_64")]
    fn normalization(&self) -> f32 { 1.0 / 255.0 }
    fn len(&self) -> usize {
        self.0.len()
    }
    #[inline(always)]
    fn at(&self, i: usize) -> f32 {
        // SAFETY: çağıran `i < len` olduğunu doğruladı
        unsafe { *self.0.get_unchecked(i) as f32 * (1.0 / 255.0) }
    }
}

impl Plane for P16<'_> {
    #[cfg(target_arch = "x86_64")]
    const SAMPLE_BYTES: usize = 2;
    #[cfg(target_arch = "x86_64")]
    fn raw_row(&self, start: usize) -> *const i32 { self.0.as_ptr().wrapping_add(start).cast() }
    #[cfg(target_arch = "x86_64")]
    fn normalization(&self) -> f32 { self.1 }
    fn len(&self) -> usize {
        self.0.len()
    }
    #[inline(always)]
    fn at(&self, i: usize) -> f32 {
        // SAFETY: çağıran `i < len` olduğunu doğruladı
        unsafe { *self.0.get_unchecked(i) as f32 * self.1 }
    }
}

struct Columns {
    scalar: Vec<(usize, usize, f32, usize)>,
    #[cfg(target_arch = "x86_64")]
    blocks: Vec<avx2::Block>,
}
type ColumnKey = (usize, u32, u32);
fn cached_columns(fw: usize, w: u32, sx: u32) -> std::sync::Arc<Columns> {
    use std::sync::{Arc, Mutex};
    static LAST: Mutex<Option<(ColumnKey, Arc<Columns>)>> = Mutex::new(None);
    let make = || {
        let cw = (fw + (1 << sx) - 1) >> sx;
        let kx = fw as f32 / w as f32;
        let scalar: Vec<_> = (0..w as usize).map(|ox| {
            let fx = ((ox as f32 + 0.5) * kx - 0.5).clamp(0.0, (fw - 1) as f32);
            let x0 = fx as usize;
            let cx = ((((ox as f32 + 0.5) * kx) as usize).min(fw - 1)) >> sx;
            (x0, (x0 + 1).min(fw - 1), fx - x0 as f32, cx.min(cw - 1))
        }).collect();
        #[cfg(target_arch = "x86_64")]
        let blocks = if fw <= 8192 { avx2::blocks(&scalar, fw, cw) } else { Vec::new() };
        Arc::new(Columns { scalar, #[cfg(target_arch = "x86_64")] blocks })
    };
    if w > 8192 { return make(); }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let key = (fw,w,sx);
    if let Some((old, cols)) = &*last && *old == key { return Arc::clone(cols); }
    let cols = make();
    *last = Some((key, Arc::clone(&cols)));
    cols
}

#[allow(clippy::too_many_arguments)]
fn yuv<P: Plane>(frame: &Frame, y: &P, u: &P, v: &P, shifts: (u32, u32), c: &Coeffs, w: u32, h: u32, vector: bool) -> Vec<u8> {
    let (fw, fh) = (frame.width as usize, frame.height as usize);
    let (sx, sy) = shifts;
    let (cw, ch) = ((fw + (1 << sx) - 1) >> sx, (fh + (1 << sy) - 1) >> sy);
    let mut out = vec![0u8; (w * h * 4) as usize];
    if fw == 0 || fh == 0 || y.len() < fw * fh || u.len() < cw * ch || v.len() < cw * ch {
        return out;
    }
    if !vector && (w as usize, h as usize) == (fw, fh) && fw <= 8192 && fh <= 8192 {
        // At identical sizes both interpolation weights are exactly zero;
        // row/column centers select the same luma and chroma samples.
        out.par_chunks_mut(fw * 4).enumerate().for_each(|(oy, row)| {
            let r = oy * fw;
            let cr = (oy >> sy) * cw;
            for (ox, px) in row.chunks_exact_mut(4).enumerate() {
                let luma = (y.at(r + ox) - c.y_off) * c.y_scale;
                let cb = (u.at(cr + (ox >> sx)) - c.c_off) * c.c_scale;
                let cr = (v.at(cr + (ox >> sx)) - c.c_off) * c.c_scale;
                px[0] = u8c(luma + c.bu * cb);
                px[1] = u8c(luma + c.gu * cb + c.gv * cr);
                px[2] = u8c(luma + c.rv * cr);
                px[3] = 255;
            }
        });
        return out;
    }
    let ky = fh as f32 / h as f32;
    // Cache only resolution-dependent sample positions, never frame data.
    let cols = cached_columns(fw, w, sx);
    out.par_chunks_mut((w * 4) as usize).enumerate().for_each(|(oy, row)| {
        let fy = ((oy as f32 + 0.5) * ky - 0.5).clamp(0.0, (fh - 1) as f32);
        let y0 = fy as usize;
        let (r0, r1) = (y0 * fw, (y0 + 1).min(fh - 1) * fw);
        let ty = fy - y0 as f32;
        let crow = (((((oy as f32 + 0.5) * ky) as usize).min(fh - 1)) >> sy).min(ch - 1) * cw;
        #[cfg(target_arch = "x86_64")]
        let count = if vector && !cols.blocks.is_empty() {
            // SAFETY: vector is set only after checking AVX2. Plane bounds were
            // checked above; cached gathers stay inside the selected rows.
            unsafe { avx2::row(row, &cols.blocks, y, u, v, r0, r1, crow, ty, c); }
            cols.blocks.len() * 8
        } else { 0 };
        #[cfg(not(target_arch = "x86_64"))]
        let count = 0;
        for (px, &(x0, x1, tx, cx)) in row[count * 4..].chunks_exact_mut(4).zip(&cols.scalar[count..]) {
            let top = y.at(r0 + x0) + (y.at(r0 + x1) - y.at(r0 + x0)) * tx;
            let bot = y.at(r1 + x0) + (y.at(r1 + x1) - y.at(r1 + x0)) * tx;
            let luma = (top + (bot - top) * ty - c.y_off) * c.y_scale;
            let cb = (u.at(crow + cx) - c.c_off) * c.c_scale;
            let cr = (v.at(crow + cx) - c.c_off) * c.c_scale;
            px[0] = u8c(luma + c.bu * cb);
            px[1] = u8c(luma + c.gu * cb + c.gv * cr);
            px[2] = u8c(luma + c.rv * cr);
            px[3] = 255;
        }
    });
    out
}

/// `frame`'i `w`×`h` BGRA'ya çevirir (en-boy oranını çağıran korur).
pub fn to_bgra(frame: &Frame, w: u32, h: u32) -> Vec<u8> {
    to_bgra_inner(frame, w, h, use_avx2())
}

fn to_bgra_inner(frame: &Frame, w: u32, h: u32, vector: bool) -> Vec<u8> {
    let (w, h) = (w.max(1), h.max(1));
    match &frame.planes {
        Planes::Yuv8 { planes, chroma, .. } => {
            let c = coeffs(frame, 8);
            yuv(frame, &P8(&planes[0]), &P8(&planes[1]), &P8(&planes[2]), chroma.shifts(), &c, w, h, vector)
        }
        Planes::Yuv16 { planes, chroma, bits, .. } => {
            let c = coeffs(frame, *bits);
            let k = 1.0 / ((1u32 << (*bits).clamp(8, 16)) - 1) as f32;
            yuv(frame, &P16(&planes[0], k), &P16(&planes[1], k), &P16(&planes[2], k), chroma.shifts(), &c, w, h, vector)
        }
        Planes::Rgba8(d) => rgba(frame, w, h, |i| [d[i] as f32 / 255.0, d[i + 1] as f32 / 255.0, d[i + 2] as f32 / 255.0]),
        Planes::RgbaF32(d) => rgba(frame, w, h, |i| {
            let a = d[i + 3].max(1e-5);
            [(d[i] / a).max(0.0).powf(1.0 / 2.2), (d[i + 1] / a).max(0.0).powf(1.0 / 2.2), (d[i + 2] / a).max(0.0).powf(1.0 / 2.2)]
        }),
    }
}

fn rgba(frame: &Frame, w: u32, h: u32, at: impl Fn(usize) -> [f32; 3] + Sync) -> Vec<u8> {
    let (fw, fh) = (frame.width as usize, frame.height as usize);
    let mut out = vec![0u8; (w * h * 4) as usize];
    out.par_chunks_mut((w * 4) as usize).enumerate().for_each(|(oy, row)| {
        let sy = (((oy as f32 + 0.5) * fh as f32 / h as f32) as usize).min(fh - 1);
        for ox in 0..w as usize {
            let sx = (((ox as f32 + 0.5) * fw as f32 / w as f32) as usize).min(fw - 1);
            let [r, g, b] = at((sy * fw + sx) * 4);
            let o = ox * 4;
            row[o] = u8c(b);
            row[o + 1] = u8c(g);
            row[o + 2] = u8c(r);
            row[o + 3] = 255;
        }
    });
    out
}

#[cfg(all(test, target_arch = "x86_64"))]
mod vector_parity {
    use super::*;
    use filmcraft_frame::Chroma;
    use std::sync::Arc;

    #[test]
    fn simd_matches_scalar_at_rows_edges_and_supported_depths() {
        assert!(std::is_x86_feature_detected!("avx2"), "run this parity test on an AVX2 machine");
        let mut rng = 0x92f4_b0cdu32;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            rng
        };
        let mut tested = 0;
        for chroma in [Chroma::C420, Chroma::C422, Chroma::C444] {
            let (sx, sy) = chroma.shifts();
            for (fw, fh) in [(1, 1), (7, 13), (33, 19), (64, 31), (321, 181)] {
                let cw = (fw + (1 << sx) - 1) >> sx;
                let ch = (fh + (1 << sy) - 1) >> sy;
                let size = [(fw * fh) as usize, (cw * ch) as usize, (cw * ch) as usize];
                for bits in [8u32, 10, 12, 16] {
                    let mut frame = Frame::yuv420_solid(fw, fh, 16, 128, 128);
                    let max = (1u32 << bits) - 1;
                    frame.planes = if bits == 8 {
                        Planes::Yuv8 {
                            planes: size.map(|n| Arc::new((0..n).map(|_| next() as u8).collect())),
                            chroma, alpha: None,
                        }
                    } else {
                        Planes::Yuv16 {
                            planes: size.map(|n| Arc::new((0..n).map(|_| (next() & max) as u16).collect())),
                            chroma, bits, alpha: None,
                        }
                    };
                    for (w, h) in [(1, 1), (fw, fh), (fw / 2 + 1, fh / 2 + 1), (fw * 2 + 3, fh * 2 + 3)] {
                        for (matrix, range) in [(Matrix::Bt601, Range::Limited), (Matrix::Bt709, Range::Full), (Matrix::Bt2020Ncl, Range::Limited)] {
                            frame.color.matrix = matrix;
                            frame.color.range = range;
                            let a = to_bgra_inner(&frame, w, h, false);
                            let b = to_bgra_inner(&frame, w, h, true);
                            assert_eq!(a.len(), b.len());
                            let err = a.iter().zip(&b).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
                            assert_eq!(err, 0, "{fw}x{fh} -> {w}x{h}; {chroma:?} {bits}-bit {matrix:?} {range:?}");
                            tested += 1;
                        }
                    }
                }
            }
        }
        println!("{tested} pixel-exact conversion cases");
    }
}

