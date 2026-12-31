//! Choosing a velocity that collides with nobody, after van den Berg, Guy, Lin
//! and Manocha, "Reciprocal n-body collision avoidance": every neighbour and
//! wall forbids a half of the velocity plane, and a small linear program finds
//! the allowed velocity closest to the preferred one.

use foundation::vec::Vec2;

use crate::geom::cross;

const EPSILON: f32 = 1.0e-5;

/// Velocities on the left of the line are allowed.
#[derive(Clone, Copy)]
pub(crate) struct Line {
    point: Vec2,
    direction: Vec2,
}

impl Line {
    pub(crate) fn forbids(&self, velocity: Vec2) -> f32 {
        cross(self.direction, self.point - velocity)
    }
}

/// The limit a wall sets: towards it no faster than would reach it in
/// `horizon` seconds. `away` is the unit vector from the wall to the agent.
pub(crate) fn wall_line(away: Vec2, distance: f32, horizon: f32) -> Line {
    Line {
        point: away * (-distance / horizon),
        direction: Vec2::new(away.y, -away.x),
    }
}

/// The limit of a wall for someone at `me`, on its left seen from `a` to `b`, who wants to go past
/// one of its ends: to stay on that side of it. `None` if the wish leads into the wall.
pub(crate) fn past_wall(me: Vec2, a: Vec2, b: Vec2, wish: Vec2) -> Option<Line> {
    // A way leads right along the end, to within what rounding makes of that.
    const GRAZE: f32 = 0.02;
    // Towards `b` the wall is on the right, and towards `a` on the left.
    [(b, 1.0), (a, -1.0)].into_iter().find_map(|(end, hand)| {
        let to = end - me;
        let length = to.length();
        let line = Line {
            point: Vec2::ZERO,
            direction: to * (hand / length.max(EPSILON)),
        };
        let graze = GRAZE * wish.length();
        (length > 1.0e-3 && line.forbids(wish) <= graze).then_some(line)
    })
}

/// The limit a neighbour sets. `offset` leads from me to it, `radius` is the
/// sum of both, and `share` is my part of getting out of the way.
#[allow(clippy::too_many_arguments)]
pub(crate) fn neighbor_line(
    offset: Vec2,
    velocity: Vec2,
    their_velocity: Vec2,
    radius: f32,
    horizon: f32,
    step: f32,
    share: f32,
) -> Line {
    let relative = velocity - their_velocity;
    let distance_sq = offset.length_sq();
    let radius_sq = radius * radius;
    let (direction, change) = if distance_sq > radius_sq {
        let w = relative - offset * (1.0 / horizon);
        let w_sq = w.length_sq();
        let along = w.dot(offset);
        if along < 0.0 && along * along > radius_sq * w_sq {
            // The rounded front of the cone.
            let length = w_sq.sqrt();
            let unit = w * (1.0 / length);
            (
                Vec2::new(unit.y, -unit.x),
                unit * (radius / horizon - length),
            )
        } else {
            let leg = (distance_sq - radius_sq).max(0.0).sqrt();
            let direction = if cross(offset, w) > 0.0 {
                Vec2::new(
                    offset.x * leg - offset.y * radius,
                    offset.x * radius + offset.y * leg,
                ) * (1.0 / distance_sq)
            } else {
                Vec2::new(
                    offset.x * leg + offset.y * radius,
                    -offset.x * radius + offset.y * leg,
                ) * (-1.0 / distance_sq)
            };
            (direction, direction * relative.dot(direction) - relative)
        }
    } else {
        // Already touching: part within one step.
        let w = relative - offset * (1.0 / step);
        let length = w.length();
        let unit = if length > EPSILON {
            w * (1.0 / length)
        } else {
            Vec2::new(1.0, 0.0)
        };
        (Vec2::new(unit.y, -unit.x), unit * (radius / step - length))
    };
    Line {
        point: velocity + change * share,
        direction,
    }
}

/// The velocity on line `number` closest to the wish that all earlier lines and
/// the speed limit allow.
fn on_line(
    lines: &[Line],
    number: usize,
    speed: f32,
    wish: Vec2,
    direction_only: bool,
) -> Option<Vec2> {
    let line = lines[number];
    let along = line.point.dot(line.direction);
    let discriminant = along * along + speed * speed - line.point.length_sq();
    if discriminant < 0.0 {
        return None;
    }
    let root = discriminant.sqrt();
    let (mut low, mut high) = (-along - root, -along + root);
    for other in &lines[..number] {
        let denominator = cross(line.direction, other.direction);
        let numerator = cross(other.direction, line.point - other.point);
        if denominator.abs() <= EPSILON {
            if numerator < 0.0 {
                return None;
            }
            continue;
        }
        let t = numerator / denominator;
        if denominator >= 0.0 {
            high = high.min(t);
        } else {
            low = low.max(t);
        }
        if low > high {
            return None;
        }
    }
    let t = if direction_only {
        if wish.dot(line.direction) > 0.0 {
            high
        } else {
            low
        }
    } else {
        line.direction.dot(wish - line.point).clamp(low, high)
    };
    Some(line.point + line.direction * t)
}

/// Returns how many of the lines could be satisfied, in order.
fn program(
    lines: &[Line],
    speed: f32,
    wish: Vec2,
    direction_only: bool,
    result: &mut Vec2,
) -> usize {
    *result = if direction_only {
        wish * speed
    } else if wish.length_sq() > speed * speed {
        wish.normalize() * speed
    } else {
        wish
    };
    for (number, line) in lines.iter().enumerate() {
        if line.forbids(*result) > 0.0 {
            match on_line(lines, number, speed, wish, direction_only) {
                Some(found) => *result = found,
                None => return number,
            }
        }
    }
    lines.len()
}

/// The velocity closest to `wish`, no faster than `speed`. The first `walls`
/// lines always hold; when the others cannot all be met, the one broken worst
/// is broken as little as possible.
pub(crate) fn solve(lines: &[Line], walls: usize, speed: f32, wish: Vec2) -> Vec2 {
    let mut result = Vec2::ZERO;
    let met = program(lines, speed, wish, false, &mut result);
    if met == lines.len() {
        return result;
    }
    let mut allowed = 0.0;
    let mut projected: Vec<Line> = Vec::with_capacity(lines.len());
    for number in met.max(walls)..lines.len() {
        let line = lines[number];
        if line.forbids(result) <= allowed {
            continue;
        }
        projected.clear();
        projected.extend_from_slice(&lines[..walls]);
        for other in &lines[walls..number] {
            let denominator = cross(line.direction, other.direction);
            let point = if denominator.abs() <= EPSILON {
                if line.direction.dot(other.direction) > 0.0 {
                    continue;
                }
                (line.point + other.point) * 0.5
            } else {
                let t = cross(other.direction, line.point - other.point) / denominator;
                line.point + line.direction * t
            };
            projected.push(Line {
                point,
                direction: (other.direction - line.direction).normalize(),
            });
        }
        let before = result;
        let inward = Vec2::new(-line.direction.y, line.direction.x);
        if program(&projected, speed, inward, true, &mut result) < projected.len() {
            result = before;
        }
        allowed = line.forbids(result);
    }
    // Walls that could not all be met leave standing still as the safe choice.
    if lines[..walls]
        .iter()
        .any(|line| line.forbids(result) > 1.0e-3)
    {
        return Vec2::ZERO;
    }
    result
}
