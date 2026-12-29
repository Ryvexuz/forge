//! A walking character: an upright capsule that physics does not move by
//! itself. It climbs slopes and steps, rides platforms and pushes bodies.
//!
//! Every character plans its step against the world as it was before any of
//! them moved, so the plans can be made on several threads and the result is
//! the same for any number. Pushes are then applied in id order.

use crate::shape::{finite, pose, vec3, vector};
use crate::sweep::{Obstacle, Push, SKIN, Sweeper};
use crate::types::{CharacterMotion, CharacterSpec, CharacterState, ContactEvent, Error, Id};
use crate::water::Swim;
use crate::world::{Kind, World};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use rapier3d::control::{CharacterCollision, CharacterLength, KinematicCharacterController};
use rapier3d::na::ComplexField;
use rapier3d::parry::query::{self, ShapeCastHit, ShapeCastStatus};
use rapier3d::parry::shape::Capsule;
use rapier3d::prelude::*;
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
    near: Vec<ColliderHandle>,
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
    /// its feet to stay where they are.
    pub(crate) fn scale(&mut self, scale: Vec3) -> f32 {
        let foot = |spec: &CharacterSpec| spec.offset.y - spec.height / 2.0;
        let before = foot(&self.spec);
        let base = &self.base;
        let radius = base.radius * scale.x.abs().max(scale.z.abs());
        self.spec = CharacterSpec {
            radius,
            height: (base.height * scale.y.abs()).max(2.0 * radius),
            offset: Vec3::new(
                base.offset.x * scale.x,
                base.offset.y * scale.y,
                base.offset.z * scale.z,
            ),
            ..*base
        };
        before - foot(&self.spec)
    }

    pub(crate) fn geometry(&self) -> (Capsule, Vec3) {
        (self.capsule(), self.spec.offset)
    }

    fn capsule(&self) -> Capsule {
        let radius = self.spec.radius;
        Capsule::new_y((self.spec.height / 2.0 - radius).max(0.0), radius)
    }
}

/// What one character is going to do in a step.
struct Plan {
    id: Id,
    from: Pose,
    moved: Vector,
    own: Vector,
    intent: Vector,
    rise: f32,
    grounded: bool,
    ground: Option<Id>,
    pushes: Vec<Push>,
    near: Vec<ColliderHandle>,
}

/// One side of a character touching something.
struct Touch {
    pair: (Id, Id),
    distance: f32,
    point: Vector,
    /// From the first of the pair towards the second.
    normal: Vector,
    impulse: f32,
    closing: f32,
}

