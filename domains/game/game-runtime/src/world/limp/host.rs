//! What a level and its scripts have to do with limp figures: falling down, lying about and getting
//! up again.

use std::sync::Arc;

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::{QueryFilter, Shape as Solid};
use game_script::{EntityId, GameHost as _, LimpHost, LogLevel, LyingOn, NavHost as _, Push};
use live_link::level_document::{Body, Collider, Shape};

use super::super::breaking::CRUMBS;
use super::super::entities::Entity;
use super::super::models::Animation;
use super::super::state::{STEP, World};
use super::{Doll, Fall, LimpState};

/// Seconds in which a figure that others let fall goes over to what they say.
const OVER: f64 = 0.1;
/// Somebody who gets up needs this little more room than the body has, in metres.
const ROOM: f32 = 0.05;
/// How far from where it lies something may stand up, in metres.
const ASIDE: [f32; 4] = [0.0, 0.25, 0.5, 0.8];

/// A limp thing that is not as the level has it.
#[derive(Clone, Debug, PartialEq)]
pub enum KeptLimp {
    /// It got up.
    Up,
    Lying(LimpState),
}

/// How far the middle of a shape is above its lowest point.
fn half_height(shape: &Shape) -> Option<f32> {
    match shape {
        Shape::Box([_, height, _]) | Shape::Capsule { height, .. } => Some(height * 0.5),
        Shape::Sphere { radius } => Some(*radius),
        // The origin of a model is on the ground.
        Shape::Mesh(_) => None,
    }
}

/// How far the origin of an entity is above the lowest point of its collider.
fn lift_of(collider: &Collider, scale: Vec3) -> f32 {
    half_height(&collider.shape).map_or(0.0, |half| (half - collider.offset[1]) * scale.y)
}

/// The turn about the upright axis that takes one way over level ground to another.
fn yaw_between(from: Vec3, to: Vec3) -> Quat {
    let angle = |v: Vec3| v.x.atan2(v.z);
    Quat::from_axis_angle(Vec3::Y, angle(to) - angle(from))
}

impl World {
    pub(in super::super) fn is_limp(&self, id: EntityId) -> bool {
        self.bodies.limps.is_limp(id)
    }

    /// The figure that belongs to an entity: its own model, or one that hangs on it.
    fn doll_of(&self, id: EntityId) -> Result<(EntityId, Arc<Doll>), String> {
        let mut why = "it has no model".to_owned();
        let below = self.entities.subtree(id);
        for id in std::iter::once(id).chain(below.into_iter().filter(|part| *part != id)) {
            let model = self.entities.get(id);
            let model = model.and_then(|entity| entity.components.model.as_ref());
            let Some(name) = model.map(|model| &model.asset) else {
                continue;
            };
            match self.assets.model(name).map(|model| &model.doll) {
                Some(Ok(doll)) => return Ok((id, doll.clone())),
                Some(Err(error)) => why = format!("model `{name}`: {error}"),
                None => why = format!("there is no model `{name}`"),
            }
        }
        Err(why)
    }

    /// Lets something fall as it stands. `led` says that a server moves its limbs.
    fn fall(&mut self, id: EntityId, led: bool, over: f64) -> Result<(), String> {
        if self.is_limp(id) {
            return Ok(());
        }
        let entity = self.known(id)?;
        let name = entity.name.clone();
        let wrong = |why: String| format!("`{name}` cannot go limp: {why}");
        if self.bodies.broken_share(id).is_some() {
            return Err(wrong("it is breakable".to_owned()));
        }
        let parts = &entity.components;
        let collider = parts.collider.as_ref();
        let mass = collider.and_then(|collider| match collider.body {
            Body::Character { mass } | Body::Dynamic { mass } => Some(mass),
            _ => None,
        });
        let mass = parts.ragdoll.and_then(|ragdoll| ragdoll.mass).or(mass);
        let at = entity.world();
        let lift = collider.map(|collider| lift_of(collider, at.scale));
        let (figure, doll) = self.doll_of(id).map_err(&wrong)?;
        let place = self.known(figure)?.world();
        let rig = doll.rig.clone();
        let animation = self.animations.entry(figure);
        let animation = animation.or_insert_with(|| Animation::still(rig));
        let poses = animation.swing(STEP);
        let shapes = [doll.shapes(&poses[0]), doll.shapes(&poses[1])];
        let [before, now] = shapes;
        let fall = Fall {
            doll,
            figure,
            at: place,
            shapes: [before.map_err(&wrong)?, now.map_err(&wrong)?],
            velocity: self.bodies.velocity(id).unwrap_or(Vec3::ZERO),
            mass,
            height: at.translation.y,
            lift,
            led,
        };
        (self.bodies.limps.add(id, fall, &mut self.bodies.physics)).map_err(&wrong)?;
        self.bodies.fell(id);
        let [_, now] = poses;
        if let Some(animation) = self.animations.get_mut(&figure) {
            animation.fall(now, over);
        }
        self.stop_walking(id)?;
        self.note(id);
        if self.solid.is_some() {
            // There may be no ground under it yet.
            self.stream.look_soon();
        }
        Ok(())
    }

