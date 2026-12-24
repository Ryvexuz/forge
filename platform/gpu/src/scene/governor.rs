//! Picks the size the scene is drawn at so that it fits a time budget.
use super::timing::GpuTimes;

/// Sizes to choose from. A few fixed ones keep targets from being rebuilt all the time.
const SCALES: [f32; 7] = [1.0, 0.88, 0.77, 0.68, 0.6, 0.54, 0.5];
/// Measurements per decision. The first few after a change belong to the previous size.
const WINDOW: u32 = 30;
const SETTLE: u32 = 6;

#[derive(Clone, Copy, Debug)]
pub(super) struct Governor {
    scale: f32,
    budget_ms: Option<f64>,
    seen: u32,
    /// Sums over the window: work that does not depend on the size, and work that does.
    fixed_ms: f64,
    sized_ms: f64,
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

    pub(super) fn observe(&mut self, times: GpuTimes) {
        let Some(budget) = self.budget_ms else {
            return;
        };
        self.seen += 1;
        if self.seen <= SETTLE {
            return;
        }
        self.fixed_ms += times.shadow_ms;
        self.sized_ms += times.total_ms - times.shadow_ms;
        if self.seen < SETTLE + WINDOW {
            return;
        }
        let [fixed, sized] = [self.fixed_ms, self.sized_ms].map(|sum| sum / f64::from(WINDOW));
        let expected = |scale: f32| fixed + sized * f64::from(scale / self.scale).powi(2);
        // Going up needs room to spare, so the size does not swing back and forth.
        let fits = |&scale: &f32| {
            let room = if scale > self.scale { 0.8 } else { 1.0 };
            expected(scale) <= budget * room
        };
        let smallest = SCALES[SCALES.len() - 1];
        let scale = SCALES.into_iter().find(fits).unwrap_or(smallest);
        *self = Self {
            scale,
            budget_ms: self.budget_ms,
            ..Self::fixed(1.0)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs a GPU that needs `shadow` ms plus `full` ms at full size, and lists every size used.
    fn settle(governor: &mut Governor, shadow: f64, full: f64) -> Vec<f32> {
        let mut used = vec![governor.scale()];
        for _ in 0..400 {
            let sized = full * f64::from(governor.scale()).powi(2);
            governor.observe(GpuTimes {
                shadow_ms: shadow,
                total_ms: shadow + sized,
                ..GpuTimes::default()
            });
            if used.last() != Some(&governor.scale()) {
                used.push(governor.scale());
            }
        }
        used
    }

    #[test]
    fn a_budget_is_met_in_one_step_and_then_held() {
        let mut governor = Governor::budget(8.0);
        let used = settle(&mut governor, 1.0, 14.0);
        assert_eq!(used, [1.0, 0.68]);
        assert!(1.0 + 14.0 * f64::from(governor.scale()).powi(2) <= 8.0);
        // Lighter work brings the size back, and hopeless work stops at the smallest.
        assert_eq!(settle(&mut governor, 0.5, 5.0), [0.68, 1.0]);
        assert_eq!(settle(&mut governor, 3.0, 90.0).last(), Some(&0.5));
    }

    #[test]
    fn a_fixed_scale_ignores_measurements() {
        for (asked, used) in [(0.7, 0.7), (0.1, 0.5), (3.0, 1.0), (f32::NAN, 1.0)] {
            assert_eq!(settle(&mut Governor::fixed(asked), 9.0, 90.0), [used]);
        }
    }
}
