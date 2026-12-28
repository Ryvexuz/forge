//! The sea, lakes and rivers of a level: what floats in them, who swims, and what scripts hear and
//! ask about them.
//!
//! The surface depends only on the time of the step and on where the water is, so that a computer
//! that plays steps again finds the same waves there.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::{Swim, WATER_DENSITY, WaterSurface};
use game_script::{EntityId, Event, GameHost as _, InWater, ScriptValue, WaterHost, WaterSpot};
use live_link::level_document::{Body, Components};
use live_link::water::{Basin, Surface};

use super::state::{STEP, World, is_character};

/// What scripts hear when something goes into water and comes out of it.
const ENTER: &str = "water_enter";
const EXIT: &str = "water_exit";
/// The part of something that is under water before that counts. It is out when nothing is.
const WET: f32 = 0.02;
/// The part of a character that is under water when it neither rises nor sinks.
const FLOATS: f32 = 0.85;
/// A character that does not stand swims from this part on.
const SWIMS: f32 = 0.5;
/// What is wider than this lies on several waves at once.
const WIDE: f32 = 1.0;
/// Deeper than this under water things can sleep, whatever the waves do.
const UNDER: f32 = 0.999;

/// All water that is there.
#[derive(Debug, Default)]
pub(super) struct Waters {
    all: BTreeMap<EntityId, Here>,
    /// Of the step, in seconds since the level began.
    time: f64,
    /// What was in the water at the last step.
    inside: BTreeMap<EntityId, Inside>,
    /// What scripts know to be in it.
    told: BTreeMap<EntityId, EntityId>,
    /// Water that is new, went somewhere else or is gone since the last step.
    stirred: bool,
}

#[derive(Debug)]
struct Here {
    place: Transform,
    basin: Arc<Basin>,
}

#[derive(Clone, Copy, Debug)]
struct Inside {
    water: EntityId,
    share: f32,
    /// How fast it moved in the water before that slowed it down, in metres per second.
    speed: f32,
}

impl Waters {
    /// Takes a new entity into account.
    pub fn add(&mut self, id: EntityId, parts: &Components, place: Transform) {
        if let Some(water) = &parts.water {
            let basin = Arc::new(Basin::new(water, parts.path.as_ref(), place));
            self.all.insert(id, Here { place, basin });
            self.stirred = true;
        }
    }

    pub fn entity_gone(&mut self, id: EntityId) {
        self.stirred |= self.all.remove(&id).is_some();
        self.inside.remove(&id);
        self.told.remove(&id);
    }

    /// All water, in ascending order.
    pub fn basins(&self) -> impl Iterator<Item = (EntityId, &Arc<Basin>, Transform)> {
        self.all
            .iter()
            .map(|(id, here)| (*id, &here.basin, here.place))
    }

    pub fn time(&self) -> f64 {
        self.time
    }

    fn off(&self) -> bool {
        self.all.is_empty() && self.inside.is_empty() && !self.stirred
    }

    /// How high the surface of the water is that something between two heights is in, at a time.
    pub fn height(&self, x: f32, z: f32, ends: [f32; 2], time: f64) -> Option<f32> {
        let ends = ends.map(f64::from);
        let found = self.surface_at(x.into(), z.into(), ends, time)?;
        Some(found.1.height as f32)
    }

    /// The highest surface at a place whose water reaches up or down to something between two heights.
    fn surface(&self, x: f64, z: f64, ends: [f64; 2]) -> Option<(EntityId, Surface)> {
        self.surface_at(x, z, ends, self.time)
    }

    fn surface_at(
        &self,
        x: f64,
        z: f64,
        [low, high]: [f64; 2],
        time: f64,
    ) -> Option<(EntityId, Surface)> {
        let mut best: Option<(EntityId, Surface)> = None;
        for (id, basin, _) in self.basins() {
            if low > basin.highest() {
                continue;
            }
            let Some(found) = basin.surface(x, z, time) else {
                continue;
            };
            let ground = found.still - f64::from(basin.water.deep);
            if high >= ground && best.is_none_or(|(_, best)| found.height > best.height) {
                best = Some((id, found));
            }
        }
        best
    }

