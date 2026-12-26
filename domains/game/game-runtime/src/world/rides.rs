//! What moves along the paths of a level, and what scripts ask about paths.
//!
//! Before physics everything that rides goes on by one step, so that others can stand on it and are
//! pushed by it. Only the server does this. The others see it like everything else that it moves.

use std::collections::BTreeMap;
use std::sync::Arc;

use foundation::hash::Fnv1a64Hasher;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_script::space::unplace;
use game_script::{
    EntityId, Event, GameHost as _, PathHost, PathSpot, RideRequest, Riding, ScriptValue,
};
use live_link::curve::{Spot, Way};
use live_link::level_document::{self, AtEnd, Body, RideTurn};

use super::entities::Entity;
use super::map::places;
use super::state::{STEP, World};

/// What scripts hear when something has come to an end of an open path.
const END: &str = "path_end";
/// What stays near something comes this much nearer to it in a second, as a share of what is left.
/// So it neither starts nor stops with a jolt.
const EAGER: f64 = 6.0;
/// Seconds of its way that somebody who walks along a path may be behind before the path waits.
const BEHIND: f64 = 0.5;
/// A walker beside its path comes back to it by this share of the distance in a second.
const BACK: f32 = 3.0;
/// So many times faster than along the path it walks at most.
const HURRY: f32 = 1.5;

/// Everything that rides, and the paths of the level that somebody has asked for.
#[derive(Debug, Default)]
pub(super) struct Rides {
    riding: BTreeMap<EntityId, Ride>,
    ways: BTreeMap<EntityId, Known>,
}

#[derive(Debug)]
struct Known {
    place: Transform,
    way: Arc<Way>,
}

#[derive(Clone, Debug, PartialEq)]
struct Ride {
    /// What the level or a script wants. Its start counts no more.
    rides: level_document::Rides,
    /// Metres from the beginning of the path.
    along: f64,
    /// On its way back from the end.
    returns: bool,
    /// At the end of the path, where it stays.
    over: bool,
    /// It has not been put on the path yet, or somewhere else on it. It does not travel there.
    leaps: bool,
}

/// How a saved game has the ride of an entity.
#[derive(Clone, Debug, PartialEq)]
pub enum KeptRide {
    /// The level lets it ride, but a script has stopped it.
    Ended,
    On {
        rides: Box<level_document::Rides>,
        along: f64,
        returns: bool,
        over: bool,
    },
}

impl Rides {
    /// What the level does not know about the ride of an entity. `starts` says whether that lets it
    /// ride.
    pub fn kept(&self, id: EntityId, starts: bool) -> Option<KeptRide> {
        let Some(ride) = self.riding.get(&id) else {
            return starts.then_some(KeptRide::Ended);
        };
        Some(KeptRide::On {
            rides: Box::new(ride.rides.clone()),
            along: ride.along,
            returns: ride.returns,
            over: ride.over,
        })
    }

    pub fn restore(&mut self, id: EntityId, kept: &KeptRide) {
        match kept {
            KeptRide::Ended => {
                self.riding.remove(&id);
            }
            KeptRide::On {
                rides,
                along,
                returns,
                over,
            } => {
                let ride = Ride {
                    rides: (**rides).clone(),
                    along: *along,
                    returns: *returns,
                    over: *over,
                    leaps: true,
                };
                self.riding.insert(id, ride);
            }
        }
    }

    pub fn hash(&self, hash: &mut Fnv1a64Hasher) {
        for (id, ride) in &self.riding {
            hash.update(&id.to_le_bytes());
            hash.update(&ride.along.to_bits().to_le_bytes());
        }
    }

