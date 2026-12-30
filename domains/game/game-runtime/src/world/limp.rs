//! Figures without any strength: what is hit too hard falls down as a few limbs that hang together.
//! They can keep some, and pull their limbs to where an animation has them.
//!
//! While an entity is limp, physics has a body for each limb of its figure in place of its own. The
//! entity stays on the ground under the hips, upright, and the figure is posed after its limbs. In
//! a game of several players the server lets things fall, and the others move the limbs where it
//! says.

mod balance;
mod host;

pub use balance::Unsteady;
pub use host::KeptLimp;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use animation_core::figure::flinch::Flinch;
use animation_core::figure::guard::Turn;
use animation_core::figure::legs::{Footwork, Legs};
use animation_core::figure::limbs::{Bend, LimbShape, Limbs, Placed};
use animation_core::math::{Quat as WideQuat, Vec3 as WideVec3};
use animation_core::skeleton::Pose;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::{
    BodySpec, BodyState, BodyType, ContactEvent, Id, Joining, JointId, JointSettings, JointSpec,
    Muscle, QueryFilter, RagdollSpec, Shape as Solid, World as Physics, shape_gap, shape_ray,
};
use game_script::{EntityId, Fall as Falling};
use scene::gltf::GlbDocument;

use super::breaking::{CHARACTERS, CRUMBS};
use super::models::Rig;
use super::state::STEP;

/// The bodies of limbs have ids from here on. No entity and no part of something broken has one.
const FIRST_LIMB: Id = 1 << 62;
/// More limbs than any figure has.
pub const MOST_LIMBS: usize = 64;
/// Kilograms of a cubic metre of a body.
const DENSITY: f64 = 985.0;
/// Limbs this close together at rest do not collide with each other, in parts of the figure.
const CLOSE: f32 = 0.004;
/// Air and stiff joints brake the limbs by so much in a second.
const DAMPING: f32 = 0.05;
const SPIN_DAMPING: f32 = 1.2;
/// Slower than this for a while, a figure lies still, in metres per second.
const STILL: f32 = 0.12;
/// Joints and the ground push limbs to and fro by less than can be seen, for as long as they are awake.
/// So a figure of which nothing has got any farther than `NOWHERE` metres in so many steps can sleep
/// although its limbs are as fast as `TREMBLING`, in metres per second.
const LOOK_EVERY: u32 = 30;
const NOWHERE: f32 = 0.012;
const TREMBLING: f32 = 1.0;
/// Seconds before a figure sleeps that is slow, and one that has got nowhere for some time. In a heap
/// all of them have to be slow at once.
const SLEEPS_AFTER: [f32; 2] = [0.5, 0.05];
/// A limb can be stuck and struggle for ever. So a figure of which the hips stay where they are, within
/// this many metres, gets stiffer every time that it is looked at, up to so many times, until a limb is
/// `STRUCK` that fast, in metres per second. And it can sleep when its limbs get a little farther than that.
const IN_PLACE: f32 = 0.05;
const STIFFEST: u32 = 8;
const STIFFER: [f32; 2] = [0.4, 1.6];
const STRUCK: f32 = 2.0;
/// How often a limb that is moved out of its pose swings around it in a second, with the least
/// strength and with all of it, and how quickly that calms down.
const FIRM: [f32; 2] = [3.0, 9.0];
const CALM: f32 = 0.8;
/// Metres per second in a second that muscles are made to hold against.
const WEIGHT: f32 = 9.81;
/// With this and all its strength a knee has some 100 newton metres, and an elbow 50, in somebody of
/// 70 kilograms.
const STRONG: f32 = 1.5;
/// A pose that changes by more than this many radians in a step moves the limbs.
const STIRS: f32 = 1.0e-3;
/// Somebody who protects themselves does so when they would hit something within so many seconds, and
/// moves faster than this, in metres per second.
const SEES: f32 = 0.6;
const FALLING: f32 = 0.8;
/// Seconds in which hands go there, and in which they come back.
const GUARDS: [f32; 2] = [0.1, 0.5];
/// How much stronger the limbs are that do it.
const FRIGHT: f32 = 1.0;
/// The strength of somebody who is only told to do that.
const GUARDED: f32 = 0.4;
/// An animation does not throw limbs any faster, in metres and radians per second.
const FASTEST: f32 = 12.0;
const FASTEST_SPIN: f32 = 20.0;

/// How a model falls down.
#[derive(Debug)]
pub struct Doll {
    rig: Arc<Rig>,
    limbs: Limbs,
    /// Pairs of limbs that touch at rest, besides those with a joint between them.
    through: Vec<(usize, usize)>,
    /// Cubic metres.
    volume: f64,
    /// For each limb, for a figure of its own size and one kilogram.
    muscles: Vec<Strength>,
}

/// What the joint of a limb is up to.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Strength {
    /// How hard it is to turn what hangs on it, in kilograms and metres squared.
    inertia: f32,
    /// The newton metres that it has.
    torque: f32,
}

/// Limbs in the space of the model.
pub type Shapes = Vec<Placed>;

fn single(v: WideVec3) -> Vec3 {
    Vec3::from_array(v.to_array().map(|x| x as f32))
}

fn wide(v: Vec3) -> WideVec3 {
    WideVec3::from_array(v.to_array().map(f64::from))
}

fn turn_of(turn: WideQuat) -> Quat {
    let (x, y, z, w) = (turn.x, turn.y, turn.z, turn.w);
    Quat::from_xyzw([x as f32, y as f32, z as f32, w as f32]).normalize()
}

