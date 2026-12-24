//! Plan a bounded render in the displayed source's coordinate space.
//! JPEG XL decoders can request only this rectangle before allocating display
//! output; limits on source geometry, per-frame samples and aggregate work stay
//! independent so large inputs do not imply a large crop allocation.
use super::{crop_plan, source_pixel};
use crate::look::{jxl_animation_export::JxlAnimationTransform, jxl_edit_limits};
use anyhow::{Context, Result, ensure};
use jxl_oxide::{CropInfo, JxlImage};

pub(super) const MAX_SOURCE_PIXELS: usize = 64 << 20;
pub(super) const MAX_ROI_SAMPLES: usize = 24_000_000;
const MAX_TOTAL_SAMPLES: usize = 80_000_000;

pub(super) struct Plan {
    region: CropInfo,
    displayed_size: (usize, usize),
    selection: [usize; 4],
    display_edits: u32,
    samples: usize,
}

pub(super) fn source_dimensions(w: usize, h: usize) -> Result<()> {
    ensure!(
        (1..=jxl_edit_limits::MAX_AXIS).contains(&w)
            && (1..=jxl_edit_limits::MAX_AXIS).contains(&h)
            && w.checked_mul(h).is_some_and(|n| n <= MAX_SOURCE_PIXELS),
        "JPEG XL crop source or reference exceeds 16,384 pixels per side or 64 Mi-pixels"
    );
    Ok(())
}

impl Plan {
    pub(super) fn new(
        selection: [f32; 4],
        edits: JxlAnimationTransform,
        source_orientation: u32,
        w: usize,
        h: usize,
        planes: usize,
    ) -> Result<Self> {
        use crate::look::jxl_animation_export::compose_orientation;
        source_dimensions(w, h)?;
        let orientation = compose_orientation(source_orientation, edits)?;
        let display_edits = compose_orientation(1, edits)?;
        let selection = crop_plan(selection, orientation, w, h)?;
        let [l, t, r, b] = selection;
        let displayed_size = if source_orientation >= 5 {
            (h, w)
        } else {
            (w, h)
        };
        let (dw, dh) = displayed_size;
        let (ax, ay) = source_pixel(display_edits, l, t, dw, dh);
        let (bx, by) = source_pixel(display_edits, r - 1, b - 1, dw, dh);
        let region = CropInfo {
            left: ax.min(bx) as u32,
            top: ay.min(by) as u32,
            width: (ax.abs_diff(bx) + 1) as u32,
            height: (ay.abs_diff(by) + 1) as u32,
        };
        let samples = (r - l)
            .checked_mul(b - t)
            .and_then(|n| n.checked_mul(planes))
            .context("JPEG XL rendered crop geometry overflow")?;
        ensure!(
            samples > 0 && samples <= MAX_ROI_SAMPLES,
            "JPEG XL rendered crop exceeds 24 million samples per frame; select a smaller region"
        );
        Ok(Self {
            region,
            displayed_size,
            selection,
            display_edits,
            samples,
        })
    }

    pub(super) fn region(&self) -> CropInfo {
        self.region
    }

    pub(super) fn size(&self) -> (usize, usize) {
        let [l, t, r, b] = self.selection;
        (r - l, b - t)
    }

    #[inline]
    pub(super) fn source_index(&self, x: usize, y: usize) -> usize {
        let [l, t, ..] = self.selection;
        let (dw, dh) = self.displayed_size;
        let (sx, sy) = source_pixel(self.display_edits, l + x, t + y, dw, dh);
        (sy - self.region.top as usize) * self.region.width as usize + sx
            - self.region.left as usize
    }

    pub(super) fn check_sequence(&self, count: usize) -> Result<()> {
        ensure!(
            (1..=jxl_edit_limits::MAX_FRAMES).contains(&count)
                && self
                    .samples
                    .checked_mul(count)
                    .is_some_and(|n| n <= MAX_TOTAL_SAMPLES),
            "JPEG XL rendered crop exceeds the frame-count or total sample budget; select a smaller region"
        );
        Ok(())
    }
}

/// Large independent full-canvas frames do not need to pin every previously
/// rendered backing grid. Dependent animations keep their reference caches
/// for correctness and still run under the decoder's tracked heap cap.
pub(super) fn can_reset_between_frames(image: &JxlImage) -> Result<bool> {
    use jxl_oxide::frame::FrameType;
    let canvas = &image.image_header().size;
    let (w, h) = (canvas.width as usize, canvas.height as usize);
    let mut independent = image.num_loaded_keyframes() > 1
        && w * h > jxl_edit_limits::MAX_PIXELS
        && image.num_loaded_frames() == image.num_loaded_keyframes();
    for i in 0..image.num_loaded_frames() {
        let f = image.frame(i).context("Missing JPEG XL frame")?;
        let m = f.header();
        source_dimensions(m.width as usize, m.height as usize)?;
        independent &= m.frame_type == FrameType::RegularFrame
            && m.resets_canvas
            && !m.have_crop
            && !m.flags.patches()
            && !m.flags.use_lf_frame()
            && m.save_as_reference == 0;
    }
    Ok(independent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_reverses_rotation_and_flips_without_full_canvas_samples() {
        for source_orientation in 1..=8 {
            for clockwise_turns in 0..4 {
                for (flip_horizontal, flip_vertical) in
                    [(false, false), (true, false), (false, true), (true, true)]
                {
                    let edits = JxlAnimationTransform {
                        clockwise_turns,
                        flip_horizontal,
                        flip_vertical,
                        ..Default::default()
                    };
                    let p = Plan::new(
                        [0.11, 0.25, 0.136, 0.29],
                        edits,
                        source_orientation,
                        9504,
                        6336,
                        4,
                    )
                    .unwrap();
                    let (w, h) = p.size();
                    assert_eq!(w * h, p.region.width as usize * p.region.height as usize);
                    let mut used = vec![false; w * h];
                    for y in 0..h {
                        for x in 0..w {
                            let idx = p.source_index(x, y);
                            assert!(!used[idx]);
                            used[idx] = true;
                        }
                    }
                    assert!(used.into_iter().all(|value| value));
                }
            }
        }
        assert!(Plan::new([0., 0., 1., 1.], Default::default(), 1, 9504, 6336, 3).is_err());
        assert!(Plan::new([0.1, 0.1, 0.2, 0.2], Default::default(), 1, 9504, 8336, 3).is_err());
    }
}
