use std::time::Instant;

/// Maximum wall-clock prediction with no new audio sample. This is deliberately
/// bounded: a blocked decoder cannot make highlights run ahead indefinitely.
const MAX_AGE: f64 = 0.050;
#[derive(Clone, Copy, Debug)]
pub(super) struct ClockSample { pub position: f64, pub at: Instant, pub speed: f64 }
impl ClockSample {
    pub fn project(self, now: Instant, running: bool, duration: f64) -> f64 {
        let age = if running { now.saturating_duration_since(self.at).as_secs_f64().min(MAX_AGE) } else { 0.0 };
        (self.position + age * self.speed).clamp(0.0, duration.max(0.0))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    fn assert_close(a:f64,b:f64) { assert!((a-b).abs()<0.000001, "{a} != {b}"); }
    #[test]
    fn sample_age_is_not_observation_age_at_60hz() {
        let begin=Instant::now();
        for speed in [0.5,1.0,1.5,2.0] {
            // Device observations every 32ms, paint at 60Hz. The old
            // renderer's first-observation clock misses sample age entirely.
            for frame in 1..=600 {
                let wall=frame as f64/60.0;
                let sampled=(wall/0.032).floor()*0.032;
                let s=ClockSample{position:10.0+sampled*speed,at:begin+Duration::from_secs_f64(sampled),speed};
                assert_close(s.project(begin+Duration::from_secs_f64(wall),true,100.0),10.0+wall*speed);
            }
        }
    }
    #[test]
    fn pause_resume_seek_and_stale() {
        let at=Instant::now();
        let s=ClockSample{position:2.0,at,speed:1.0};
        assert_close(s.project(at+Duration::from_millis(15),true,12.0),2.015);
        assert_close(s.project(at+Duration::from_millis(100),true,12.0),2.05);
        assert_close(s.project(at+Duration::from_secs(3),true,12.0),2.05);
        assert_close(s.project(at+Duration::from_secs(3),false,12.0),2.0);
        let seek=ClockSample{position:0.5,at:at+Duration::from_secs(3),speed:2.0};
        assert_close(seek.project(at+Duration::from_secs(3),true,12.0),0.5);
        assert_close(seek.project(at+Duration::from_millis(3025),true,12.0),0.55);
        assert_close(seek.project(at+Duration::from_millis(3025),true,0.53),0.53);
    }
}