fn wide_turn(turn: Quat) -> WideQuat {
    let [x, y, z, w] = turn.to_xyzw().map(f64::from);
    WideQuat::new(x, y, z, w)
}

fn solid(shape: LimbShape, size: f32) -> Solid {
    match shape {
        LimbShape::Capsule { radius, half } => Solid::Capsule {
            radius: radius as f32 * size,
            height: 2.0 * half as f32 * size,
        },
        LimbShape::Box(half) => Solid::Box(single(half) * (2.0 * size)),
    }
}

/// One size for something that may be stretched: limbs cannot be.
fn size_of(scale: Vec3) -> f32 {
    (scale.x * scale.y * scale.z).abs().cbrt().max(1e-3)
}

/// From the space of a figure to the world.
fn into_world(figure: Transform, (turn, at): Placed) -> Transform {
    let at = figure.translation + figure.rotation.rotate_vec(single(at) * figure.scale);
    let turn = (figure.rotation * turn_of(turn)).normalize();
    Transform::new(at, turn, Vec3::ONE)
}

fn out_of_world(figure: Transform, limb: Transform) -> Placed {
    let back = figure.rotation.conjugate();
    let at = back.rotate_vec(limb.translation - figure.translation);
    let part = |x: f32, scale: f32| if scale == 0.0 { 0.0 } else { x / scale };
    let scale = figure.scale;
    let at = Vec3::new(
        part(at.x, scale.x),
        part(at.y, scale.y),
        part(at.z, scale.z),
    );
    let turn = (back * limb.rotation).normalize();
    (wide_turn(turn), wide(at))
}

impl Doll {
    /// `Err` says why the model cannot fall.
    pub fn of(rig: &Arc<Rig>, document: &GlbDocument) -> Result<Self, String> {
        let limbs = rig.figure().limbs(document).map_err(|e| e.to_string())?;
        let limbs = limbs.filter(|limbs| (2..=MOST_LIMBS).contains(&limbs.all.len()));
        let limbs = limbs.ok_or("it is not made of limbs that hang together")?;
        let shapes: Vec<_> = (limbs.all.iter().zip(&limbs.rest))
            .map(|(limb, (turn, at))| (solid(limb.shape, 1.0), (single(*at), turn_of(*turn))))
            .collect();
        let ends = shapes.iter().map(|(_, (at, _))| at.y);
        let tall = ends.clone().fold(f32::MIN, f32::max) - ends.fold(f32::MAX, f32::min);
        let mut through = Vec::new();
        for (b, (shape, at)) in shapes.iter().enumerate() {
            for (a, (other, there)) in shapes.iter().enumerate().take(b) {
                if limbs.all[b].parent == Some(a) {
                    continue;
                }
                let gap = shape_gap((other, *there), (shape, *at)).map_err(|e| e.to_string())?;
                if gap <= CLOSE * tall {
                    through.push((a, b));
                }
            }
        }
        let volume = limbs.all.iter().map(|limb| limb.shape.volume()).sum();
        let muscles = strengths(&limbs);
        Ok(Self {
            rig: rig.clone(),
            limbs,
            through,
            volume,
            muscles,
        })
    }

    /// Every limb and where it is in the model at rest.
    pub fn at_rest(&self) -> Vec<(LimbShape, Placed)> {
        let shapes = self.limbs.all.iter().map(|limb| limb.shape);
        shapes.zip(self.limbs.rest.iter().copied()).collect()
    }

    /// The joints that the limbs move.
    pub fn joints(&self) -> impl Iterator<Item = usize> {
        self.limbs.all.iter().map(|limb| limb.joint)
    }

    /// Kilograms of a figure that is `size` times as large as its model.
    fn weight(&self, size: f32) -> f32 {
        (f64::from(size).powi(3) * self.volume * DENSITY) as f32
    }

    /// A blow on somebody who stands in a pose. `push` is the speed that it would give all of it,
    /// and `at` the place that it hits, or else the hips. Both are in the space of the model.
    pub fn blow(
        &self,
        flinch: &mut Option<Flinch>,
        pose: &Pose,
        (at, push): (Option<Vec3>, Vec3),
        stiff: f32,
    ) -> Result<(), String> {
        let shapes = self.shapes(pose)?;
        let at = at.map_or(shapes[0].1, wide);
        let flinch = flinch.get_or_insert_with(|| Flinch::new(&self.limbs));
        flinch.blow(&self.limbs, &shapes, at, wide(push), stiff.into());
        Ok(())
    }

    /// Blows from [`Flinch::numbers`], unless they are of another figure.
    pub fn flinching(&self, numbers: &[f64]) -> Option<Flinch> {
        Flinch::from_numbers(&self.limbs, numbers)
    }

    /// Bends a pose after the blows on it.
    pub fn bend(&self, flinch: &Flinch, pose: &mut Pose, part: f32) {
        // Both were made for this figure.
        let _ = flinch.bend(&self.limbs, self.rig.figure(), pose, part.into());
    }

    /// The legs of whoever goes on two.
    fn legs(&self) -> Option<&Legs> {
        self.limbs.legs.as_ref()
    }

    /// Puts the feet of a pose somewhere else.
    pub fn stand(&self, work: &Footwork, pose: &mut Pose) {
        if let Some(legs) = self.legs() {
            // Both were made for this figure.
            let figure = self.rig.figure();
            let _ = legs.stand(figure, pose, work);
            let guard = &self.limbs.guard;
            let _ = guard.throw_out(&self.limbs, figure, pose, work.lean * work.part);
        }
    }

