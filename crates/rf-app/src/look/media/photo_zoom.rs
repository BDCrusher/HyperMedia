//! Display-clock zoom following; input streams retarget rather than restart the easing curve.

/// The same source point stays under the pointer at every intermediate scale.
pub(super) fn anchored_pan(pan: f32, cursor: f32, old: f32, new: f32) -> f32 {
    cursor + (pan - cursor) * (new / old)
}

const MIN: f32 = 0.15;
const MAX: f32 = 16.0;

/// Scale is filtered in logarithmic space so in/out directions are reciprocal.
/// The small terminal error is snapped to avoid an idle tail.
pub(super) fn sample_zoom(current: f32, target: f32, dt_seconds: f32) -> (f32, bool) {
    let error = (target / current).ln();
    let remain = error * (-dt_seconds.max(0.) / 0.025).exp();
    if remain.abs() <= 0.00035 {
        (target, false)
    } else {
        (current * (error - remain).exp(), true)
    }
}

pub(super) fn zoom_target(scale: f32, multiplier: f32) -> Option<f32> {
    if !multiplier.is_finite() || multiplier <= 0. { return None; }
    let target = (scale * multiplier).clamp(MIN, MAX);
    (target != scale).then_some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dense_input_and_irregular_frames_keep_cursor_anchor_and_settle() {
        let mut scale = 1.0;
        let mut target = 1.0;
        let mut pan = -23.5;
        let cursor = 381.2;
        let fixed = (pan - cursor) / scale;
        // A burst arrives in 120 small wheel/touchpad slices, not distinct animations.
        for i in 0..120 {
            let dt = [0.001, 0.002, 0.006, 0.016, 0.003][i % 5];
            target = zoom_target(target, 1.011).unwrap();
            let (next, active) = sample_zoom(scale, target, dt);
            assert!(active && next >= scale && next <= target);
            pan = anchored_pan(pan, cursor, scale, next);
            scale = next;
            assert!(((pan-cursor)/scale-fixed).abs() < 0.003);
        }
        for i in 0..16 {
            let dt = [0.008, 0.016, 0.009, 0.025][i % 4];
            let (next, active) = sample_zoom(scale, target, dt);
            pan = anchored_pan(pan, cursor, scale, next);
            scale = next;
            assert!(((pan-cursor)/scale-fixed).abs() < 0.003);
            if !active {break;}
        }
        assert_eq!(scale, target);
    }

    #[test]
    fn display_rate_does_not_change_motion_and_limits_are_idle() {
        let target = 4.2;
        let single = sample_zoom(1.0,target,0.057).0;
        let burst = [0.004,0.016,0.012,0.025].into_iter()
            .fold(1.0,|current,dt|sample_zoom(current,target,dt).0);
        assert!((single-burst).abs() < 0.00001);
        assert!(sample_zoom(3.0,1.0,0.011).0 < 3.0);
        assert_eq!(sample_zoom(2.0,2.0,0.011),(2.0,false));
        assert_eq!(zoom_target(MAX,1.2),None);
        assert_eq!(zoom_target(MIN,0.8),None);
        assert_eq!(zoom_target(1.0,f32::NAN),None);
    }
}

