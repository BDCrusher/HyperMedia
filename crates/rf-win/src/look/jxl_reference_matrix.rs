//! A bounded D50 matrix/shaper conversion for original RGB ICC profiles
//! whose native JPEG XL ICC output path is unreliable. No CLUT, tone map or
//! clipping is applied. Algorithm extends zero-based TRCs symmetrically to
//! finite negative color values; outside the ICC's nominal 0..1 range this
//! is the same signed extension used for analytical JPEG XL transfer curves.
use anyhow::{Context, Result, ensure};
use moxcms::{ColorProfile, DataColorSpace, Matrix3d, ToneCurveEvaluator, ToneReprCurve};

pub(super) struct MatrixTarget {
    profile: ColorProfile,
    gamma: Vec<Box<dyn ToneCurveEvaluator + Send + Sync>>,
}
pub(super) struct MatrixTransform {
    matrix: Matrix3d,
    gamma: Vec<Box<dyn ToneCurveEvaluator + Send + Sync>>,
}
impl MatrixTarget {
    pub(super) fn validated(icc: &[u8]) -> Result<Self> {
        let profile = ColorProfile::new_from_slice(icc)?;
        ensure!(
            profile.color_space == DataColorSpace::Rgb
                && profile.pcs == DataColorSpace::Xyz
                && profile.lut_a_to_b_perceptual.is_none()
                && profile.lut_a_to_b_colorimetric.is_none()
                && profile.lut_a_to_b_saturation.is_none()
                && profile.lut_b_to_a_perceptual.is_none()
                && profile.lut_b_to_a_colorimetric.is_none()
                && profile.lut_b_to_a_saturation.is_none()
                && profile.gamut.is_none(),
            "JPEG XL ICC is not a matrix/shaper RGB profile"
        );
        let mut gamma = Vec::new();
        for trc in [&profile.red_trc, &profile.green_trc, &profile.blue_trc] {
            let trc = trc.as_ref().context("Missing JPEG XL ICC transfer curve")?;
            let analytical = match trc {
                ToneReprCurve::Lut(values) => values.len() <= 1,
                ToneReprCurve::Parametric(values) => {
                    matches!(values.len(), 1 | 3 | 4 | 5 | 7)
                        && values.iter().all(|x| x.is_finite())
                }
            };
            ensure!(
                analytical,
                "JPEG XL ICC curve is not analytically invertible"
            );
            let forward = trc.make_linear_evaluator()?;
            let inverse = trc.make_gamma_evaluator()?;
            ensure!(
                forward.evaluate_value(0.0).abs() <= 2e-5
                    && (forward.evaluate_value(1.0) - 1.0).abs() <= 2e-4,
                "JPEG XL ICC curve has shifted black or white"
            );
            let mut prior = -1.0;
            for i in 0..=4096 {
                let x = i as f32 / 4096.0;
                let y = forward.evaluate_value(x);
                ensure!(
                    y.is_finite() && y > prior && (inverse.evaluate_value(y) - x).abs() <= 1e-4,
                    "JPEG XL ICC curve does not have a stable monotone inverse"
                );
                prior = y;
            }
            for x in [1.125, 2.0, 4.0] {
                let y = inverse.evaluate_value(x);
                ensure!(
                    y.is_finite() && (forward.evaluate_value(y) - x).abs() <= 0.001,
                    "JPEG XL ICC curve cannot represent finite highlights"
                );
            }
            gamma.push(inverse);
        }
        let matrix = profile.rgb_to_xyz_matrix();
        ensure!(
            matrix.determinant().is_some_and(|v| v.abs() > 0.001),
            "JPEG XL ICC color matrix is singular"
        );
        Ok(Self { profile, gamma })
    }

    pub(super) fn from_linear(self, icc: &[u8]) -> Result<MatrixTransform> {
        let from = ColorProfile::new_from_slice(icc)?;
        ensure!(
            from.color_space == DataColorSpace::Rgb && from.pcs == DataColorSpace::Xyz,
            "Unexpected linear JPEG XL ICC raster profile"
        );
        let dst = self.profile.rgb_to_xyz_matrix();
        let src = from.rgb_to_xyz_matrix();
        let matrix = from.transform_matrix(&self.profile);
        ensure!(
            matrix
                .v
                .iter()
                .flatten()
                .all(|x| x.is_finite() && x.abs() < 16.0)
                && dst
                    .mat_mul(matrix)
                    .v
                    .iter()
                    .flatten()
                    .zip(src.v.iter().flatten())
                    .all(|(actual, expected)| (actual - expected).abs() <= 1e-8),
            "JPEG XL D50 color-matrix validation failed"
        );
        Ok(MatrixTransform {
            matrix,
            gamma: self.gamma,
        })
    }
}

impl MatrixTransform {
    pub(super) fn apply(&self, data: &mut [f32]) -> Result<()> {
        for pixel in data.chunks_exact_mut(3) {
            let [r, g, b] = [
                f64::from(pixel[0]),
                f64::from(pixel[1]),
                f64::from(pixel[2]),
            ];
            for (i, dest) in pixel.iter_mut().enumerate() {
                let row = self.matrix.v[i];
                let v = (row[0] * r + row[1] * g + row[2] * b) as f32;
                ensure!(
                    v.is_finite() && v.abs() <= 128.0,
                    "JPEG XL ICC data exceeds the finite matrix/shaper range"
                );
                *dest = self.gamma[i].evaluate_value(v.abs()).copysign(v);
                ensure!(
                    dest.is_finite(),
                    "JPEG XL ICC transform produced a non-finite value"
                );
            }
        }
        Ok(())
    }
}