    /// The name of a limb.
    fn name(&self, limb: usize) -> &str {
        &self.rig.figure().skeleton.joints[self.limbs.all[limb].joint].name
    }

    /// Which way the model faces.
    fn front(&self) -> Vec3 {
        single(self.limbs.front)
    }

    /// Where the limbs are in a pose.
    fn shapes(&self, pose: &Pose) -> Result<Shapes, String> {
        let placed = self.limbs.placed(self.rig.figure(), pose);
        placed.map_err(|e| e.to_string())
    }

    /// Poses a figure after its limbs.
    fn pose(&self, shapes: &[Placed], pose: &mut Pose) -> Result<(), String> {
        let posed = self.limbs.pose(self.rig.figure(), shapes, pose);
        posed.map_err(|e| e.to_string())
    }
}

/// How strong the joints of a figure are that weighs a kilogram.
fn strengths(limbs: &Limbs) -> Vec<Strength> {
    let weight = |of: usize, on: WideVec3| {
        let limb = &limbs.all[of];
        let far = (limbs.rest[of].1 - on).length();
        let own = f64::from(reach(limb.shape)).powi(2) / 3.0;
        let inertia = limb.share * (far * far + own);
        (inertia as f32, (limb.share * far) as f32 * WEIGHT)
    };
    let sum = |a: (f32, f32), b: (f32, f32)| (a.0 + b.0, a.1 + b.1);
    let all = 0..limbs.all.len();
    let (_, whole) = (all.clone())
        .map(|limb| weight(limb, limbs.all[0].at))
        .fold((0.0, 0.0), sum);
    let hangs = |mut limb: usize, on: usize| {
        // What hangs on something comes after it.
        while limb > on {
            limb = limbs.all[limb].parent.unwrap_or(0);
        }
        limb == on
    };
    let strength = |on: usize| {
        let at = limbs.all[on].at;
        let parts = all.clone().filter(|limb| hangs(*limb, on));
        let (inertia, held) = parts.map(|limb| weight(limb, at)).fold((0.0, 0.0), sum);
        Strength {
            inertia,
            // A knee holds much more than the shin, and a wrist not all of the body.
            torque: STRONG * (held * whole).sqrt(),
        }
    };
    all.clone().map(strength).collect()
}

/// How something falls.
struct Fall {
    doll: Arc<Doll>,
    /// The entity with the model, and where it is.
    figure: EntityId,
    at: Transform,
    /// Where the limbs are, and were a step ago, next to the figure.
    shapes: [Shapes; 2],
    velocity: Vec3,
    /// Kilograms. `None` goes by the size.
    mass: Option<f32>,
    /// Where the entity is, upright.
    height: f32,
    /// How far that is above the ground that it stands on. `None` goes by the figure.
    lift: Option<f32>,
    /// A server moves the limbs.
    led: bool,
}

pub struct Limp {
    doll: Arc<Doll>,
    figure: EntityId,
    first: Id,
    size: f32,
    mass: f32,
    lift: f32,
    /// How far the hips are above the ground when it stands.
    hips: f32,
    led: bool,
    /// Where the limbs are.
    limbs: Vec<Transform>,
    /// They did not go there: the figure lay like that before anybody saw it.
    jumped: bool,
    /// Where they were some steps ago, and how many.
    earlier: (Vec<Transform>, u32),
    /// It slept when it was put away. So it does again once it has touched what it lies on, or a head
    /// that lies on its edge would roll on.
    slept: bool,
    /// They get nowhere.
    calm: bool,
    /// How stiff it has become.
    stiff: u32,
    /// One for each limb but the first.
    joints: Vec<JointId>,
    /// `None` hangs without strength.
    braced: Option<Braced>,
    /// It gets up as soon as there is room, in so many seconds, and looks again in so many steps.
    rises: Option<(f32, u32)>,
}

/// The strength that something limp still has.
#[derive(Clone, Debug)]
struct Braced {
    /// From 0 to 1.
    strength: f32,
    /// How much of it goes away in a second.
    fades: f32,
    /// For each joint: how what hangs on it is to be turned against the limb above.
    wants: Vec<Quat>,
    /// `None` does not protect itself.
    guard: Option<Guarding>,
    /// Whether that has just changed.
    stirs: bool,
}

/// What somebody does who protects themselves in a fall.
#[derive(Clone, Debug, Default)]
struct Guarding {
    /// From 0 to 1.
    part: f32,
    /// How limbs are to be turned against what they hang on.
    aims: Vec<(usize, Quat)>,
}

/// Everything that lies about without strength.
#[derive(Default)]
pub struct Limps {
    all: BTreeMap<EntityId, Limp>,
    /// Entities by the ids of their first limbs.
    owners: BTreeMap<Id, EntityId>,
    made: u64,
    /// The hips of what got up or went since the last step, which physics still says has left
    /// places.
    gone: Vec<(Id, EntityId)>,
}

/// How a limp entity was when it was put away.
#[derive(Clone, Debug, PartialEq)]
pub struct LimpState(pub Arc<[u8]>);

impl Limp {
    fn ids(&self) -> impl Iterator<Item = Id> + use<> {
        self.first..self.first + self.limbs.len() as Id
    }

