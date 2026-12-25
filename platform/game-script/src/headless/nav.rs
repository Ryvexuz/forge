//! Walking in the headless game, which has no ground to find a way over: walkers go straight to
//! where they are sent, and `nav` answers as on an open floor. Enough to try what a script does
//! when its walker arrives.

use std::collections::BTreeMap;

use foundation::rng::Rng;
use foundation::vec::Vec3;
use live_link::level_document::Body;

use super::World;
use crate::host::{EntityId, GameHost};
use crate::nav::{NavHost, NavPath, WalkEvent, WalkOptions, WalkTarget, Walking};

#[derive(Clone, Copy, Debug)]
enum To {
    Target(WalkTarget),
    Follow(EntityId, f32),
}

#[derive(Clone, Copy, Debug)]
struct Walk {
    to: To,
    speed: f32,
    arrive: f32,
    state: Walking,
}

#[derive(Debug, Default)]
pub(super) struct Walks {
    all: BTreeMap<EntityId, Walk>,
    events: Vec<(EntityId, WalkEvent)>,
    /// Ways that were asked for and not fetched yet.
    asked: BTreeMap<u64, NavPath>,
    tickets: u64,
}

impl Walks {
    pub(super) fn forget(&mut self, entity: EntityId) {
        self.all.remove(&entity);
    }
}

impl World {
    /// Sets the speeds of walkers for the step that comes.
    pub(super) fn walk(&mut self, dt: f32) {
        let ids: Vec<EntityId> = self.walks.all.keys().copied().collect();
        for id in ids {
            let Some(mut walk) = self.walks.all.get(&id).copied() else {
                continue;
            };
            // A walk that ended moves no more. Following goes on.
            let following = matches!(walk.to, To::Follow(..));
            if !following && matches!(walk.state, Walking::Arrived | Walking::Unreachable) {
                continue;
            }
            let (to, within) = match walk.to {
                To::Target(WalkTarget::Point(point)) => (Some(point), walk.arrive),
                To::Target(WalkTarget::Entity(other)) => (
                    self.transform(other).map(|at| at.translation),
                    walk.arrive.max(1.0),
                ),
                To::Follow(other, away) => (self.transform(other).map(|at| at.translation), away),
            };
            let at = self.transform(id).map(|at| at.translation);
            let (Some(at), Some(to)) = (at, to) else {
                self.halt(id);
                self.reach(id, &mut walk, Walking::Unreachable);
                self.walks.all.insert(id, walk);
                continue;
            };
            let way = Vec3::new(to.x - at.x, 0.0, to.z - at.z);
            let far = way.length();
            if far <= within {
                self.halt(id);
                self.reach(id, &mut walk, Walking::Arrived);
            } else {
                let speed = walk.speed.min(far / dt);
                self.drive(id, way * (speed / far));
                walk.state = Walking::Walking;
            }
            self.walks.all.insert(id, walk);
        }
    }

    fn reach(&mut self, id: EntityId, walk: &mut Walk, state: Walking) {
        if walk.state == state {
            return;
        }
        walk.state = state;
        let event = match state {
            Walking::Arrived => WalkEvent::Arrived,
            _ => WalkEvent::Unreachable,
        };
        self.walks.events.push((id, event));
    }

    fn drive(&mut self, id: EntityId, across: Vec3) {
        let falls = matches!(
            self.body(id),
            Some(Body::Dynamic { .. } | Body::Character { .. })
        );
        if let Some(thing) = self.things.get_mut(&id) {
            let up = if falls { thing.velocity.y } else { 0.0 };
            thing.velocity = Vec3::new(across.x, up, across.z);
        }
    }

    fn halt(&mut self, id: EntityId) {
        self.drive(id, Vec3::ZERO);
    }

    /// The walker's own speed, if `id` is something that can walk.
    fn walker_speed(&self, id: EntityId) -> Option<f32> {
        let thing = self.things.get(&id)?;
        let moves = matches!(
            thing.components.collider.as_ref()?.body,
            Body::Character { .. } | Body::Kinematic
        );
        let speed = thing.components.walker.as_ref()?.speed;
        moves.then_some(speed)
    }

    fn size_exists(&self, size: Option<&str>) -> Result<(), String> {
        let sizes = &self.level.world.navigation;
        match size {
            Some(name) if !sizes.iter().any(|s| s.name.as_deref() == Some(name)) => {
                Err(format!("there is no navigation size `{name}`"))
            }
            _ => Ok(()),
        }
    }

