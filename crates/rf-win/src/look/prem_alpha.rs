//! ISO-BMFF premultiplied alpha operates on encoded RGB sample values.
use anyhow::{Result, ensure};

pub(super) fn straighten(rgba: &mut [u16; 4], color_depth: u8) -> Result<()> {
    ensure!(
        matches!(color_depth, 8 | 10 | 12 | 16),
        "Unknown premultiplied RGB depth"
    );
    let a = u32::from(rgba[3]);
    if a == 65535 {
        return Ok(());
    }
    if a == 0 {
        // Accept up to two coded levels of rounding noise, not color emission.
        let limit = 131070u32.div_ceil((1u32 << color_depth) - 1);
        ensure!(
            rgba[..3].iter().all(|&v| u32::from(v) <= limit),
            "Color at zero opacity cannot be represented by straight alpha"
        );
        rgba[..3].fill(0);
    } else {
        for v in &mut rgba[..3] {
            *v = ((u64::from(*v) * 65535 + u64::from(a / 2)) / u64::from(a)).min(65535) as u16;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encoded_alpha_preserves_coverage_and_clamps_rounding() {
        let mut p = [16384, 8192, 32768, 32768];
        straighten(&mut p, 10).unwrap();
        assert_eq!(p, [32768, 16384, 65535, 32768]);
        let mut p = [32769, 65535, 0, 32768];
        straighten(&mut p, 10).unwrap();
        assert_eq!(p, [65535, 65535, 0, 32768]);
        let mut p = [31, 64, 129, 0];
        straighten(&mut p, 10).unwrap();
        assert_eq!(p, [0, 0, 0, 0]);
        assert!(straighten(&mut [0, 0, 130, 0], 10).is_err());
    }
}
