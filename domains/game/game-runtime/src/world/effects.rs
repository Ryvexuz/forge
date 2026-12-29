//! The particle effects of a level: which are going on, and where.
//!
//! They only show something. Nothing that decides the game depends on them, so each computer has
//! its own particles, and one that nobody looks at has none.

use std::collections::BTreeMap;
use std::sync::Arc;

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::Mesh;
use game_script::{EffectChange, EffectRequest, EntityId, Ray};
use live_link::level_document::{self, Collider};
use threads::Pool;
use vfx::{Air, Effect, EffectDef, Place, Running, Solid, Tuning};

use super::bodies::Bodies;
use super::entities::{Entities, Entity};
use super::ground::Ground;
use super::solid::GroundAround;
use super::state::TERRAIN_ENTITY;

/// Effects going on at a time. The oldest that scripts started make room for new ones.
const MOST: usize = 500;
/// With fewer particles than this, waking other threads takes longer than they help.
const WORTH_IT: usize = 4000;

/// An effect of the level, ready to start.
#[derive(Debug)]
pub struct LoadedEffect {
    pub effect: Arc<Effect>,
    /// Asset names of its pictures, by what the effect calls them.
    pub pictures: BTreeMap<String, String>,
}

impl LoadedEffect {
    /// Reads an effect file. `picture` finds the asset for a path from the folder of the effect.
    pub fn new(
        bytes: Vec<u8>,
        picture: impl Fn(&str) -> Result<String, String>,
    ) -> Result<Self, String> {
        let text = String::from_utf8(bytes).map_err(|_| "is not UTF-8 text".to_owned())?;
        let def = EffectDef::from_json(&text)?;
        let pictures = def.pictures().into_iter();
        let pictures = pictures.map(|path| Ok((path.to_owned(), picture(path)?)));
        let pictures = pictures.collect::<Result<_, String>>()?;
        let effect = Arc::new(Effect::new(def)?);
        Ok(Self { effect, pictures })
    }

    /// Whether it goes on until it is stopped.
    pub fn goes_on(&self) -> bool {
        let mut emitters = self.effect.def().emitters.iter();
        emitters.any(|emitter| emitter.after.is_none() && emitter.looping)
    }
}

#[derive(Debug)]
struct Going {
    loaded: Arc<LoadedEffect>,
    running: Running,
    entity: Option<EntityId>,
    /// In the space of `entity`, or of the level without one.
    at: Transform,
    /// The level gave it to the entity. No script started it.
    own: bool,
}

#[derive(Debug, Default)]
pub struct Effects {
    /// Handles never come back, not even in the next level.
    last: u64,
    going: BTreeMap<u64, Going>,
}

impl Effects {
    pub fn restart(&mut self) {
        self.going.clear();
    }

