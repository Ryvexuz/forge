//! What a level and its scripts have to do with limp figures: falling down, lying about and getting
//! up again.

use std::sync::Arc;

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::{QueryFilter, Shape as Solid};
use game_script::{
    Blow, EntityId, Fall as Falling, GameHost as _, LimbHit, LimpHost, LogLevel, LyingOn,
    NavHost as _, Push, Ray,
};
use live_link::level_document::{Body, Collider, Shape};

use super::super::breaking::CRUMBS;
use super::super::entities::Entity;
use super::super::models::Animation;
use super::super::state::{STEP, World};
use super::{AGAIN, Doll, Fall, LimpState, into_world, out_of_world, shape_ray, size_of, solid};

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

/// Kilograms, unless it goes by the size of the figure.
fn weight_of(entity: &Entity) -> Option<f32> {
    let parts = &entity.components;
    let body = parts.collider.as_ref().map(|collider| collider.body);
    let own = body.and_then(|body| match body {
        Body::Character { mass } | Body::Dynamic { mass } => Some(mass),
        _ => None,
    });
    parts.ragdoll.and_then(|ragdoll| ragdoll.mass).or(own)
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
    pub(super) fn doll_of(&self, id: EntityId) -> Result<(EntityId, Arc<Doll>), String> {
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
        let mass = weight_of(entity);
        let at = entity.world();
        let collider = entity.components.collider.as_ref();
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
            doll: doll.clone(),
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
            animation.fall(&doll, now, over);
        }
        self.stop_walking(id)?;
        self.note(id);
        if self.solid.is_some() {
            // There may be no ground under it yet.
            self.stream.look_soon();
        }
        Ok(())
    }

    /// Gives something limp some strength, or takes it away.
    fn brace(&mut self, id: EntityId, how: &Falling) -> Result<(), String> {
        let bodies = &mut self.bodies;
        let strong = (bodies.limps).brace(id, how, &mut bodies.physics);
        self.flex_now(id, strong)
    }

    /// Its muscles begin with the next step.
    fn flex_now(&mut self, id: EntityId, strong: bool) -> Result<(), String> {
        let bodies = &mut self.bodies;
        let Some(limp) = bodies.limps.all.get_mut(&id) else {
            return Ok(());
        };
        let Some(animation) = self.animations.get_mut(&limp.figure) else {
            return Ok(());
        };
        animation.go_on(strong);
        match animation.wanted() {
            Some(pose) => limp.flex(&pose, &mut bodies.physics),
            None => Ok(()),
        }
    }

    /// Lets somebody who stands take a blow.
    fn sway(&mut self, id: EntityId, blow: &Blow) -> Result<(), String> {
        let Blow { push, stiff, .. } = blow;
        let entity = self.known(id)?;
        let name = entity.name.clone();
        let wrong = |why: String| format!("`{name}` cannot flinch: {why}");
        let mass = weight_of(entity);
        let (figure, doll) = self.doll_of(id).map_err(&wrong)?;
        let place = self.known(figure)?.world();
        let size = size_of(place.scale);
        let mass = mass.unwrap_or_else(|| doll.weight(size)).max(0.01);
        let back = |v: Vec3| {
            let origin = Transform::new(Vec3::ZERO, place.rotation, place.scale);
            super::single(out_of_world(origin, Transform::new(v, Quat::IDENTITY, Vec3::ONE)).1)
        };
        let at = push.at.map(|at| back(at - place.translation));
        let gained = back(push.impulse * (1.0 / mass));
        let rig = doll.rig.clone();
        let animation = self.animations.entry(figure);
        let animation = animation.or_insert_with(|| Animation::still(rig));
        animation
            .flinch(&doll, (at, gained), *stiff)
            .map_err(&wrong)?;
        if blow.balance {
            let gained = push.impulse * (1.0 / mass);
            self.lose_balance(id, (figure, doll), gained)
                .map_err(wrong)?;
        }
        Ok(())
    }

    /// A blow that the server says somebody took.
    pub(in super::super) fn sway_as_told(&mut self, id: EntityId, blow: &Blow) {
        if !self.is_limp(id)
            && let Err(why) = self.sway(id, blow)
        {
            self.log(LogLevel::Error, &why);
        }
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
        let bodies = &mut self.bodies;
        for limp in bodies.limps.all.values_mut() {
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
                // Whoever has some strength does what is played meanwhile.
                if limp.braced.is_some() {
                    let strong = limp.tire(&mut bodies.physics);
                    animation.go_on(strong);
                    if let Some(pose) = animation.wanted().filter(|_| strong) {
                        limp.flex(&pose, &mut bodies.physics)?;
                    }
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
            self.bodies.limps.restore(id, state, physics)?;
            let limp = self.bodies.limps.all.get(&id);
            let strong = limp.is_some_and(|limp| limp.braced.is_some());
            self.flex_now(id, strong)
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

impl World {
    /// Lets those stand up who wait for room.
    pub(in super::super) fn rise_when_free(&mut self) -> Result<(), String> {
        let mut ready = Vec::new();
        for (id, limp) in &mut self.bodies.limps.all {
            if let Some((blend, wait)) = &mut limp.rises {
                *wait = wait.saturating_sub(1);
                if *wait == 0 {
                    ready.push((*id, *blend));
                }
            }
        }
        for (id, blend) in ready {
            self.get_up(id, blend, true)?;
        }
        Ok(())
    }
}

impl LimpHost for World {
    fn go_limp(&mut self, entity: EntityId, fall: Falling) -> Result<(), String> {
        self.fall(entity, false, 0.0)?;
        if let Some(limp) = self.bodies.limps.all.get_mut(&entity) {
            limp.rises = None;
        }
        if fall.stiff.is_some() || fall.soften.is_some() || fall.protect.is_some() {
            self.brace(entity, &fall)?;
        }
        if let Some(Push { impulse, at }) = fall.push {
            let physics = &mut self.bodies.physics;
            self.bodies.limps.push(entity, impulse, at, physics)?;
        }
        Ok(())
    }

    fn is_unsteady(&self, entity: EntityId) -> bool {
        self.bodies.is_unsteady(entity)
    }

    fn flinch(&mut self, entity: EntityId, blow: Blow) -> Result<(), String> {
        if self.is_limp(entity) {
            let push = blow.push;
            let physics = &mut self.bodies.physics;
            return (self.bodies.limps).push(entity, push.impulse, push.at, physics);
        }
        self.sway(entity, &blow)?;
        if self.party.tells() && !self.is_local(entity) {
            self.party.news.blows.push((entity, blow));
        }
        Ok(())
    }

    fn limb_at(&self, entity: EntityId, ray: Ray) -> Result<Option<LimbHit>, String> {
        let limp = self.bodies.limps.all.get(&entity);
        let (doll, size, limbs) = match limp {
            Some(limp) => (limp.doll.clone(), limp.size, limp.limbs.clone()),
            None => {
                let name = self.known(entity)?.name.clone();
                let wrong = |why: String| format!("`{name}` has no limbs: {why}");
                let (figure, doll) = self.doll_of(entity).map_err(&wrong)?;
                let place = self.known(figure)?.world();
                let shapes = match self.animations.get(&figure) {
                    Some(animation) => doll.shapes(&animation.pose(1.0)).map_err(wrong)?,
                    None => doll.limbs.rest.clone(),
                };
                let limbs = shapes.into_iter().map(|limb| into_world(place, limb));
                (doll, size_of(place.scale), limbs.collect())
            }
        };
        let mut nearest: Option<(usize, f32, Vec3)> = None;
        for (index, (limb, at)) in doll.limbs.all.iter().zip(&limbs).enumerate() {
            let most = nearest.map_or(ray.max_distance, |(_, far, _)| far);
            let there = (at.translation, at.rotation);
            let shape = solid(limb.shape, size);
            let hit = shape_ray((&shape, there), ray.origin, ray.direction, most);
            if let Some((far, normal)) = hit.map_err(|e| e.to_string())?
                && nearest.is_none_or(|(_, before, _)| far < before)
            {
                nearest = Some((index, far, normal));
            }
        }
        Ok(nearest.map(|(limb, distance, normal)| LimbHit {
            limb: doll.name(limb).to_owned(),
            point: ray.origin + ray.direction * distance,
            normal,
            distance,
        }))
    }

    fn get_up(
        &mut self,
        entity: EntityId,
        blend: f32,
        when_free: bool,
    ) -> Result<Option<LyingOn>, String> {
        let old = self.known(entity)?.world();
        let Some(limp) = self.bodies.limps.all.get_mut(&entity) else {
            return Ok(None);
        };
        limp.rises = when_free.then_some((blend, AGAIN));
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
