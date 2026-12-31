//! A walking character: an upright capsule that physics does not move by
//! itself. It climbs slopes and steps, rides platforms and pushes bodies.
//!
//! Every character plans its step against the world as it was before any of
//! them moved, so the plans can be made on several threads and the result is
//! the same for any number. Pushes are then applied in id order.

use crate::shape::{self, Built, Part, finite, some};
use crate::sweep::{Obstacle, Push, SKIN, Sweeper, closest, touches};
use crate::types::{CharacterMotion, CharacterSpec, CharacterState, ContactEvent, Error, Id};
use crate::water::Swim;
use crate::world::{Kind, Look, Touching, World, material, velocity_at};
use bodies::body::Kind as Moves;
use bodies::collider::ColliderId;
use bodies::events::Blow;
use bodies::math::{Aabb, Pose, cos, quat_from_axis_angle};
use bodies::shape::{Capsule, Shape as Solid};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use threads::prelude::*;

/// Characters touch what is this close, in metres. They keep [`SKIN`] to it.
const TOUCH: f32 = 2.0 * SKIN;
/// And let go when further than this, so that trembling is not touching again.
const LET_GO: f32 = 5.0 * SKIN;
/// Things this far beyond a character's own movement can matter to it.
const REACH: f32 = 0.5;

pub(crate) struct Character {
    /// As it was added, before any scaling.
    base: CharacterSpec,
    /// As it is now.
    spec: CharacterSpec,
    walk: Vec3,
    jump: Option<f32>,
    /// A vertical speed given for the next step.
    vertical: Option<f32>,
    /// Speed up (or down) from jumping and falling.
    rise: f32,
    /// Its own movement in the last step, without that of the ground.
    own: Vec3,
    /// What it meant to do in the last step, for the impulse of a new touch.
    intent: Vec3,
    /// Colliders near its last movement.
    near: Vec<ColliderId>,
    pub(crate) state: CharacterState,
    pub(crate) swim: Option<Swim>,
}

impl Character {
    fn new(spec: CharacterSpec, position: Vec3) -> Self {
        Self {
            base: spec,
            spec,
            walk: Vec3::ZERO,
            jump: None,
            vertical: None,
            rise: 0.0,
            own: Vec3::ZERO,
            intent: Vec3::ZERO,
            near: Vec::new(),
            state: CharacterState {
                position,
                velocity: Vec3::ZERO,
                grounded: false,
                ground: None,
            },
            swim: None,
        }
    }

    /// The speed up or down after a step in which nothing is in the way.
    fn falls(&self, speed: f32, gravity: f32, dt: f32) -> f32 {
        match &self.swim {
            Some(swim) => swim.rise(speed, gravity, dt),
            None => speed + gravity * dt,
        }
    }

    /// Forgets what it stood on, if that was `ground`.
    pub(crate) fn lose_ground(&mut self, ground: Id) {
        if self.state.ground == Some(ground) {
            self.state.ground = None;
        }
    }

    /// Starts over after being moved: nothing underfoot and no fall under way.
    pub(crate) fn land_afresh(&mut self) {
        self.rise = 0.0;
        self.jump = None;
        self.vertical = None;
        self.own = Vec3::ZERO;
        self.state.grounded = false;
        self.state.ground = None;
        self.state.velocity = Vec3::ZERO;
    }

    /// What [`World::velocity`] reports: its own movement across, and the speed
    /// up or down it would have in the next step if nothing were said.
    pub(crate) fn velocity(&self, gravity: f32, dt: f32) -> Vec3 {
        let up = self.vertical.unwrap_or(if self.state.grounded {
            0.0
        } else {
            self.falls(self.rise, gravity, dt)
        });
        Vec3::new(self.own.x, up, self.own.z)
    }

    pub(crate) fn set_velocity(&mut self, velocity: Vec3) {
        self.walk = Vec3::new(velocity.x, 0.0, velocity.z);
        self.own = self.walk;
        // Saying nothing up or down to a character on the ground leaves
        // falling to physics, so that it drops when the ground ends.
        self.vertical = (!(self.state.grounded && velocity.y == 0.0)).then_some(velocity.y);
    }

    /// Resizes the capsule and returns how far up the entity has to move for
    /// its feet to stay where they are. `None` and no change if that is too large.
    pub(crate) fn scale(&mut self, scale: Vec3) -> Option<f32> {
        let foot = |spec: &CharacterSpec| spec.offset.y - spec.height / 2.0;
        let before = foot(&self.spec);
        let base = &self.base;
        let radius = base.radius * scale.x.abs().max(scale.z.abs());
        let spec = CharacterSpec {
            radius,
            height: (base.height * scale.y.abs()).max(2.0 * radius),
            offset: Vec3::new(
                base.offset.x * scale.x,
                base.offset.y * scale.y,
                base.offset.z * scale.z,
            ),
            ..*base
        };
        if !some(spec.height) || !finite(spec.offset) {
            return None;
        }
        self.spec = spec;
        Some(before - foot(&self.spec))
    }