    pub fn entity_gone(&mut self, id: EntityId) {
        self.riding.remove(&id);
        self.ways.remove(&id);
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

fn narrow(spot: &Spot) -> Quat {
    let turn = spot.rotation();
    Quat::new(turn.w as f32, turn.x as f32, turn.y as f32, turn.z as f32)
}

/// The turn of something upright whose -Z axis points along `way`.
fn facing(way: Vec3) -> Option<Quat> {
    let forward = DVec3::from(way).try_normalize(1e-6)?;
    let right = forward.cross(DVec3::Y).try_normalize(1e-6)?;
    Some(narrow(&Spot {
        along: 0.0,
        at: DVec3::ZERO,
        forward,
        right,
        width: 0.0,
    }))
}

impl World {
    /// The path of an entity where it is now. One in a part of the world that is not loaded is where
    /// the level has it, or where it was put away.
    fn way(&mut self, id: EntityId) -> Option<Arc<Way>> {
        let known = self.rides.ways.get(&id);
        let (way, place) = match self.entities.get(id) {
            Some(entity) => {
                let place = entity.world();
                if let Some(known) = known.filter(|known| known.place == place) {
                    return Some(known.way.clone());
                }
                (Way::new(entity.components.path.as_ref()?, place), place)
            }
            None => {
                if let Some(known) = known {
                    return Some(known.way.clone());
                }
                let level = &self.level;
                let root = level.map.root_of(&level.document, id)?;
                let group = self.as_kept(root).ok()?;
                let place = *places(&group.iter().collect::<Vec<_>>()).get(&id)?;
                let entity = group.into_iter().find(|entity| entity.id == id)?;
                (Way::new(entity.components.path.as_ref()?, place), place)
            }
        };
        let way = Arc::new(way);
        let known = Known {
            place,
            way: way.clone(),
        };
        self.rides.ways.insert(id, known);
        Some(way)
    }

    /// Lets a new entity ride if the level says so.
    pub(super) fn ride_at_start(&mut self, id: EntityId, rides: &level_document::Rides) {
        if !(self.party.side.server || self.is_local(id)) {
            return;
        }
        let ride = Ride {
            along: f64::from(rides.start),
            rides: rides.clone(),
            returns: false,
            over: false,
            leaps: true,
        };
        self.rides.riding.insert(id, ride);
    }

    /// Everything that rides goes on. Hands out what scripts hear of it.
    pub(super) fn step_rides(&mut self) -> Result<Vec<(EntityId, Event)>, String> {
        let mut news = Vec::new();
        let ids: Vec<EntityId> = self.rides.riding.keys().copied().collect();
        for id in ids {
            // What a cutscene leads goes on from where it was afterwards.
            if self.sequences.is_led(id) || self.is_carried(id) || self.is_limp(id) {
                continue;
            }
            let Some(ride) = self.rides.riding.get(&id).cloned() else {
                continue;
            };
            let Some(way) = self.way(ride.rides.path) else {
                self.complain(&format!(
                    "entity {id} cannot ride along entity {}, which has no path or is gone",
                    ride.rides.path
                ));
                self.rides.riding.remove(&id);
                continue;
            };
            if let Some(event) = self.step_ride(id, ride, &way)? {
                news.push((id, event));
            }
        }
        Ok(news)
    }

    fn step_ride(
        &mut self,
        id: EntityId,
        mut ride: Ride,
        way: &Way,
    ) -> Result<Option<Event>, String> {
        let Some(now) = self.entities.get(id).map(Entity::world) else {
            return Ok(None);
        };
        let walks = matches!(self.bodies.kind(id), Some(Body::Character { .. }));
        // Walkers go to the path on their feet.
        let leaps = std::mem::take(&mut ride.leaps) && !walks;
        let before = way.spot(ride.along);
        let target = ride.rides.near.clone();
        let target = target.and_then(|tag| self.nearest_tagged(id, &tag, now.translation));
        let mut ended = false;
        if ride.rides.near.is_some() {
            if let Some(target) = target {
                let (wanted, _) = way.nearest(target.into());
                ride.along = match leaps {
                    true => wanted,
                    false => nearer(way, ride.along, wanted, f64::from(ride.rides.speed)),
                };
            }
        } else if !leaps && !ride.over {
            let speed = f64::from(ride.rides.speed);
            let behind = walks && {
                // Whoever is held up does not lose the path.
                let ahead = before.at - now.translation.into();
                ahead.x.hypot(ahead.z) > 0.5 + speed.abs() * BEHIND
            };
            if !behind {
                let by = if ride.returns { -speed } else { speed } * STEP;
                ended = ride.go(way, by);
            }
        }
        let spot = way.spot(ride.along);
        let turned = match ride.rides.turns {
            RideTurn::No => None,
            RideTurn::Along if walks => facing(spot.forward.into()),
            RideTurn::Along => Some(narrow(&spot)),
            RideTurn::Near => target.and_then(|target| facing(target - spot.at.into())),
        };
        let leaps = leaps || ride.leaps;
        let mut to = Transform {
            translation: spot.at.into(),
            rotation: turned.unwrap_or(now.rotation),
            scale: now.scale,
        };
        if walks {
            // The path is on the ground, and the middle of a body is above it.
            to.translation.y = now.translation.y + (spot.at.y - before.at.y) as f32;
        }
        ride.leaps = false;
        let (path, speed) = (ride.rides.path, ride.rides.speed);
        let goes = apart(way, before.along, spot.along) / STEP;
        self.rides.riding.insert(id, ride);
        if walks && !leaps {
            let most = speed.abs() * HURRY;
            let along = Vec3::from(spot.forward) * goes as f32;
            self.walk_along(id, now, to, along, most)?;
        } else if to != now {
            let base = self.entities.get(id).and_then(Entity::base);
            let base = base.and_then(|base| self.entities.get(base));
            let local = base.map_or(to, |base| unplace(base.world(), to));
            self.stream.moved(now.translation, to.translation);
            self.put(id, local, leaps)?;
            self.note(id);
        }
        Ok(ended.then(|| Event {
            name: END.to_owned(),
            data: Some(ScriptValue::Map(BTreeMap::from([(
                "path".to_owned(),
                ScriptValue::Entity(path),
            )]))),
            sender: None,
            everywhere: false,
        }))
    }

    /// Lets a character walk to the next place of its path. It climbs and falls as ever.
    fn walk_along(
        &mut self,
        id: EntityId,
        now: Transform,
        to: Transform,
        along: Vec3,
        most: f32,
    ) -> Result<(), String> {
        let mut wanted = along + (to.translation - now.translation) * BACK;
        wanted.y = 0.0;
        let wanted = match wanted.length() {
            fast if fast > most => wanted * (most / fast),
            _ => wanted,
        };
        self.bodies.walk(id, wanted)?;
        if to.rotation != now.rotation {
            let local = self.entities.get(id).map(Entity::local);
            if let Some(mut local) = local {
                local.rotation = to.rotation;
                self.put(id, local, false)?;
            }
            self.note(id);
        }
        Ok(())
    }

    /// What walked along a path walks no more.
    fn stand_still(&mut self, id: EntityId) -> Result<(), String> {
        match self.bodies.kind(id) {
            Some(Body::Character { .. }) => self.bodies.walk(id, Vec3::ZERO),
            _ => Ok(()),
        }
    }

    /// Where the nearest thing with a tag is, besides `id` itself.
    fn nearest_tagged(&self, id: EntityId, tag: &str, to: Vec3) -> Option<Vec3> {
        let all = self.entities.tagged(tag).filter(|other| *other != id);
        let places = all.filter_map(|other| {
            let at = self.entities.get(other)?.world().translation;
            Some((at.distance(to), at))
        });
        places.min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, at)| at)
    }
}

