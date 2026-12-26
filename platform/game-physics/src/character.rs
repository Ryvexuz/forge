//! A walking character: an upright capsule that physics does not move by
//! itself. It climbs slopes and steps, rides platforms and pushes bodies.
//!
//! Every character plans its step against the world as it was before any of
//! them moved, so the plans can be made on several threads and the result is
//! the same for any number. Pushes are then applied in id order.

use crate::rapier::Rapier;
use crate::shape::{finite, pose, vec3, vector};
use crate::sweep::{Obstacle, Push, SKIN, Sweeper};
use crate::types::{
    CharacterMotion, CharacterSpec, CharacterState, ContactEvent, Error, Id, Layer,
};
use crate::world::Kind;
use foundation::quat::Quat;
use foundation::vec::Vec3;
use rapier3d::control::{CharacterCollision, CharacterLength, KinematicCharacterController};
use rapier3d::na::ComplexField;
use rapier3d::parry::query::{self, ShapeCastHit, ShapeCastStatus};
use rapier3d::parry::shape::Capsule;
use rapier3d::prelude::*;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
#[cfg(feature = "parallel")]
use std::sync::Arc;

/// Characters touch what is this close, in metres. They keep [`SKIN`] to it.
const TOUCH: f32 = 2.0 * SKIN;
/// And let go when further than this, so that trembling is not touching again.
const LET_GO: f32 = 5.0 * SKIN;
/// Things this far beyond a character's own movement can matter to it.
const REACH: f32 = 0.5;

/// A character, in a world that knows the shapes it can meet as `H`.
pub(crate) struct Character<H> {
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
    /// Shapes near its last movement.
    near: Vec<H>,
    pub(crate) state: CharacterState,
}

impl<H> Character<H> {
    /// One standing at `position`, if that and `spec` make sense.
    pub(crate) fn new(spec: CharacterSpec, position: Vec3) -> Result<Self, Error> {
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
        Ok(Self {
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
        })
    }

    pub(crate) fn walk(&mut self, velocity: Vec3) -> Result<(), Error> {
        if !finite(velocity) {
            return Err(Error::Invalid("velocity"));
        }
        self.walk = Vec3::new(velocity.x, 0.0, velocity.z);
        Ok(())
    }

    pub(crate) fn jump(&mut self, speed: f32) -> Result<(), Error> {
        if !(speed.is_finite() && speed > 0.0) {
            return Err(Error::Invalid("jump speed"));
        }
        self.jump = Some(speed);
        Ok(())
    }

    /// All that the next step depends on, for one whose body is at `position`.
    pub(crate) fn motion(&self, position: Vec3) -> CharacterMotion {
        CharacterMotion {
            position,
            walk: self.walk,
            own: self.own,
            rise: self.rise,
            vertical: self.vertical,
            jump: self.jump,
            grounded: self.state.grounded,
            ground: self.state.ground,
        }
    }

