//! Native sampling of the Music Tunnel effect (no web renderer).
//!
//! The square tunnel mapping is adapted from Music Tunnel by Dani John and
//! "Deform - square tunnel" by Inigo Quilez. See music_stage_assets for notices.
use gpui_kit::RenderImage;
use std::sync::Arc;

pub(super) struct Texture {
    width: usize,
    height: usize,
    pixels: Vec<u8>, // BGRA, as used by GPUI
    center: [u8; 3],
    text: [u8; 3],
}

impl Texture {
    pub(super) fn from_render(image: &RenderImage) -> Option<Self> {
        let size = image.size(0);
        Self::from_bgra(
            size.width.0.try_into().ok()?,
            size.height.0.try_into().ok()?,
            image.as_bytes(0)?,
        )
    }

    pub(super) fn from_bgra(width: u32, height: u32, bytes: &[u8]) -> Option<Self> {
        let (width, height) = (width as usize, height as usize);
        let count = width.checked_mul(height)?;
        if count == 0 || count.checked_mul(4)? != bytes.len() {
            return None;
        }
        // Quantized RGB histogram. Like the reference, use the most common
        // hue for the center and a high-contrast color from the same cover.
        let mut bins = vec![(0u32, [0u32; 3]); 4096];
        for i in (0..count).step_by((count / 4096).max(1)) {
            let p = &bytes[i * 4..][..4];
            if p[3] < 128 {
                continue;
            }
            let rgb = [p[2], p[1], p[0]];
            let b = &mut bins[((rgb[0] as usize >> 4) << 8)
                | ((rgb[1] as usize >> 4) << 4)
                | (rgb[2] as usize >> 4)];
            b.0 += 1;
            for (sum, channel) in b.1.iter_mut().zip(rgb) {
                *sum += channel as u32;
            }
        }
        bins.sort_unstable_by_key(|b| std::cmp::Reverse(b.0));
        let mut colors = bins
            .into_iter()
            .take(6)
            .filter(|b| b.0 != 0)
            .map(|(n, s)| s.map(|v| (v / n) as u8));
        let center = colors.next().unwrap_or([18, 18, 18]);
        let text = colors
            .max_by(|a, b| contrast(*a, center).total_cmp(&contrast(*b, center)))
            .filter(|&c| contrast(c, center) >= 3.)
            .unwrap_or_else(|| {
                if contrast([255; 3], center) >= contrast([0; 3], center) {
                    [255; 3]
                } else {
                    [0; 3]
                }
            });
        Some(Self {
            width,
            height,
            pixels: bytes.to_vec(),
            center,
            text,
        })
    }

    pub(super) fn palette(&self) -> ([u8; 3], [u8; 3]) {
        (self.center, self.text)
    }

    fn sample(&self, u: f32, v: f32) -> [u16; 3] {
        let x = mirror(u) * (self.width - 1) as f32;
        let y = v * (self.height - 1) as f32;
        let ix = x as usize;
        let iy = y as usize;
        let dx = ((x - ix as f32) * 256.) as u32;
        let dy = ((y - iy as f32) * 256.) as u32;
        let r = (ix + 1).min(self.width - 1);
        let b = (iy + 1).min(self.height - 1);
        let a0 = (iy * self.width + ix) * 4;
        let a1 = (iy * self.width + r) * 4;
        let b0 = (b * self.width + ix) * 4;
        let b1 = (b * self.width + r) * 4;
        std::array::from_fn(|c| {
            let s = |i| self.pixels[i] as u32;
            let top = s(a0 + c) * (256 - dx) + s(a1 + c) * dx;
            let bottom = s(b0 + c) * (256 - dx) + s(b1 + c) * dx;
            ((top * (256 - dy) + bottom * dy) >> 16) as u16
        })
    }
}

fn mirror(v: f32) -> f32 {
    // Euclidean repeat then reflection. Handles both negative angular UVs
    // and positive depth UVs (prewrapped to keep near-center precision).
    let x = v.rem_euclid(2.);
    (1. - (1. - x).abs()).clamp(0., 1.)
}