    /// Its shape, and where that is in the entity.
    pub(crate) fn geometry(&self) -> (Built, Vec3) {
        let solid = Solid::Capsule(self.capsule());
        let pose = Pose::IDENTITY;
        (Built([Part { pose, solid }].into()), self.spec.offset)
    }

    fn capsule(&self) -> Capsule {
        let radius = self.spec.radius;
        shape::capsule((self.spec.height / 2.0 - radius).max(0.0), radius)
    }

    /// Around its capsule with the middle at `at`.
    fn around(&self, at: Vec3) -> Aabb {
        let radius = self.spec.radius;
        Aabb::from_center_half_extents(at, Vec3::new(radius, self.spec.height / 2.0, radius))
    }
}

/// What one character is going to do in a step.
struct Plan {
    id: Id,
    from: Pose,
    moved: Vec3,
    own: Vec3,
    intent: Vec3,
    rise: f32,
    grounded: bool,
    ground: Option<Id>,
    pushes: Vec<Push>,
    near: Vec<ColliderId>,
}

/// One side of a character touching something.
struct Touch {
    pair: (Id, Id),
    distance: f32,
    point: Vec3,
    /// From the first of the pair towards the second.
    normal: Vec3,
    impulse: f32,
    closing: f32,
}

impl World {
    /// Adds a character standing at `position`.
    pub fn add_character(
        &mut self,
        id: Id,
        spec: &CharacterSpec,
        position: Vec3,
    ) -> Result<(), Error> {
        if self.entities.contains_key(&id) {
            return Err(Error::Exists(id));
        }
        let ok = spec.radius > 0.0
            && spec.height >= 2.0 * spec.radius
            && some(spec.height)
            && spec.step_height >= 0.0
            && spec.snap_distance >= 0.0
            && spec.mass > 0.0
            && spec.max_slope >= 0.0
            && finite(spec.offset)
            && finite(position);
        if !ok {
            return Err(Error::Invalid("character"));
        }
        let character = Character::new(*spec, position);
        let (built, offset) = character.geometry();
        let look = Look {
            material: material(0.5, 0.0),
            filter: self.filter(spec.layer),
            sensor: false,
        };
        let place = Pose::new(position, Quat::IDENTITY);
        let offset = Pose::new(offset, Quat::IDENTITY);
        self.stand(id, Kind::Character, place, offset, &built.0, look)?;
        self.characters.insert(id, character);
        Ok(())
    }

    /// Sets the horizontal velocity the character tries to walk at, until told
    /// otherwise. The vertical part is ignored: falling goes on as before.
    /// [`World::set_velocity`] sets that too.
    pub fn walk(&mut self, id: Id, velocity: Vec3) -> Result<(), Error> {
        if !finite(velocity) {
            return Err(Error::Invalid("velocity"));
        }
        let character = self.characters.get_mut(&id).ok_or(Error::Unknown(id))?;
        character.walk = Vec3::new(velocity.x, 0.0, velocity.z);
        Ok(())
    }

    /// Leaves the ground at `speed` metres per second, if standing on it at the
    /// next step.
    pub fn jump(&mut self, id: Id, speed: f32) -> Result<(), Error> {
        if !some(speed) || speed == 0.0 {
            return Err(Error::Invalid("jump speed"));
        }
        let character = self.characters.get_mut(&id).ok_or(Error::Unknown(id))?;
        character.jump = Some(speed);
        Ok(())
    }

    pub fn character(&self, id: Id) -> Option<CharacterState> {
        let mut state = self.characters.get(&id)?.state;
        state.position = self.body(id)?.transform.translation;
        Some(state)
    }

    /// All that the next step of a character depends on, apart from the world around it.
    pub fn motion(&self, id: Id) -> Option<CharacterMotion> {
        let character = self.characters.get(&id)?;
        Some(CharacterMotion {
            position: self.body(id)?.transform.translation,
            walk: character.walk,
            own: character.own,
            rise: character.rise,
            vertical: character.vertical,
            jump: character.jump,
            grounded: character.state.grounded,
            ground: character.state.ground,
        })
    }