    /// Whether any limb is somewhere else than some steps ago.
    fn gets_anywhere(&self) -> bool {
        let nowhere = NOWHERE * (1.0 + 0.5 * self.stiff as f32);
        let limbs = self.limbs.iter().zip(&self.earlier.0);
        let mut limbs = limbs.zip(&self.doll.limbs.all);
        limbs.any(|((now, was), limb)| {
            let moved = (now.translation - was.translation).length();
            let turned = now.rotation.angular_distance(was.rotation);
            moved + turned * reach(limb.shape) * self.size > nowhere
        })
    }

    /// Lets it come to rest. `struck` says that a limb is fast.
    fn settle(&mut self, struck: bool, physics: &mut Physics) {
        self.earlier.1 += 1;
        let (mut calm, mut stiff) = (self.calm, self.stiff);
        if struck {
            (calm, stiff) = (false, 0);
        } else if self.earlier.1 >= LOOK_EVERY {
            calm = !self.gets_anywhere();
            let hips = [&self.limbs, &self.earlier.0].map(|limbs| limbs[0].translation);
            stiff = match (hips[0] - hips[1]).length() < IN_PLACE {
                true => (stiff + 1).min(STIFFEST),
                false => 0,
            };
            self.earlier = (self.limbs.clone(), 0);
        }
        // The limbs are there and can sleep: they were made like that.
        if calm != self.calm {
            self.calm = calm;
            let speed = if calm { TREMBLING } else { STILL };
            let after = SLEEPS_AFTER[usize::from(calm)];
            for limb in self.ids() {
                let _ = physics.set_sleep(limb, speed, after);
            }
        }
        if stiff != self.stiff {
            self.stiff = stiff;
            let [linear, angular] = STIFFER.map(|more| more * stiff as f32);
            for limb in self.ids() {
                let _ = physics.set_damping(limb, DAMPING + linear, SPIN_DAMPING + angular);
            }
        }
    }

    /// Where the body is going to hit something soon, and which way it goes there.
    fn lands(&self, physics: &Physics) -> Option<(Vec3, Vec3)> {
        let trunk = self.doll.limbs.guard.trunk(&self.doll.limbs)?;
        let body = physics.body(self.first + trunk as Id)?;
        if body.velocity.length() < FALLING {
            return None;
        }
        // It gets faster on the way.
        let velocity = body.velocity - Vec3::Y * (WEIGHT * 0.5 * SEES);
        let filter = QueryFilter {
            layers: !(1 << CRUMBS.0 | 1 << CHARACTERS.0),
            ..QueryFilter::default()
        };
        let speed = velocity.length();
        let from = body.transform.translation;
        let hit = physics.raycast(from, velocity, speed * SEES, &filter)?;
        Some((hit.point, velocity * (1.0 / speed)))
    }

    /// Looks whether arms and head have to protect it now, and how.
    fn guard(&mut self, physics: &Physics) {
        if self.braced.as_ref().is_none_or(|b| b.guard.is_none()) {
            return;
        }
        let aims = self.lands(physics).map(|(place, way)| {
            let limbs = self.limbs.iter();
            let now: Shapes = limbs
                .map(|limb| (wide_turn(limb.rotation), wide(limb.translation)))
                .collect();
            let all = &self.doll.limbs;
            let to = (wide(place), wide(way));
            let turns = all.guard.turns(all, &now, to, self.size.into());
            let aim = |turn: Turn| (turn.limb, bent(turn.pose.map(turn_of)));
            turns.into_iter().map(aim).collect()
        });
        if let Some(guard) = self.braced.as_mut().and_then(|b| b.guard.as_mut()) {
            let step = STEP as f32;
            match aims {
                Some(aims) => {
                    guard.part = (guard.part + step / GUARDS[0]).min(1.0);
                    guard.aims = aims;
                }
                None => guard.part = (guard.part - step / GUARDS[1]).max(0.0),
            }
        }
    }

    /// Lets its muscles pull toward a pose for the next step.
    fn flex(&mut self, pose: &Pose, physics: &mut Physics) -> Result<(), String> {
        self.guard(physics);
        let Some(braced) = &mut self.braced else {
            return Ok(());
        };
        let shapes = self.doll.shapes(pose)?;
        let turns: Vec<Quat> = shapes.iter().map(|(turn, _)| turn_of(*turn)).collect();
        let all = self.doll.limbs.all.iter().enumerate();
        let hung = all.filter_map(|(limb, one)| Some((one.parent?, limb)));
        let mut wants = Vec::with_capacity(self.joints.len());
        for ((parent, limb), joint) in hung.zip(&self.joints) {
            let mut want = bent([turns[parent], turns[limb]]);
            let mut strength = braced.strength;
            if let Some(guard) = &braced.guard
                && let Some((_, aim)) = guard.aims.iter().find(|(one, _)| *one == limb)
            {
                want = want.slerp(*aim, guard.part);
                strength += (FRIGHT * strength).min(1.0 - strength) * guard.part;
            }
            wants.push(want);
            let hertz = FIRM[0] + (FIRM[1] - FIRM[0]) * strength;
            let rate = std::f32::consts::TAU * hertz;
            let Strength { inertia, torque } = self.doll.muscles[limb];
            let inertia = inertia * self.mass * self.size * self.size;
            let muscle = Muscle {
                pose: [Quat::IDENTITY, want],
                stiffness: inertia * rate * rate,
                damping: 2.0 * CALM * inertia * rate,
                torque: torque * self.mass * self.size * strength,
            };
            let set = physics.set_muscle(*joint, Some(&muscle));
            set.map_err(|e| e.to_string())?;
        }
        let same = |(old, new): (&Quat, &Quat)| old.angular_distance(*new) <= STIRS;
        let stirs = braced.wants.len() != wants.len() || !braced.wants.iter().zip(&wants).all(same);
        braced.stirs = stirs;
        if stirs {
            braced.wants = wants;
        }
        Ok(())
    }

