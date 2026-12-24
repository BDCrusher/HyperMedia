//! Non-destructive display-only settings for the native HDR preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Adjustments {
    choices: [u8; 4],
}

pub(super) const BASE: u32 = 4100;
pub(super) const RESET: u32 = 4200;
pub(super) const GROUPS: &[(&str, &[&str])] = &[
    ("Exposure", &["-3 EV", "-2 EV", "-1 EV", "-0.5 EV", "0 EV (original)", "+0.5 EV", "+1 EV", "+2 EV", "+3 EV"]),
    ("White level", &["50%", "75%", "100% (original)", "125%", "150%", "200%"]),
    ("Saturation", &["0% (monochrome)", "50%", "100% (original)", "125%", "150%", "200%"]),
    ("Highlights", &["Original", "Soft roll-off", "Recover more"]),
];
const EV: [f32; 9] = [-3., -2., -1., -0.5, 0., 0.5, 1., 2., 3.];
const WHITE: [f32; 6] = [0.5, 0.75, 1., 1.25, 1.5, 2.];
const SAT: [f32; 6] = [0., 0.5, 1., 1.25, 1.5, 2.];

impl Default for Adjustments {
    fn default() -> Self { Self { choices: [4, 2, 2, 0] } }
}

impl Adjustments {
    pub(super) fn command(&mut self, id: u32) -> bool {
        let before = *self;
        if id == RESET {
            *self = Self::default();
        } else if let Some(offset) = id.checked_sub(BASE) {
            let (group, choice) = ((offset / 10) as usize, (offset % 10) as usize);
            if GROUPS.get(group).is_some_and(|(_, labels)| choice < labels.len()) {
                self.choices[group] = choice as u8;
            }
        }
        *self != before
    }

    pub(super) fn ids(self) -> impl Iterator<Item = (u32, u32, u32)> {
        self.choices.into_iter().enumerate().map(|(group, selected)| {
            let first = BASE + 10 * group as u32;
            (first, first + GROUPS[group].1.len() as u32 - 1, first + u32::from(selected))
        })
    }

    // Precompute the settings outside the per-pixel render loop.
    pub(super) fn controls(self, peak: f32) -> DisplayControls {
        let knee = match self.choices[3] { 1 => 0.72, 2 => 0.45, _ => 1.0 };
        let peak = peak.clamp(80., 10_000.);
        DisplayControls {
            gain: EV[self.choices[0] as usize].exp2() * WHITE[self.choices[1] as usize],
            saturation: SAT[self.choices[2] as usize],
            knee: knee * peak,
            headroom: (1. - knee) * peak,
        }
    }
}

pub(super) struct DisplayControls {
    gain: f32,
    saturation: f32,
    knee: f32,
    headroom: f32,
}

impl DisplayControls {
    pub(super) fn apply(&self, source_nits: [f32; 3]) -> [f32; 3] {
        // ACES/EXR and wide-gamut conversion can intentionally produce
        // negative channels. Keep them until the display's gamut mapping.
        let mut nits = source_nits.map(|value| if value.is_finite() { value.clamp(-1e6, 1e6) * self.gain } else { 0. });
        if self.saturation != 1. {
            let luma = 0.2126 * nits[0] + 0.7152 * nits[1] + 0.0722 * nits[2];
            nits = nits.map(|v| luma + (v - luma) * self.saturation);
        }
        let peak = nits[0].max(nits[1]).max(nits[2]);
        if self.headroom > 0. && peak > self.knee {
            let above = peak - self.knee;
            let mapped = self.knee + above * self.headroom / (above + self.headroom);
            nits = nits.map(|v| v * (mapped / peak));
        }
        nits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_neutral_and_preserves_negative_channels_and_headroom() {
        let input = [-27., 156., 4000.];
        assert_eq!(Adjustments::default().controls(1000.).apply(input), input);
    }

    #[test]
    fn exposure_white_and_reset_have_independent_checked_choices() {
        let mut a = Adjustments::default();
        assert!(a.command(BASE + 6));
        assert!(a.command(BASE + 14));
        assert!(!a.command(BASE + 19));
        assert_eq!(a.controls(1000.).apply([100.; 3]), [300.; 3]);
        assert_eq!(a.ids().map(|(_,_,v)| v).collect::<Vec<_>>(), [4106, 4114, 4122, 4130]);
        assert!(a.command(RESET));
        assert!(!a.command(RESET));
        assert_eq!(a.controls(1000.).apply([100.; 3]), [100.; 3]);
    }

    #[test]
    fn saturation_preserves_luminance_and_rolloff_preserves_channel_ratios() {
        let mut a = Adjustments::default();
        a.command(BASE + 20);
        let gray = a.controls(1000.).apply([100., 200., 50.]);
        assert!(gray.iter().all(|v| (*v - 167.91).abs() < 0.011));
        a.command(RESET);
        a.command(BASE + 32);
        let c = a.controls(1000.);
        assert_eq!(c.apply([400., 200., -40.]), [400., 200., -40.]);
        let rgb = c.apply([4000., 2000., -400.]);
        assert!((450.0..1000.0).contains(&rgb[0]));
        assert!((rgb[1] - 0.5 * rgb[0]).abs() < 0.001);
        assert!((rgb[2] + 0.1 * rgb[0]).abs() < 0.001);
        assert!(c.apply([f32::NAN, f32::INFINITY, -f32::INFINITY]).iter().all(|v| v.is_finite()));
    }
}