    fn set_off(&mut self, entity: EntityId, to: To, options: &WalkOptions) -> Result<bool, String> {
        self.size_exists(options.size.as_deref())?;
        if !self.exists(entity) {
            return Err(format!("entity {entity} no longer exists"));
        }
        let Some(own) = self.walker_speed(entity) else {
            return Ok(false);
        };
        let walk = Walk {
            to,
            speed: options.speed.unwrap_or(own),
            arrive: options.arrive.unwrap_or(0.15),
            state: Walking::Planning,
        };
        self.walks.all.insert(entity, walk);
        Ok(true)
    }
}

impl NavHost for World {
    fn walk_to(
        &mut self,
        entity: EntityId,
        target: WalkTarget,
        options: WalkOptions,
    ) -> Result<bool, String> {
        self.set_off(entity, To::Target(target), &options)
    }

    fn follow(
        &mut self,
        entity: EntityId,
        other: EntityId,
        distance: f32,
        options: WalkOptions,
    ) -> Result<bool, String> {
        if entity == other {
            return Ok(false);
        }
        self.set_off(entity, To::Follow(other, distance), &options)
    }

    fn walk_group(
        &mut self,
        entities: &[EntityId],
        point: Vec3,
        options: WalkOptions,
    ) -> Result<bool, String> {
        let mut all = true;
        for &id in entities {
            all &= self.set_off(id, To::Target(WalkTarget::Point(point)), &options)?;
        }
        Ok(all)
    }

    fn stop_walking(&mut self, entity: EntityId) -> Result<(), String> {
        if self.walks.all.remove(&entity).is_some() {
            self.halt(entity);
        }
        Ok(())
    }

    fn walking(&self, entity: EntityId) -> Walking {
        self.walks
            .all
            .get(&entity)
            .map_or(Walking::Idle, |walk| walk.state)
    }

    fn path_left(&self, entity: EntityId) -> f32 {
        let Some(walk) = self.walks.all.get(&entity) else {
            return 0.0;
        };
        if walk.state != Walking::Walking {
            return 0.0;
        }
        let to = match walk.to {
            To::Target(WalkTarget::Point(point)) => Some(point),
            To::Target(WalkTarget::Entity(other)) | To::Follow(other, _) => {
                self.transform(other).map(|at| at.translation)
            }
        };
        let at = self.transform(entity).map(|at| at.translation);
        at.zip(to)
            .map_or(0.0, |(at, to)| (to.x - at.x).hypot(to.z - at.z))
    }

    fn path(&self, from: Vec3, to: Vec3, size: Option<&str>) -> Result<NavPath, String> {
        self.size_exists(size)?;
        if self.level.world.navigation.is_empty() {
            return Ok(NavPath::default());
        }
        Ok(NavPath {
            points: vec![from, to],
            complete: true,
        })
    }

    fn request_path(&mut self, from: Vec3, to: Vec3, size: Option<&str>) -> Result<u64, String> {
        let path = self.path(from, to, size)?;
        self.walks.tickets += 1;
        self.walks.asked.insert(self.walks.tickets, path);
        Ok(self.walks.tickets)
    }

    fn take_path(&mut self, ticket: u64) -> Result<Option<NavPath>, String> {
        let path = self.walks.asked.remove(&ticket);
        path.map(Some)
            .ok_or_else(|| "this path was fetched before or never asked for".to_owned())
    }

    fn nearest(&self, point: Vec3, _: f32, size: Option<&str>) -> Result<Option<Vec3>, String> {
        self.size_exists(size)?;
        Ok((!self.level.world.navigation.is_empty()).then_some(point))
    }

    fn random_point(
        &self,
        around: Vec3,
        radius: f32,
        seed: u64,
        size: Option<&str>,
    ) -> Result<Option<Vec3>, String> {
        self.size_exists(size)?;
        let mut rng = Rng::from_seed(seed);
        let turn = rng.next_f64_unit() as f32 * std::f32::consts::TAU;
        let away = radius * (rng.next_f64_unit() as f32).sqrt();
        let point = around + Vec3::new(turn.cos(), 0.0, turn.sin()) * away;
        Ok((!self.level.world.navigation.is_empty()).then_some(point))
    }

    fn nav_raycast(
        &self,
        from: Vec3,
        to: Vec3,
        size: Option<&str>,
    ) -> Result<(bool, Vec3), String> {
        self.size_exists(size)?;
        Ok(match self.level.world.navigation.is_empty() {
            true => (true, from),
            false => (false, to),
        })
    }

    fn take_walk_events(&mut self) -> Vec<(EntityId, WalkEvent)> {
        std::mem::take(&mut self.walks.events)
    }
}