    /// Lets some of its strength go. Returns whether it has any left.
    fn tire(&mut self, physics: &mut Physics) -> bool {
        let Some(braced) = &mut self.braced else {
            return false;
        };
        braced.strength -= braced.fades * STEP as f32;
        if braced.strength > 0.0 {
            return true;
        }
        self.slacken(physics);
        false
    }

    fn slacken(&mut self, physics: &mut Physics) {
        if self.braced.take().is_some() {
            for joint in &self.joints {
                // They are there as long as the limbs are.
                let _ = physics.set_muscle(*joint, None);
            }
        }
    }

    /// Where the limbs are next to their figure.
    fn shapes(&self, figure: Transform) -> Shapes {
        let limbs = self.limbs.iter();
        limbs.map(|limb| out_of_world(figure, *limb)).collect()
    }

    fn is_awake(&self, physics: &Physics) -> bool {
        // They hang together, so they fall asleep together.
        physics.body(self.first).is_some_and(|body| !body.sleeping)
    }
}

impl Limps {
    pub fn is_limp(&self, id: EntityId) -> bool {
        self.all.contains_key(&id)
    }

    /// The body that stands for a limp entity: its hips.
    pub fn body(&self, id: EntityId) -> Option<Id> {
        self.all.get(&id).map(|limp| limp.first)
    }

    /// The entity that a limb belongs to, or `None` for the bodies of other things.
    pub fn owner(&self, body: Id) -> Option<EntityId> {
        if body < FIRST_LIMB {
            return None;
        }
        let (first, id) = self.owners.range(..=body).next_back()?;
        let limp = self.all.get(id)?;
        (body - first < limp.limbs.len() as Id).then_some(*id)
    }

    /// The entities that a touch is reported for. Limbs do not touch each other, and only the hips
    /// enter and leave places, so that something limp does so once.
    pub fn touched(&self, a: Id, b: Id, event: &ContactEvent) -> Option<(EntityId, EntityId)> {
        let (ContactEvent::Begin { sensor, .. } | ContactEvent::End { sensor, .. }) = event;
        let one = |body: Id| match self.owner(body) {
            Some(id) => (!sensor || self.body(id) == Some(body)).then_some(id),
            None if body < FIRST_LIMB => Some(body),
            None => {
                let hips = self.gone.iter().find(|(first, _)| *first == body);
                hips.map(|(_, id)| *id)
            }
        };
        let (a, b) = (one(a)?, one(b)?);
        (a != b).then_some((a, b))
    }

    /// Adds the limbs of limp entities among `ids`.
    pub fn with_limbs(&self, ids: &[EntityId], out: &mut Vec<Id>) {
        for limp in ids.iter().filter_map(|id| self.all.get(id)) {
            out.extend(limp.ids());
        }
    }

    /// Those that have not come to rest.
    pub fn awake(&self, physics: &Physics) -> BTreeSet<EntityId> {
        let awake = |(_, limp): &(&EntityId, &Limp)| !limp.led && limp.is_awake(physics);
        self.all.iter().filter(awake).map(|(id, _)| *id).collect()
    }

    /// The hips of those that need ground.
    pub fn falling<'a>(&'a self, physics: &'a Physics) -> impl Iterator<Item = BodyState> + 'a {
        let own = self.all.values().filter(|limp| !limp.led);
        own.filter_map(|limp| physics.body(limp.first))
    }

    fn add(&mut self, id: EntityId, fall: Fall, physics: &mut Physics) -> Result<(), String> {
        let count = fall.doll.limbs.all.len();
        let first = FIRST_LIMB + self.made;
        let size = size_of(fall.at.scale);
        let mass = fall.mass.unwrap_or(fall.doll.weight(size)).max(0.01);
        let spec = spec_of(&fall, first, mass, size);
        let joints = physics.add_ragdoll(&spec).map_err(|e| e.to_string())?;
        self.made += count as u64;
        let rest = fall.doll.limbs.rest.iter();
        let rest: Vec<Transform> = rest.map(|limb| into_world(fall.at, *limb)).collect();
        let low = fall.doll.limbs.all.iter().zip(&rest);
        let low = low.map(|(limb, at)| at.translation.y - below(limb.shape, at.rotation) * size);
        let low = low.fold(f32::MAX, f32::min);
        let lift = fall.lift.unwrap_or(fall.height - low);
        // Next to the ground that the entity stands on, whatever the feet are in.
        let hips = (rest[0].translation.y - (fall.height - lift)).max(0.1 * size);
        let limbs: Vec<_> = (spec.bones.iter())
            .map(|(_, bone)| bone.transform)
            .collect();
        let limp = Limp {
            doll: fall.doll,
            figure: fall.figure,
            first,
            size,
            mass,
            lift,
            hips,
            led: fall.led,
            earlier: (limbs.clone(), 0),
            limbs,
            jumped: false,
            slept: false,
            calm: false,
            stiff: 0,
            joints,
            braced: None,
            rises: None,
        };
        self.owners.insert(first, id);
        self.all.insert(id, limp);
        Ok(())
    }

