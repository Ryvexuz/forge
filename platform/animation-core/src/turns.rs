//! Slerps for whole poses.
//!
//! A pose is mixed from a hundred turns or more, and there are hundreds of figures. One slerp by way
//! of angles takes an arc cosine and three sines, and none of that can be done for several joints at
//! once. For turns that are not far apart the two weights are short sums instead, after D. Eberly, "A
//! Fast and Accurate Algorithm for Computing SLERP" (2011): with `x` as the cosine of the angle and
//! `b(i) = (t²/(i(2i+1)) - i/(2i+1))·(x - 1)`, `sin(t·angle)/sin(angle)` is
//! `t·(1 + b(1)·(1 + b(2)·(1 + …)))`. That is as exact as the sines are.

use crate::math::{Quat, Transform};

/// Joints that are done together.
const WIDE: usize = 4;
/// Turns whose cosine is less than this go by way of angles.
const NEAR: f64 = 0.8;
/// Enough of the sum for [`NEAR`]: what comes after it is less than the last digit.
const TERMS: usize = 16;

/// `1/(i(2i+1))` and `i/(2i+1)`.
const FACTORS: [[f64; 2]; TERMS] = {
    let mut out = [[0.0; 2]; TERMS];
    let mut at = 0;
    while at < TERMS {
        let i = (at + 1) as f64;
        let above = 2.0 * i + 1.0;
        out[at] = [1.0 / (i * above), i / above];
        at += 1;
    }
    out
};

/// Part of the way from one turn to another, with what the sums need of it.
#[derive(Clone, Copy)]
struct Part {
    t: f64,
    left: f64,
    from: [f64; TERMS],
    to: [f64; TERMS],
}

impl Part {
    /// `t` is above 0 and below 1.
    fn new(t: f64) -> Self {
        let left = 1.0 - t;
        let factors = |t: f64| FACTORS.map(|[by, less]| t * t * by - less);
        Self {
            t,
            left,
            from: factors(left),
            to: factors(t),
        }
    }

    /// How much of both turns there is, by the cosine of the angle between them, from 0 to 1.
    #[inline(always)]
    fn weights(&self, cosine: &[f64; WIDE]) -> [[f64; WIDE]; 2] {
        let mut from = [1.0; WIDE];
        let mut to = [1.0; WIDE];
        for i in (0..TERMS).rev() {
            for lane in 0..WIDE {
                let x = cosine[lane] - 1.0;
                from[lane] = 1.0 + self.from[i] * x * from[lane];
                to[lane] = 1.0 + self.to[i] * x * to[lane];
            }
        }
        for lane in 0..WIDE {
            from[lane] *= self.left;
            to[lane] *= self.t;
            if cosine[lane] < NEAR {
                let angle = cosine[lane].min(1.0).acos();
                let sine = angle.sin();
                from[lane] = (self.left * angle).sin() / sine;
                to[lane] = (self.t * angle).sin() / sine;
            }
        }
        [from, to]
    }
}

/// Turns of several joints: all `x`, all `y`, all `z` and all `w`.
type Turns = [[f64; WIDE]; 4];

const NONE: Turns = [[0.0; WIDE], [0.0; WIDE], [0.0; WIDE], [1.0; WIDE]];

#[inline(always)]
fn dot(a: &Turns, b: &Turns) -> [f64; WIDE] {
    std::array::from_fn(|lane| {
        a[0][lane] * b[0][lane]
            + a[1][lane] * b[1][lane]
            + a[2][lane] * b[2][lane]
            + a[3][lane] * b[3][lane]
    })
}

#[inline(always)]
fn normalize(turns: &mut Turns) {
    let mut long = dot(turns, turns);
    for long in &mut long {
        *long = long.sqrt();
    }
    let fits = |long: &f64| *long > 1e-12 && *long < f64::INFINITY;
    if !long.iter().all(fits) {
        // As `Quat::normalized` has it.
        for (lane, long) in long.iter_mut().enumerate().filter(|(_, long)| !fits(long)) {
            *long = 1.0;
            for (numbers, none) in turns.iter_mut().zip(NONE) {
                numbers[lane] = none[lane];
            }
        }
    }
    for numbers in turns {
        for lane in 0..WIDE {
            numbers[lane] /= long[lane];
        }
    }
}

