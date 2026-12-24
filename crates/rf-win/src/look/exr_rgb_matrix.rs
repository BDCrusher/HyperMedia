//! Linear OpenEXR custom primaries to D65 scRGB, with Bradford adaptation.
use anyhow::{Context, ensure};
use exr::{math::Vec2, meta::attribute::Chromaticities};

type Mat = [[f64; 3]; 3];
type V = [f64; 3];
const BRADFORD: Mat = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];

fn cross(a: V, b: V) -> V {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: V, b: V) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn apply(m: Mat, v: V) -> V {
    m.map(|r| dot(r, v))
}

fn transpose(m: Mat) -> Mat {
    std::array::from_fn(|i| m.map(|r| r[i]))
}

fn multiply(a: Mat, b: Mat) -> Mat {
    let columns = transpose(b);
    a.map(|r| columns.map(|c| dot(r, c)))
}

fn inverse(m: Mat) -> Option<Mat> {
    let [a, b, c] = transpose(m);
    let det = dot(a, cross(b, c));
    if !det.is_finite() || det.abs() < 1.0e-9 {
        return None;
    }
    Some([cross(b, c), cross(c, a), cross(a, b)].map(|row| row.map(|v| v / det)))
}

fn xy_basis(Vec2(x, y): Vec2<f32>) -> V {
    let (x, y) = (f64::from(x), f64::from(y));
    [x, y, 1. - x - y]
}

fn white_xyz(xy: Vec2<f32>) -> anyhow::Result<V> {
    let xyz = xy_basis(xy);
    ensure!(
        xyz.into_iter().all(|v| v.is_finite() && v > 0.),
        "OpenEXR white or adopted neutral is not a valid chromaticity"
    );
    Ok(xyz.map(|v| v / xyz[1]))
}

fn rgb_xyz(c: Chromaticities) -> anyhow::Result<Mat> {
    // Don't divide individual primary coordinates by y; some encodings use
    // imaginary primaries (and y=0 can still be a valid matrix basis).
    let primaries = [c.red, c.green, c.blue].map(xy_basis);
    ensure!(
        primaries
            .iter()
            .flatten()
            .all(|v| v.is_finite() && v.abs() <= 4.),
        "OpenEXR has invalid primary chromaticities"
    );
    let basis = transpose(primaries);
    let scales = apply(
        inverse(basis).context("OpenEXR RGB primary matrix is singular")?,
        white_xyz(c.white)?,
    );
    ensure!(
        scales.iter().all(|v| v.is_finite() && *v > 0. && *v <= 64.),
        "OpenEXR white is outside the supported RGB primary basis"
    );
    Ok(std::array::from_fn(|i| {
        std::array::from_fn(|j| basis[i][j] * scales[j])
    }))
}

pub(in crate::look) fn to_rec709(
    source: Chromaticities,
    neutral: Vec2<f32>,
) -> anyhow::Result<[[f32; 3]; 3]> {
    let d65 = Vec2(0.3127, 0.3290);
    let target = Chromaticities {
        red: Vec2(0.640, 0.330),
        green: Vec2(0.300, 0.600),
        blue: Vec2(0.150, 0.060),
        white: d65,
    };
    let from_cone = apply(BRADFORD, white_xyz(neutral)?);
    let to_cone = apply(BRADFORD, white_xyz(d65)?);
    ensure!(
        from_cone.into_iter().all(|s| s > 1.0e-5),
        "OpenEXR adopted neutral cannot be adapted to D65"
    );
    let adapted = std::array::from_fn(|i| BRADFORD[i].map(|v| v * to_cone[i] / from_cone[i]));
    let adaptation = multiply(
        inverse(BRADFORD).context("Could not invert Bradford basis")?,
        adapted,
    );
    let matrix = multiply(
        inverse(rgb_xyz(target)?).context("Could not invert Rec.709 basis")?,
        multiply(adaptation, rgb_xyz(source)?),
    );
    ensure!(
        matrix
            .iter()
            .flatten()
            .all(|v| v.is_finite() && v.abs() <= 64.),
        "OpenEXR RGB conversion is outside supported bounds"
    );
    Ok(matrix.map(|row| row.map(|v| v as f32)))
}