    /// Takes the limbs away, if there are any.
    pub fn remove(&mut self, id: EntityId, physics: &mut Physics) -> Option<Limp> {
        let limp = self.all.remove(&id)?;
        self.owners.remove(&limp.first);
        self.gone.push((limp.first, id));
        for limb in limp.ids() {
            // They are there: both lists change together.
            let _ = physics.remove(limb);
        }
        Some(limp)
    }

    /// After a step: looks where the limbs are now.
    pub fn after_step(&mut self, physics: &mut Physics) {
        self.gone.clear();
        for limp in self.all.values_mut() {
            if limp.led || !limp.is_awake(physics) {
                continue;
            }
            let mut struck = false;
            for (limb, id) in limp.limbs.iter_mut().zip(limp.first..) {
                if let Some(body) = physics.body(id) {
                    *limb = body.transform;
                    struck |= body.velocity.length() > STRUCK;
                }
            }
            if std::mem::take(&mut limp.slept) && !struck {
                // The limbs are there: they were made like that.
                let _ = physics.sleep(limp.first);
                continue;
            }
            // Whoever moves by themselves is not stuck.
            struck |= limp.braced.as_ref().is_some_and(|braced| braced.stirs);
            limp.settle(struck, physics);
        }
    }

    /// Where a limp entity is: on the ground under its hips, or else as far below them as if it
    /// stood.
    pub fn stand(&self, id: EntityId, physics: &Physics) -> Option<Vec3> {
        let limp = self.all.get(&id)?;
        let hips = limp.limbs.first()?.translation;
        let filter = QueryFilter {
            layers: !(1 << CRUMBS.0 | 1 << CHARACTERS.0),
            ..QueryFilter::default()
        };
        let ground = physics.raycast(hips, Vec3::Y * -1.0, limp.hips, &filter);
        let ground = ground.map_or(hips.y - limp.hips, |hit| hit.point.y);
        Some(Vec3::new(hips.x, ground + limp.lift, hips.z))
    }