    /// Something that the server let fall.
    pub(in super::super) fn fall_as_told(&mut self, id: EntityId, old: bool) {
        if self.is_limp(id) {
            return;
        }
        if let Err(why) = self.fall(id, true, if old { 0.0 } else { OVER }) {
            // The game goes on, with something upright where the others see it lie.
            self.log(LogLevel::Error, &why);
        }
        if let Some(limp) = self.bodies.limps.all.get_mut(&id) {
            limp.jumped = old;
        }
    }

    /// What starts out limp, as the level has it.
    pub(in super::super) fn fall_at_start(&mut self, ids: &[EntityId]) -> Result<(), String> {
        for &id in ids {
            let entity = self.entities.get(id);
            let limp = entity.and_then(|entity| entity.components.ragdoll);
            if limp.is_some_and(|ragdoll| ragdoll.limp) && self.moves_here(id) {
                self.fall(id, false, 0.0)?;
            }
        }
        Ok(())
    }

    /// Entities under the hips of limp figures that move.
    pub(in super::super) fn lying(&self) -> Vec<(EntityId, Vec3)> {
        let (limps, physics) = (&self.bodies.limps, &self.bodies.physics);
        let awake = limps.awake(physics).into_iter();
        let places = awake.filter_map(|id| Some((id, limps.stand(id, physics)?)));
        places.collect()
    }

    /// Poses limp figures after their limbs, when everything has its place in this step.
    pub(in super::super) fn pose_limp(&mut self) -> Result<(), String> {
        for limp in self.bodies.limps.all.values_mut() {
            let Some(at) = self.entities.get(limp.figure).map(Entity::world) else {
                continue;
            };
            if let Some(animation) = self.animations.get_mut(&limp.figure) {
                let shapes = limp.shapes(at);
                let times = if std::mem::take(&mut limp.jumped) {
                    2
                } else {
                    1
                };
                for _ in 0..times {
                    animation.hang(|pose| limp.doll.pose(&shapes, pose))?;
                }
            }
        }
        Ok(())
    }

    /// Gives an entity its own body back where it is, and its figure goes back to what it did.
    pub(in super::super) fn rise(&mut self, id: EntityId, blend: f32) -> Result<(), String> {
        let limps = &mut self.bodies.limps;
        let Some(limp) = limps.remove(id, &mut self.bodies.physics) else {
            return Ok(());
        };
        let Some(entity) = self.entities.get(id) else {
            return Ok(());
        };
        if let Some(collider) = &entity.components.collider {
            let collider = self.role(id, collider);
            let assets = &self.assets;
            let mesh = |name: &str| assets.model(name).map(|model| &model.solid);
            self.bodies.add(id, &collider, entity.world(), mesh)?;
        }
        if let Some(at) = self.entities.get(limp.figure).map(Entity::world)
            && let Some(animation) = self.animations.get_mut(&limp.figure)
        {
            animation.rise(blend, |pose| limp.doll.pose(&limp.shapes(at), pose))?;
        }
        self.note(id);
        Ok(())
    }

