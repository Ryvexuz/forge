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

/// The limit of wall `number` for someone at `me`, on the left of all of them seen from their first
/// end to their second, who wants to go past one of its ends: to stay on that side of it. `None` if
/// the wish leads into the wall. The limit never forbids the wish itself, so however many walls
/// there are, together they leave a way to go.
pub(crate) fn past_wall(
    me: Vec2,
    walls: &[(Vec2, Vec2)],
    number: usize,
    wish: Vec2,
) -> Option<Line> {
    // A way leads right along the end, to within what rounding makes of that.
    const GRAZE: f32 = 0.02;
    let speed = wish.length();
    let (a, b) = walls[number];
    let ahead = wish * (1.0 / speed.max(EPSILON));
    // How far to the left of the wish a point is seen: up to 1 ahead, more than that behind.
    let turn = |to: Vec2| {
        let sine = cross(ahead, to) / to.length().max(EPSILON);
        if ahead.dot(to) >= 0.0 {
            sine
        } else {
            (2.0 - sine.abs()).copysign(sine)
        }
    };
    // Towards `b` the wall is on the right, and towards `a` on the left.
    [(a, b, 1.0), (b, a, -1.0)]
        .into_iter()
        .find_map(|(start, end, hand)| {
            let to = end - me;
            let length = to.length();
            if length <= 1.0e-3 {
                return None;
            }
            let forward = to * (1.0 / length);
            let off = cross(forward, wish) * hand;
            if off < -GRAZE * speed {
                return None;
            }
            // Right at a corner, the wall that goes on from there may close that side more than
            // this one closes the other. Then the way leads around both on the other side.
            let own = turn(start - me).abs();
            let closed = off <= GRAZE * speed
                && walls.iter().any(|&(first, second)| {
                    let (joint, far) = if hand > 0.0 {
                        (first, second)
                    } else {
                        (second, first)
                    };
                    joint.distance(end) < 1.0e-3 && turn(far - me) * hand > own
                });
            let hand = if closed { -hand } else { hand };
            let line = |direction: Vec2| Line {
                point: Vec2::ZERO,
                direction: direction * hand,
            };
            let past = line(forward);
            Some(if past.forbids(wish) > 0.0 {
                line(ahead)
            } else {
                past
            })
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
/// is broken as little as possible, and the answer says so with `false`.
pub(crate) fn solve(lines: &[Line], walls: usize, speed: f32, wish: Vec2) -> (Vec2, bool) {
    let mut result = Vec2::ZERO;
    let met = program(lines, speed, wish, false, &mut result);
    if met == lines.len() {
        return (result, true);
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
        return (Vec2::ZERO, false);
    }
    (result, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32, y: f32) -> Vec2 {
        Vec2::new(x, y)
    }

    /// The velocity of someone at `me` who wants `wish`, with walls that all stand in the way.
    fn past(me: Vec2, walls: &[(Vec2, Vec2)], wish: Vec2, others: &[Line]) -> Vec2 {
        let lines = (0..walls.len()).filter_map(|n| past_wall(me, walls, n, wish));
        let mut lines: Vec<Line> = lines.collect();
        let count = lines.len();
        lines.extend_from_slice(others);
        solve(&lines, count, 6.0, wish).0
    }

    /// Between two trunks as far apart as the walker is wide: past the end of one on the right, and
    /// then of one on the left that is a little further round.
    #[test]
    fn a_way_that_bends_in_a_narrow_gap_does_not_stop_anyone() {
        let me = at(2.566_656_4, 3.537_619_6);
        let walls = [
            (at(2.389_062_6, 3.335_937_5), at(3.423_437_6, 3.764_843_7)),
            (at(4.153_125_3, 3.950_781_3), at(4.0, 5.0)),
        ];
        let wish = (walls[0].1 - me).normalize() * 6.0;
        let found = past(me, &walls, wish, &[]);
        assert!(found.distance(wish) < 0.01, "{found:?} for {wish:?}");
    }

    /// Up to the corner of a doorway, whose inside is seen edge-on, with someone at the shoulder:
    /// away from the wall is always open.
    #[test]
    fn who_is_pushed_at_the_corner_of_a_doorway_gives_way_to_the_free_side() {
        let me = at(-0.994_917_2, 0.564_215_8);
        let corner = at(-0.319_531_44, 0.580_468_8);
        let walls = [
            (corner, at(-0.660_937_3, 0.881_25)),
            (at(0.319_531_44, 0.580_468_8), corner),
        ];
        let wish = (corner - me).normalize() * 4.0;
        // They touch, and the other one stands.
        let offset = at(0.195_153_5, 0.577_939_4);
        let other = neighbor_line(offset, Vec2::ZERO, Vec2::ZERO, 0.61, 1.0, 1.0 / 60.0, 1.0);
        let found = past(me, &walls, wish, &[other]);
        assert!(found.x > 3.0 && found.y < 0.0, "{found:?} for {wish:?}");
        // The same seen in a mirror.
        let turned = |p: Vec2| at(p.x, -p.y);
        let mirror = walls.map(|(a, b)| (turned(b), turned(a)));
        let other = neighbor_line(
            turned(offset),
            Vec2::ZERO,
            Vec2::ZERO,
            0.61,
            1.0,
            1.0 / 60.0,
            1.0,
        );
        let found = past(turned(me), &mirror, turned(wish), &[other]);
        assert!(found.x > 3.0 && found.y > 0.0, "{found:?} in the mirror");
    }

    /// Along a wall that is bent a little inwards, to its far corner: the bend is no corner to go
    /// around, and the side away from the wall stays open.
    #[test]
    fn a_wall_that_is_nearly_straight_leaves_the_side_away_from_it_open() {
        let me = at(-1.085, -0.573);
        let ends = [
            at(-0.602, -0.685),
            at(-0.3, -0.603),
            at(0.0, -0.6),
            at(0.32, -0.58),
        ];
        let walls = [
            (ends[0], ends[1]),
            (ends[1], ends[2]),
            (ends[2], ends[3]),
            (ends[3], at(0.661, -0.881)),
        ];
        let wish = (ends[3] - me).normalize() * 4.0;
        for number in 0..3 {
            let line = past_wall(me, &walls, number, wish).unwrap();
            assert!(line.forbids(wish) < 1.0e-5);
            assert!(line.forbids(wish + at(0.0, 1.0)) < 0.0, "wall {number}");
        }
    }
}