    /// The surface around something with these corners, as flat as it is for that.
    fn around(&self, [low, high]: [Vec3; 2]) -> Option<(EntityId, WaterSurface)> {
        let middle = (low + high) * 0.5;
        let heights = [low.y, high.y].map(f64::from);
        let [x, z] = [middle.x, middle.z].map(f64::from);
        let (id, found) = self.surface(x, z, heights)?;
        let mut out = WaterSurface {
            at: Vec3::new(middle.x, found.height as f32, middle.z),
            normal: found.normal.into(),
            flow: found.flow.into(),
            density: WATER_DENSITY,
        };
        let half = [high.x - low.x, high.z - low.z].map(|size| f64::from(size) * 0.5);
        let basin = self.all.get(&id).map(|here| &here.basin)?;
        if basin.swell.is_none() || half.into_iter().all(|half| half < f64::from(WIDE) * 0.5) {
            return Some((id, out));
        }
        // The plane that fits nine places best. Where one of them is beyond the water, there is no
        // room for something this wide anyway.
        let (mut sum, mut slope) = (0.0, [0.0; 2]);
        for across in [-1.0, 0.0, 1.0] {
            for along in [-1.0, 0.0, 1.0] {
                let [x, z] = [x + across * half[0], z + along * half[1]];
                let Some(there) = basin.surface(x, z, self.time) else {
                    return Some((id, out));
                };
                sum += there.height;
                slope[0] += there.height * across;
                slope[1] += there.height * along;
            }
        }
        let [by_x, by_z] = [0, 1].map(|axis| (slope[axis] / (6.0 * half[axis].max(1e-3))) as f32);
        out.at.y = (sum / 9.0) as f32;
        out.normal = Vec3::new(-by_x, 1.0, -by_z).normalize();
        Some((id, out))
    }
}

impl World {
    /// Water goes along with its entities, and characters are told how deep they are in it. Comes
    /// before scripts say where they go in this step.
    pub(super) fn wade(&mut self, time: f64) -> Result<(), String> {
        let waters = &mut self.waters;
        waters.time = time;
        for (id, here) in &mut waters.all {
            let Some(entity) = self.entities.get(*id) else {
                continue;
            };
            let place = entity.world();
            let parts = &entity.components;
            if place != here.place
                && let Some(water) = &parts.water
            {
                here.place = place;
                here.basin = Arc::new(Basin::new(water, parts.path.as_ref(), place));
                waters.stirred = true;
            }
        }
        if waters.off() {
            return Ok(());
        }
        for id in self.bodies.characters().collect::<Vec<_>>() {
            let physics = &mut self.bodies.physics;
            let found = physics.bounds(id).and_then(|b| waters.around(b));
            let wet = found.and_then(|(water, surface)| {
                let share = physics.wet(id, &surface)?.share;
                Some((water, surface.flow, share))
            });
            let swim = wet.map(|(_, flow, share)| Swim {
                share,
                floats: FLOATS,
                flow,
            });
            let speed = physics.velocity(id).unwrap_or(Vec3::ZERO);
            physics.swim(id, swim).map_err(|e| e.to_string())?;
            match wet {
                Some((water, flow, share)) => {
                    let speed = (speed - flow).length();
                    let inside = Inside {
                        water,
                        share,
                        speed,
                    };
                    waters.inside.insert(id, inside);
                }
                None => {
                    waters.inside.remove(&id);
                }
            }
        }
        Ok(())
    }