    /// Moves everything without the way in between.
    pub fn shift(&mut self, id: EntityId, by: Vec3, physics: &mut Physics) -> Result<(), String> {
        let Some(limp) = self.all.get_mut(&id).filter(|limp| !limp.led) else {
            return Ok(());
        };
        for (limb, id) in limp.limbs.iter_mut().zip(limp.first..) {
            limb.translation += by;
            let moved = physics.teleport(id, limb.translation, limb.rotation);
            moved.map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Hits a limp entity with some newton seconds: the limb next to `at`, or else all of it.
    fn push(
        &mut self,
        id: EntityId,
        impulse: Vec3,
        at: Option<Vec3>,
        physics: &mut Physics,
    ) -> Result<(), String> {
        let Some(limp) = self.all.get(&id).filter(|limp| !limp.led) else {
            return Ok(());
        };
        let shares = limp.doll.limbs.all.iter().map(|limb| limb.share as f32);
        let away = |(_, limb): &(Id, &Transform)| at.map(|at| (limb.translation - at).length());
        let nearest = (limp.first..).zip(&limp.limbs);
        let nearest = nearest.min_by(|a, b| {
            let [a, b] = [a, b].map(|limb| away(limb).unwrap_or(0.0));
            a.total_cmp(&b)
        });
        let hit = nearest.filter(|_| at.is_some()).map(|(limb, _)| limb);
        for (limb, share) in (limp.first..).zip(shares) {
            // A blow on a hand also takes some of the rest along, as muscles and skin do.
            let share = match hit {
                Some(hit) if hit == limb => 0.5 + 0.5 * share,
                Some(_) => 0.5 * share,
                None => share,
            };
            let pushed = physics.apply_impulse(limb, impulse * share);
            pushed.map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// An explosion that reached a limb.
    pub fn throw(
        &self,
        body: Id,
        (at, radius): (Vec3, f32),
        (impulse, speed): (f32, f32),
        physics: &mut Physics,
    ) -> Result<(), String> {
        let limp = self.owner(body).and_then(|id| self.all.get(&id));
        let (Some(limp), Some(state)) = (limp.filter(|limp| !limp.led), physics.body(body)) else {
            return Ok(());
        };
        let away = state.transform.translation - at;
        let weight = (1.0 - away.length() / radius).max(0.1);
        let way = away.try_normalize_scaled().unwrap_or(Vec3::Y);
        let gained = (impulse / limp.mass).min(speed) * weight;
        let thrown = physics.set_velocity(body, state.velocity + way * gained);
        thrown.map_err(|e| e.to_string())
    }

    /// Gives a limp entity some strength, or takes it away. What is `None` stays as it is. Returns
    /// whether it has any.
    fn brace(&mut self, id: EntityId, how: &Falling, physics: &mut Physics) -> bool {
        let Some(limp) = self.all.get_mut(&id).filter(|limp| !limp.led) else {
            return false;
        };
        let old = limp.braced.as_ref();
        let guards = how
            .protect
            .unwrap_or(old.is_some_and(|old| old.guard.is_some()));
        let usual = if guards { GUARDED } else { 0.0 };
        let strength = (how.stiff).unwrap_or(old.map_or(usual, |old| old.strength));
        let fades = match how.soften {
            Some(seconds) => strength / seconds.max(STEP as f32),
            None => old.map_or(0.0, |old| old.fades),
        };
        if strength <= 0.0 {
            limp.slacken(physics);
            return false;
        }
        let (wants, guard) = match limp.braced.take() {
            Some(old) => (old.wants, old.guard),
            None => (Vec::new(), None),
        };
        limp.braced = Some(Braced {
            strength,
            fades,
            wants,
            stirs: true,
            guard: guards.then(|| guard.unwrap_or_default()),
        });
        true
    }

    /// Where the limbs are, for others.
    pub fn limbs(&self, id: EntityId) -> Option<&[Transform]> {
        self.all.get(&id).map(|limp| limp.limbs.as_slice())
    }

    /// Sends the limbs that the server moves on their way. The first time they jump.
    pub fn guide(
        &mut self,
        id: EntityId,
        limbs: &[Transform],
        physics: &mut Physics,
    ) -> Result<(), String> {
        let Some(limp) = self.all.get_mut(&id).filter(|limp| limp.led) else {
            return Ok(());
        };
        for ((limb, to), id) in limp.limbs.iter_mut().zip(limbs).zip(limp.first..) {
            *limb = *to;
            let moved = physics.set_transform(id, to.translation, to.rotation);
            moved.map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// To put it back later, with everything that moves.
    pub fn state(&self, id: EntityId, physics: &Physics) -> Option<LimpState> {
        let mut out = Vec::new();
        for limb in self.all.get(&id)?.ids() {
            let body = physics.body(limb)?;
            let at = body.transform;
            let numbers = at.translation.to_array().into_iter();
            let numbers = numbers
                .chain(at.rotation.to_xyzw())
                .chain(body.velocity.to_array())
                .chain(body.angular_velocity.to_array());
            out.extend(numbers.flat_map(f32::to_le_bytes));
            out.push(u8::from(body.sleeping));
        }
        let limp = self.all.get(&id)?;
        if let Some(braced) = &limp.braced {
            out.extend(
                [braced.strength, braced.fades]
                    .map(f32::to_le_bytes)
                    .as_flattened(),
            );
            out.push(u8::from(braced.guard.is_some()));
        }
        if let Some((blend, _)) = limp.rises {
            out.extend(blend.to_le_bytes());
        }
        Some(LimpState(out.into()))
    }

    fn restore(
        &mut self,
        id: EntityId,
        state: &LimpState,
        physics: &mut Physics,
    ) -> Result<(), String> {
        let Some(limp) = self.all.get_mut(&id) else {
            return Ok(());
        };
        let known = read_state(&state.0).filter(|(bodies, ..)| bodies.len() == limp.limbs.len());
        let (bodies, braced, rises) = known.ok_or("it had other limbs")?;
        limp.rises = rises.map(|blend| (blend, AGAIN));
        limp.braced = braced.map(|([strength, fades], guards)| Braced {
            strength,
            fades,
            wants: Vec::new(),
            stirs: true,
            guard: guards.then(Guarding::default),
        });
        limp.slept = bodies.iter().all(|body| body.sleeping);
        for ((limb, body), id) in limp.limbs.iter_mut().zip(bodies).zip(limp.first..) {
            let at = body.transform;
            *limb = at;
            let put = physics
                .teleport(id, at.translation, at.rotation)
                .and_then(|()| physics.set_velocity(id, body.velocity))
                .and_then(|()| physics.set_angular_velocity(id, body.angular_velocity));
            put.map_err(|e| e.to_string())?;
        }
        limp.jumped = true;
        Ok(())
    }
}

/// Somebody who waits for room looks again after so many steps.
const AGAIN: u32 = 10;

/// Numbers of one limb in a [`LimpState`]: place, turn, velocity and spin.
const NUMBERS: usize = 13;

/// The limbs; how strong they are, how quickly that goes away, and whether they protect
/// themselves; and the seconds in which somebody gets up as soon as there is room.
type Kept = (Vec<BodyState>, Option<([f32; 2], bool)>, Option<f32>);

fn read_state(bytes: &[u8]) -> Option<Kept> {
    let (limbs, rest) = bytes.as_chunks::<{ NUMBERS * 4 + 1 }>();
    // Who waits for room has one more number at the end.
    let (how, rises) = match rest.len() {
        4 | 13 => rest
            .split_last_chunk()
            .map(|(how, last)| (how, Some(f32::from_le_bytes(*last))))?,
        _ => (rest, None),
    };
    let braced = match how.as_chunks::<4>() {
        ([], []) => None,
        // Older saved games do not have the last one.
        ([strength, fades], [] | [0 | 1]) => {
            let braced = [*strength, *fades].map(f32::from_le_bytes);
            if !(0.0..=1.0).contains(&braced[0]) || braced[1].is_nan() || braced[1] < 0.0 {
                return None;
            }
            Some((braced, how.len() == 9 && how[8] == 1))
        }
        _ => return None,
    };
    if rises.is_some_and(|blend| blend.is_nan() || blend < 0.0) {
        return None;
    }
    let limb = |bytes: &[u8; NUMBERS * 4 + 1]| {
        let (numbers, asleep) = bytes.as_chunks::<4>();
        let mut n = [0.0; NUMBERS];
        for (n, bytes) in n.iter_mut().zip(numbers) {
            *n = f32::from_le_bytes(*bytes);
        }
        let turn = Quat::from_xyzw([n[3], n[4], n[5], n[6]]);
        let right = n.iter().all(|x| x.is_finite()) && (turn.norm() - 1.0).abs() < 1e-3;
        right.then(|| BodyState {
            transform: Transform::new(Vec3::new(n[0], n[1], n[2]), turn, Vec3::ONE),
            velocity: Vec3::new(n[7], n[8], n[9]),
            angular_velocity: Vec3::new(n[10], n[11], n[12]),
            sleeping: asleep == [1],
        })
    };
    let limbs: Option<Vec<_>> = limbs.iter().map(limb).collect();
    Some((limbs?, braced, rises))
}

/// The turn from one limb to another.
fn bent([from, to]: [Quat; 2]) -> Quat {
    (from.conjugate() * to).normalize()
}

/// How far a shape reaches down from its middle.
fn below(shape: LimbShape, turn: Quat) -> f32 {
    match shape {
        LimbShape::Capsule { radius, half } => {
            let up = turn.rotate_vec(Vec3::Y).y.abs();
            radius as f32 + (half - radius) as f32 * up
        }
        LimbShape::Box(half) => {
            let half = single(half);
            let up = turn.conjugate().rotate_vec(Vec3::Y);
            half.x * up.x.abs() + half.y * up.y.abs() + half.z * up.z.abs()
        }
    }
}

/// How far a shape goes from its middle.
fn reach(shape: LimbShape) -> f32 {
    match shape {
        LimbShape::Capsule { radius, half } => (radius + half) as f32,
        LimbShape::Box(half) => single(half).length(),
    }
}

fn at_most(v: Vec3, most: f32) -> Vec3 {
    let length = v.length();
    if length > most {
        v * (most / length)
    } else {
        v
    }
}

fn spec_of(fall: &Fall, first: Id, mass: f32, size: f32) -> RagdollSpec {
    let limbs = &fall.doll.limbs;
    let [before, now] = &fall.shapes;
    let mut out = RagdollSpec::default();
    for (index, limb) in limbs.all.iter().enumerate() {
        let id = first + index as Id;
        let at = into_world(fall.at, now[index]);
        let was = into_world(fall.at, before[index]);
        let body = if fall.led {
            BodyType::Kinematic
        } else {
            let mass = (mass * limb.share as f32).max(0.001);
            BodyType::Dynamic { mass }
        };
        let (axis, angle) = (at.rotation * was.rotation.conjugate()).to_axis_angle(1e-12);
        let per_second = 1.0 / STEP as f32;
        let own = (at.translation - was.translation) * per_second;
        out.bones.push((
            id,
            BodySpec {
                transform: at,
                friction: 0.8,
                layer: CRUMBS,
                velocity: fall.velocity + at_most(own, FASTEST),
                angular_velocity: at_most(axis * (angle * per_second), FASTEST_SPIN),
                sleep_speed: STILL,
                sleep_after: SLEEPS_AFTER[0],
                continuous: true,
                linear_damping: DAMPING,
                angular_damping: SPIN_DAMPING,
                ..BodySpec::new(solid(limb.shape, size), body, at.translation)
            },
        ));
        let Some(parent) = limb.parent.filter(|_| !fall.led) else {
            continue;
        };
        let anchor = into_world(fall.at, (WideQuat::IDENTITY, limb.at)).translation;
        let turned = |axis: WideVec3| fall.at.rotation.rotate_vec(single(axis));
        let spec = match limb.bend {
            Bend::Hinge { axis, limits } => JointSpec::Hinge {
                anchor,
                axis: turned(axis),
                limits: Some(limits.map(|limit| limit as f32)),
            },
            Bend::Cone { axis, swing, twist } => JointSpec::SwingTwist {
                anchor,
                axis: turned(axis),
                swing: swing as f32,
                twist: [-twist as f32, twist as f32],
            },
        };
        out.joints.push(Joining {
            a: Some(first + parent as Id),
            b: id,
            spec,
            settings: JointSettings::default(),
            rest: Some([parent, index].map(|limb| into_world(fall.at, limbs.rest[limb]))),
        });
    }
    if !fall.led {
        let pairs = fall.doll.through.iter();
        out.through = pairs
            .map(|(a, b)| (first + *a as Id, first + *b as Id))
            .collect();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_games_from_before_somebody_protected_themselves_are_read() {
        let mut limb: Vec<u8> = [0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]
            .into_iter()
            .chain([0.0; 6])
            .flat_map(f32::to_le_bytes)
            .collect();
        limb.push(0);
        let strength: Vec<u8> = [0.5_f32, 0.1]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();
        let read = |more: &[u8]| {
            let bytes = [&limb[..], &limb, more].concat();
            read_state(&bytes).map(|(limbs, braced, rises)| (limbs.len(), braced, rises))
        };
        assert_eq!(read(&[]), Some((2, None, None)));
        let with = |last: &[u8]| read(&[&strength[..], last].concat());
        assert_eq!(with(&[]), Some((2, Some(([0.5, 0.1], false)), None)));
        assert_eq!(with(&[0]), Some((2, Some(([0.5, 0.1], false)), None)));
        assert_eq!(with(&[1]), Some((2, Some(([0.5, 0.1], true)), None)));
        for wrong in [&[2][..], &[1, 0], &[0; 4]] {
            assert_eq!(with(wrong), None);
        }
        // Who gets up as soon as there is room.
        let half = 0.5_f32.to_le_bytes();
        assert_eq!(read(&half), Some((2, None, Some(0.5))));
        let both = [&[1], &half[..]].concat();
        assert_eq!(with(&both), Some((2, Some(([0.5, 0.1], true)), Some(0.5))));
        assert_eq!(read(&(-1.0_f32).to_le_bytes()), None);
    }
}