    /// Where something limp can stand up near to where it lies.
    fn room_for(&self, id: EntityId, at: Transform) -> Option<Vec3> {
        let collider = self.entities.get(id)?.components.collider.as_ref();
        let Some(collider) = collider.filter(|c| matches!(c.body, Body::Character { .. })) else {
            return Some(at.translation);
        };
        let Shape::Capsule { radius, height } = collider.shape else {
            return Some(at.translation);
        };
        let wide = at.scale.x.abs().max(at.scale.z.abs());
        let radius = radius * wide;
        let height = (height * at.scale.y.abs()).max(2.0 * radius);
        let middle = Vec3::from_array(collider.offset) * at.scale;
        // What is right under it does not count.
        let space = Solid::Capsule {
            radius,
            height: (height - ROOM).max(2.0 * radius),
        };
        let own = self.bodies.bodies_of(&self.entities.subtree(id));
        let filter = QueryFilter {
            ignore: &own,
            layers: !(1 << CRUMBS.0),
            sensors: false,
        };
        let physics = &self.bodies.physics;
        let free = |to: Vec3| {
            let to = to + middle + Vec3::Y * ROOM;
            let near = physics.overlap(&space, to, Quat::IDENTITY, &filter);
            near.is_ok_and(|near| near.is_empty())
        };
        // Not on the other side of a wall.
        let hips = Vec3::Y * (height * 0.5);
        let open = |to: Vec3| {
            let way = to - at.translation;
            let from = at.translation + hips;
            let wall = physics.raycast(from, way, way.length(), &filter);
            way.length() == 0.0 || wall.is_none()
        };
        let spots = ASIDE.iter().flat_map(|far| {
            let ways = if *far == 0.0 { 1 } else { 8 };
            (0..ways).map(move |way| {
                let (sin, cos) = (way as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
                at.translation + Vec3::new(sin, 0.0, cos) * *far
            })
        });
        spots.into_iter().find(|to| open(*to) && free(*to))
    }

    /// How something limp is, if that is not as the level has it.
    pub(in super::super) fn kept_limp(&self, id: EntityId) -> Option<KeptLimp> {
        if let Some(state) = self.bodies.limp_state(id) {
            return Some(KeptLimp::Lying(state));
        }
        let ragdoll = self.entities.get(id)?.components.ragdoll?;
        ragdoll.limp.then_some(KeptLimp::Up)
    }

    pub(in super::super) fn restore_limp(
        &mut self,
        id: EntityId,
        kept: &KeptLimp,
    ) -> Result<(), String> {
        let KeptLimp::Lying(state) = kept else {
            return self.rise(id, 0.0);
        };
        let restored = self.fall(id, false, 0.0).and_then(|()| {
            let physics = &mut self.bodies.physics;
            self.bodies.limps.restore(id, state, physics)
        });
        if let Err(why) = restored {
            // The model may be another one since.
            self.log(
                LogLevel::Warning,
                &format!("entity {id} stands again: {why}"),
            );
            return self.rise(id, 0.0);
        }
        Ok(())
    }
}

impl LimpHost for World {
    fn go_limp(&mut self, entity: EntityId, push: Option<Push>) -> Result<(), String> {
        self.fall(entity, false, 0.0)?;
        if let Some(Push { impulse, at }) = push {
            let physics = &mut self.bodies.physics;
            self.bodies.limps.push(entity, impulse, at, physics)?;
        }
        Ok(())
    }

    fn get_up(&mut self, entity: EntityId, blend: f32) -> Result<Option<LyingOn>, String> {
        let old = self.known(entity)?.world();
        let Some(limp) = self.bodies.limps.all.get(&entity) else {
            return Ok(None);
        };
        let (Some(hips), Some(figure)) = (limp.limbs.first(), self.entities.get(limp.figure))
        else {
            return Ok(None);
        };
        // How the hips turned from the model at rest to the world.
        let rest = super::turn_of(limp.doll.limbs.rest[0].0);
        let turned = hips.rotation * rest.conjugate();
        let model_front = limp.doll.front();
        let front = turned.rotate_vec(model_front);
        let head = turned.rotate_vec(Vec3::Y);
        let side = if front.y >= 0.0 {
            LyingOn::Back
        } else {
            LyingOn::Front
        };
        // Who lies on their back sits up toward their feet, and looks there.
        let looks = match side {
            _ if head.y.abs() > 0.8 => front,
            LyingOn::Back => head * -1.0,
            LyingOn::Front => head,
        };
        let faces = (old.rotation.conjugate() * figure.world().rotation).rotate_vec(model_front);
        let turn = yaw_between(faces, looks).normalize();
        let stands = self.bodies.limps.stand(entity, &self.bodies.physics);
        let to = Transform::new(stands.unwrap_or(old.translation), turn, old.scale);
        let Some(spot) = self.room_for(entity, to) else {
            return Ok(None);
        };
        let to = Transform {
            translation: spot,
            ..to
        };
        let mut changed = Vec::new();
        self.entities.place(entity, to, |_, _| false, &mut changed);
        self.entities.arrive(entity);
        for id in changed.into_iter().filter(|id| *id != entity) {
            if let Some(at) = self.entities.get(id).map(Entity::world) {
                self.bodies.jump(id, at)?;
            }
        }
        self.rise(entity, blend)?;
        self.party.risen.insert(entity, blend);
        Ok(Some(side))
    }

    fn is_limp(&self, entity: EntityId) -> bool {
        self.bodies.limps.is_limp(entity)
    }
}