#[inline(always)]
fn slerp(mut a: Turns, mut b: Turns, part: &Part) -> Turns {
    normalize(&mut a);
    normalize(&mut b);
    let mut cosine = dot(&a, &b);
    let mut side = [1.0; WIDE];
    for lane in 0..WIDE {
        side[lane] = if cosine[lane] < 0.0 { -1.0 } else { 1.0 };
        cosine[lane] = cosine[lane].abs();
    }
    let [from, to] = part.weights(&cosine);
    let mut out = NONE;
    for number in 0..4 {
        for lane in 0..WIDE {
            out[number][lane] =
                a[number][lane] * from[lane] + b[number][lane] * (to[lane] * side[lane]);
        }
    }
    normalize(&mut out);
    out
}

/// The same with four numbers in a register. It rounds in the same way.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx")]
fn slerp_wide(a: &Turns, b: &Turns, part: &Part) -> Turns {
    slerp(*a, *b, part)
}

fn slerp_best(a: &Turns, b: &Turns, part: &Part) -> Turns {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx") {
        // SAFETY: The processor can do what `slerp_wide` needs, as asked right before.
        return unsafe { slerp_wide(a, b, part) };
    }
    slerp(*a, *b, part)
}

/// Slerps that wait until there are enough for one go.
struct Gather<'a> {
    part: Part,
    out: &'a mut [Transform],
    a: Turns,
    b: Turns,
    joints: [usize; WIDE],
    count: usize,
}

impl<'a> Gather<'a> {
    fn new(part: Part, out: &'a mut [Transform]) -> Self {
        Self {
            part,
            out,
            a: NONE,
            b: NONE,
            joints: [0; WIDE],
            count: 0,
        }
    }

    #[inline(always)]
    fn add(&mut self, joint: usize, a: [f64; 4], b: [f64; 4]) {
        for number in 0..4 {
            self.a[number][self.count] = a[number];
            self.b[number][self.count] = b[number];
        }
        self.joints[self.count] = joint;
        self.count += 1;
        if self.count == WIDE {
            self.finish();
        }
    }

    #[inline(always)]
    fn lerp(&mut self, joint: usize, b: &Transform) {
        let a = &mut self.out[joint];
        a.translation = a.translation.lerp(b.translation, self.part.t);
        a.scale = a.scale.lerp(b.scale, self.part.t);
        let turn = numbers(a.rotation);
        self.add(joint, turn, numbers(b.rotation));
    }

    fn finish(&mut self) {
        if self.count == 0 {
            return;
        }
        let done = slerp_best(&self.a, &self.b, &self.part);
        for (lane, joint) in self.joints[..self.count].iter().enumerate() {
            let [x, y, z, w] = done;
            self.out[*joint].rotation = Quat::new(x[lane], y[lane], z[lane], w[lane]);
        }
        self.count = 0;
    }
}

fn numbers(q: Quat) -> [f64; 4] {
    [q.x, q.y, q.z, q.w]
}

/// Which joints of a pose count. All do without a list.
pub(crate) type Needed<'a> = Option<&'a [bool]>;

#[inline(always)]
pub(crate) fn needs(needed: Needed<'_>, joint: usize) -> bool {
    needed.is_none_or(|needed| needed[joint])
}

/// Turns `joints` part of the way from what one row has for them to what the next one has.
pub(crate) fn between_rows(
    joints: &[usize],
    [a, b]: [&[[f32; 4]]; 2],
    t: f64,
    needed: Needed<'_>,
    out: &mut [Transform],
) {
    let rows = joints.iter().zip(a.iter().zip(b));
    let rows = rows.filter(|(joint, _)| needs(needed, **joint));
    if t <= 0.0 {
        for (joint, (a, _)) in rows {
            let [x, y, z, w] = a.map(f64::from);
            out[*joint].rotation = Quat::new(x, y, z, w).normalized();
        }
        return;
    }
    let mut gather = Gather::new(Part::new(t), out);
    for (joint, (a, b)) in rows {
        gather.add(*joint, a.map(f64::from), b.map(f64::from));
    }
    gather.finish();
}

/// Takes a pose part of the way to another one, as [`Transform::lerp`] does for one joint.
pub(crate) fn blend_into(out: &mut [Transform], other: &[Transform], t: f64, needed: Needed<'_>) {
    if t <= 0.0 || t >= 1.0 {
        for (joint, (a, b)) in out.iter_mut().zip(other).enumerate() {
            if needs(needed, joint) {
                *a = a.lerp(*b, t);
            }
        }
        return;
    }
    let mut gather = Gather::new(Part::new(t), out);
    for (joint, b) in other.iter().enumerate() {
        if needs(needed, joint) {
            gather.lerp(joint, b);
        }
    }
    gather.finish();
}

