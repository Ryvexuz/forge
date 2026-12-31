//! Moving an upright capsule through the few colliders near it.
//!
//! A character walks by sweeping up, across and down. Lifted by its step
//! height, the sweep across meets nothing on level or walkable ground, so it
//! covers exactly the distance asked for; the sweep down then sets it on the
//! ground again, whether that rose or fell.

use crate::types::Id;
use bodies::cast::Cast;
use bodies::collide::convex;
use bodies::collider::ColliderId;
use bodies::manifold::{Cache, LocalManifold};
use bodies::math::{Aabb, Pose, Quat};
use bodies::shape::{Capsule, Shape};
use foundation::vec::Vec3;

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
    pub collider: ColliderId,
    pub pose: Pose,
    pub shape: &'a Shape,
    /// Around the shape, to pass over what is nowhere near cheaply.
    pub bounds: Aabb,
    pub dynamic: bool,
    /// A character, which gives way as much as this one does.
    pub character: bool,
    /// How far it will travel this step, if it is being carried along.
    pub travel: Vec3,
}

#[derive(Clone, Copy)]
pub(crate) struct Met {
    /// Distance covered before meeting.
    pub distance: f32,
    /// Points from the obstacle towards the capsule.
    pub normal: Vec3,
    pub point: Vec3,
    pub index: usize,
}

/// Something dynamic that was walked into, with the movement it cut short.
pub(crate) struct Push {
    pub collider: ColliderId,
    pub at: Vec3,
    pub left: Vec3,
    pub normal: Vec3,
}

/// Where a walk ended.
pub(crate) struct Walked {
    pub at: Vec3,
    /// The obstacle stood on.
    pub ground: Option<usize>,
    /// A ceiling stopped the way up.
    pub bumped: bool,
}

/// Where two shapes are closest to each other.
#[derive(Clone, Copy)]
pub(crate) struct Closest {
    /// Negative if they overlap.
    pub gap: f32,
    /// From the other shape towards the capsule.
    pub normal: Vec3,
    /// On the other shape.
    pub point: Vec3,
}

/// How close a capsule at `at` is to a shape, unless that is more than `most`.
pub(crate) fn closest(
    shape: &Shape,
    pose: &Pose,
    capsule: &Capsule,
    at: Vec3,
    most: f32,
) -> Option<Closest> {
    let (mover, here) = (
        Shape::Capsule(*capsule),
        pose.seen(&Pose::new(at, Quat::IDENTITY)),
    );
    let near = shape.apart(&mover, &here, most)?;
    if near.normal != Vec3::ZERO {
        return Some(Closest {
            gap: near.gap,
            normal: pose.way(near.normal),
            point: pose.point(near.a),
        });
    }
    // Its axis is in there: then the closest points say nothing.
    let touch = touches(shape, pose, capsule, at)?;
    touch.into_iter().min_by(|a, b| a.gap.total_cmp(&b.gap))
}

/// Up to four points at which a capsule touches something solid.
pub(crate) fn touches(
    shape: &Shape,
    pose: &Pose,
    capsule: &Capsule,
    at: Vec3,
) -> Option<Vec<Closest>> {
    let mover = Shape::Capsule(*capsule);
    let place = Pose::new(at, Quat::IDENTITY);
    let mut found = LocalManifold::default();
    if matches!(shape, Shape::Mesh { .. } | Shape::Height(_)) {
        return None;
    }
    // The engine wants the simpler of the two second.
    let (base, away) = if shape.rank() >= mover.rank() {
        let (seen, cache) = (pose.seen(&place), &mut Cache::Nothing);
        convex(shape, &mover, &seen, cache, &mut found);
        (*pose, 1.0)
    } else {
        let (seen, cache) = (place.seen(pose), &mut Cache::Nothing);
        convex(&mover, shape, &seen, cache, &mut found);
        (place, -1.0)
    };
    let normal = base.way(found.normal) * away;
    let points = found.points().iter().map(|point| Closest {
        gap: point.gap,
        normal,
        // It is halfway between the two.
        point: base.point(point.at) - normal * (0.5 * point.gap),
    });
    Some(points.collect()).filter(|points: &Vec<Closest>| !points.is_empty())
}