    /// Puts a character back into a state that [`World::motion`] gave, here or in another world. From
    /// there on it moves as it did then, if the world around it is the same.
    pub fn set_motion(&mut self, id: Id, motion: &CharacterMotion) -> Result<(), Error> {
        let speeds = [motion.vertical, motion.jump, Some(motion.rise)];
        let speeds = speeds.into_iter().flatten();
        let ok = finite(motion.position)
            && finite(motion.walk)
            && finite(motion.own)
            && speeds.into_iter().all(|speed| some(speed.abs()));
        if !ok {
            return Err(Error::Invalid("motion"));
        }
        if !self.characters.contains_key(&id) {
            return Err(Error::Unknown(id));
        }
        self.teleport(id, motion.position, Quat::IDENTITY)?;
        if let Some(character) = self.characters.get_mut(&id) {
            character.walk = Vec3::new(motion.walk.x, 0.0, motion.walk.z);
            character.own = motion.own;
            character.rise = motion.rise;
            character.vertical = motion.vertical;
            character.jump = motion.jump;
            character.state = CharacterState {
                position: motion.position,
                velocity: motion.own,
                grounded: motion.grounded,
                ground: motion.ground,
            };
        }
        Ok(())
    }

    /// Calls `work` for every character, on several threads if there are many,
    /// and returns the results in id order.
    fn for_characters<T: Send>(&self, work: impl Fn(Id, &Character) -> T + Sync) -> Vec<T> {
        let pool = &self.config.pool;
        if self.characters.len() > 16 && pool.size() > 1 {
            let all: Vec<(Id, &Character)> =
                self.characters.iter().map(|(&id, c)| (id, c)).collect();
            return pool.run(|| all.par_iter().map(|&(id, c)| work(id, c)).collect());
        }
        self.characters.iter().map(|(&id, c)| work(id, c)).collect()
    }

    pub(crate) fn step_characters(&mut self, dt: f32) {
        let plans = self.for_characters(|id, character| self.plan(id, character, dt));
        for plan in plans.into_iter().flatten() {
            self.carry_out(plan, dt);
        }
    }

    /// Works out one character's step without changing anything.
    fn plan(&self, id: Id, character: &Character, dt: f32) -> Option<Plan> {
        let entity = self.entities.get(&id)?;
        let from = self.place(entity);
        let (spec, before) = (&character.spec, &character.state);
        let jump = character.jump.filter(|_| before.grounded);
        let rise = jump.or(character.vertical).unwrap_or_else(|| {
            let held = if before.grounded {
                character.rise.max(0.0)
            } else {
                character.rise
            };
            character.falls(held, self.config.gravity.y, dt)
        });
        let capsule = character.capsule();
        let centre = from.at + spec.offset;
        let foot = centre - Vec3::Y * (spec.height / 2.0);

        // How far the ground underfoot carries the character this step.
        let ground = before
            .ground
            .filter(|_| rise <= 0.0)
            .and_then(|g| Some((g, self.entities.get(&g)?)));
        let carried = ground.map_or(Vec3::ZERO, |(_, ground)| match ground.kind {
            Kind::Kinematic => ground.travel(foot),
            // Round the arc, not along its tangent, which would creep
            // outwards on anything that turns.
            Kind::Dynamic => self.engine.body(ground.body).map_or(Vec3::ZERO, |body| {
                let arm = foot - body.centre;
                let turned = body.spin.try_normalize(0.0).map_or(arm, |axis| {
                    let turn = quat_from_axis_angle(axis, body.spin.length() * dt);
                    turn.rotate_vec(arm)
                });
                turned - arm + body.velocity * dt
            }),
            _ => Vec3::ZERO,
        });
        let swim = character.swim.as_ref();
        let walk = swim.map_or(character.walk, |swim| swim.walk(character.walk));
        let drift = swim.map_or(Vec3::ZERO, Swim::drift) * dt;
        let walk = walk * dt + drift;
        let height = rise * dt;

        let reach = walk.length()
            + height.abs()
            + carried.length()
            + spec.step_height
            + spec.snap_distance
            + REACH;
        let area = character.around(centre).expand(reach);
        let filter = self.filter(spec.layer);
        let space = self.engine.space();
        let mut found = Vec::new();
        let solid = |_, other: &bodies::collider::Collider| {
            !other.sensor && filter.lets(&other.filter) && self.owner(other) != id
        };
        space.in_box(&area, solid, &mut found);
        let mut obstacles: Vec<Obstacle> = found
            .into_iter()
            .filter_map(|index| {
                let collider = &space.colliders[index as usize];
                let other = self.owner(collider);
                let entity = self.entities.get(&other)?;
                let kind = entity.kind;
                let travel = match kind {
                    Kind::Kinematic => entity.travel(foot),
                    // Others on the same ground are carried with it.
                    Kind::Character
                        if ground.is_some_and(|(g, _)| {
                            self.characters
                                .get(&other)
                                .is_some_and(|c| c.state.ground == Some(g))
                        }) =>
                    {
                        carried
                    }
                    _ => Vec3::ZERO,
                };
                let pose = space.bodies[collider.body as usize].pose;
                Some(Obstacle {
                    id: other,
                    collider: self.engine.collider_id(index),
                    pose,
                    shape: &collider.shape,
                    bounds: shape::around(&collider.shape, &pose),
                    dynamic: kind == Kind::Dynamic,
                    character: kind == Kind::Character,
                    travel,
                })
            })
            .collect();
        obstacles.sort_by_key(|o| o.id);
        let near = obstacles.iter().map(|o| o.collider).collect();
        let under = ground.map(|(g, _)| g);
        let in_reach = obstacles.iter().any(|o| Some(o.id) == under);

        let mut sweeper = Sweeper {
            id,
            obstacles,
            capsule,
            level: cos(spec.max_slope),
            step: spec.step_height,
            snap: spec.snap_distance,
            pushes: Vec::new(),
        };
        let start = sweeper.step_out(centre, under);
        let walked = if before.grounded && rise <= 0.0 {
            sweeper.walk(start, walk, -height)
        } else {
            let climbs = swim.is_some_and(Swim::carries);
            let climbs = if climbs { spec.step_height } else { 0.0 };
            sweeper.fly(start, walk, height, climbs)
        };
        let ground = walked.ground.map(|i| sweeper.obstacles[i].id);
        let own = walked.at - start;
        let at = match under {
            Some(under) if carried != Vec3::ZERO && in_reach => {
                sweeper.carry(walked.at, carried, under)
            }
            // The ground is out of reach of the query: go with it all the same.
            Some(_) => walked.at + carried,
            _ => walked.at,
        };
        // Landing ends a fall, and a ceiling ends a jump.
        let landed = walked.ground.is_some() && rise <= 0.0;
        Some(Plan {
            id,
            from,
            moved: at - centre,
            own: own - drift,
            intent: character.walk + Vec3::Y * rise,
            rise: if landed || walked.bumped { 0.0 } else { rise },
            grounded: landed,
            ground,
            pushes: sweeper.pushes,
            near,
        })
    }