/// The same with a part of the way for each joint. Those with 0 stay as they are.
pub(crate) fn blend_each(
    out: &mut [Transform],
    other: &[Transform],
    parts: impl Iterator<Item = f64>,
) {
    let mut gather = Gather::new(Part::new(0.5), out);
    for ((joint, b), t) in other.iter().enumerate().zip(parts) {
        if t >= 1.0 {
            let a = &mut gather.out[joint];
            *a = a.lerp(*b, t);
        } else if t > 0.0 {
            if t != gather.part.t {
                gather.finish();
                gather.part = Part::new(t);
            }
            gather.lerp(joint, b);
        }
    }
    gather.finish();
}

/// A pose between two others. `t` is above 0 and below 1.
pub(crate) fn blend(a: &[Transform], b: &[Transform], t: f64) -> Vec<Transform> {
    let mut out = a.to_vec();
    blend_into(&mut out, b, t, None);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Vec3;

    fn turn(seed: usize) -> Quat {
        let at = |by: f64| (seed as f64 * by).sin();
        let axis = Vec3::new(at(1.3), at(2.1), at(0.7));
        Quat::from_axis_angle(axis, 3.1 * at(0.37))
    }

    #[test]
    fn many_slerps_at_once_are_the_same_as_one_by_one() {
        let pose = |from: usize, near: f64| -> Vec<Transform> {
            let joint = |at: usize| {
                let other = Quat::from_axis_angle(Vec3::Y, near * at as f64);
                Transform {
                    translation: Vec3::new(at as f64, from as f64, 1.0),
                    rotation: turn(at) * other * Quat::slerp(Quat::IDENTITY, turn(from), near),
                    scale: Vec3::ONE * (1.0 + at as f64),
                }
            };
            (0..61).map(joint).collect()
        };
        let far = |a: Quat, b: Quat| {
            let [a, b] = [numbers(a), numbers(b)];
            let off = |side: f64| {
                let both = a.iter().zip(b);
                both.map(|(a, b)| (a - b * side).abs()).fold(0.0, f64::max)
            };
            off(1.0).min(off(-1.0))
        };
        // Everything from no way at all to more than half a turn.
        for near in [0.0, 1e-9, 1e-4, 0.01, 0.1, 0.4, 1.0] {
            let (a, b) = (pose(3, 0.0), pose(8, near));
            for t in [0.0, 1e-6, 0.25, 0.5, 0.9, 1.0 - 1e-9, 1.0] {
                let mut done = a.clone();
                blend_into(&mut done, &b, t, None);
                for (done, (a, b)) in done.iter().zip(a.iter().zip(&b)) {
                    let one = a.lerp(*b, t);
                    let exact = Quat(exact(a.rotation, b.rotation, t));
                    assert!(far(done.rotation, exact) < 2e-15, "{near} {t}");
                    assert_eq!((done.translation, done.scale), (one.translation, one.scale));
                }
            }
        }
    }

    /// By way of angles that are exact for small ones as well.
    fn exact(a: Quat, b: Quat, t: f64) -> foundation::quat::DQuat {
        let (a, b) = (a.normalized(), b.normalized());
        let b = if a.dot(b) < 0.0 { b.negated() } else { b };
        let mut apart = 0.0;
        for (a, b) in numbers(a).into_iter().zip(numbers(b)) {
            apart += (a - b) * (a - b);
        }
        let angle = 2.0 * (0.5 * apart.sqrt()).asin();
        if angle == 0.0 {
            return a.0;
        }
        let [from, to] = [1.0 - t, t].map(|t| (t * angle).sin() / angle.sin());
        let [x, y, z, w] = [0, 1, 2, 3].map(|at| numbers(a)[at] * from + numbers(b)[at] * to);
        foundation::quat::DQuat { w, x, y, z }.normalize()
    }

    #[test]
    fn joints_that_nobody_needs_stay() {
        let mut out = vec![Transform::IDENTITY; 6];
        let other: Vec<Transform> = (0..6)
            .map(|at| Transform {
                rotation: turn(at + 1),
                ..Transform::IDENTITY
            })
            .collect();
        let needed = [false, true, false, true, true, false];
        blend_into(&mut out, &other, 0.5, Some(&needed));
        for (joint, needed) in needed.into_iter().enumerate() {
            assert_eq!(out[joint] != Transform::IDENTITY, needed);
        }
    }
}