fn contrast(a: [u8; 3], b: [u8; 3]) -> f32 {
    fn lum(rgb: [u8; 3]) -> f32 {
        let [r, g, b] = rgb.map(|v| {
            let x = v as f32 / 255.;
            if x <= 0.04045 {
                x / 12.92
            } else {
                ((x + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }
    let (a, b) = (lum(a) + 0.05, lum(b) + 0.05);
    a.max(b) / a.min(b)
}

struct Pixel {
    u: f32,
    v: f32,
    backdrop: u16,
}

pub(super) struct Warp {
    width: u32,
    height: u32,
    uv: Vec<Pixel>,
}

impl Warp {
    pub(super) fn new(width: u32, height: u32, square: bool, backdrop: u8) -> Self {
        let (width, height) = (width.max(1), height.max(1));
        let mut uv = Vec::with_capacity(width as usize * height as usize);
        // Screenbox uses a square (p-norm 8) by default. Its WebGL layer has
        // a 1.09 overscan and the vertical coordinate increases upwards.
        let d = height as f32 * 1.09;
        for y in 0..height {
            let py = (height as f32 - (2. * y as f32 + 1.)) / d;
            for x in 0..width {
                let px = (2. * x as f32 + 1. - width as f32) / d;
                let r = if square {
                    (px.powi(8) + py.powi(8)).powf(0.125)
                } else {
                    px.hypot(py)
                };
                let k = if backdrop == 0 {
                    1.
                } else {
                    (100. * r / f32::from(backdrop)).clamp(0., 1.)
                };
                let smooth = k * k * (3. - 2. * k);
                let mut v = 0.5 + py.atan2(px) / std::f32::consts::PI;
                if v > 1. {
                    v -= 2.;
                }
                uv.push(Pixel {
                    u: (0.3 / r.max(0.00001)).rem_euclid(2.),
                    v: 1. - mirror(v), // Three.js flips the image on texture upload.
                    backdrop: ((1. - smooth) * 256.) as u16,
                });
            }
        }
        Self { width, height, uv }
    }

    pub(super) fn render(
        &self,
        current: &Texture,
        previous: Option<&Texture>,
        blend: f32,
        phase: f32,
        blur: u8,
    ) -> Arc<RenderImage> {
        let shift = phase.rem_euclid(2.); // integrated, so speed changes do not jump
        let blend = (blend.clamp(0., 1.) * 256.) as u16;
        let previous = previous.filter(|_| blend != 256);
        let center = std::array::from_fn::<_, 3, _>(|c| {
            let now = current.center[2 - c] as u16;
            previous.map_or(now, |old| {
                (old.center[2 - c] as u16 * (256 - blend) + now * blend) >> 8
            })
        });
        let mut output = Vec::with_capacity(self.uv.len() * 4);
        for px in &self.uv {
            let t = current.sample(px.u + shift, px.v);
            let color = previous.map_or(t, |old| {
                let b = old.sample(px.u + shift, px.v);
                std::array::from_fn(|c| (b[c] * (256 - blend) + t[c] * blend) >> 8)
            });
            for c in 0..3 {
                let mixed = (color[c] * (256 - px.backdrop) + center[c] * px.backdrop) >> 8;
                // Original CSS opacity is 0.8 on a black stage.
                output.push((mixed * 205 / 256) as u8);
            }
            output.push(255);
        }
        if blur > 0 {
            soft_focus(
                &mut output,
                self.width as usize,
                self.height as usize,
                blur.min(100),
            );
        }
        Arc::new(RenderImage::new(vec![image::Frame::new(
            image::RgbaImage::from_raw(self.width, self.height, output).expect("warp pixel count"),
        )]))
    }
}

/// The original CSS uses a 5 px blur on its full-size canvas. Approximate it
/// with a small separable filter before GPUI scales this bounded frame up.
fn soft_focus(image: &mut [u8], width: usize, height: usize, blur: u8) {
    let radius = ((width + 128) / 256).clamp(1, 3) * usize::from(blur);
    let step = (radius / 50).max(1);
    let mix = (radius * 256 / 50).min(256) as u32;
    let stride = width * 4;
    let mut half = Vec::with_capacity(image.len());
    for line in image.chunks_exact(stride) {
        for x in 0..width {
            let (l, i, r) = (
                x.saturating_sub(step) * 4,
                x * 4,
                (x + step).min(width - 1) * 4,
            );
            for c in 0..3 {
                half.push(
                    ((line[l + c] as u16 + line[i + c] as u16 * 2 + line[r + c] as u16) >> 2) as u8,
                );
            }
            half.push(255);
        }
    }
    for (y, line) in image.chunks_exact_mut(stride).enumerate() {
        let (t, i, b) = (
            y.saturating_sub(step) * stride,
            y * stride,
            (y + step).min(height - 1) * stride,
        );
        for (x, value) in line.iter_mut().enumerate() {
            let blurred =
                (u32::from(half[t + x]) + u32::from(half[i + x]) * 2 + u32::from(half[b + x])) >> 2;
            *value = ((blurred * mix + u32::from(*value) * (256 - mix)) >> 8) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirrored_wrapping_matches_texture_repeat() {
        for (x, y) in [
            (-2.25, 0.25),
            (-1.75, 0.25),
            (-0.25, 0.25),
            (0.25, 0.25),
            (1.25, 0.75),
            (2.25, 0.25),
        ] {
            assert_eq!(mirror(x), y);
        }
    }

    #[test]
    fn center_and_crossfade_match_artwork() {
        let a = Texture::from_bgra(1, 1, &[0, 0, 255, 255]).unwrap();
        let b = Texture::from_bgra(1, 1, &[255, 0, 0, 255]).unwrap();
        assert_eq!(a.palette().0, [255, 0, 0]);
        let map = Warp::new(7, 7, true, 100);
        for (mix, color) in [
            (0., [0, 0, 204, 255]),
            (1., [204, 0, 0, 255]),
            (0.5, [101, 0, 101, 255]),
        ] {
            let image = map.render(&b, Some(&a), mix, 0., 50);
            assert_eq!(&image.as_bytes(0).unwrap()[96..100], &color);
        }
    }

    #[test]
    fn shape_backdrop_blur_and_phase_change_the_image() {
        let source = Texture::from_bgra(
            2,
            2,
            &[255, 0, 0, 255, 0, 0, 255, 255, 0, 255, 0, 255, 0, 0, 0, 255],
        )
        .unwrap();
        let square = Warp::new(30, 20, true, 100);
        let base = square.render(&source, None, 1., 0., 0);
        for different in [
            Warp::new(30, 20, false, 100).render(&source, None, 1., 0., 0),
            Warp::new(30, 20, true, 0).render(&source, None, 1., 0., 0),
            square.render(&source, None, 1., 0., 100),
            square.render(&source, None, 1., 0.5, 0),
        ] {
            assert_ne!(base.as_bytes(0), different.as_bytes(0));
        }
    }
}
