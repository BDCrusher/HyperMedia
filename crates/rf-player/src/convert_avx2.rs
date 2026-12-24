//! Eight adjacent output pixels at a time, keeping the scalar filter and rounding rules.
use std::arch::x86_64::*;

use super::{Coeffs, Plane};

#[derive(Clone, Copy)]
pub(super) struct Block {
    x0: [i32; 8],
    x1: [i32; 8],
    cx: [i32; 8],
    tx: [f32; 8],
}

pub(super) fn blocks(cols: &[(usize, usize, f32, usize)], width: usize, chroma_width: usize) -> Vec<Block> {
    use std::array::from_fn;
    // AVX2 gathers read an entire dword. Reserve three source samples on the
    // right for the scalar tail, even for the final row of a tightly packed plane.
    cols.chunks_exact(8)
        .take_while(|c| c.iter().all(|&(_, x1, _, cx)| x1 + 3 < width && cx + 3 < chroma_width))
        .map(|c| Block {
            x0: from_fn(|i| c[i].0 as i32),
            x1: from_fn(|i| c[i].1 as i32),
            cx: from_fn(|i| c[i].3 as i32),
            tx: from_fn(|i| c[i].2),
        })
        .collect()
}

/// The dispatch caller must prove AVX2 support and that four-byte reads from
/// every offset in these blocks fit within its respective luma or chroma row.
#[allow(clippy::too_many_arguments)]
#[target_feature(enable = "avx2")]
pub(super) unsafe fn row<P: Plane>(
    out: &mut [u8], blocks: &[Block], y: &P, u: &P, v: &P,
    y0: usize, y1: usize, crow: usize, ty: f32, c: &Coeffs,
) {
    // SAFETY: each block writes exactly 32 bytes to an output sub-slice of
    // that size. Plane lengths are validated before any row is dispatched;
    // block construction bounds all gathered dwords within their source row.
    unsafe {
        let load = |p: *const i32, idx| {
            let data = if P::SAMPLE_BYTES == 1 {
                _mm256_i32gather_epi32::<1>(p, idx)
            } else {
                _mm256_i32gather_epi32::<2>(p, idx)
            };
            _mm256_cvtepi32_ps(_mm256_and_si256(data, _mm256_set1_epi32(if P::SAMPLE_BYTES == 1 {255} else {65535})))
        };
        let lerp = |a, b, w| _mm256_add_ps(a, _mm256_mul_ps(_mm256_sub_ps(b, a), w));
        let pack = |a| {
            let a = _mm256_add_ps(_mm256_mul_ps(a, _mm256_set1_ps(255.0)), _mm256_set1_ps(0.5));
            _mm256_cvttps_epi32(_mm256_min_ps(_mm256_max_ps(a, _mm256_setzero_ps()), _mm256_set1_ps(255.0)))
        };
        let y0 = y.raw_row(y0);
        let y1 = y.raw_row(y1);
        let u0 = u.raw_row(crow);
        let v0 = v.raw_row(crow);
        let norm = _mm256_set1_ps(y.normalization());
        let ys = _mm256_set1_ps(c.y_scale);
        let yo = _mm256_set1_ps(c.y_off);
        let cs = _mm256_set1_ps(c.c_scale);
        let co = _mm256_set1_ps(c.c_off);
        let bu = _mm256_set1_ps(c.bu);
        let gu = _mm256_set1_ps(c.gu);
        let gv = _mm256_set1_ps(c.gv);
        let rv = _mm256_set1_ps(c.rv);
        let ty = _mm256_set1_ps(ty);

        for (dest, b) in out.chunks_exact_mut(32).zip(blocks) {
            let x0 = _mm256_loadu_si256(b.x0.as_ptr().cast());
            let x1 = _mm256_loadu_si256(b.x1.as_ptr().cast());
            let cx = _mm256_loadu_si256(b.cx.as_ptr().cast());
            let tx = _mm256_loadu_ps(b.tx.as_ptr());
            let top = lerp(_mm256_mul_ps(load(y0, x0), norm), _mm256_mul_ps(load(y0, x1), norm), tx);
            let bot = lerp(_mm256_mul_ps(load(y1, x0), norm), _mm256_mul_ps(load(y1, x1), norm), tx);
            let luma = _mm256_mul_ps(_mm256_sub_ps(lerp(top, bot, ty), yo), ys);
            let cb = _mm256_mul_ps(_mm256_sub_ps(_mm256_mul_ps(load(u0, cx), norm), co), cs);
            let cr = _mm256_mul_ps(_mm256_sub_ps(_mm256_mul_ps(load(v0, cx), norm), co), cs);
            let b = pack(_mm256_add_ps(luma, _mm256_mul_ps(bu, cb)));
            let g = pack(_mm256_add_ps(_mm256_add_ps(luma, _mm256_mul_ps(gu, cb)), _mm256_mul_ps(gv, cr)));
            let r = pack(_mm256_add_ps(luma, _mm256_mul_ps(rv, cr)));
            let bg = _mm256_or_si256(b, _mm256_slli_epi32::<8>(g));
            let ra = _mm256_or_si256(_mm256_slli_epi32::<16>(r), _mm256_set1_epi32(0xff00_0000u32 as i32));
            _mm256_storeu_si256(dest.as_mut_ptr().cast(), _mm256_or_si256(bg, ra));
        }
    }
}

