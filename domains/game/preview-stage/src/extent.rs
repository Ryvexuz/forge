//! Where most of an effect shows, and when.

use std::time::{Duration, Instant};

use foundation::vec::{DVec3, Vec3};
use vfx::{Air, Place, Running, Solid};

/// Seconds of one step while looking.
pub const LOOK_STEP: f32 = 1.0 / 30.0;
/// An effect is looked at for three seconds.
const STEPS: u32 = 90;

/// Flat ground at a height of zero.
pub struct Floor;

impl Solid for Floor {
    fn ray(&self, from: Vec3, way: Vec3, reach: f32) -> Option<(f32, Vec3)> {
        let away = -from.y / way.y;
        (way.y < 0.0 && from.y >= 0.0 && away <= reach).then_some((away, Vec3::Y))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Extent {
    pub middle: DVec3,
    pub radius: f64,
    /// After so many steps of [`LOOK_STEP`] there is the most to see.
    pub best: u32,
}

/// Looks at the first seconds of an effect that has just begun, but not for longer than
/// `patience`. The last wisps of smoke do not count, or the fire below them would be tiny.
pub fn extent(
    mut running: Running,
    place: Place,
    air: &Air,
    floor: Option<&dyn Solid>,
    patience: Duration,
) -> Extent {
    let begin = Instant::now();
    let mut seen: Vec<(DVec3, f64)> = Vec::new();
    let mut best = (0.0, 0);
    for step in 0..STEPS {
        running.step(LOOK_STEP, place, air, floor);
        if step % 6 == 0 {
            let before = seen.len();
            for batch in running.batches() {
                batch.draw(1.0, &mut seen, |drawn| {
                    let [r, g, b, a] = drawn.color.map(f64::from);
                    let size = f64::from(drawn.size);
                    let strength = 0.02 + r.max(g).max(b).clamp(0.0, 4.0);
                    (drawn.position.into(), a * size * size * strength)
                });
            }
            let now: f64 = seen[before..].iter().map(|(_, weight)| weight).sum();
            if now > best.0 {
                best = (now, step + 1);
            }
        }
        if begin.elapsed() > patience {
            break;
        }
    }
    let (middle, radius) = most(&seen).unwrap_or((DVec3::ZERO, 1.0));
    Extent {
        middle,
        radius: radius.max(0.2),
        best: best.1,
    }
}

/// The middle and radius of where most of the points are, given how much each of them counts.
fn most(points: &[(DVec3, f64)]) -> Option<(DVec3, f64)> {
    let all: f64 = points.iter().map(|(_, weight)| weight).sum();
    if !(all > 0.0 && all.is_finite()) {
        return None;
    }
    let mean = |of: &dyn Fn(DVec3) -> DVec3| {
        let sum = points.iter().map(|&(at, weight)| of(at) * weight);
        sum.fold(DVec3::ZERO, |sum, part| sum + part) * (1.0 / all)
    };
    let middle = mean(&|at| at);
    let apart = mean(&|at| (at - middle) * (at - middle));
    // Twice the usual distance holds nearly all of them.
    let widest = apart.x.max(apart.y).max(apart.z).sqrt();
    Some((middle, 2.5 * widest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_hardly_shows_does_not_count() {
        let fire = |i: i32| (DVec3::new(f64::from(i % 5) * 0.1, 1.0, 0.0), 1.0);
        let mut points: Vec<_> = (0..100).map(fire).collect();
        points.push((DVec3::new(0.0, 50.0, 0.0), 1e-4));
        let (middle, radius) = most(&points).unwrap();
        assert!((middle - DVec3::new(0.2, 1.0, 0.0)).length() < 0.01);
        assert!((0.2..0.5).contains(&radius), "{radius}");
        assert_eq!(most(&[]), None);
    }

    #[test]
    fn the_floor_is_only_hit_from_above() {
        let down = Vec3::new(0.0, -1.0, 0.0);
        let from = Vec3::new(1.0, 2.0, 0.0);
        assert_eq!(Floor.ray(from, down, 3.0), Some((2.0, Vec3::Y)));
        assert_eq!(Floor.ray(from, down, 1.0), None);
        assert_eq!(Floor.ray(from, Vec3::Y, 9.0), None);
        assert_eq!(Floor.ray(from, Vec3::X, 9.0), None);
        assert_eq!(Floor.ray(from * -1.0, down, 9.0), None);
    }
}