    /// A handle for an effect that nobody sees here.
    pub fn unseen(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    pub fn play(
        &mut self,
        loaded: &Arc<LoadedEffect>,
        request: &EffectRequest,
        entities: &Entities,
        air: &Air,
    ) -> u64 {
        self.last += 1;
        let at = Transform {
            translation: request.at,
            rotation: request.rotation,
            scale: Vec3::ONE,
        };
        let place = match request.entity.and_then(|id| entities.get(id)) {
            Some(entity) => placed(entity.world(), at),
            None => placed(Transform::IDENTITY, at),
        };
        let tuning = asked(request);
        if self.going.len() >= MOST {
            self.going.pop_first();
        }
        // Another number for each, so that no two look the same.
        let seed = (self.last as u32).wrapping_mul(0x9e37_79b9);
        let running = Running::new(loaded.effect.clone(), seed, place, tuning, air);
        let going = Going {
            loaded: loaded.clone(),
            running,
            entity: request.entity,
            at,
            own: false,
        };
        self.going.insert(self.last, going);
        self.last
    }

    /// Starts what the level gave to an entity.
    pub fn play_own(
        &mut self,
        loaded: &Arc<LoadedEffect>,
        request: &EffectRequest,
        entities: &Entities,
        air: &Air,
    ) {
        let handle = self.play(loaded, request, entities, air);
        if let Some(going) = self.going.get_mut(&handle) {
            going.own = true;
        }
    }

    /// Changes what the level gave to an entity.
    pub fn tune_own(&mut self, entity: EntityId, tuning: Tuning) {
        let going = self.going.values_mut();
        for going in going.filter(|going| going.own && going.entity == Some(entity)) {
            going.running.tuning = tuning;
        }
    }

    pub fn tune(&mut self, handle: u64, change: &EffectChange) {
        if let Some(going) = self.going.get_mut(&handle) {
            going.running.tuning = tuned(going.running.tuning, change);
        }
    }

    /// Lets no new particles appear.
    pub fn stop(&mut self, handle: u64) {
        if let Some(going) = self.going.get_mut(&handle) {
            going.running.stop();
        }
    }

    pub fn entity_gone(&mut self, entity: EntityId) {
        for going in self.going.values_mut() {
            if going.entity == Some(entity) {
                going.entity = None;
                going.running.stop();
            }
        }
    }

    /// Goes on by one step, after everything has moved. Effects know nothing of each other, so many
    /// go on at a time.
    pub fn step(
        &mut self,
        seconds: f32,
        entities: &Entities,
        bodies: &Bodies,
        air: &Air,
        pool: &Pool,
    ) {
        let step = |going: &mut Going| {
            let Going {
                running,
                entity,
                at,
                ..
            } = going;
            let carrier = entity.and_then(|id| entities.get(id));
            let place = match carrier {
                Some(entity) => placed(entity.world(), *at),
                None => running.place(),
            };
            if carrier.is_some_and(jumped) {
                running.jump(place);
            }
            let around = Around {
                bodies,
                except: *entity,
            };
            running.step(seconds, place, air, Some(&around));
        };
        let particles = self.going.values().map(|going| going.running.count());
        if particles.sum::<usize>() < WORTH_IT {
            self.going.values_mut().for_each(step);
        } else {
            let mut all: Vec<&mut Going> = self.going.values_mut().collect();
            pool.change(&mut all, 1, |going| step(going));
        }
        self.going.retain(|_, going| !going.running.finished());
    }

    /// Everything that has particles, after what it hangs on.
    pub fn iter(&self) -> impl Iterator<Item = (Option<EntityId>, &LoadedEffect, &Running)> {
        let going = self.going.values();
        going.map(|going| (going.entity, &*going.loaded, &going.running))
    }
}

fn tuned(old: Tuning, change: &EffectChange) -> Tuning {
    let [r, g, b, a] = old.tint;
    let [r, g, b] = change.tint.unwrap_or([r, g, b]);
    Tuning {
        amount: change.amount.unwrap_or(old.amount),
        size: change.size.unwrap_or(old.size),
        speed: change.speed.unwrap_or(old.speed),
        tint: [r, g, b, change.opacity.unwrap_or(a)],
    }
}

fn asked(request: &EffectRequest) -> Tuning {
    Tuning {
        amount: request.amount,
        size: request.size,
        speed: request.speed,
        tint: request.tint,
    }
}

/// The same change for an effect that others are to hear of.
pub fn change_request(request: &mut EffectRequest, change: &EffectChange) {
    let Tuning {
        amount,
        size,
        speed,
        tint,
    } = tuned(asked(request), change);
    request.amount = amount;
    request.size = size;
    request.speed = speed;
    request.tint = tint;
}

/// A change to all that a request says about the particles.
pub fn change_to(request: &EffectRequest) -> EffectChange {
    let [r, g, b, a] = request.tint;
    EffectChange {
        amount: Some(request.amount),
        size: Some(request.size),
        speed: Some(request.speed),
        tint: Some([r, g, b]),
        opacity: Some(a),
    }
}

/// What the level does to particles.
pub fn air(world: &level_document::WorldSettings) -> Air {
    Air {
        gravity: Vec3::from_array(world.gravity),
        wind: Vec3::from_array(world.wind),
    }
}

/// Whether it was put where it is instead of moving there.
fn jumped(entity: &Entity) -> bool {
    entity.before() == entity.world()
}

fn placed(entity: Transform, at: Transform) -> Place {
    let scale = entity.scale.abs();
    Place {
        position: entity.transform_point(at.translation),
        rotation: (entity.rotation * at.rotation).normalize(),
        // Particles are round, so one number has to do.
        scale: scale.x.max(scale.y).max(scale.z),
    }
}

/// The level as something that particles hit.
struct Around<'a> {
    bodies: &'a Bodies,
    /// What the effect hangs on. Particles that start inside would never get out.
    except: Option<EntityId>,
}

/// The solid things of a level that nobody plays, for the particles that an editor shows. They
/// have the same shapes as in the game.
#[derive(Debug)]
pub struct Surroundings(Bodies);

impl Surroundings {
    /// `around` has the tiles if the ground is large. `mesh` finds the shape of a model. Things
    /// without a usable shape are left out.
    pub fn new<'a, 'm>(
        things: impl IntoIterator<Item = (EntityId, &'a Collider, Transform)>,
        ground: Option<&Ground>,
        around: &GroundAround,
        mesh: impl Fn(&str) -> Option<&'m Arc<Mesh>>,
    ) -> Result<Self, String> {
        let mut bodies = Bodies::new(Vec3::ZERO, 0, Pool::shared())?;
        if let Some(ground) = ground {
            bodies.add_ground(TERRAIN_ENTITY, ground, None, &[])?;
        } else {
            bodies.add_wide_ground(TERRAIN_ENTITY)?;
            bodies.change_ground(TERRAIN_ENTITY, &[], &around.tiles())?;
        }
        for (id, collider, at) in things {
            // Someone is about to change what is wrong with it.
            let _ = bodies.add(id, collider, at, &mesh);
        }
        Ok(Self(bodies))
    }

    /// What particles of an effect that hangs on `except` can hit.
    pub fn around(&self, except: Option<EntityId>) -> impl Solid + '_ {
        Around {
            bodies: &self.0,
            except,
        }
    }
}

/// Where an effect is that hangs on something at `entity`.
pub fn place_of(entity: Transform) -> Place {
    placed(entity, Transform::IDENTITY)
}

/// The changes to an effect that a level has.
pub fn tuning_of(effect: &level_document::Effect) -> Tuning {
    Tuning {
        amount: effect.amount,
        size: effect.size,
        speed: effect.speed,
        tint: effect.tint,
    }
}

impl Solid for Around<'_> {
    fn ray(&self, from: Vec3, way: Vec3, reach: f32) -> Option<(f32, Vec3)> {
        let ray = Ray {
            origin: from,
            direction: way,
            max_distance: reach,
            ignore: None,
        };
        let hit = self.bodies.raycast(ray, self.except.as_slice())?;
        Some((hit.distance, hit.normal))
    }
}
