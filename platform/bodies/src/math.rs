//! Poses, and small things that `foundation` does not have.

pub use foundation::aabb::Aabb3 as Aabb;
pub use foundation::mat::Mat3;
pub use foundation::quat::Quat;
pub use foundation::vec::Vec3;

use crate::tuning::MOST_GIVEN;
use core::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};

/// Determinants above this are far enough from zero to divide by, of a symmetric matrix whose diagonal
/// adds up to one, see [`near_one`]. Rounding leaves some 1e-7 where there should be nothing. All others go
/// to [`solve_what_moves`].
pub(crate) const PLAIN: f32 = 1e-5;
/// What moves less than this part of what moves the most is held fast: less is rounding.
pub(crate) const HELD: f32 = 1e-5;

/// Solves `k * x = b` for a symmetric `k` that gives nothing below zero and whose diagonal adds up to one, but
/// only in the directions in which something moves: `x` is zero along the others, which are left as they are.
/// With an axis that nobody may move along, a plain solution divides rounding by rounding.
#[cold]
#[inline(never)]
pub(crate) fn solve_what_moves<const N: usize>(mut k: [[f32; N]; N], mut b: [f32; N]) -> [f32; N] {
    let mut order = [N; N];
    // What moves the most comes first, and is taken out of the others.
    for turn in 0..N {
        let mut most = (HELD, N);
        for i in (0..N).filter(|i| !order.contains(i)) {
            if k[i][i] > most.0 {
                most = (k[i][i], i);
            }
        }
        let (heavy, at) = most;
        if at == N {
            break;
        }
        order[turn] = at;
        let row = k[at];
        for i in (0..N).filter(|i| !order.contains(i)) {
            let part = k[i][at] / heavy;
            b[i] -= part * b[at];
            for (to, from) in k[i].iter_mut().zip(row) {
                *to -= part * from;
            }
        }
    }
    let mut x = [0.0; N];
    for (turn, &at) in order.iter().enumerate().rev() {
        if at < N {
            let others = order[turn + 1..].iter().filter(|&&i| i < N);
            x[at] = others.fold(b[at], |left, &i| left - k[at][i] * x[i]) / k[at][at];
        }
    }
    x
}

/// Wraps `radians` into `[-π, π]`. Uses only basic operations so every processor gets the same
/// bits.
#[inline]
pub fn unwind(radians: f32) -> f32 {
    const INV_TAU: f32 = 1.0 / TAU;
    // 2π split into a 12-bit exact high part (3217 / 512) and the residual.
    const TAU_HI: f32 = 3217.0 / 512.0;
    const TAU_LO: f32 = -1.781_782e-5;
    let k = (radians * INV_TAU + 0.5).floor();
    let r = (radians - k * TAU_HI) - k * TAU_LO;
    if r > PI {
        r - TAU
    } else if r < -PI {
        r + TAU
    } else {
        r
    }
}