/// Goes from one place of a path toward another for one step, at `speed` at most.
fn nearer(way: &Way, from: f64, to: f64, speed: f64) -> f64 {
    let most = speed * STEP;
    way.within(from + (apart(way, from, to) * EAGER * STEP).clamp(-most, most))
}

/// Metres from one place of a path to another, the shorter way round.
fn apart(way: &Way, from: f64, to: f64) -> f64 {
    let left = to - from;
    match way.is_closed() && way.length() > 0.0 {
        true => left - (left / way.length()).round() * way.length(),
        false => left,
    }
}

impl Ride {
    /// Goes on by so many metres. Returns whether it came to an end of the path.
    fn go(&mut self, way: &Way, by: f64) -> bool {
        let (length, wanted) = (way.length(), self.along + by);
        if way.is_closed() || (0.0..=length).contains(&wanted) {
            self.along = way.within(wanted);
            return false;
        }
        let beyond = if wanted > length {
            wanted - length
        } else {
            -wanted
        };
        let beyond = beyond.min(length);
        match self.rides.end {
            AtEnd::Stop => {
                self.along = way.within(wanted);
                self.over = true;
            }
            AtEnd::Again => {
                self.along = if wanted > length {
                    beyond
                } else {
                    length - beyond
                };
                self.leaps = true;
            }
            AtEnd::Back => {
                self.along = if wanted > length {
                    length - beyond
                } else {
                    beyond
                };
                self.returns = !self.returns;
            }
        }
        true
    }
}

