//! Picks the size the scene is drawn at so that it fits a time budget.
//!
//! Times say less than they seem to. A graphics card that has little to do lowers its clock, and
//! then everything takes longer. So a frame that fits says nothing about whether a larger one would
//! not, and the only way to find out is to try: soon at first, and less often each time it fails.
use super::timing::{GpuTimes, Part};

const SUN: [Part; 3] = [Part::NearShadow, Part::MiddleShadow, Part::FarShadow];
/// Sizes to choose from. A few fixed ones keep targets from being rebuilt all the time.
const SCALES: [f32; 7] = [1.0, 0.88, 0.77, 0.68, 0.6, 0.54, 0.5];
/// Measurements per decision. The first few after a change belong to the previous size.
const WINDOW: u32 = 30;
const SETTLE: u32 = 6;
/// Measurements that decide on a size that was only tried.
const TRIAL: u32 = 10;
/// Decisions before a larger size is tried, the first time and at most.
const PATIENCE: [u32; 2] = [8, 128];

#[derive(Clone, Copy, Debug)]
pub(super) struct Governor {
    scale: f32,
    budget_ms: Option<f64>,
    seen: u32,
    /// Sums over the window: work that does not depend on the size, and work that does.
    fixed_ms: f64,
    sized_ms: f64,
    /// The size to go back to if the present one does not fit.
    trial_from: Option<f32>,
    /// Decisions until the next trial, and between trials.
    wait: u32,
    patience: u32,
}

impl Default for Governor {
    fn default() -> Self {
        Self::fixed(1.0)
    }
}

impl Governor {
    pub(super) const fn fixed(scale: f32) -> Self {
        // NaN ends up at full size.
        let scale = if scale < 1.0 { scale.max(0.5) } else { 1.0 };
        Self {
            scale,
            budget_ms: None,
            seen: 0,
            fixed_ms: 0.0,
            sized_ms: 0.0,
            trial_from: None,
            wait: PATIENCE[0],
            patience: PATIENCE[0],
        }
    }

    pub(super) const fn budget(gpu_ms: f64) -> Self {
        Self {
            budget_ms: Some(gpu_ms),
            ..Self::fixed(1.0)
        }
    }

    pub(super) const fn scale(&self) -> f32 {
        self.scale
    }

    /// Forgets what was measured since the last decision, for a frame of another size comes.
    pub(super) const fn restart(&mut self) {
        (self.seen, self.fixed_ms, self.sized_ms) = (0, 0.0, 0.0);
    }

    pub(super) const fn has_budget(&self) -> bool {
        self.budget_ms.is_some()
    }

