//! Moving an upright capsule through the few colliders near it.
//!
//! A character walks by sweeping up, across and down. Lifted by its step
//! height, the sweep across meets nothing on level or walkable ground, so it
//! covers exactly the distance asked for; the sweep down then sets it on the
//! ground again, whether that rose or fell.

use crate::types::Id;
use rapier3d::parry::query::{self, ShapeCastOptions, ShapeCastStatus};
use rapier3d::parry::shape::Capsule;
use rapier3d::prelude::*;

/// The gap kept between the capsule and the world, in metres.
pub(crate) const SKIN: f32 = 0.01;
/// Sweeps up and down stop this close, so that resting at [`SKIN`] is not
/// already touching.
const FLOOR: f32 = 0.5 * SKIN;
/// The same for sweeps across made without stepping.
const BESIDE: f32 = 0.75 * SKIN;
/// After meeting a surface the capsule backs off this far, so that sliding
/// along it does not meet it again.
const CLEAR: f32 = 5e-4;
/// Sliding gives up after meeting this many surfaces in one step.
const TURNS: usize = 4;

/// A collider the capsule can meet.
pub(crate) struct Obstacle<'a> {
    pub id: Id,
    pub handle: ColliderHandle,
    pub pose: Pose,
    pub shape: &'a dyn Shape,
    /// Around the shape, to pass over what is nowhere near cheaply.
    pub bounds: Aabb,
    pub dynamic: bool,
    /// A character, which gives way as much as this one does.
    pub character: bool,
    /// How far it will travel this step, if it is being carried along.
    pub travel: Vector,
}

#[derive(Clone, Copy)]
pub(crate) struct Met {
    /// Distance covered before meeting.
    pub distance: f32,
    /// Points from the obstacle towards the capsule.
    pub normal: Vector,
    pub point: Vector,
    pub index: usize,
}

/// Something dynamic that was walked into, with the movement it cut short.
pub(crate) struct Push {
    pub handle: ColliderHandle,
    pub at: Vector,
    pub left: Vector,
    pub normal: Vector,
}

/// Where a walk ended.
pub(crate) struct Walked {
    pub at: Vector,
    /// The obstacle stood on.
    pub ground: Option<usize>,
    /// A ceiling stopped the way up.
    pub bumped: bool,
}

pub(crate) struct Sweeper<'a> {
    pub obstacles: Vec<Obstacle<'a>>,
    pub capsule: Capsule,
    /// Cosine of the steepest walkable slope.
    pub level: f32,
    pub step: f32,
    pub snap: f32,
    pub pushes: Vec<Push>,
}

fn flat(v: Vector) -> Vector {
    Vector::new(v.x, 0.0, v.z)
}