    fn carry_out(&mut self, plan: Plan, dt: f32) {
        for push in &plan.pushes {
            self.push(plan.id, push, dt);
        }
        let to = plan.from.at + plan.moved;
        if let Some(entity) = self.entities.get_mut(&plan.id) {
            entity.go(Pose::new(to, plan.from.turn));
        }
        let Some(character) = self.characters.get_mut(&plan.id) else {
            return;
        };
        character.rise = plan.rise;
        character.jump = None;
        character.vertical = None;
        character.own = plan.own * (1.0 / dt);
        character.intent = plan.intent;
        character.near = plan.near;
        character.state = CharacterState {
            position: to,
            velocity: plan.moved * (1.0 / dt),
            grounded: plan.grounded,
            ground: plan.ground,
        };
    }

    /// Hands the movement that something dynamic cut short on to it: as if the two hit each other
    /// where they touch, and stayed together.
    fn push(&mut self, id: Id, push: &Push, dt: f32) {
        let Some(character) = self.characters.get(&id) else {
            return;
        };
        let Some(collider) = self.engine.collider(push.collider) else {
            return;
        };
        let Some(owner) = self.engine.owner(push.collider) else {
            return;
        };
        let Some(body) = self.engine.body(owner) else {
            return;
        };
        let capsule = character.capsule();
        let points = touches(&collider.shape, &body.pose, &capsule, push.at);
        let points = points.unwrap_or_default();
        let (theirs, own) = (1.0 / body.inverse_mass, character.spec.mass);
        let shared = theirs * own / (theirs + own);
        for point in points {
            let Some(body) = self.engine.body(owner) else {
                return;
            };
            let into = -point.normal;
            let wanted = push.normal * (push.left.dot(push.normal) / dt);
            let faster = (wanted - velocity_at(body, point.point)).dot(into);
            let impulse = into * (faster.max(0.0) * shared);
            // It is dynamic, and all of this is finite.
            let _ = self.engine.push(owner, impulse, Some(point.point));
        }
    }