/// How far a kinematic body will carry `point` this step.
fn travel(body: &RigidBody, point: Vector) -> Vector {
    body.next_position()
        .transform_point(body.position().inverse_transform_point(point))
        - point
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
            && spec.radius.is_finite()
            && spec.height >= 2.0 * spec.radius
            && spec.height.is_finite()
            && spec.step_height >= 0.0
            && spec.snap_distance >= 0.0
            && spec.mass > 0.0
            && spec.max_slope >= 0.0
            && finite(spec.offset)
            && finite(position);
        if !ok {
            return Err(Error::Invalid("character"));
        }
        let body =
            RigidBodyBuilder::kinematic_position_based().pose(pose(position, Quat::IDENTITY));
        let collider = ColliderBuilder::capsule_y(spec.height / 2.0 - spec.radius, spec.radius)
            .translation(vector(spec.offset));
        self.insert(id, Kind::Character, spec.layer, Vec3::ONE, body, collider);
        self.characters.insert(id, Character::new(*spec, position));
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
        if !(speed.is_finite() && speed > 0.0) {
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
            && speeds.into_iter().all(f32::is_finite);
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
        let from = *self.rapier.bodies.get(entity.body)?.position();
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
        let centre = from.translation + vector(spec.offset);
        let foot = centre - Vector::Y * (spec.height / 2.0);

        // How far the ground underfoot carries the character this step.
        let ground = before
            .ground
            .filter(|_| rise <= 0.0)
            .and_then(|g| Some((g, self.entities.get(&g)?)));
        let carried = ground.map_or(Vector::ZERO, |(_, ground)| {
            let Some(body) = self.rapier.bodies.get(ground.body) else {
                return Vector::ZERO;
            };
            match ground.kind {
                Kind::Kinematic => travel(body, foot),
                // Round the arc, not along its tangent, which would creep
                // outwards on anything that turns.
                Kind::Dynamic => {
                    let about = body.center_of_mass();
                    let turn = Rotation::from_scaled_axis(body.angvel() * dt);
                    about + turn * (foot - about) + body.linvel() * dt - foot
                }
                _ => Vector::ZERO,
            }
        });
        let swim = character.swim.as_ref();
        let walk = swim.map_or(character.walk, |swim| swim.walk(character.walk));
        let drift = vector(swim.map_or(Vec3::ZERO, Swim::drift)) * dt;
        let walk = vector(walk) * dt + drift;
        let height = rise * dt;

        let reach = walk.length()
            + height.abs()
            + carried.length()
            + spec.step_height
            + spec.snap_distance
            + REACH;
        let area = capsule
            .compute_aabb(&Pose::from_translation(centre))
            .loosened(reach);
        let filter = QueryFilter::default()
            .exclude_rigid_body(entity.body)
            .exclude_sensors()
            .groups(self.groups(spec.layer));
        let queries = self.rapier.query_pipeline_with_filter(filter);
        let mut obstacles: Vec<Obstacle> = queries
            .intersect_aabb_conservative(area)
            .filter_map(|(handle, collider)| {
                let other = *self.owners.get(&handle)?;
                let kind = self.entities.get(&other)?.kind;
                // A part of a body of parts hangs from no body, and stays put.
                let body = collider.parent().and_then(|p| self.rapier.bodies.get(p));
                let travel = match kind {
                    Kind::Kinematic => body.map_or(Vector::ZERO, |b| travel(b, foot)),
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
                    _ => Vector::ZERO,
                };
                Some(Obstacle {
                    id: other,
                    handle,
                    pose: *collider.position(),
                    shape: collider.shape(),
                    bounds: collider.compute_aabb(),
                    dynamic: kind == Kind::Dynamic,
                    character: kind == Kind::Character,
                    travel,
                })
            })
            .collect();
        obstacles.sort_unstable_by_key(|o| o.id);
        let near = obstacles.iter().map(|o| o.handle).collect();
        let under = ground.and_then(|(g, _)| obstacles.iter().position(|o| o.id == g));

        let mut sweeper = Sweeper {
            obstacles,
            capsule,
            // Through nalgebra, which gives every platform the same answer
            // when determinism across them is asked for.
            level: ComplexField::cos(spec.max_slope),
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
            Some(under) if carried != Vector::ZERO => sweeper.carry(walked.at, carried, under),
            // The ground is out of reach of the query: go with it all the same.
            None if carried != Vector::ZERO => walked.at + carried,
            _ => walked.at,
        };
        // Landing ends a fall, and a ceiling ends a jump.
        let landed = walked.ground.is_some() && rise <= 0.0;
        Some(Plan {
            id,
            from,
            moved: at - centre,
            own: own - drift,
            intent: vector(character.walk) + Vector::Y * rise,
            rise: if landed || walked.bumped { 0.0 } else { rise },
            grounded: landed,
            ground,
            pushes: sweeper.pushes,
            near,
        })
    }

    fn carry_out(&mut self, plan: Plan, dt: f32) {
        let Some(entity) = self.entities.get(&plan.id) else {
            return;
        };
        let own = entity.body;
        let Some(character) = self.characters.get_mut(&plan.id) else {
            return;
        };
        if !plan.pushes.is_empty() {
            push(&mut self.rapier, own, character, &plan.pushes, dt);
        }
        if let Some(body) = self.rapier.bodies.get_mut(own) {
            let mut next = plan.from;
            next.translation += plan.moved;
            body.set_next_kinematic_position(next);
        }
        character.rise = plan.rise;
        character.jump = None;
        character.vertical = None;
        character.own = vec3(plan.own / dt);
        character.intent = vec3(plan.intent);
        character.near = plan.near;
        character.state = CharacterState {
            position: vec3(plan.from.translation + plan.moved),
            velocity: vec3(plan.moved / dt),
            grounded: plan.grounded,
            ground: plan.ground,
        };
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
                || self.touching.get(&(a, b)) != Some(&false)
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
            if self.touching.insert(pair, false).is_none() {
                self.events.push(ContactEvent::Begin {
                    a: pair.0,
                    b: pair.1,
                    sensor: false,
                    point: vec3(touch.point),
                    normal: vec3(touch.normal),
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
        let (Some(own), Some(body)) = (
            self.rapier.colliders.get(entity.collider),
            self.rapier.bodies.get(entity.body),
        ) else {
            return Vec::new();
        };
        let capsule = character.capsule();
        let mut here = *body.position();
        here.translation += vector(character.spec.offset);

        // Dynamic bodies may strike and bounce off within the step, which only
        // the narrow phase sees.
        let struck = self
            .rapier
            .narrow_phase
            .contact_pairs_with(entity.collider)
            .filter(|pair| pair.has_any_active_contact())
            .map(|pair| {
                let other = if pair.collider1 == entity.collider {
                    pair.collider2
                } else {
                    pair.collider1
                };
                (other, Some(pair.total_impulse_magnitude()))
            });
        let others = character
            .near
            .iter()
            .map(|&handle| (handle, None))
            .chain(struck);

        let around = capsule.compute_aabb(&here).loosened(LET_GO);
        let mut touches = Vec::new();
        for (handle, struck) in others {
            let (Some(&other), Some(collider)) =
                (self.owners.get(&handle), self.rapier.colliders.get(handle))
            else {
                continue;
            };
            if other == id || !own.collision_groups().test(collider.collision_groups()) {
                continue;
            }
            let pair = (other.min(id), other.max(id));
            let fixed_underfoot = character.state.ground == Some(other)
                && collider
                    .parent()
                    .and_then(|parent| self.rapier.bodies.get(parent))
                    .is_none_or(RigidBody::is_fixed);
            // Fixed ground it stood on this step and was already touching needs
            // no second look: only a new touch needs where and how hard.
            if struck.is_none() && fixed_underfoot && self.touching.contains_key(&pair) {
                touches.push(Touch {
                    pair,
                    distance: 0.0,
                    point: Vector::ZERO,
                    normal: Vector::Y,
                    impulse: 0.0,
                    closing: 0.0,
                });
                continue;
            }
            if struck.is_none() && !around.intersects(&collider.compute_aabb()) {
                continue;
            }
            let within = if struck.is_some() { 1.0 } else { LET_GO };
            let Ok(Some(contact)) = query::contact(
                collider.position(),
                collider.shape(),
                &here,
                &capsule,
                within,
            ) else {
                continue;
            };
            let theirs = collider
                .parent()
                .and_then(|parent| self.rapier.bodies.get(parent))
                .map_or(Vector::ZERO, |b| b.velocity_at_point(contact.point1));
            let arrived = (self.moved_at(handle, contact.point1) - vector(character.intent))
                .dot(contact.normal1)
                .max(0.0);
            let closing = (theirs - vector(character.intent))
                .dot(contact.normal1)
                .max(0.0);
            let normal = if other < id {
                contact.normal1
            } else {
                -contact.normal1
            };
            touches.push(Touch {
                pair,
                distance: if struck.is_some() { 0.0 } else { contact.dist },
                point: contact.point1,
                normal,
                impulse: (closing * character.spec.mass).max(struck.unwrap_or(0.0)),
                closing: closing.max(arrived),
            });
        }
        touches
    }
}

/// Hands the movement that dynamic bodies cut short on to them.
fn push(
    rapier: &mut PhysicsWorld,
    own: RigidBodyHandle,
    character: &Character,
    pushes: &[Push],
    dt: f32,
) {
    let collisions: Vec<CharacterCollision> = pushes
        .iter()
        .map(|p| CharacterCollision {
            handle: p.handle,
            character_pos: Pose::from_translation(p.at),
            translation_applied: Vector::ZERO,
            translation_remaining: p.left,
            hit: ShapeCastHit {
                time_of_impact: 0.0,
                witness1: Vector::ZERO,
                witness2: Vector::ZERO,
                normal1: p.normal,
                normal2: -p.normal,
                status: ShapeCastStatus::Converged,
                subshape1: 0,
                subshape2: 0,
            },
        })
        .collect();
    let controller = KinematicCharacterController {
        offset: CharacterLength::Absolute(SKIN),
        ..KinematicCharacterController::default()
    };
    let filter = QueryFilter::default()
        .exclude_rigid_body(own)
        .exclude_sensors();
    let mut queries = rapier.broad_phase.as_query_pipeline_mut(
        rapier.narrow_phase.query_dispatcher(),
        &mut rapier.bodies,
        &mut rapier.colliders,
        filter,
    );
    controller.solve_character_collision_impulses(
        dt,
        &mut queries,
        &character.capsule(),
        character.spec.mass,
        &collisions,
    );
}