/// Sine and cosine of `radians`, giving the same bits on every processor.
///
/// Reduces into `[-π/4, π/4]` and evaluates minimax polynomials using `+`, `-` and `*` only.
#[inline]
pub fn sin_cos(radians: f32) -> (f32, f32) {
    const INV_HALF_PI: f32 = 2.0 / PI;
    // π/2 split into a 12-bit exact high part (3217 / 2048) and the residual.
    const HALF_PI_HI: f32 = 3217.0 / 2048.0;
    const HALF_PI_LO: f32 = -4.454_455e-6;

    let q_f = (radians * INV_HALF_PI + 0.5).floor();
    let u = (radians - q_f * HALF_PI_HI) - q_f * HALF_PI_LO;
    let u2 = u * u;

    // Odd minimax polynomial for sin on [-π/4, π/4] (max error < 1.5e-7).
    let s = u * (1.0 + u2 * (-0.166_666_67 + u2 * (0.008_333_334 + u2 * -0.000_198_412_7)));
    // Even minimax polynomial for cos on [-π/4, π/4] (max error < 1.5e-7).
    let c =
        1.0 + u2 * (-0.5 + u2 * (0.041_666_668 + u2 * (-0.001_388_888_9 + u2 * 0.000_024_801_588)));

    let quadrant = (q_f - 4.0 * (q_f * 0.25).floor()) as i32;
    match quadrant & 3 {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

/// Sine of `radians`, giving the same bits on every processor.
#[inline]
pub fn sin(radians: f32) -> f32 {
    sin_cos(radians).0
}

/// Cosine of `radians`, giving the same bits on every processor.
#[inline]
pub fn cos(radians: f32) -> f32 {
    sin_cos(radians).1
}

/// Four-quadrant arctangent in `[-π, π]`, giving the same bits on every processor.
#[inline]
pub fn atan2(y: f32, x: f32) -> f32 {
    if x == 0.0 && y == 0.0 {
        return 0.0;
    }
    let ax = x.abs();
    let ay = y.abs();
    let (mn, mx, swap) = if ay > ax {
        (ax, ay, true)
    } else {
        (ay, ax, false)
    };
    let a = mn / mx;

    // Reduce [0, 1] to [-tan(π/8), tan(π/8)] via atan(a) = π/4 + atan((a - 1)/(a + 1)).
    const TAN_PI_8: f32 = 0.414_213_56;
    let (t, offset) = if a > TAN_PI_8 {
        ((a - 1.0) / (a + 1.0), FRAC_PI_4)
    } else {
        (a, 0.0)
    };
    let t2 = t * t;
    let r = offset
        + t * (1.0
            + t2 * (-0.333_333_34
                + t2 * (0.2
                    + t2 * (-0.142_857_15
                        + t2 * (0.111_111_11 + t2 * (-0.090_909_09 + t2 * 0.076_923_08))))));

    let r = if swap { FRAC_PI_2 - r } else { r };
    let r = if x < 0.0 { PI - r } else { r };
    if y < 0.0 { -r } else { r }
}

/// Arcsine in `[-π/2, π/2]`, giving the same bits on every processor. Inputs outside `[-1, 1]`
/// are clamped.
#[inline]
pub fn asin(x: f32) -> f32 {
    let clamped = x.clamp(-1.0, 1.0);
    let abs = clamped.abs();
    let cos = ((1.0 - abs) * (1.0 + abs)).max(0.0).sqrt();
    atan2(clamped, cos)
}

/// Arccosine in `[0, π]`, giving the same bits on every processor. Inputs outside `[-1, 1]` are
/// clamped.
#[inline]
pub fn acos(x: f32) -> f32 {
    let clamped = x.clamp(-1.0, 1.0);
    let sin = ((1.0 - clamped) * (1.0 + clamped)).max(0.0).sqrt();
    atan2(sin, clamped)
}

/// `e` to the power of `x`, giving the same bits on every processor.
#[inline]
pub fn exp(x: f32) -> f32 {
    use core::f64::consts::{LN_2, LOG2_E};
    // Beyond these it is zero or endless.
    let x = f64::from(x).clamp(-120.0, 120.0);
    // So large a number has no place left for anything behind the point.
    const WHOLE: f64 = 1.5 * (1u64 << 52) as f64;
    let twos = (x * LOG2_E + WHOLE) - WHOLE;
    let r = x - twos * LN_2;
    // The series up to the eighth power, which is a tenth of what an `f32` can tell. In pairs, so
    // that the processor can work on several at once.
    let r2 = r * r;
    let low = (1.0 + r) + r2 * (1.0 / 2.0 + r * (1.0 / 6.0));
    let high = (1.0 / 24.0 + r * (1.0 / 120.0)) + r2 * (1.0 / 720.0 + r * (1.0 / 5040.0));
    let r4 = r2 * r2;
    let near = low + r4 * (high + r4 * (1.0 / 40320.0));
    let twos = f64::from_bits(((1023 + twos as i64) as u64) << 52);
    (near * twos) as f32
}

/// The natural logarithm of `x`, giving the same bits on every processor. Of nothing it is endless
/// below zero, and of less than nothing it is no number.
pub fn ln(x: f32) -> f32 {
    use core::f64::consts::{LN_2, SQRT_2};
    if x <= 0.0 || !x.is_finite() {
        return match x {
            0.0 => f32::NEG_INFINITY,
            f32::INFINITY => x,
            _ => f32::NAN,
        };
    }
    // In double precision no `f32` is too small to be written like this.
    let bits = f64::from(x).to_bits();
    let mut twos = (bits >> 52) as i64 - 1023;
    let mut part = f64::from_bits(bits & ((1 << 52) - 1) | 1023 << 52);
    if part > SQRT_2 {
        part *= 0.5;
        twos += 1;
    }
    let s = (part - 1.0) / (part + 1.0);
    let sum = (0..9)
        .rev()
        .fold(0.0, |sum, n| sum * s * s + 1.0 / f64::from(2 * n + 1));
    (2.0 * s * sum + twos as f64 * LN_2) as f32
}

/// A unit quaternion turning by `radians` about the unit vector `axis`, deterministic across
/// processors.
#[inline]
pub fn quat_from_axis_angle(axis: Vec3, radians: f32) -> Quat {
    let (s, c) = sin_cos(0.5 * radians);
    Quat::new(c, axis.x * s, axis.y * s, axis.z * s)
}

/// A unit quaternion that turns unit vector `from` onto unit vector `to`, without trigonometry.
#[inline]
pub fn quat_between(from: Vec3, to: Vec3) -> Quat {
    let mid = (from + to) * 0.5;
    let len_sq = mid.length_sq();
    if len_sq > 1e-10 {
        let v = from.cross(mid);
        let w = from.dot(mid);
        unit(Quat::new(w, v.x, v.y, v.z))
    } else {
        let (perp, _) = square(from);
        Quat::new(0.0, perp.x, perp.y, perp.z)
    }
}

/// What brings a matrix with that much on its diagonal near to one, so that its determinant is neither too
/// small nor too large for a number. What a turn weighs goes with the fifth power of the size: a
/// die has 10⁻⁷ kg m², a grain 10⁻¹¹ and a ship 10¹³, and a determinant has the third power of that.
#[inline]
pub fn near_one(diagonal: f32) -> f32 {
    1.0 / if diagonal > 0.0 { diagonal } else { 1.0 }
}

/// Solves a symmetric 2×2 system `[[a00, a01], [a01, a11]] * x = b` that gives nothing below zero, see
/// [`solve_what_moves`].
#[inline]
pub fn solve2(a00: f32, a01: f32, a11: f32, b: [f32; 2]) -> [f32; 2] {
    let s = near_one(a00 + a11);
    let (a00, a01, a11) = (a00 * s, a01 * s, a11 * s);
    let det = a00 * a11 - a01 * a01;
    if det > PLAIN {
        let inv = s / det;
        [
            inv * (a11 * b[0] - a01 * b[1]),
            inv * (a00 * b[1] - a01 * b[0]),
        ]
    } else {
        solve_what_moves([[a00, a01], [a01, a11]], b.map(|b| b * s))
    }
}

/// Solves `m * x = b` for a symmetric `m` that gives nothing below zero, see [`solve_what_moves`].
#[inline]
pub fn solve3(m: &Mat3, b: Vec3) -> Vec3 {
    let s = near_one(m.cols[0].x + m.cols[1].y + m.cols[2].z);
    let [c0, c1, c2] = m.cols.map(|c| c * s);
    let s0 = c1.cross(c2);
    let det = c0.dot(s0);
    if det > PLAIN {
        let inv = s / det;
        let s1 = c2.cross(c0);
        let s2 = c0.cross(c1);
        Vec3::new(inv * s0.dot(b), inv * s1.dot(b), inv * s2.dot(b))
    } else {
        let k = [c0, c1, c2].map(|c| c.to_array());
        Vec3::from_array(solve_what_moves(k, (b * s).to_array()))
    }
}

/// Inverse of a symmetric `m` that gives nothing below zero, in the directions in which it gives something,
/// see [`solve_what_moves`].
#[inline]
pub fn invert(m: &Mat3) -> Mat3 {
    let s = near_one(m.cols[0].x + m.cols[1].y + m.cols[2].z);
    let [c0, c1, c2] = m.cols.map(|c| c * s);
    let r0 = c1.cross(c2);
    let det = c0.dot(r0);
    if det > PLAIN {
        let inv = s / det;
        let r1 = c2.cross(c0);
        let r2 = c0.cross(c1);
        Mat3::from_cols(r0 * inv, r1 * inv, r2 * inv).transpose()
    } else {
        let k = [c0, c1, c2].map(|c| c.to_array());
        let [x, y, z] = invert_what_moves(k).map(|c| Vec3::from_array(c) * s);
        Mat3::from_cols(x, y, z)
    }
}

/// [`solve_what_moves`] for each axis.
#[cold]
#[inline(never)]
pub(crate) fn invert_what_moves(k: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].map(|axis| solve_what_moves(k, axis))
}

/// About its easiest axis a body has at least this part of all its inertia. Rounding is about a quarter of it.
const LEAST_INERTIA: f32 = 2e-6;

/// Inverse of the inertia `m` of one body, or zero if it has none. However thin the body is, it turns about
/// every axis, and never the wrong way: about its easiest one it is as hard to turn as rounding can tell.
#[inline]
pub fn invert_or_zero(m: &Mat3) -> Mat3 {
    let s = near_one(m.cols[0].x + m.cols[1].y + m.cols[2].z);
    let [mut c0, mut c1, mut c2] = m.cols.map(|c| c * s);
    if c0.dot(c1.cross(c2)) < 0.25 * LEAST_INERTIA {
        c0.x += LEAST_INERTIA;
        c1.y += LEAST_INERTIA;
        c2.z += LEAST_INERTIA;
    }
    let r0 = c1.cross(c2);
    let det = c0.dot(r0);
    if m.cols != [Vec3::ZERO; 3] && det > 0.0 {
        let inv = s / det;
        let r1 = c2.cross(c0);
        let r2 = c0.cross(c1);
        Mat3::from_cols(r0 * inv, r1 * inv, r2 * inv).transpose()
    } else {
        Mat3::ZERO
    }
}

/// Whether a number that somebody gave can be reckoned with. What is not a number cannot.
#[inline]
pub(crate) fn usable(v: f32) -> bool {
    v.abs() <= MOST_GIVEN
}

/// The same for something that is never below zero.
#[inline]
pub(crate) fn some(v: f32) -> bool {
    (0.0..=MOST_GIVEN).contains(&v)
}

/// The same for a place, a way or a speed.
#[inline]
pub(crate) fn usable_vec(v: Vec3) -> bool {
    v.length_sq() <= MOST_GIVEN * MOST_GIVEN
}

/// Where something is and how it is turned.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub at: Vec3,
    pub turn: Quat,
}

