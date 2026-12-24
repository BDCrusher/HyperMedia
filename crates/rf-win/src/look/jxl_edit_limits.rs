//! Resource ceilings shared by the advanced JPEG XL crop paths.
//! Keep coded size, geometry, frame count, decoder heap, and cumulative native
//! sample work separate: a small compressed animation can be expensive.
use anyhow::{Context, Result, ensure};

pub(super) const MAX_INPUT: u64 = 256 << 20;
pub(super) const MAX_OUTPUT: usize = 256 << 20;
pub(super) const MAX_AXIS: usize = 16_384;
pub(super) const MAX_PIXELS: usize = 33_554_432;
pub(super) const MAX_FRAMES: usize = 2048;
pub(super) const DECODE_HEAP: usize = 768 << 20;
const MAX_FRAME_SAMPLES: usize = 128_000_000;
const MAX_TOTAL_SAMPLES: usize = 256_000_000;

pub(super) fn dimensions(w: usize, h: usize) -> Result<()> {
    ensure!(
        (1..=MAX_AXIS).contains(&w)
            && (1..=MAX_AXIS).contains(&h)
            && w.checked_mul(h).is_some_and(|n| n <= MAX_PIXELS),
        "JPEG XL edit canvas or layer is limited to 16,384 pixels per side and 32 megapixels"
    );
    Ok(())
}

pub(super) struct SampleBudget(usize);

impl Default for SampleBudget {
    fn default() -> Self {
        Self(MAX_TOTAL_SAMPLES)
    }
}

impl SampleBudget {
    pub(super) fn consume(
        &mut self,
        w: usize,
        h: usize,
        color_planes: usize,
        extra_shifts: impl IntoIterator<Item = u32>,
    ) -> Result<()> {
        dimensions(w, h)?;
        let mut samples = w
            .checked_mul(h)
            .and_then(|n| n.checked_mul(color_planes))
            .context("JPEG XL sample count overflow")?;
        for shift in extra_shifts {
            let step = 1usize
                .checked_shl(shift)
                .context("Invalid JPEG XL plane sampling")?;
            let plane = w
                .div_ceil(step)
                .checked_mul(h.div_ceil(step))
                .context("JPEG XL sample count overflow")?;
            samples = samples
                .checked_add(plane)
                .context("JPEG XL sample count overflow")?;
        }
        ensure!(
            samples <= MAX_FRAME_SAMPLES,
            "JPEG XL layer exceeds the 128 million sample budget"
        );
        self.0 = self
            .0
            .checked_sub(samples)
            .context("JPEG XL layers exceed the 256 million sample budget")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_are_separate_and_use_actual_sampled_grid() {
        assert!(dimensions(16_384, 2048).is_ok());
        assert!(dimensions(16_385, 1).is_err());
        assert!(dimensions(8192, 8192).is_err());
        let mut capacity = SampleBudget::default();
        assert!(capacity.consume(16_384, 2048, 3, [1, 2, 3]).is_ok());
        assert_eq!(
            capacity.0,
            MAX_TOTAL_SAMPLES - (16_384 * 2048 * 3 + 8192 * 1024 + 4096 * 512 + 2048 * 256)
        );
        assert!(capacity.consume(16_384, 2048, 3, [0]).is_err());
        assert!(capacity.consume(16_384, 2048, 3, [1, 2, 3]).is_ok());
        assert!(capacity.consume(16_384, 2048, 3, [1, 2, 3]).is_err());
    }
}
