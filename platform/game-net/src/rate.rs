//! A limit on how often something may happen.

use std::time::Duration;

/// Allows `per_second` on average and `burst` at once.
#[derive(Clone, Copy, Debug)]
pub struct Rate {
    per_second: f64,
    burst: f64,
    left: f64,
    last: Duration,
}

impl Rate {
    pub fn new(per_second: f64, burst: f64) -> Self {
        Self {
            per_second,
            burst,
            left: burst,
            last: Duration::ZERO,
        }
    }

    /// Takes `amount` if there is enough.
    pub fn take(&mut self, now: Duration, amount: f64) -> bool {
        self.fill(now);
        let enough = self.left >= amount;
        if enough {
            self.left -= amount;
        }
        enough
    }

    /// Takes `amount` in any case and says whether that was within the limit.
    pub fn spend(&mut self, now: Duration, amount: f64) -> bool {
        self.fill(now);
        self.left -= amount;
        self.left >= 0.0
    }

    fn fill(&mut self, now: Duration) {
        let passed = now.saturating_sub(self.last).as_secs_f64();
        self.last = self.last.max(now);
        self.left = (self.left + passed * self.per_second).min(self.burst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_and_then_the_steady_rate() {
        let mut rate = Rate::new(10.0, 3.0);
        let at = Duration::from_millis;
        let taken = |rate: &mut Rate, ms| (0..9).filter(|_| rate.take(at(ms), 1.0)).count();
        assert_eq!(taken(&mut rate, 0), 3);
        assert_eq!(taken(&mut rate, 99), 0);
        assert_eq!(taken(&mut rate, 101), 1);
        assert_eq!(taken(&mut rate, 10_000), 3);
        // A clock that goes back gives nothing.
        assert_eq!(taken(&mut rate, 5_000), 0);
        assert!(!rate.spend(at(10_000), 1.0));
    }
}