impl Default for Pose {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Pose {
    pub const IDENTITY: Self = Self {
        at: Vec3::ZERO,
        turn: Quat::IDENTITY,
    };

    #[inline]
    pub const fn new(at: Vec3, turn: Quat) -> Self {
        Self { at, turn }
    }

    /// A point from inside this pose to outside of it.
    #[inline]
    pub fn point(&self, p: Vec3) -> Vec3 {
        self.turn.rotate_vec(p) + self.at
    }

    /// A direction from inside this pose to outside of it.
    #[inline]
    pub fn way(&self, v: Vec3) -> Vec3 {
        self.turn.rotate_vec(v)
    }

    /// A point from outside to inside.
    #[inline]
    pub fn point_in(&self, p: Vec3) -> Vec3 {
        self.turn.conjugate().rotate_vec(p - self.at)
    }

    /// A direction from outside to inside.
    #[inline]
    pub fn way_in(&self, v: Vec3) -> Vec3 {
        self.turn.conjugate().rotate_vec(v)
    }

    /// `other`, which is given inside this one, seen from outside.
    #[inline]
    pub fn then(&self, other: &Self) -> Self {
        Self::new(self.point(other.at), self.turn * other.turn)
    }

    /// `other`, which is given outside, seen from inside this one.
    #[inline]
    pub fn seen(&self, other: &Self) -> Self {
        Self::new(self.point_in(other.at), self.turn.conjugate() * other.turn)
    }
}

/// `turn` after the rotation `by` (its axis times its angle, at most a whole turn), of length one again.
#[inline]
pub fn turned(turn: Quat, by: Vec3) -> Quat {
    let half = by * 0.5;
    let sq = half.length_sq();
    // The tangent of half the angle as a fraction (Padé), right to 1e-5 up to half a turn.
    let above = 1.0 - sq * (1.0 / 9.0 - sq * (1.0 / 945.0));
    let below = 1.0 - sq * (4.0 / 9.0 - sq * (1.0 / 63.0));
    let half = half * above;
    let change = Quat::new(0.0, half.x, half.y, half.z) * turn;
    let turn = Quat::new(
        turn.w * below,
        turn.x * below,
        turn.y * below,
        turn.z * below,
    );
    unit(Quat::new(
        turn.w + change.w,
        turn.x + change.x,
        turn.y + change.y,
        turn.z + change.z,
    ))
}

/// A quaternion of length one. Division and root are exact on every processor.
#[inline]
pub fn unit(q: Quat) -> Quat {
    let s = 1.0 / q.norm_sq().sqrt();
    Quat::new(q.w * s, q.x * s, q.y * s, q.z * s)
}

/// Any direction square to the unit vector `n`, and the one square to both. `n`, the first and the
/// second are right-handed. The same for the same `n` always.
#[inline(always)]
pub fn square(n: Vec3) -> (Vec3, Vec3) {
    // One of the components is at least 1/√3.
    let first = if n.x.abs() >= 0.57735 || n.y.abs() >= 0.57735 {
        Vec3::new(n.y, -n.x, 0.0)
    } else {
        Vec3::new(0.0, n.z, -n.y)
    };
    let first = first * (1.0 / first.length());
    (first, n.cross(first))
}

/// `r` × as a matrix.
#[inline]
pub fn skew(r: Vec3) -> Mat3 {
    Mat3::from_cols(
        Vec3::new(0.0, r.z, -r.y),
        Vec3::new(-r.z, 0.0, r.x),
        Vec3::new(r.y, -r.x, 0.0),
    )
}

/// `m` given inside `turn`, seen from outside: `R m Rᵀ`.
#[inline]
pub fn outside(turn: Quat, m: &Mat3) -> Mat3 {
    let r = turn.to_mat3();
    r * *m * r.transpose()
}

/// The box around `inner`, which stands in `pose`.
#[inline]
pub fn boxed(inner: Aabb, pose: &Pose) -> Aabb {
    let half = (inner.max - inner.min) * 0.5;
    let r = pose.turn.to_mat3();
    let reach = r.cols[0].abs() * half.x + r.cols[1].abs() * half.y + r.cols[2].abs() * half.z;
    let middle = pose.point((inner.max + inner.min) * 0.5);
    Aabb {
        min: middle - reach,
        max: middle + reach,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose() -> Pose {
        Pose::new(
            Vec3::new(1.0, -2.0, 3.0),
            unit(Quat::new(0.7, 0.1, -0.5, 0.3)),
        )
    }

    #[test]
    fn a_pose_undoes_itself() {
        let (a, p) = (pose(), Vec3::new(0.3, 5.0, -2.0));
        assert!(a.point_in(a.point(p)).approx_eq(p, 1e-5));
        assert!(a.way_in(a.way(p)).approx_eq(p, 1e-5));
        let b = Pose::new(p, unit(Quat::new(0.2, 0.9, 0.1, 0.0)));
        let back = a.then(&a.seen(&b));
        assert!(back.at.approx_eq(b.at, 1e-5));
        assert!(back.point(p).approx_eq(b.point(p), 1e-4));
    }

    #[test]
    fn square_is_right_handed() {
        for n in [
            Vec3::X,
            Vec3::Y,
            Vec3::Z,
            Vec3::new(1.0, 1.0, 1.0).normalize(),
            -Vec3::Z,
        ] {
            let (a, b) = square(n);
            assert!(a.dot(n).abs() < 1e-6 && (a.length() - 1.0).abs() < 1e-6);
            assert!(a.cross(b).approx_eq(n, 1e-6));
        }
    }

    #[test]
    fn skew_is_the_cross_product() {
        let (a, b) = (Vec3::new(1.0, 2.0, 3.0), Vec3::new(-4.0, 0.5, 2.0));
        assert!(skew(a).mul_vec3(b).approx_eq(a.cross(b), 1e-6));
    }

    #[test]
    fn a_small_turn_turns_the_way_it_says() {
        let q = turned(Quat::IDENTITY, Vec3::new(0.0, 0.01, 0.0));
        assert!(q.rotate_vec(Vec3::Z).x > 0.0099);
    }

    #[test]
    fn powers_match_double_precision() {
        for i in -8_000..=8_000 {
            let x = i as f32 * 0.01;
            let right = f64::from(x).exp();
            assert!((f64::from(exp(x)) / right - 1.0).abs() < 1.2e-7, "{x}");
            let (x, exact) = (exp(x), f64::from(exp(x)).ln());
            let off = (f64::from(ln(x)) - exact).abs();
            assert!(off <= 1.2e-7 * exact.abs(), "{x}: {off}");
        }
        assert_eq!(
            (exp(0.0), exp(-200.0), exp(200.0)),
            (1.0, 0.0, f32::INFINITY)
        );
        assert_eq!((ln(1.0), ln(0.0)), (0.0, f32::NEG_INFINITY));
        assert!(ln(-1.0).is_nan() && ln(f32::NAN).is_nan() && exp(f32::NAN).is_nan());
        assert!((ln(1e-44) - 1e-44f64.ln() as f32).abs() < 0.1);
    }

    #[test]
    fn a_large_turn_goes_as_far_as_it_says() {
        for i in 1..60 {
            let angle = i as f32 * 0.1;
            let axis = Vec3::new(0.6, 0.0, 0.8);
            let (got, right) = (
                turned(Quat::IDENTITY, axis * angle),
                quat_from_axis_angle(axis, angle),
            );
            let off = (got * right.conjugate()).to_xyzw();
            let off = 2.0 * Vec3::new(off[0], off[1], off[2]).length();
            let most = if angle < 3.2 { 2e-5 } else { 0.03 };
            assert!(off < most, "{angle}: {off}");
        }
    }

    #[test]
    fn trig_matches_double_precision_closely() {
        let mut max_sin = 0.0_f64;
        let mut max_cos = 0.0_f64;
        for i in -10_000..=10_000 {
            let x = i as f32 * 0.01;
            let (s, c) = sin_cos(x);
            let xd = f64::from(x);
            max_sin = max_sin.max((f64::from(s) - xd.sin()).abs());
            max_cos = max_cos.max((f64::from(c) - xd.cos()).abs());
            assert_eq!(s, sin(x));
            assert_eq!(c, cos(x));
        }
        assert!(max_sin < 5e-6, "max sin error {max_sin}");
        assert!(max_cos < 5e-6, "max cos error {max_cos}");

        // Tighter bound on a single turn.
        let mut turn_err = 0.0_f64;
        for i in -4096..=4096 {
            let x = i as f32 * (TAU / 4096.0);
            let (s, c) = sin_cos(x);
            let xd = f64::from(x);
            turn_err = turn_err
                .max((f64::from(s) - xd.sin()).abs())
                .max((f64::from(c) - xd.cos()).abs());
        }
        assert!(turn_err < 1e-6, "single-turn error {turn_err}");
    }

    #[test]
    fn atan2_asin_acos_match_double_precision() {
        assert_eq!(atan2(0.0, 0.0), 0.0);
        let mut max_atan2 = 0.0_f64;
        for i in 0..7200 {
            let theta = (i as f64 / 7200.0) * core::f64::consts::TAU - core::f64::consts::PI;
            let y = theta.sin() as f32;
            let x = theta.cos() as f32;
            let got = f64::from(atan2(y, x));
            let want = f64::from(y).atan2(f64::from(x));
            let mut diff = (got - want).abs();
            if diff > core::f64::consts::PI {
                diff = core::f64::consts::TAU - diff;
            }
            max_atan2 = max_atan2.max(diff);
        }
        assert!(max_atan2 < 1e-6, "max atan2 error {max_atan2}");

        let mut max_asin = 0.0_f64;
        let mut max_acos = 0.0_f64;
        for i in -2000..=2000 {
            let x = i as f32 / 2000.0;
            let xd = f64::from(x);
            max_asin = max_asin.max((f64::from(asin(x)) - xd.asin()).abs());
            max_acos = max_acos.max((f64::from(acos(x)) - xd.acos()).abs());
        }
        assert!(max_asin < 1e-6, "max asin error {max_asin}");
        assert!(max_acos < 1e-6, "max acos error {max_acos}");
        assert!((asin(1.5) - FRAC_PI_2).abs() < 1e-6);
        assert!((asin(-1.5) + FRAC_PI_2).abs() < 1e-6);
        assert!(acos(1.5).abs() < 1e-6);
        assert!((acos(-1.5) - PI).abs() < 1e-6);
    }

    #[test]
    fn unwind_keeps_angles_within_half_a_turn() {
        for k in -20..=20 {
            let a = 0.37 + k as f32 * TAU;
            let u = unwind(a);
            assert!((-PI..=PI).contains(&u), "{a} -> {u}");
            assert!((u - 0.37).abs() < 1e-4, "{a} -> {u}");
        }
    }

    #[test]
    fn linear_solvers_and_quat_helpers_work() {
        let x = solve2(4.0, 1.0, 3.0, [5.0, 4.0]);
        assert!((4.0 * x[0] + x[1] - 5.0).abs() < 1e-6);
        assert!((x[0] + 3.0 * x[1] - 4.0).abs() < 1e-6);
        assert_eq!(solve2(0.0, 0.0, 0.0, [1.0, 2.0]), [0.0, 0.0]);

        let m = Mat3::from_cols(
            Vec3::new(3.0, 1.0, 0.0),
            Vec3::new(1.0, 4.0, 1.0),
            Vec3::new(0.0, 1.0, 5.0),
        );
        let b = Vec3::new(2.0, -3.0, 7.0);
        let s = solve3(&m, b);
        assert!((m * s).approx_eq(b, 1e-5));
        let inv = invert_or_zero(&m);
        assert!((m * inv).approx_eq(Mat3::IDENTITY, 1e-5));
        assert_eq!(invert_or_zero(&Mat3::ZERO), Mat3::ZERO);
        // From grains to ships.
        for e in -30..=30 {
            let size = 10f32.powi(e);
            let of =
                |m: &Mat3, by: f32| Mat3::from_cols(m.cols[0] * by, m.cols[1] * by, m.cols[2] * by);
            let large = of(&m, size);
            let back = invert_or_zero(&large);
            assert!(of(&back, size).approx_eq(inv, 1e-5), "10^{e}: {back:?}");
            assert!((solve3(&large, b) * size).approx_eq(s, 1e-5), "10^{e}");
            let two = solve2(4.0 * size, size, 3.0 * size, [5.0, 4.0]);
            assert!((two[0] * size - x[0]).abs() < 1e-5, "10^{e}: {two:?}");
        }

        let a = Vec3::new(1.0, 2.0, 3.0).normalize();
        let c = Vec3::new(-2.0, 1.0, 0.5).normalize();
        assert!(quat_between(a, c).rotate_vec(a).approx_eq(c, 1e-5));
        assert!(quat_between(a, -a).rotate_vec(a).approx_eq(-a, 1e-5));

        let q = quat_from_axis_angle(Vec3::Y, FRAC_PI_2);
        assert!(q.rotate_vec(Vec3::X).approx_eq(-Vec3::Z, 1e-5));
    }
}
