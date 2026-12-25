//! What the own player pushes: it answers at once instead of after the way to the server and back.
//!
//! Only the server decides where things that fall go, and a player's computer shows them a little
//! late, as everything of others. What stands near the own character falls here as well, ahead of
//! the server like the character, so that both meet at the same time. The server says in every
//! snapshot how such things move, and what differs is corrected together with the character.

use std::collections::{BTreeMap, BTreeSet};

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::{EntityId, GameHost as _, ScriptRuntime};

use super::super::state::World;
use super::client::Known;
use super::server::foreseeable;
use super::state::{Motion, Step};

/// What is this near to the own character falls here before it is touched, in metres, so that not
/// even the first step goes against something that stands like a wall.
const REACH: f32 = 1.5;
/// The same for what is ahead of something fast, in seconds of its speed.
const AHEAD: f32 = 0.1;
/// The same for what is near to something that moves here.
const BESIDE: f32 = 0.25;
/// Whatever is further away than this goes back to the server once it is where that has it. Near to
/// something that moves here it stays up to twice as far as it is taken.
const STAYS: f32 = 3.0;
/// Things that fall here at the same time.
const MOST: usize = 16;
/// Metres and radians that nobody sees.
const SAME_PLACE: f32 = 0.02;
const SAME_TURN: f32 = 0.04;

/// Something that falls here ahead of the server.
#[derive(Clone, Copy, Debug)]
pub struct Pushed {
    /// The first step in which it did.
    pub since: Step,
    /// How it was before that.
    pub from: Motion,
    /// Whether the own character, or something that it pushed, has touched it.
    pub touched: bool,
    /// Where it last was at rest, here as at the server.
    rested: Transform,
}

impl Pushed {
    pub fn new(since: Step, from: Motion, touched: bool) -> Self {
        Self {
            since,
            from,
            touched,
            rested: from.local,
        }
    }
}

/// What should fall here or not.
#[derive(Debug, Default)]
pub struct Change {
    /// With the velocity that it is shown with, and whether it is touched already.
    pub new: Vec<(EntityId, Vec3, bool)>,
    /// Too far away to be pushed soon.
    pub far: BTreeSet<EntityId>,
    /// Where the server has it, too.
    pub settled: BTreeSet<EntityId>,
}

fn same_place(a: &Transform, b: &Transform) -> bool {
    let off = (a.translation - b.translation).length();
    off <= SAME_PLACE && a.rotation.angular_distance(b.rotation) <= SAME_TURN
}

/// Whether somebody else drives something. The server tells of those that are near while the player
/// drives as well. They go on as they were last driven, so that everybody is at the same time.
pub fn is_rival(world: &World, id: EntityId) -> bool {
    let driver = world.owner(id);
    driver.is_some()
        && driver != world.party.me
        && world.bodies.vehicles.has(id)
        && world.falls(id)
        && world.is_free(id)
}

/// Looks at what is around the own character. Others are shown at `view`.
pub fn reach_out(
    world: &World,
    scripts: &ScriptRuntime,
    known: &BTreeMap<EntityId, Known>,
    pushed: &mut BTreeMap<EntityId, Pushed>,
    view: f64,
) -> Change {
    let own: Vec<EntityId> = world.party.predicted.iter().copied().collect();
    let mut out = Change::default();
    if own.is_empty() && pushed.is_empty() {
        return out;
    }

    // What the own character touches, what that touches, and so on.
    let falls = |id: EntityId| {
        let vehicle = world.bodies.vehicles.has(id);
        world.falls(id)
            && world.is_free(id)
            && !world.is_local(id)
            && !own.contains(&id)
            && foreseeable(id, world, scripts)
            // How a parked one is held has to be known first.
            && (!vehicle || known.get(&id).is_some_and(|known| known.pedals.is_some()))
    };
    let mut touched = BTreeSet::new();
    let pairs: Vec<(EntityId, EntityId)> = world
        .bodies
        .touching()
        .filter(|(a, b)| {
            let mover = |id: &EntityId| own.contains(id) || falls(*id);
            mover(a) && mover(b)
        })
        .collect();
    let mut open = own.clone();
    while let Some(id) = open.pop() {
        for (a, b) in &pairs {
            let other = match id {
                id if id == *a => *b,
                id if id == *b => *a,
                _ => continue,
            };
            if falls(other) && touched.insert(other) && pushed.contains_key(&other) {
                open.push(other);
            }
        }
    }

    let rivals: BTreeSet<EntityId> = (pushed.keys().copied())
        .filter(|id| is_rival(world, *id))
        .collect();
    for (id, pushed) in pushed.iter_mut() {
        if rivals.contains(id) {
            continue;
        }
        let known = known.get(id);
        if let Some(entity) = world.entities.get(*id) {
            // What the server never moved is as in the level.
            let there = known.map_or(entity.start(), |known| known.place(view));
            let here = entity.local();
            if known.is_none_or(Known::rests) && same_place(&here, &there) {
                out.settled.insert(*id);
                pushed.touched = false;
                pushed.rested = here;
            }
            // A character keeps away a little from what it pushes, and what it has pushed may be
            // out of its reach after one step. But nothing else moves it here.
            pushed.touched |= !same_place(&here, &pushed.rested);
        }
        pushed.touched |= touched.contains(id);
    }

    // What is ahead of something fast is soon beside it.
    let around = |id: EntityId, reach: f32| {
        let speed = world.bodies.velocity(id).unwrap_or(Vec3::ZERO).length();
        world.bodies.near(id, reach + speed * AHEAD)
    };
    let rolling: Vec<EntityId> = (pushed.iter())
        .filter(|(id, pushed)| pushed.touched && world.bodies.is_awake(**id))
        .map(|(id, _)| *id)
        .collect();
    let near = |reach: f32, beside: f32| -> BTreeSet<EntityId> {
        let own = own.iter().map(|id| (*id, reach));
        let all = own.chain(rolling.iter().map(|id| (*id, beside)));
        all.flat_map(|(id, reach)| around(id, reach)).collect()
    };
    let stays = near(STAYS, 2.0 * BESIDE);
    let far = pushed.keys().filter(|id| !stays.contains(id));
    out.far.extend(far.copied());

    let found = near(REACH, BESIDE);
    // What is touched already comes first, even if it moves.
    let mut seen = BTreeSet::new();
    for id in touched.iter().copied().chain(found) {
        if pushed.len() - rivals.len() + out.new.len() >= MOST {
            break;
        }
        if pushed.contains_key(&id) || !seen.insert(id) || !falls(id) {
            continue;
        }
        let is_touched = touched.contains(&id);
        let known = known.get(&id);
        if is_touched || known.is_none_or(Known::rests) {
            let speed = known.map_or(Vec3::ZERO, |known| known.speed(view));
            out.new.push((id, speed, is_touched));
        }
    }
    out
}