impl PathHost for World {
    fn path_length(&mut self, entity: EntityId) -> Option<f64> {
        Some(self.way(entity)?.length())
    }

    fn path_at(&mut self, entity: EntityId, along: f64) -> Option<PathSpot> {
        let spot = self.way(entity)?.spot(along);
        Some(PathSpot {
            at: spot.at.into(),
            forward: spot.forward.into(),
            up: spot.up().into(),
            width: spot.width as f32,
        })
    }

    fn path_nearest(&mut self, entity: EntityId, to: Vec3) -> Option<(f64, f64)> {
        Some(self.way(entity)?.nearest(to.into()))
    }

    fn ride(&mut self, entity: EntityId, request: Option<RideRequest>) -> Result<(), String> {
        let rider = self.known(entity)?;
        let (name, at) = (rider.name.clone(), rider.world().translation);
        let Some(request) = request else {
            if self.rides.riding.remove(&entity).is_some() {
                self.stand_still(entity)?;
            }
            return Ok(());
        };
        if matches!(
            self.bodies.kind(entity),
            Some(Body::Static | Body::Dynamic { .. })
        ) {
            return Err(format!(
                "`{name}` cannot ride along a path; its collider has to be kinematic, character or \
                 sensor"
            ));
        }
        let way = self.way(request.path);
        let way = way.ok_or_else(|| format!("entity {} has no path", request.path))?;
        let start = request.start.map(f64::from);
        let ride = Ride {
            along: way.within(start.unwrap_or_else(|| way.nearest(at.into()).0)),
            leaps: true,
            rides: level_document::Rides {
                path: request.path,
                speed: request.speed,
                start: 0.0,
                end: request.end,
                near: request.near,
                turns: request.turns,
            },
            returns: false,
            over: false,
        };
        self.rides.riding.insert(entity, ride);
        Ok(())
    }

    fn riding(&self, entity: EntityId) -> Option<Riding> {
        let ride = self.rides.riding.get(&entity)?;
        Some(Riding {
            path: ride.rides.path,
            along: ride.along,
            speed: ride.rides.speed,
        })
    }

    fn change_ride(
        &mut self,
        entity: EntityId,
        along: Option<f64>,
        speed: Option<f32>,
    ) -> Result<(), String> {
        let name = self.known(entity)?.name.clone();
        let path = self.rides.riding.get(&entity).map(|ride| ride.rides.path);
        let way = path.and_then(|path| self.way(path));
        let (Some(ride), Some(way)) = (self.rides.riding.get_mut(&entity), way) else {
            return Err(format!("`{name}` does not ride along a path"));
        };
        if let Some(along) = along {
            ride.along = way.within(along);
            ride.leaps = true;
        }
        if let Some(speed) = speed {
            ride.rides.speed = speed;
        }
        // From the end it may go on now.
        ride.over = false;
        Ok(())
    }
}
