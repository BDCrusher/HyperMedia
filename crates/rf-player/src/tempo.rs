//! Bounded waveform-similarity overlap-add for interleaved PCM playback.
//! Grains are copied at the device sample rate; only their source hop changes.
pub(crate) struct Tempo {
    hop: usize,
    search: usize,
    channels: usize,
    speed: f64,
    origin: i64,
    next_in: i64,
    output_left: i64,
    rendered: i64,
    base: i64,
    input: Vec<f32>,
    tail: Vec<f32>,
}

impl Tempo {
    pub(crate) fn new(rate: u32, channels: usize, speed: f64, position: f64, duration: f64, delay: i32) -> Self {
        let origin = (position * f64::from(rate)).round() as i64
            - i64::from(delay) * i64::from(rate) / 1000;
        Self {
            hop: (rate as usize / 50).clamp(8, 4096), // 20 ms overlap and advance at 1x
            search: (rate as usize * 12 / 1000).clamp(4, 1920), // ±12 ms alignment
            channels,
            speed,
            origin,
            next_in: origin,
            output_left: (((duration - position).max(0.0) * f64::from(rate)) / speed).ceil() as i64,
            rendered: 0,
            base: origin,
            input: Vec::new(),
            tail: Vec::new(),
        }
    }

    pub(crate) fn next(&mut self, out: &mut Vec<f32>, mut read: impl FnMut(i64, usize) -> Vec<f32>) -> bool {
        if self.output_left <= 0 { return false; }
        let ch = self.channels;
        let center = self.origin + (self.rendered as f64 * self.speed).round() as i64;
        let radius = if self.tail.is_empty() { 0 } else { self.search as i64 };
        let min = (center - radius).max(self.base);
        let max = center + radius;
        let needed = max + self.hop as i64 * 2;
        // Retain only the input still needed for this or subsequent grains.
        if min > self.base {
            let frames = (min - self.base).min((self.input.len() / ch) as i64) as usize;
            self.input.drain(..frames * ch);
            self.base += frames as i64;
            if self.input.is_empty() {
                self.base = min;
                self.next_in = min;
            }
        }
        while self.next_in < needed {
            let frames = ((needed - self.next_in) as usize).max(self.hop * 2);
            if self.next_in < 0 {
                let silence = frames.min((-self.next_in) as usize);
                self.input.resize(self.input.len() + silence * ch, 0.0);
                self.next_in += silence as i64;
            } else {
                let samples = read(self.next_in, frames);
                let want = frames * ch;
                self.input.extend_from_slice(&samples[..samples.len().min(want)]);
                if want > samples.len() {
                    self.input.resize(self.input.len() + want - samples.len(), 0.0);
                }
                self.next_in += frames as i64;
            }
        }
        let index = |frame: i64| (frame - self.base) as usize * ch;
        let grain = if radius == 0 { center } else {
            self.similar(min, center, max, index)
        };
        let from = index(grain);
        let frames = self.hop.min(self.output_left as usize);
        if self.tail.is_empty() {
            out.extend_from_slice(&self.input[from..from + frames * ch]);
        } else {
            for f in 0..frames {
                let weight = f as f32 / self.hop as f32;
                for c in 0..ch {
                    let sample = f * ch + c;
                    out.push(self.tail[sample] * (1.0 - weight) + self.input[from + sample] * weight);
                }
            }
        }
        self.tail.clear();
        self.tail.extend_from_slice(&self.input[from + self.hop * ch..from + 2 * self.hop * ch]);
        self.rendered += frames as i64;
        self.output_left -= frames as i64;
        true
    }

    fn similar(&self, min: i64, center: i64, max: i64, index: impl Fn(i64) -> usize) -> i64 {
        // Decimate the correlator, then refine only around the best coarse candidate.
        // Compare channels together to keep stereo phase and never cancel opposing channels.
        let step = 4;
        let stride = self.channels * step;
        let tail_energy = (0..self.tail.len()).step_by(stride).map(|i| {
            self.tail[i..i + self.channels].iter().map(|s| s * s).sum::<f32>()
        }).sum::<f32>();
        if tail_energy <= 1e-10 { return center; }
        let score = |frame: i64| {
            let at = index(frame);
            let (mut dot, mut energy) = (0.0, 0.0);
            for f in (0..self.hop).step_by(step) {
                for c in 0..self.channels {
                    let i = f * self.channels + c;
                    let n = self.input[at + i];
                    dot += self.tail[i] * n;
                    energy += n * n;
                }
            }
            // Small preference for the requested source time when several candidates tie.
            dot / (tail_energy * energy).sqrt().max(1e-12)
                - 0.001 * ((frame - center).abs() as f32 / self.search as f32)
        };
        let mut best = center;
        let mut value = score(best);
        for candidate in (min..=max).step_by(step) {
            let s = score(candidate);
            if s > value { best = candidate; value = s; }
        }
        for candidate in (best - step as i64 + 1).max(min)..=(best + step as i64 - 1).min(max) {
            let s = score(candidate);
            if s > value { best = candidate; value = s; }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pitch_and_tempo_at_four_rates() {
        let rate = 48_000;
        let note = 437.0f64;
        for speed in [0.5, 0.75, 1.25, 2.0] {
            let mut tempo = Tempo::new(rate, 2, speed, 0., 1.4, 0);
            let mut out = Vec::new();
            while tempo.next(&mut out, |start, frames| {
                (start..start + frames as i64).flat_map(|i| {
                    let s = (std::f64::consts::TAU * note * i as f64 / f64::from(rate)).sin() as f32;
                    [s, -s * 0.7]
                }).collect()
            }) {}
            assert_eq!(out.len(), 2 * (1.4 * f64::from(rate) / speed).ceil() as usize);
            assert!(out.chunks_exact(2).all(|s| (s[0] * 0.7 + s[1]).abs() < 1e-6));
            let left = out.chunks_exact(2).map(|s| s[0]).collect::<Vec<_>>();
            let crossings = left.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
            let hz = crossings as f64 * f64::from(rate) / left.len() as f64;
            println!("{speed:.2}x: {hz:.2} Hz, {} PCM frames", left.len());
            assert!((note - hz).abs() < 2.5, "{speed}x measured {hz}");
            assert!(left.iter().map(|s| s * s).sum::<f32>() / left.len() as f32 > 0.40);
        }
    }

    #[test]
    fn seek_and_delay_do_not_read_negative_source_or_reuse_old_grains() {
        let mut delayed = Tempo::new(48_000, 1, 0.75, 0.0, 0.06, 30);
        let mut out = Vec::new();
        while delayed.next(&mut out, |start, frames| {
            assert!(start >= 0);
            vec![1.0; frames]
        }) {}
        assert!(out[..960].iter().all(|&s| s == 0.0));
        assert!(out.iter().any(|&s| s > 0.9));
        let mut seek = Tempo::new(48_000, 1, 2.0, 0.4, 0.45, 0);
        let mut fresh = Vec::new();
        assert!(seek.next(&mut fresh, |start, frames| {
            assert_eq!(start, 19_200);
            vec![0.5; frames]
        }));
        assert!(fresh.iter().all(|&s| s == 0.5));
    }
}