    /// Lets water carry everything that falls in the next step of the physics.
    pub(super) fn float(&mut self) -> Result<(), String> {
        let waters = &mut self.waters;
        if waters.off() {
            return Ok(());
        }
        let stirred = std::mem::take(&mut waters.stirred);
        let still = !stirred && waters.basins().all(|(_, basin, _)| basin.is_still());
        let mut there = BTreeSet::new();
        for (body, sleeps) in self.bodies.physics.falling().collect::<Vec<_>>() {
            let owner = self.bodies.owner(body);
            // Of what is in pieces, or has limbs, one of them counts.
            let counts = self.bodies.body(owner) == Some(body);
            if sleeps {
                let known = waters.inside.get(&owner).filter(|_| counts);
                if still || !stirred && known.is_some_and(|now| now.share > UNDER) {
                    there.insert(owner);
                    continue;
                }
            }
            let physics = &mut self.bodies.physics;
            let found = physics.bounds(body).and_then(|b| waters.around(b));
            let Some((water, surface)) = found else {
                if sleeps && stirred && waters.inside.contains_key(&owner) {
                    // The water that held it is gone.
                    physics.wake(body);
                }
                continue;
            };
            if sleeps && physics.wet(body, &surface).is_some() {
                physics.wake(body);
            }
            let speed = physics.velocity(body).unwrap_or(Vec3::ZERO) - surface.flow;
            let wet = physics.float(body, &surface, STEP as f32);
            let wet = wet.map_err(|error| error.to_string())?;
            if let Some(wet) = wet.filter(|_| counts) {
                let inside = Inside {
                    water,
                    share: wet.share,
                    speed: speed.length(),
                };
                waters.inside.insert(owner, inside);
                there.insert(owner);
            }
        }
        let bodies = &self.bodies;
        waters.inside.retain(|id, _| {
            there.contains(id) || matches!(bodies.kind(*id), Some(Body::Character { .. }))
        });
        Ok(())
    }

    /// What scripts hear about things that went into the water or came out of it. Only the computer
    /// that moves them tells it.
    pub(super) fn splashes(&mut self) -> Vec<(EntityId, Event)> {
        let waters = &self.waters;
        if waters.inside.is_empty() && waters.told.is_empty() {
            return Vec::new();
        }
        let mut news = Vec::new();
        let mut told = BTreeMap::new();
        for (&id, &water) in &waters.told {
            match waters.inside.get(&id) {
                Some(now) if now.water == water => {
                    told.insert(id, water);
                }
                _ => news.push((id, water, None)),
            }
        }
        for (&id, now) in &waters.inside {
            let ours = self.party.side.server || self.is_local(id);
            if ours && now.share >= WET && !told.contains_key(&id) {
                told.insert(id, now.water);
                news.push((id, now.water, Some(now.speed)));
            }
        }
        self.waters.told = told;
        let events = news.into_iter().flat_map(|(id, water, speed)| {
            let event = |other: (&str, EntityId)| {
                let mut data = BTreeMap::from([(other.0.to_owned(), ScriptValue::Entity(other.1))]);
                if let Some(speed) = speed {
                    data.insert("speed".to_owned(), ScriptValue::Number(speed.into()));
                }
                Event {
                    name: if speed.is_some() { ENTER } else { EXIT }.to_owned(),
                    data: Some(ScriptValue::Map(data)),
                    sender: None,
                    everywhere: false,
                }
            };
            [(id, event(("water", water))), (water, event(("other", id)))]
        });
        events.filter(|(id, _)| self.exists(*id)).collect()
    }
}

impl WaterHost for World {
    fn water_at(&self, at: Vec3) -> Option<WaterSpot> {
        let [x, y, z] = at.to_array().map(f64::from);
        // From above, any water is there to look at.
        let (entity, found) = self.waters.surface(x, z, [f64::NEG_INFINITY, y])?;
        Some(WaterSpot {
            entity,
            height: found.height as f32,
            normal: found.normal.into(),
            flow: found.flow.into(),
        })
    }

    fn in_water(&mut self, id: EntityId) -> Option<InWater> {
        if let Some(now) = self.waters.inside.get(&id) {
            let walks = matches!(self.bodies.kind(id), Some(Body::Character { .. }));
            let grounded = self.bodies.motion(id).is_some_and(|motion| motion.grounded);
            return Some(InWater {
                entity: now.water,
                share: now.share,
                swims: walks && now.share >= SWIMS && !grounded,
            });
        }
        // What does not fall here, such as the figures of other players.
        let entity = self.entities.get(id)?;
        let at = entity.world().translation;
        let [low, high] = self.bodies.physics.bounds(id).unwrap_or([at, at]);
        let (water, surface) = self.waters.around([low, high])?;
        let deep = surface.at.y - low.y;
        let share = (deep / (high.y - low.y).max(1e-3)).clamp(0.0, 1.0);
        (share > 0.0).then(|| InWater {
            entity: water,
            share,
            swims: is_character(entity) && share >= FLOATS * 0.9,
        })
    }
}