    /// Begin and end events for what characters touch. They keep a gap to
    /// everything, so physics alone would not report them.
    pub(crate) fn character_contacts(&mut self) {
        if self.characters.is_empty() {
            return;
        }
        let touches = self.for_characters(|id, character| self.touches_of(id, character));
        // A pair seen from both sides keeps the nearest and hardest view.
        let mut now: BTreeMap<(Id, Id), Touch> = BTreeMap::new();
        for touch in touches.into_iter().flatten() {
            match now.entry(touch.pair) {
                Entry::Vacant(slot) => {
                    slot.insert(touch);
                }
                Entry::Occupied(mut slot) => {
                    let kept = slot.get_mut();
                    // The nearest says where, as a body of parts is seen once
                    // for each part.
                    if touch.distance < kept.distance {
                        kept.distance = touch.distance;
                        (kept.point, kept.normal) = (touch.point, touch.normal);
                    }
                    kept.impulse = kept.impulse.max(touch.impulse);
                    kept.closing = kept.closing.max(touch.closing);
                }
            }
        }
        now.retain(|pair, touch| touch.distance <= TOUCH || self.touching.contains_key(pair));

        for (a, b) in std::mem::take(&mut self.by_distance) {
            // It may have ended when a body went, and its id come back as no
            // character.
            if now.contains_key(&(a, b))
                || !self.of_a_character((a, b))
                || self.touching.get(&(a, b)).is_none_or(|two| two.sensor)
            {
                continue;
            }
            self.touching.remove(&(a, b));
            self.events.push(ContactEvent::End {
                a,
                b,
                sensor: false,
            });
        }
        self.by_distance = now.keys().copied().collect();
        for (pair, touch) in now {
            let touching = Touching {
                sensor: false,
                pairs: 1,
            };
            if self.touching.insert(pair, touching).is_none() {
                self.events.push(ContactEvent::Begin {
                    a: pair.0,
                    b: pair.1,
                    sensor: false,
                    point: touch.point,
                    normal: touch.normal,
                    impulse: touch.impulse,
                    closing: touch.closing,
                });
            }
        }
    }

    /// Everything within [`LET_GO`] of a character.
    fn touches_of(&self, id: Id, character: &Character) -> Vec<Touch> {
        let Some(entity) = self.entities.get(&id) else {
            return Vec::new();
        };
        let own = self.filter(character.spec.layer);
        let capsule = character.capsule();
        let here = self.place(entity).at + character.spec.offset;

        // Dynamic bodies may strike and bounce off within the step, which only
        // their contacts tell.
        let bodies = self.engine.space().bodies;
        let struck = self.engine.contacts_of(entity.body);
        let struck = struck.filter(|contact| contact.is_solid()).map(|contact| {
            let first = bodies[contact.bodies[0] as usize].user == id;
            let other = contact.colliders[usize::from(first)];
            let blow = Blow::of(contact, bodies);
            (self.engine.collider_id(other), Some(blow))
        });
        let others = character.near.iter().map(|&one| (one, None)).chain(struck);

        let around = character.around(here).expand(LET_GO);
        let mut touches = Vec::new();
        for (index, struck) in others {
            let Some(collider) = self.engine.collider(index) else {
                continue;
            };
            let (other, body) = (self.owner(collider), &bodies[collider.body as usize]);
            if other == id || !own.lets(&collider.filter) {
                continue;
            }
            let pair = (other.min(id), other.max(id));
            let fixed_underfoot =
                character.state.ground == Some(other) && body.kind == Moves::Static;
            // Fixed ground it stood on this step and was already touching needs
            // no second look: only a new touch needs where and how hard.
            if struck.is_none() && fixed_underfoot && self.touching.contains_key(&pair) {
                touches.push(Touch {
                    pair,
                    distance: 0.0,
                    point: Vec3::ZERO,
                    normal: Vec3::Y,
                    impulse: 0.0,
                    closing: 0.0,
                });
                continue;
            }
            if struck.is_none() && !around.intersects(shape::around(&collider.shape, &body.pose)) {
                continue;
            }
            let within = if struck.is_some() { 1.0 } else { LET_GO };
            let near = closest(&collider.shape, &body.pose, &capsule, here, within);
            let Some(near) = near else {
                continue;
            };
            let closing = (velocity_at(body, near.point) - character.intent)
                .dot(near.normal)
                .max(0.0);
            touches.push(Touch {
                pair,
                distance: if struck.is_some() { 0.0 } else { near.gap },
                point: near.point,
                normal: if other < id {
                    near.normal
                } else {
                    -near.normal
                },
                impulse: (closing * character.spec.mass).max(struck.map_or(0.0, |b| b.impulse)),
                // Afterwards the two have already stopped each other.
                closing: closing.max(struck.map_or(0.0, |blow| blow.speed)),
            });
        }
        touches
    }
}