    /// `steady_ms` is what of the work on the finished picture takes as long at any size.
    pub(super) fn observe(&mut self, times: GpuTimes, steady_ms: f64) {
        let Some(budget) = self.budget_ms else {
            return;
        };
        self.seen += 1;
        if self.seen <= SETTLE {
            return;
        }
        // The maps of the sun shrink with the picture, and about a quarter of their time does not.
        let sun: f64 = SUN.map(|part| times.part_ms[part as usize]).iter().sum();
        let fixed = times.shadow_ms - 0.75 * sun + steady_ms;
        self.fixed_ms += fixed;
        self.sized_ms += times.total_ms - fixed;
        let window = if self.trial_from.is_some() {
            TRIAL
        } else {
            WINDOW
        };
        if self.seen < SETTLE + window {
            return;
        }
        let [fixed, sized] = [self.fixed_ms, self.sized_ms].map(|sum| sum / f64::from(window));
        self.restart();
        let trial = self.trial_from.take();
        let expected = |scale: f32| fixed + sized * f64::from(scale / self.scale).powi(2);
        let smallest = SCALES[SCALES.len() - 1];
        if fixed + sized > budget {
            if let Some(before) = trial {
                self.scale = before;
                self.patience = (self.patience * 2).min(PATIENCE[1]);
            } else {
                let fits = SCALES.into_iter().find(|scale| expected(*scale) <= budget);
                self.scale = fits.unwrap_or(smallest);
                self.patience = PATIENCE[0];
            }
            self.wait = self.patience;
            return;
        }
        if trial.is_some() {
            self.wait = PATIENCE[0];
            self.patience = PATIENCE[0];
        }
        // This much room is enough at any clock.
        let sure = SCALES
            .into_iter()
            .find(|scale| expected(*scale) <= 0.8 * budget);
        if let Some(scale) = sure.filter(|scale| *scale > self.scale) {
            self.scale = scale;
            return;
        }
        let larger = SCALES.into_iter().rev().find(|scale| *scale > self.scale);
        if let Some(larger) = larger {
            self.wait -= 1;
            if self.wait == 0 {
                self.trial_from = Some(self.scale);
                self.scale = larger;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A card that shows a picture every 16.7 ms. It needs `shadow` ms plus `full` ms at full size
    /// and full clock, and picks the clock so that it is busy for most of the time, but not less
    /// than a third of the full one.
    struct Card {
        shadow: f64,
        full: f64,
    }

    impl Card {
        /// Lists every size used in so many frames.
        fn run(&self, governor: &mut Governor, frames: u32) -> Vec<f32> {
            let mut used = vec![governor.scale()];
            for _ in 0..frames {
                let sized = self.full * f64::from(governor.scale()).powi(2);
                let clock = ((self.shadow + sized) / 12.0).clamp(0.33, 1.0);
                governor.observe(
                    GpuTimes {
                        shadow_ms: self.shadow / clock,
                        total_ms: (self.shadow + sized) / clock,
                        ..GpuTimes::default()
                    },
                    0.0,
                );
                if used.last() != Some(&governor.scale()) {
                    used.push(governor.scale());
                }
            }
            used
        }
    }

    const MINUTE: u32 = 3600;

    #[test]
    fn a_card_that_saves_power_does_not_make_the_picture_small() {
        for full in [2.0, 5.0, 8.0, 12.0] {
            let mut governor = Governor::budget(14.0);
            let card = Card { shadow: 1.0, full };
            assert_eq!(card.run(&mut governor, MINUTE), [1.0], "{full} ms");
        }
        // Back to full size after something heavy, though the clock is low then.
        let mut governor = Governor::budget(14.0);
        let heavy = Card {
            shadow: 2.0,
            full: 30.0,
        };
        assert_eq!(heavy.run(&mut governor, 100), [1.0, 0.6]);
        let light = Card {
            shadow: 1.0,
            full: 8.0,
        };
        light.run(&mut governor, MINUTE);
        assert_eq!(governor.scale(), 1.0);
    }

    #[test]
    fn a_budget_is_met_in_one_step_and_then_held() {
        let mut governor = Governor::budget(14.0);
        let heavy = Card {
            shadow: 1.0,
            full: 20.0,
        };
        let used = heavy.run(&mut governor, 200);
        assert_eq!(used, [1.0, 0.77]);
        // Now and then it tries the next size, and less often each time.
        let tries = |used: Vec<f32>| used.iter().filter(|scale| **scale == 0.88).count();
        assert!((3..=5).contains(&tries(heavy.run(&mut governor, MINUTE))));
        assert!(tries(heavy.run(&mut governor, MINUTE)) <= 1);
        // Hopeless work stops at the smallest.
        let hopeless = Card {
            shadow: 3.0,
            full: 90.0,
        };
        hopeless.run(&mut governor, 200);
        assert_eq!(governor.scale(), 0.5);
    }

    #[test]
    fn a_fixed_scale_ignores_measurements() {
        for (asked, used) in [(0.7, 0.7), (0.1, 0.5), (3.0, 1.0), (f32::NAN, 1.0)] {
            let heavy = Card {
                shadow: 9.0,
                full: 90.0,
            };
            assert_eq!(heavy.run(&mut Governor::fixed(asked), 400), [used]);
        }
    }
}