impl Sweeper<'_> {
    fn half_height(&self) -> f32 {
        self.capsule.half_height() + self.capsule.radius
    }

    /// Around the capsule when its middle is at `at`.
    fn around(&self, at: Vector) -> Aabb {
        let radius = self.capsule.radius;
        let half = Vector::new(radius, self.half_height(), radius);
        Aabb::new(at - half, at + half)
    }

    /// The first obstacle met moving `motion` from `at`, keeping `gap` to it.
    fn cast(&self, at: Vector, motion: Vector, gap: f32, skip: &[usize]) -> Option<Met> {
        let length = motion.length();
        if length <= 1e-7 {
            return None;
        }
        let direction = motion / length;
        let options = ShapeCastOptions {
            max_time_of_impact: length,
            target_distance: gap,
            stop_at_penetration: false,
            compute_impact_geometry_on_penetration: true,
        };
        let from = Pose::from_translation(at);
        let mut swept = self.around(at);
        swept.mins += motion.min(Vector::ZERO);
        swept.maxs += motion.max(Vector::ZERO);
        let swept = swept.loosened(gap + 1e-3);
        let mut first: Option<Met> = None;
        for (index, obstacle) in self.obstacles.iter().enumerate() {
            if skip.contains(&index) || !swept.intersects(&obstacle.bounds) {
                continue;
            }
            let Ok(Some(hit)) = query::cast_shapes(
                &obstacle.pose,
                Vector::ZERO,
                obstacle.shape,
                &from,
                direction,
                &self.capsule,
                options,
            ) else {
                continue;
            };
            if hit.status == ShapeCastStatus::Failed {
                continue;
            }
            // Obstacles are in id order, so equal distances go to the lowest.
            if first.is_none_or(|f| hit.time_of_impact < f.distance) {
                first = Some(Met {
                    distance: hit.time_of_impact,
                    normal: obstacle.pose.rotation * hit.normal1,
                    point: obstacle.pose * hit.witness1,
                    index,
                });
            }
        }
        first.map(|met| self.sharpen(met, at, direction, length, gap))
    }

    /// The sweep finds where it met something to within a tenth of a
    /// millimetre or so, and the normal there to within a part in a hundred,
    /// worse against very large shapes: enough to make a walker sink and
    /// drift. Going back and forth between the capsule's axis and the shape
    /// finds the closest points there exactly.
    fn sharpen(&self, met: Met, from: Vector, direction: Vector, length: f32, gap: f32) -> Met {
        let obstacle = &self.obstacles[met.index];
        let middle = from + direction * met.distance;
        let half = self.capsule.half_height();
        let on_axis = |point: Vector| {
            Vector::new(
                middle.x,
                point.y.clamp(middle.y - half, middle.y + half),
                middle.z,
            )
        };
        let mut axis = on_axis(met.point);
        let mut surface = met.point;
        for _ in 0..16 {
            surface = obstacle
                .shape
                .project_point(&obstacle.pose, axis, true)
                .point;
            let next = on_axis(surface);
            if (next.y - axis.y).abs() < 1e-6 {
                break;
            }
            axis = next;
        }
        let Some(normal) = (axis - surface).try_normalize() else {
            return met;
        };
        // Something else may be closer there, such as the floor beside a wall.
        if normal.dot(met.normal) < 0.99 {
            return met;
        }
        let closing = -direction.dot(normal);
        let distance = if closing > 0.2 {
            let short = (axis - surface).length() - self.capsule.radius - gap;
            (met.distance + short / closing).clamp(0.0, length)
        } else {
            met.distance
        };
        Met {
            distance,
            normal,
            point: surface,
            index: met.index,
        }
    }

    fn walkable(&self, normal: Vector) -> bool {
        normal.y >= self.level
    }

    /// Moves across, following walkable surfaces no higher than `limit` and
    /// sliding along everything else.
    fn slide(&mut self, mut at: Vector, mut motion: Vector, gap: f32, limit: f32) -> Vector {
        let wish = motion;
        for _ in 0..TURNS {
            let length = motion.length();
            if length <= 1e-7 {
                break;
            }
            let Some(met) = self.cast(at, motion, gap, &[]) else {
                return at + motion;
            };
            let direction = motion / length;
            let covered = met.distance.clamp(0.0, length);
            at += direction * covered;
            let mut left = motion - direction * covered;
            let n = met.normal;
            let surface = self.walkable(n) && met.point.y <= limit;
            // Back off without moving across on ground it can follow.
            at += if surface { Vector::Y } else { n } * CLEAR;
            if self.obstacles[met.index].dynamic {
                self.pushes.push(Push {
                    handle: self.obstacles[met.index].handle,
                    at,
                    left,
                    normal: n,
                });
            }
            if surface {
                // Keep the ground speed and follow the surface.
                let along = flat(left);
                left = along - Vector::Y * ((n.x * along.x + n.z * along.z) / n.y);
            } else {
                let wall = flat(n).normalize_or_zero();
                let into = left.dot(wall);
                if into < 0.0 {
                    left -= wall * into;
                }
            }
            // Never be turned back the way it came.
            if left.dot(wish) <= 0.0 {
                break;
            }
            motion = left;
        }
        at
    }

    /// Moves up or down. Falling, it lands on walkable ground and slides down
    /// steeper.
    fn drop(&self, mut at: Vector, height: f32) -> Walked {
        let mut motion = Vector::Y * height;
        let (mut ground, mut bumped) = (None, false);
        for _ in 0..TURNS {
            let length = motion.length();
            if length <= 1e-7 {
                break;
            }
            let Some(met) = self.cast(at, motion, FLOOR, &[]) else {
                at += motion;
                break;
            };
            let direction = motion / length;
            let covered = met.distance.clamp(0.0, length);
            at += direction * covered;
            let n = met.normal;
            if height < 0.0 && self.walkable(n) {
                at.y += (SKIN - FLOOR) / n.y;
                ground = Some(met.index);
                break;
            }
            if height > 0.0 && n.y < 0.0 {
                bumped = true;
                break;
            }
            let left = motion - direction * covered;
            motion = left - n * left.dot(n);
            at += n * CLEAR;
        }
        Walked { at, ground, bumped }
    }

    /// How far it can rise, up to `height`.
    fn headroom(&self, at: Vector, height: f32) -> f32 {
        self.cast(at, Vector::Y * height, FLOOR, &[])
            .map_or(height, |met| met.distance.clamp(0.0, height))
    }

    /// Whether there is ground to walk onto a little further on, which tells a
    /// step's edge from a slope too steep to climb.
    fn ground_ahead(&self, at: Vector, way: Vector, foot: f32, limit: f32) -> bool {
        let Some(way) = flat(way).try_normalize() else {
            return false;
        };
        let ahead = way * (self.capsule.radius + 2.0 * SKIN);
        let reached = self
            .cast(at, ahead, FLOOR, &[])
            .map_or(ahead.length(), |met| met.distance);
        let over = at + way * reached;
        let down = Vector::Y * -(2.0 * self.step + self.snap + 2.0 * SKIN);
        self.cast(over, down, FLOOR, &[]).is_some_and(|met| {
            self.walkable(met.normal)
                && met.point.y <= limit
                && met.point.y >= foot - self.snap - SKIN
        })
    }

    /// A step of a character standing on something: `across` along the ground
    /// and at most `fall` downwards where the ground ends.
    pub(crate) fn walk(&mut self, at: Vector, across: Vector, fall: f32) -> Walked {
        let limit = at.y - self.half_height() + self.step + SKIN;
        let below = self.snap.max(fall);
        // First just above the ground, which passes under anything overhead.
        let before = self.pushes.len();
        let low_lift = self.headroom(at, SKIN);
        let low = self.slide(at + Vector::Y * low_lift, across, SKIN, limit);
        let reached = flat(low - at);
        if (reached - across).length() > 1e-5 && self.step > 0.0 {
            // Something is in the way: try again from a step higher.
            let low_pushes = self.pushes.split_off(before);
            let lift = self.headroom(at, self.step + SKIN);
            let high = self.slide(at + Vector::Y * lift, across, SKIN, limit);
            // Only if stepping gets it further by more than rounding.
            let gained = (flat(high - at) - reached).dot(across.normalize_or_zero());
            if gained > 1e-4_f32.min(0.5 * across.length())
                && let Some(walked) = self.land(at, high, lift, across, below, fall)
            {
                return walked;
            }
            self.pushes.truncate(before);
            self.pushes.extend(low_pushes);
        }
        self.land(at, low, low_lift, across, below, fall)
            .unwrap_or_else(|| self.drop(low - Vector::Y * low_lift, -fall))
    }

    /// Sets a capsule that walked from `at` to `over`, `lift` higher, down on
    /// the ground, or drops it where there is none. `None` if it ended up on
    /// something it cannot climb onto.
    fn land(
        &self,
        at: Vector,
        over: Vector,
        lift: f32,
        across: Vector,
        below: f32,
        fall: f32,
    ) -> Option<Walked> {
        let foot = at.y - self.half_height();
        let limit = foot + self.step + SKIN;
        let level = over - Vector::Y * lift;
        let reach = Vector::Y * -(lift + below + SKIN);
        let Some(met) = self.cast(over, reach, FLOOR, &[]) else {
            return Some(self.drop(level, -fall));
        };
        let settle = (SKIN - FLOOR) / met.normal.y.max(0.5);
        let landing = over - Vector::Y * (met.distance - settle);
        let higher = landing.y > at.y + 1e-4;
        let holds = met.point.y <= limit
            && (self.walkable(met.normal) || self.ground_ahead(over, across, foot, limit))
            && !(higher && self.obstacles[met.index].dynamic);
        if holds {
            Some(Walked {
                at: landing,
                ground: Some(met.index),
                bumped: false,
            })
        } else {
            (!higher).then(|| self.drop(level, -fall))
        }
    }

    /// A step of a character in the air, or in water. Ground up to `climbs` above its foot takes it
    /// along, as something that floats does not sink onto a slope that it reaches.
    pub(crate) fn fly(&mut self, at: Vector, across: Vector, height: f32, climbs: f32) -> Walked {
        let limit = at.y - self.half_height() + climbs + SKIN;
        if height > 0.0 {
            let risen = self.drop(at, height);
            let at = self.slide(risen.at, across, BESIDE, limit);
            Walked {
                at,
                ground: None,
                bumped: risen.bumped,
            }
        } else {
            let at = self.slide(at, across, BESIDE, limit);
            self.drop(at, height)
        }
    }

    /// Goes along with what carries it, stopped only by what stays behind.
    pub(crate) fn carry(&self, mut at: Vector, mut motion: Vector, ground: usize) -> Vector {
        let with: Vec<usize> = self
            .obstacles
            .iter()
            .enumerate()
            .filter(|(i, o)| *i == ground || (o.travel - motion).length() < 0.01)
            .map(|(i, _)| i)
            .collect();
        for _ in 0..TURNS {
            let length = motion.length();
            if length <= 1e-7 {
                break;
            }
            let Some(met) = self.cast(at, motion, BESIDE, &with) else {
                return at + motion;
            };
            let direction = motion / length;
            let covered = met.distance.clamp(0.0, length);
            at += direction * covered + met.normal * CLEAR;
            let left = motion - direction * covered;
            motion = left - met.normal * left.dot(met.normal);
        }
        at
    }

    /// Steps out of fixed and moved things that have run into it.
    pub(crate) fn step_out(&self, mut at: Vector, ground: Option<usize>) -> Vector {
        for _ in 0..TURNS {
            let mut moved = false;
            for (index, obstacle) in self.obstacles.iter().enumerate() {
                if obstacle.dynamic
                    || Some(index) == ground
                    || !self.around(at).intersects(&obstacle.bounds)
                {
                    continue;
                }
                let here = Pose::from_translation(at);
                let contact =
                    query::contact(&obstacle.pose, obstacle.shape, &here, &self.capsule, 0.0);
                if let Ok(Some(contact)) = contact
                    && contact.dist < -1e-4
                {
                    // Two characters each go half the way.
                    let share = if obstacle.character { 0.5 } else { 1.0 };
                    let out = (SKIN - contact.dist).min(self.capsule.radius);
                    at += contact.normal1 * (out * share);
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }
        at
    }
}