    /// Takes on what [`Character::motion`] gave. The body is moved by the caller.
    pub(crate) fn restore(&mut self, motion: &CharacterMotion) {
        self.walk = Vec3::new(motion.walk.x, 0.0, motion.walk.z);
        self.own = motion.own;
        self.rise = motion.rise;
        self.vertical = motion.vertical;
        self.jump = motion.jump;
        self.state = CharacterState {
            position: motion.position,
            velocity: motion.own,
            grounded: motion.grounded,
            ground: motion.ground,
        };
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
    pub(crate) fn velocity(&self, fall_per_step: f32) -> Vec3 {
        let up = self.vertical.unwrap_or(if self.state.grounded {
            0.0
        } else {
            self.rise + fall_per_step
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

    pub(crate) fn mass(&self) -> f32 {
        self.spec.mass
    }

    pub(crate) fn capsule(&self) -> Capsule {
        let radius = self.spec.radius;
        Capsule::new_y((self.spec.height / 2.0 - radius).max(0.0), radius)
    }
}

pub(crate) fn sound(motion: &CharacterMotion) -> Result<(), Error> {
    let speeds = [motion.vertical, motion.jump, Some(motion.rise)];
    let mut speeds = speeds.into_iter().flatten();
    let ok = finite(motion.position)
        && finite(motion.walk)
        && finite(motion.own)
        && speeds.all(f32::is_finite);
    ok.then_some(()).ok_or(Error::Invalid("motion"))
}

/// A shape as a character touching it sees it.
pub(crate) struct Seen<'a> {
    pub id: Id,
    pub pose: Pose,
    pub shape: &'a dyn Shape,
    pub fixed: bool,
}

/// What characters need of the engine of the world they walk in.
pub(crate) trait Surroundings: Sync {
    /// Names one shape that a character can meet.
    type Shape: Copy + Send + Sync;

    fn gravity(&self) -> Vec3;
    fn characters(&self) -> &BTreeMap<Id, Character<Self::Shape>>;
    fn characters_mut(&mut self) -> &mut BTreeMap<Id, Character<Self::Shape>>;
    /// Where the body of a character is.
    fn stance(&self, id: Id) -> Option<Pose>;
    /// How far `ground` carries a foot at `foot` in this step, or `None` if it is gone.
    fn carried(&self, ground: Id, foot: Vector, dt: f32) -> Option<Vector>;
    /// Everything within `area` that the character `id` of `layer` can meet, in any order. The
    /// travel is that of what is moved by hand, at `foot`.
    fn obstacles(
        &self,
        id: Id,
        layer: Layer,
        area: Aabb,
        foot: Vector,
        dt: f32,
    ) -> Vec<Obstacle<'_, Self::Shape>>;
    /// Hands the movement that dynamic bodies cut short on to them.
    fn push(
        &mut self,
        own: Id,
        capsule: &Capsule,
        mass: f32,
        pushes: &[Push<Self::Shape>],
        dt: f32,
    );
    /// Has the body of a character be at `to` by the end of the step.
    fn send(&mut self, id: Id, to: Pose, dt: f32);
    /// What struck a character's body within the step, and how hard.
    fn struck(&self, id: Id) -> Vec<(Self::Shape, f32)>;
    /// A shape that the character `own` can be touched by.
    fn look(&self, own: Id, shape: Self::Shape) -> Option<Seen<'_>>;
    /// How fast what has `shape` moves at `point`, now and before the step.
    fn velocity_at(&self, shape: Self::Shape, point: Vector) -> Vector;
    fn velocity_before(&self, shape: Self::Shape, point: Vector) -> Vector;
    /// The pairs in touch and the events of the step.
    fn reports(&mut self) -> (&mut BTreeMap<(Id, Id), bool>, &mut Vec<ContactEvent>);
    fn touched(&self, pair: &(Id, Id)) -> bool;
    /// Threads to plan many characters on.
    #[cfg(feature = "parallel")]
    fn pool(&self) -> Option<Arc<rayon::ThreadPool>>;
}

/// What one character is going to do in a step.
struct Plan<H> {
    id: Id,
    from: Pose,
    moved: Vector,
    own: Vector,
    intent: Vector,
    rise: f32,
    grounded: bool,
    ground: Option<Id>,
    pushes: Vec<Push<H>>,
    near: Vec<H>,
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

impl Rapier {
    pub fn add_character(
        &mut self,
        id: Id,
        spec: &CharacterSpec,
        position: Vec3,
    ) -> Result<(), Error> {
        if self.entities.contains_key(&id) {
            return Err(Error::Exists(id));
        }
        let character = Character::new(*spec, position)?;
        let body =
            RigidBodyBuilder::kinematic_position_based().pose(pose(position, Quat::IDENTITY));
        let collider = ColliderBuilder::capsule_y(spec.height / 2.0 - spec.radius, spec.radius)
            .translation(vector(spec.offset));
        self.insert(id, Kind::Character, spec.layer, Vec3::ONE, body, collider);
        self.characters.insert(id, character);
        Ok(())
    }

    pub fn walk(&mut self, id: Id, velocity: Vec3) -> Result<(), Error> {
        let character = self.characters.get_mut(&id).ok_or(Error::Unknown(id))?;
        character.walk(velocity)
    }

    pub fn jump(&mut self, id: Id, speed: f32) -> Result<(), Error> {
        let character = self.characters.get_mut(&id).ok_or(Error::Unknown(id))?;
        character.jump(speed)
    }

    pub fn character(&self, id: Id) -> Option<CharacterState> {
        let mut state = self.characters.get(&id)?.state;
        state.position = self.body(id)?.transform.translation;
        Some(state)
    }

    pub fn motion(&self, id: Id) -> Option<CharacterMotion> {
        let character = self.characters.get(&id)?;
        Some(character.motion(self.body(id)?.transform.translation))
    }

    pub fn set_motion(&mut self, id: Id, motion: &CharacterMotion) -> Result<(), Error> {
        sound(motion)?;
        if !self.characters.contains_key(&id) {
            return Err(Error::Unknown(id));
        }
        self.teleport(id, motion.position, Quat::IDENTITY)?;
        if let Some(character) = self.characters.get_mut(&id) {
            character.restore(motion);
        }
        Ok(())
    }
}

impl Surroundings for Rapier {
    type Shape = ColliderHandle;

    fn gravity(&self) -> Vec3 {
        self.config.gravity
    }

    fn characters(&self) -> &BTreeMap<Id, Character<ColliderHandle>> {
        &self.characters
    }

    fn characters_mut(&mut self) -> &mut BTreeMap<Id, Character<ColliderHandle>> {
        &mut self.characters
    }

    fn stance(&self, id: Id) -> Option<Pose> {
        let entity = self.entities.get(&id)?;
        Some(*self.rapier.bodies.get(entity.body)?.position())
    }

    fn carried(&self, ground: Id, foot: Vector, dt: f32) -> Option<Vector> {
        let ground = self.entities.get(&ground)?;
        let Some(body) = self.rapier.bodies.get(ground.body) else {
            return Some(Vector::ZERO);
        };
        Some(match ground.kind {
            Kind::Kinematic => travel(body, foot),
            // Round the arc, not along its tangent, which would creep
            // outwards on anything that turns.
            Kind::Dynamic => {
                let about = body.center_of_mass();
                let turn = Rotation::from_scaled_axis(body.angvel() * dt);
                about + turn * (foot - about) + body.linvel() * dt - foot
            }
            _ => Vector::ZERO,
        })
    }

    fn obstacles(
        &self,
        id: Id,
        layer: Layer,
        area: Aabb,
        foot: Vector,
        _dt: f32,
    ) -> Vec<Obstacle<'_, ColliderHandle>> {
        let Some(entity) = self.entities.get(&id) else {
            return Vec::new();
        };
        let filter = QueryFilter::default()
            .exclude_rigid_body(entity.body)
            .exclude_sensors()
            .groups(self.groups(layer));
        let queries = self.rapier.query_pipeline_with_filter(filter);
        let near: Vec<ColliderHandle> = queries
            .intersect_aabb_conservative(area)
            .map(|(handle, _)| handle)
            .collect();
        near.into_iter()
            .filter_map(|handle| {
                let collider = self.rapier.colliders.get(handle)?;
                let other = *self.owners.get(&handle)?;
                let kind = self.entities.get(&other)?.kind;
                // A part of a body of parts hangs from no body, and stays put.
                let body = collider.parent().and_then(|p| self.rapier.bodies.get(p));
                Some(Obstacle {
                    id: other,
                    handle,
                    pose: *collider.position(),
                    shape: collider.shape(),
                    bounds: collider.compute_aabb(),
                    dynamic: kind == Kind::Dynamic,
                    character: kind == Kind::Character,
                    travel: match kind {
                        Kind::Kinematic => body.map_or(Vector::ZERO, |b| travel(b, foot)),
                        _ => Vector::ZERO,
                    },
                })
            })
            .collect()
    }

    fn push(
        &mut self,
        own: Id,
        capsule: &Capsule,
        mass: f32,
        pushes: &[Push<ColliderHandle>],
        dt: f32,
    ) {
        let Some(entity) = self.entities.get(&own) else {
            return;
        };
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
            .exclude_rigid_body(entity.body)
            .exclude_sensors();
        let rapier = &mut self.rapier;
        let mut queries = rapier.broad_phase.as_query_pipeline_mut(
            rapier.narrow_phase.query_dispatcher(),
            &mut rapier.bodies,
            &mut rapier.colliders,
            filter,
        );
        controller.solve_character_collision_impulses(dt, &mut queries, capsule, mass, &collisions);
    }

    fn send(&mut self, id: Id, to: Pose, _dt: f32) {
        let body = self.entities.get(&id).map(|entity| entity.body);
        if let Some(body) = body.and_then(|body| self.rapier.bodies.get_mut(body)) {
            body.set_next_kinematic_position(to);
        }
    }

    fn struck(&self, id: Id) -> Vec<(ColliderHandle, f32)> {
        let Some(entity) = self.entities.get(&id) else {
            return Vec::new();
        };
        // Dynamic bodies may strike and bounce off within the step, which only
        // the narrow phase sees.
        self.rapier
            .narrow_phase
            .contact_pairs_with(entity.collider)
            .filter(|pair| pair.has_any_active_contact())
            .map(|pair| {
                let other = if pair.collider1 == entity.collider {
                    pair.collider2
                } else {
                    pair.collider1
                };
                (other, pair.total_impulse_magnitude())
            })
            .collect()
    }

    fn look(&self, own: Id, shape: ColliderHandle) -> Option<Seen<'_>> {
        let entity = self.entities.get(&own)?;
        let own = self.rapier.colliders.get(entity.collider)?;
        let (&id, collider) = (self.owners.get(&shape)?, self.rapier.colliders.get(shape)?);
        if !own.collision_groups().test(collider.collision_groups()) {
            return None;
        }
        Some(Seen {
            id,
            pose: *collider.position(),
            shape: collider.shape(),
            fixed: collider
                .parent()
                .and_then(|parent| self.rapier.bodies.get(parent))
                .is_none_or(RigidBody::is_fixed),
        })
    }

    fn velocity_at(&self, shape: ColliderHandle, point: Vector) -> Vector {
        self.rapier
            .colliders
            .get(shape)
            .and_then(|c| c.parent())
            .and_then(|parent| self.rapier.bodies.get(parent))
            .map_or(Vector::ZERO, |b| b.velocity_at_point(point))
    }

    fn velocity_before(&self, shape: ColliderHandle, point: Vector) -> Vector {
        self.moved_at(shape, point)
    }

    fn reports(&mut self) -> (&mut BTreeMap<(Id, Id), bool>, &mut Vec<ContactEvent>) {
        (&mut self.touching, &mut self.events)
    }

    fn touched(&self, pair: &(Id, Id)) -> bool {
        self.touching.contains_key(pair)
    }

    #[cfg(feature = "parallel")]
    fn pool(&self) -> Option<Arc<rayon::ThreadPool>> {
        self.rapier
            .thread_pool()
            .filter(|_| self.config.threads > 1)
    }
}

/// Calls `work` for every character, on the solver's threads if there are
/// several, and returns the results in id order.
fn for_characters<S: Surroundings, T: Send>(
    world: &S,
    work: impl Fn(Id, &Character<S::Shape>) -> T + Sync,
) -> Vec<T> {
    let characters = world.characters();
    #[cfg(feature = "parallel")]
    if characters.len() > 16
        && let Some(pool) = world.pool()
    {
        use rayon::prelude::*;
        let all: Vec<(Id, &Character<S::Shape>)> =
            characters.iter().map(|(&id, c)| (id, c)).collect();
        return pool.install(|| all.par_iter().map(|&(id, c)| work(id, c)).collect());
    }
    characters.iter().map(|(&id, c)| work(id, c)).collect()
}

pub(crate) fn step_characters<S: Surroundings>(world: &mut S, dt: f32) {
    let plans = for_characters(world, |id, character| plan(world, id, character, dt));
    for plan in plans.into_iter().flatten() {
        carry_out(world, plan, dt);
    }
}

/// Works out one character's step without changing anything.
fn plan<S: Surroundings>(
    world: &S,
    id: Id,
    character: &Character<S::Shape>,
    dt: f32,
) -> Option<Plan<S::Shape>> {
    let from = world.stance(id)?;
    let (spec, before) = (&character.spec, &character.state);
    let jump = character.jump.filter(|_| before.grounded);
    let rise = jump.or(character.vertical).unwrap_or_else(|| {
        let held = if before.grounded {
            character.rise.max(0.0)
        } else {
            character.rise
        };
        held + world.gravity().y * dt
    });
    let capsule = character.capsule();
    let centre = from.translation + vector(spec.offset);
    let foot = centre - Vector::Y * (spec.height / 2.0);

    // How far the ground underfoot carries the character this step.
    let ground = before
        .ground
        .filter(|_| rise <= 0.0)
        .and_then(|g| Some((g, world.carried(g, foot, dt)?)));
    let carried = ground.map_or(Vector::ZERO, |(_, carried)| carried);
    let walk = vector(character.walk) * dt;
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
    let mut obstacles = world.obstacles(id, spec.layer, area, foot, dt);
    // Others on the same ground are carried with it.
    if let Some((ground, carried)) = ground {
        let characters = world.characters();
        for other in obstacles.iter_mut().filter(|o| o.character) {
            if characters
                .get(&other.id)
                .is_some_and(|c| c.state.ground == Some(ground))
            {
                other.travel = carried;
            }
        }
    }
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
        sweeper.fly(start, walk, height)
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
        own,
        intent: vector(character.walk) + Vector::Y * rise,
        rise: if landed || walked.bumped { 0.0 } else { rise },
        grounded: landed,
        ground,
        pushes: sweeper.pushes,
        near,
    })
}

