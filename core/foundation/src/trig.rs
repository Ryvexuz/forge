//! Sine and cosine that give the same bits on every platform.
//!
//! [`f32::sin_cos`] comes from the platform's C library, and Windows and Linux
//! round some angles differently. Geometry that must export the same bytes
//! everywhere uses this instead. It only uses operations IEEE 754 fixes.

/// `(sin, cos)` of `angle` in radians, like [`f32::sin_cos`]. Made for angles
/// of a few turns. Accuracy falls off far outside that.
#[must_use]
pub fn sin_cos(angle: f32) -> (f32, f32) {
    // π/2 as the nearest f64 and what that leaves out.
    const HALF_PI: f64 = std::f64::consts::FRAC_PI_2;
    const HALF_PI_REST: f64 = 6.123_233_995_736_766e-17;

    let angle = f64::from(angle);
    let turns = (angle * std::f64::consts::FRAC_2_PI).round();
    let r = (angle - turns * HALF_PI) - turns * HALF_PI_REST;
    let rr = r * r;
    // Taylor series. |r| <= π/4, so the first dropped term is below 1e-13.
    let sin = r
        * (1.0
            + rr * (-1.0 / 6.0
                + rr * (1.0 / 120.0
                    + rr * (-1.0 / 5_040.0
                        + rr * (1.0 / 362_880.0
                            + rr * (-1.0 / 39_916_800.0 + rr * (1.0 / 6_227_020_800.0)))))));
    let cos = 1.0
        + rr * (-1.0 / 2.0
            + rr * (1.0 / 24.0
                + rr * (-1.0 / 720.0
                    + rr * (1.0 / 40_320.0
                        + rr * (-1.0 / 3_628_800.0
                            + rr * (1.0 / 479_001_600.0 + rr * (-1.0 / 87_178_291_200.0)))))));
    let (sin, cos) = match (turns as i64).rem_euclid(4) {
        0 => (sin, cos),
        1 => (cos, -sin),
        2 => (-sin, -cos),
        _ => (-cos, sin),
    };
    (sin as f32, cos as f32)
}

#[cfg(test)]
mod tests {
    use super::sin_cos;

    #[test]
    fn matches_double_precision_over_several_turns() {
        for step in -40_000..=40_000 {
            let angle = step as f32 * 0.000_5;
            let (sin, cos) = f64::from(angle).sin_cos();
            assert_eq!(sin_cos(angle), (sin as f32, cos as f32), "{angle}");
        }
    }

    #[test]
    fn quarter_turns_and_bad_input() {
        assert_eq!(sin_cos(0.0), (0.0, 1.0));
        let (sin, cos) = sin_cos(std::f32::consts::FRAC_PI_2);
        assert_eq!(sin, 1.0);
        assert!(cos.abs() < 1e-7);
        for angle in [f32::NAN, f32::INFINITY] {
            let (sin, cos) = sin_cos(angle);
            assert!(sin.is_nan() && cos.is_nan(), "{angle}");
        }
    }
}
