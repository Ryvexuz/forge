//! Quintic decay used by inertial blending.

/// A scalar offset that starts with a given value and velocity and reaches zero
/// with zero velocity and acceleration.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Decay {
    coefficients: [f64; 6],
    end: f64,
}

impl Decay {
    pub fn new(x0: f64, v0: f64, duration: f64) -> Self {
        if duration <= 0.0 || (x0 == 0.0 && v0 == 0.0) {
            return Self::default();
        }
        let sign = if x0 < 0.0 || (x0 == 0.0 && v0 < 0.0) {
            -1.0
        } else {
            1.0
        };
        let (x, v) = (x0 * sign, v0 * sign);
        // An offset already closing fast finishes sooner so it overshoots less,
        // but never in under half the time, which would jerk the velocity.
        let t = if v < 0.0 && x > 0.0 {
            duration.min((-5.0 * x / v).max(0.5 * duration))
        } else {
            duration
        };
        let t2 = t * t;
        let a0 = ((-8.0 * v * t - 20.0 * x) / t2).max(0.0);
        let a = -(a0 * t2 + 6.0 * v * t + 12.0 * x) / (2.0 * t2 * t2 * t);
        let b = (3.0 * a0 * t2 + 16.0 * v * t + 30.0 * x) / (2.0 * t2 * t2);
        let c = -(3.0 * a0 * t2 + 12.0 * v * t + 20.0 * x) / (2.0 * t2 * t);
        Self {
            coefficients: [x, v, 0.5 * a0, c, b, a].map(|k| k * sign),
            end: t,
        }
    }

    pub fn at(&self, t: f64) -> f64 {
        if t >= self.end {
            return 0.0;
        }
        self.coefficients
            .iter()
            .rev()
            .fold(0.0, |acc, &k| acc * t + k)
    }
}

#[cfg(test)]
mod tests {
    use super::Decay;

    #[test]
    fn keeps_start_value_and_velocity_and_ends_at_rest() {
        for (x0, v0) in [
            (1.0, 0.0),
            (0.5, 2.0),
            (-0.25, 3.0),
            (0.0, -1.5),
            (2.0, -30.0),
        ] {
            let d = Decay::new(x0, v0, 0.4);
            let h = 1e-6;
            assert!((d.at(0.0) - x0).abs() < 1e-12, "value {x0} {v0}");
            let velocity = (d.at(h) - d.at(0.0)) / h;
            assert!(
                (velocity - v0).abs() < 1e-3,
                "velocity {x0} {v0}: {velocity}"
            );
            assert_eq!(d.at(0.4), 0.0);
            assert!(d.at(d.end - 1e-4).abs() < 1e-6);
        }
    }
}