fn carry_out<S: Surroundings>(world: &mut S, plan: Plan<S::Shape>, dt: f32) {
    let Some(character) = world.characters().get(&plan.id) else {
        return;
    };
    if !plan.pushes.is_empty() {
        let (capsule, mass) = (character.capsule(), character.mass());
        world.push(plan.id, &capsule, mass, &plan.pushes, dt);
    }
    let mut next = plan.from;
    next.translation += plan.moved;
    world.send(plan.id, next, dt);
    let Some(character) = world.characters_mut().get_mut(&plan.id) else {
        return;
    };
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
pub(crate) fn character_contacts<S: Surroundings>(world: &mut S) {
    if world.characters().is_empty() {
        return;
    }
    let touches = for_characters(world, |id, character| touches_of(world, id, character));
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
    now.retain(|pair, touch| touch.distance <= TOUCH || world.touched(pair));

    let ids: BTreeSet<Id> = world.characters().keys().copied().collect();
    let (touching, events) = world.reports();
    touching.retain(|&(a, b), &mut sensor| {
        let ours = !sensor && (ids.contains(&a) || ids.contains(&b));
        let gone = ours && !now.contains_key(&(a, b));
        if gone {
            events.push(ContactEvent::End { a, b, sensor });
        }
        !gone
    });
    for (pair, touch) in now {
        if touching.insert(pair, false).is_none() {
            events.push(ContactEvent::Begin {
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
fn touches_of<S: Surroundings>(world: &S, id: Id, character: &Character<S::Shape>) -> Vec<Touch> {
    let Some(mut here) = world.stance(id) else {
        return Vec::new();
    };
    let capsule = character.capsule();
    here.translation += vector(character.spec.offset);

    let struck = world
        .struck(id)
        .into_iter()
        .map(|(s, hard)| (s, Some(hard)));
    let others = character
        .near
        .iter()
        .map(|&shape| (shape, None))
        .chain(struck);

    let around = capsule.compute_aabb(&here).loosened(LET_GO);
    let mut touches = Vec::new();
    for (shape, struck) in others {
        let Some(seen) = world.look(id, shape) else {
            continue;
        };
        let other = seen.id;
        if other == id {
            continue;
        }
        let pair = (other.min(id), other.max(id));
        let fixed_underfoot = character.state.ground == Some(other) && seen.fixed;
        // Fixed ground it stood on this step and was already touching needs
        // no second look: only a new touch needs where and how hard.
        if struck.is_none() && fixed_underfoot && world.touched(&pair) {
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
        if struck.is_none() && !around.intersects(&seen.shape.compute_aabb(&seen.pose)) {
            continue;
        }
        let within = if struck.is_some() { 1.0 } else { LET_GO };
        let Ok(Some(contact)) = query::contact(&seen.pose, seen.shape, &here, &capsule, within)
        else {
            continue;
        };
        let theirs = world.velocity_at(shape, contact.point1);
        let arrived = (world.velocity_before(shape, contact.point1) - vector(character.intent))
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