pub(crate) struct Sweeper<'a> {
    /// Who moves.
    pub id: Id,
    pub obstacles: Vec<Obstacle<'a>>,
    pub capsule: Capsule,
    /// Cosine of the steepest walkable slope.
    pub level: f32,
    pub step: f32,
    pub snap: f32,
    pub pushes: Vec<Push>,
}

fn flat(v: Vec3) -> Vec3 {
    Vec3::new(v.x, 0.0, v.z)
}

impl Sweeper<'_> {
    fn half_height(&self) -> f32 {
        self.capsule.b.y + self.capsule.radius
    }

    /// Around the capsule when its middle is at `at`.
    fn around(&self, at: Vec3) -> Aabb {
        let radius = self.capsule.radius;
        let half = Vec3::new(radius, self.half_height(), radius);
        Aabb::new(at - half, at + half)
    }

    /// The first obstacle met moving `motion` from `at`, keeping `gap` to it.
    fn cast(&self, at: Vec3, motion: Vec3, gap: f32, skip: &[usize]) -> Option<Met> {
        let length = motion.length();
        if length <= 1e-7 {
            return None;
        }
        let direction = motion / length;
        let mover = Shape::Capsule(self.capsule);
        let from = Pose::new(at, Quat::IDENTITY);
        let around = self.around(at);
        let swept = around.union(Aabb::new(around.min + motion, around.max + motion));
        let swept = swept.expand(gap + 1e-3);
        let mut first: Option<Met> = None;
        for (index, obstacle) in self.obstacles.iter().enumerate() {
            if skip.contains(&index) || !swept.intersects(obstacle.bounds) {
                continue;
            }
            let place = &obstacle.pose;
            let cast = Cast {
                way: place.way_in(direction),
                most: first.map_or(length, |met| met.distance),
                gap,
                may_leave: true,
            };
            let hit = obstacle.shape.cast(&mover, &place.seen(&from), &cast);
            // Obstacles are in id order, so equal distances go to the lowest.
            if let Some(hit) = hit
                && first.is_none_or(|first| hit.part < first.distance)
            {
                first = Some(Met {
                    distance: hit.part,
                    normal: place.way(hit.normal),
                    point: place.point(hit.point),
                    index,
                });
            }
        }
        first
    }

    fn walkable(&self, normal: Vec3) -> bool {
        normal.y >= self.level
    }

    /// Moves across, following walkable surfaces no higher than `limit` and
    /// sliding along everything else.
    fn slide(&mut self, mut at: Vec3, mut motion: Vec3, gap: f32, limit: f32) -> Vec3 {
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
            at += if surface { Vec3::Y } else { n } * CLEAR;
            if self.obstacles[met.index].dynamic {
                self.pushes.push(Push {
                    collider: self.obstacles[met.index].collider,
                    at,
                    left,
                    normal: n,
                });
            }
            if surface {
                // Keep the ground speed and follow the surface.
                let along = flat(left);
                left = along - Vec3::Y * ((n.x * along.x + n.z * along.z) / n.y);
            } else {
                let wall = flat(n).normalize();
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
    fn drop(&self, mut at: Vec3, height: f32) -> Walked {
        let mut motion = Vec3::Y * height;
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
    fn headroom(&self, at: Vec3, height: f32) -> f32 {
        self.cast(at, Vec3::Y * height, FLOOR, &[])
            .map_or(height, |met| met.distance.clamp(0.0, height))
    }

    /// Whether there is ground to walk onto a little further on, which tells a
    /// step's edge from a slope too steep to climb. It looks from a step up: who goes slowly gets onto
    /// an edge little by little, and from down there would see nothing but the edge.
    fn ground_ahead(&self, mut at: Vec3, way: Vec3, foot: f32, limit: f32) -> bool {
        let Some(way) = flat(way).try_normalize(0.0) else {
            return false;
        };
        at.y += self.headroom(at, (limit - (at.y - self.half_height())).max(0.0));
        let ahead = self.capsule.radius + 2.0 * SKIN;
        let reached = self
            .cast(at, way * ahead, FLOOR, &[])
            .map_or(ahead, |met| met.distance);
        let down = Vec3::Y * -(2.0 * self.step + self.snap + 2.0 * SKIN);
        // On stairs that are no deeper than the capsule is wide, the next step begins there already.
        [reached, 0.5 * reached].into_iter().any(|far| {
            let met = self.cast(at + way * far, down, FLOOR, &[]);
            met.is_some_and(|met| {
                self.walkable(met.normal)
                    && met.point.y <= limit
                    && met.point.y >= foot - self.snap - SKIN
            })
        })
    }

    /// A step of a character standing on something: `across` along the ground
    /// and at most `fall` downwards where the ground ends.
    pub(crate) fn walk(&mut self, at: Vec3, across: Vec3, fall: f32) -> Walked {
        let limit = at.y - self.half_height() + self.step + SKIN;
        let below = self.snap.max(fall);
        // First just above the ground, which passes under anything overhead.
        let before = self.pushes.len();
        let low_lift = self.headroom(at, SKIN);
        let low = self.slide(at + Vec3::Y * low_lift, across, SKIN, limit);
        let reached = flat(low - at);
        if (reached - across).length() > 1e-5 && self.step > 0.0 {
            // Something is in the way: try again from a step higher.
            let low_pushes = self.pushes.split_off(before);
            let lift = self.headroom(at, self.step + SKIN);
            let high = self.slide(at + Vec3::Y * lift, across, SKIN, limit);
            // Only if stepping gets it further by more than rounding.
            let gained = (flat(high - at) - reached).dot(across.normalize());
            if gained > 1e-4_f32.min(0.5 * across.length())
                && let Some(walked) = self.land(at, high, lift, across, below, fall)
            {
                return walked;
            }
            self.pushes.truncate(before);
            self.pushes.extend(low_pushes);
        }
        self.land(at, low, low_lift, across, below, fall)
            .unwrap_or_else(|| self.drop(low - Vec3::Y * low_lift, -fall))
    }

    /// Sets a capsule that walked from `at` to `over`, `lift` higher, down on
    /// the ground, or drops it where there is none. `None` if it ended up on
    /// something it cannot climb onto.
    fn land(
        &self,
        at: Vec3,
        over: Vec3,
        lift: f32,
        across: Vec3,
        below: f32,
        fall: f32,
    ) -> Option<Walked> {
        let foot = at.y - self.half_height();
        let limit = foot + self.step + SKIN;
        let level = over - Vec3::Y * lift;
        let reach = Vec3::Y * -(lift + below + SKIN);
        let Some(met) = self.cast(over, reach, FLOOR, &[]) else {
            return Some(self.drop(level, -fall));
        };
        let settle = (SKIN - FLOOR) / met.normal.y.max(0.5);
        let landing = over - Vec3::Y * (met.distance - settle);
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
    pub(crate) fn fly(&mut self, at: Vec3, across: Vec3, height: f32, climbs: f32) -> Walked {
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
    pub(crate) fn carry(&self, mut at: Vec3, mut motion: Vec3, ground: Id) -> Vec3 {
        let with: Vec<usize> = self
            .obstacles
            .iter()
            .enumerate()
            .filter(|(_, o)| o.id == ground || (o.travel - motion).length() < 0.01)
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
    pub(crate) fn step_out(&self, mut at: Vec3, ground: Option<Id>) -> Vec3 {
        for _ in 0..TURNS {
            let mut moved = false;
            for obstacle in &self.obstacles {
                if obstacle.dynamic
                    || Some(obstacle.id) == ground
                    || !self.around(at).intersects(obstacle.bounds)
                {
                    continue;
                }
                let near = closest(obstacle.shape, &obstacle.pose, &self.capsule, at, 0.0);
                if let Some(near) = near
                    && near.gap < -1e-4
                {
                    // Two characters each go half the way, and half of what is left the next time. So
                    // it gets out in one step even if the other cannot give way, as over the net.
                    let share = if obstacle.character { 0.5 } else { 1.0 };
                    let out = (SKIN - near.gap).min(self.capsule.radius);
                    let mut way = near.normal;
                    let across = flat(obstacle.pose.at - at).length();
                    if obstacle.character && across < 1e-4 && way.y.abs() < 0.5 {
                        // Nothing says which way is out, and both going the same way would never
                        // part them.
                        way = Vec3::X * if self.id < obstacle.id { 1.0 } else { -1.0 };
                    }
                    if ground.is_some() {
                        // Never into the ground it stands on, which nothing here would push it out of
                        // again. What stands on its head has to get off by itself.
                        way.y = way.y.max(0.0);
                    }
                    at += way * (out * share);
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
