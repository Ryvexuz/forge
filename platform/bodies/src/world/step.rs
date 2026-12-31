//! One step, in the order of `DESIGN.md`.

use std::time::Instant;

use super::contacts::{NEWS, Seen, near, roused};
use super::joints::apart;
use super::*;
use crate::axle::Axle;
use crate::contact::flag as contact;
use crate::hidden::{self, Around};
use crate::refresh::{follow, refresh};
use crate::shared::{each_of, fetch};
use crate::solver::{self, Solving};
use crate::step::Step;
use crate::sweep::{self, Stopping, stop_fast};
use crate::team::{self, Marks, Team};
use crate::tuning::STEPS;

/// Bodies that go to a thread at once.
const BODIES: usize = 64;
/// With fewer bodies and contacts, those of the last step, one thread is done before others are awake.
const MUCH: usize = 256;
/// In what a contact says about itself: it holds a body on something that cannot be pushed.
const HOLDS: u8 = 1 << 7;
/// Bodies of islands that are looked through in one step for whether they fell apart. One island is
/// looked through however large it is.
const SPLIT: usize = 1000;

/// What a step needs and the next one can use again.
#[derive(Debug, Default)]
pub(super) struct Scratch {
    contacts: Vec<u32>,
    changed: Vec<Seen>,
    /// The contacts of which something changed, and what.
    news: Vec<(u32, u8)>,
    bodies: Vec<Finished>,
    left: Vec<u32>,
    boxes: Vec<(u32, Aabb)>,
    islands: Vec<Resting>,
    could_split: Vec<(f32, u32)>,
    alone: Vec<u32>,
    resting: Vec<u32>,
    solver: solver::Scratch,
    marks: Marks,
    fast: Vec<u32>,
    sweep: sweep::Scratch,
}

/// None of it matters to the result.
impl Clone for Scratch {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// How one body came out of the step.
#[derive(Debug, Clone, Copy, Default)]
struct Finished {
    /// For how long it was still, or below zero if not long enough to sleep.
    still: f32,
    island: u32,
    /// Its collider if it has one, or [`NONE`] if it has several.
    only: u32,
    /// It has joints, so it only rests together with all of its island.
    jointed: bool,
    /// One of its colliders left its box in the tree.
    left: bool,
    /// It may have gone through something.
    fast: bool,
    bullet: bool,
}

/// What the bodies of an island say about sleeping.
#[derive(Debug, Clone, Copy)]
struct Resting {
    all: bool,
    longest: f32,
}

/// Milliseconds of each part of the last step.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Times {
    pub pairs: f32,
    pub collide: f32,
    pub settle: f32,
    pub solve: f32,
    pub finish: f32,
    pub sweep: f32,
    pub boxes: f32,
    pub sleep: f32,
}

impl Times {
    pub fn all(&self) -> [(&'static str, f32); 8] {
        [
            ("pairs", self.pairs),
            ("collide", self.collide),
            ("settle", self.settle),
            ("solve", self.solve),
            ("finish", self.finish),
            ("sweep", self.sweep),
            ("boxes", self.boxes),
            ("sleep", self.sleep),
        ]
    }
}

struct Clock(Option<Instant>);

impl Clock {
    fn lap(&mut self) -> f32 {
        self.0.as_mut().map_or(0.0, |last| {
            let now = Instant::now();
            let ms = (now - *last).as_secs_f32() * 1000.0;
            *last = now;
            ms
        })
    }
}

/// Whether the solver finds the new gaps of the contacts that are kept, and not [`World::collide`]. What one
/// thread writes another has to fetch, so with several it is quicker if only the one that needs them does. One
/// alone would only read the same contact twice.
fn solver_follows(team: &Team) -> bool {
    team.size() > 1
}

impl World {
    /// The same for the parts of `solve`, and also only with [`Config::times`](super::Config::times).
    pub fn solver_times(&self) -> &solver::Times {
        self.scratch.solver.times()
    }

    /// Goes on by `dt` seconds. The same for every step is best.
    pub fn step(&mut self, dt: f32) -> Result<(), Error> {
        let [shortest, longest] = STEPS;
        need((shortest..=longest).contains(&dt), "time step")?;
        let pool = self.config.pool.clone();
        let mut marks = std::mem::take(&mut self.scratch.marks);
        let much = self.awake.len() + self.scratch.contacts.len() >= MUCH;
        team::together(&pool, much, &mut marks, |team| self.advance(dt, team));
        self.scratch.marks = marks;
        Ok(())
    }

    /// How long the last step took, part by part, if [`Config::times`](super::Config::times) says so.
    pub fn times(&self) -> &Times {
        &self.times
    }

    fn advance(&mut self, dt: f32, team: &mut Team) {
        let step = self.told(dt);
        self.dt = dt;
        let mut scratch = std::mem::take(&mut self.scratch);
        let mut clock = Clock(self.config.times.then(Instant::now));
        self.events.clear();
        self.events.append(&mut self.waiting);
        self.stepping = true;
        std::mem::swap(&mut self.pressing, &mut self.pressed);
        self.pressing.clear();
        self.pressed.sort_unstable_by_key(|(id, ..)| *id);

        self.set_off(dt);
        self.follow();
        self.close_torn(dt);
        self.find_pairs(team);
        self.times.pairs = clock.lap();
        self.collide(dt, team, &mut scratch);
        self.times.collide = clock.lap();
        self.settle(&scratch.news);
        self.looked();
        self.sort_awake();
        self.find_resting(&mut scratch.resting);
        self.times.settle = clock.lap();
        let briefs = scratch.changed.iter().map(|seen| seen.brief);
        let briefs = scratch.contacts.iter().copied().zip(briefs);
        scratch.solver.tell(self.contacts.len(), briefs);
        let gaps_are_old = solver_follows(team);
        scratch.solver.timed = self.config.times;
        solver::solve(Solving {
            step: &step,
            team,
            bodies: &mut self.bodies,
            awake: &self.awake,
            resting: &scratch.resting,
            contacts: &mut self.contacts,
            joints: &mut self.joints,
            graph: &self.graph,
            gaps_are_old,
            scratch: &mut scratch.solver,
        });
        self.arrive();
        self.tell_blows();
        self.break_joints(&step);
        self.times.solve = clock.lap();
        self.finish(dt, team, &mut scratch);
        self.times.finish = clock.lap();
        // Bullets are stopped by what moves as well, so all others have to be where they end first.
        self.stop_fast(&step, false, team, &mut scratch);
        self.times.sweep = clock.lap();
        self.move_boxes(team, &mut scratch);
        self.times.boxes = clock.lap();
        if self.stop_fast(&step, true, team, &mut scratch) {
            self.move_boxes(team, &mut scratch);
        }
        self.times.sweep += clock.lap();
        self.fall_asleep(&mut scratch);
        self.times.sleep = clock.lap();
        self.stepping = false;
        self.scratch = scratch;
    }

    /// Finds the points of all awake contacts.
    fn collide(&mut self, dt: f32, team: &mut Team, scratch: &mut Scratch) {
        scratch.contacts.clear();
        scratch.contacts.extend(self.awake_contacts.iter());
        let (colliders, bodies) = (&self.colliders, &self.bodies);
        let substeps = self.config.substeps;
        let follow_now = !solver_follows(team);
        // Nobody looks at the trees before the step is nearly over.
        self.broad.renew(|build| {
            each_of(
                team,
                &mut self.contacts,
                &scratch.contacts,
                &mut scratch.changed,
                Some(build),
                2,
                |one| {
                    if one.flags & contact::RECYCLED == 0 {
                        // It moves, so most likely its points are looked for again.
                        fetch(one, 2..5);
                    }
                    for body in one.bodies {
                        fetch(&bodies[body as usize], 0..1);
                    }
                },
                |one| {
                    let pair = one.colliders.map(|c| &colliders[c as usize]);
                    let owners = one.bodies.map(|b| &bodies[b as usize]);
                    let mut changed = roused(one, owners, substeps);
                    refresh(one, pair, owners, dt);
                    if follow_now && one.flags & contact::RECYCLED != 0 {
                        follow(one, owners);
                    }
                    if one.flags & contact::RECYCLED == 0 {
                        one.brief = solver::brief(one);
                    }
                    if one.flags & (contact::BEGAN | contact::ENDED | contact::APART) != 0 {
                        changed |= NEWS;
                    }
                    let holds = contact::TOUCHING | contact::FIXED;
                    if one.flags & (holds | contact::SENSOR) == holds {
                        changed |= HOLDS;
                    }
                    Seen {
                        brief: one.brief,
                        changed,
                    }
                },
            )
        });
        self.hide_seams(team, scratch);
    }

    /// Finds the bodies that lie on several others that cannot be pushed, and takes away what only
    /// seems to stick out between those.
    fn hide_seams(&mut self, team: &mut Team, scratch: &mut Scratch) {
        let on = &mut scratch.left;
        on.clear();
        scratch.news.clear();
        for (&index, &Seen { changed, .. }) in scratch.contacts.iter().zip(&scratch.changed) {
            if changed == 0 {
                continue;
            }
            if changed != HOLDS {
                scratch.news.push((index, changed));
            }
            if changed & HOLDS != 0 {
                let [a, b] = self.contacts[index as usize].bodies;
                let pushed = self.bodies[a as usize].kind == Kind::Dynamic;
                on.push(if pushed { a } else { b });
            }
        }
        on.sort_unstable();
        // Only those that are there more than once, and those once.
        let mut kept = 0;
        for i in 1..on.len() {
            if on[i] == on[i - 1] && (kept == 0 || on[kept - 1] != on[i]) {
                on[kept] = on[i];
                kept += 1;
            }
        }
        on.truncate(kept);
        let around = Around {
            bodies: &self.bodies,
            colliders: &self.colliders,
        };
        let contacts = &self.contacts;
        team.change(on, BODIES, |one| {
            if !hidden::any(&around.bodies[*one as usize], around, contacts) {
                *one = NONE;
            }
        });
        for &one in on.iter().filter(|&&one| one != NONE) {
            hidden::hide(&around.bodies[one as usize], around, &mut self.contacts);
        }
    }

    /// Looks at each body once after it moved: does it rest, is it fast, did it leave its boxes?
    fn finish(&mut self, dt: f32, team: &mut Team, scratch: &mut Scratch) {
        let colliders = &self.colliders;
        let (may_sleep, sweep) = (self.config.sleep, self.config.sweep);
        each_of(
            team,
            &mut self.bodies,
            &self.awake,
            &mut scratch.bodies,
            None,
            size_of::<Body>() / 64,
            |_| {},
            |body| {
                (body.force, body.torque) = (Vec3::ZERO, Vec3::ZERO);
                let turn = body.pose.turn * body.last_turn.conjugate();
                let turned = 2.0 * Vec3::new(turn.x, turn.y, turn.z).length() * body.outer;
                let straight = body.centre.distance(body.last_centre);
                let way = straight + turned;
                let speed = body.velocity.length() + body.spin.length() * body.outer;
                // An overlap that is pushed apart counts half: it is no speed that stays.
                let restless = speed.max(0.5 * way / dt) > body.sleep_speed;
                // What is round touches where it did however it rolls.
                let slow = !matches!(body.axle, Axle::Ball | Axle::Round(_))
                    && speed.max(way / dt) < tuning::SLOW * body.sleep_speed;
                let may_sleep = may_sleep && body.flags & flag::MAY_SLEEP != 0;
                body.still = if may_sleep && !restless {
                    body.still + dt
                } else {
                    0.0
                };
                let mut fast = sweep
                    && body.still == 0.0
                    && body.kind == Kind::Dynamic
                    && way.max(speed * dt) > 0.5 * body.inner;
                if fast && body.axle != Axle::None {
                    // What rolls goes nowhere by turning.
                    let swing = body.axle.swing(body.pose.turn, body.spin).length();
                    let speed = body.velocity.length() + swing * body.outer;
                    fast = straight.max(speed * dt) > 0.5 * body.inner;
                }
                body.flags &= !(flag::FAST | flag::STOPPED | flag::NEW_BOX | flag::SLOW);
                body.flags |= if fast { flag::FAST } else { 0 };
                body.flags |= if slow { flag::SLOW } else { 0 };
                body.roam -= way;
                if body.roam < 0.0 {
                    body.roam = room(body, colliders);
                }
                let enough = body.still > 0.0 && body.still >= body.sleep_after;
                Finished {
                    still: if enough { body.still } else { -1.0 },
                    island: body.island,
                    jointed: !body.joints.is_empty(),
                    left: left_boxes(body),
                    only: match body.colliders[..] {
                        [only] => only,
                        _ => NONE,
                    },
                    fast,
                    bullet: body.flags & flag::BULLET != 0,
                }
            },
        );
    }

    /// Puts back what would have gone through something: bullets, or all others. Says whether it did.
    fn stop_fast(
        &mut self,
        step: &Step,
        bullets: bool,
        team: &mut Team,
        scratch: &mut Scratch,
    ) -> bool {
        scratch.fast.clear();
        for (&index, body) in self.awake.iter().zip(&scratch.bodies) {
            if body.fast && body.bullet == bullets {
                scratch.fast.push(index);
            }
        }
        if scratch.fast.is_empty() {
            return false;
        }
        let (colliders, joints, passing) = (&self.colliders, &self.joints, &self.passing);
        let stopping = Stopping {
            team,
            step,
            bodies: &mut self.bodies,
            fast: &scratch.fast,
            colliders,
            contacts: &self.contacts,
            joints,
            broad: &self.broad,
        };
        let keep = |bodies: &[Body], a: u32, b: u32| {
            let [a, b] = [a, b].map(|c| colliders[c as usize].body);
            !apart(a, b, bodies, joints, passing)
        };
        let stops = stop_fast(stopping, keep, &mut scratch.sweep);
        let any = !stops.is_empty();
        for stop in stops {
            let body = &mut self.bodies[stop.body as usize];
            body.roam = room(body, colliders);
            scratch.bodies[body.awake as usize].left = left_boxes(body);
        }
        for &index in scratch.sweep.moved() {
            let body = &mut self.bodies[index as usize];
            body.roam = room(body, colliders);
            scratch.bodies[body.awake as usize].left = left_boxes(body);
        }
        any
    }

    /// New boxes for all that left theirs.
    fn move_boxes(&mut self, team: &mut Team, scratch: &mut Scratch) {
        scratch.left.clear();
        for (&body, finished) in self.awake.iter().zip(&mut scratch.bodies) {
            if std::mem::take(&mut finished.left) {
                match finished.only {
                    NONE => scratch.left.extend(&self.bodies[body as usize].colliders),
                    only => scratch.left.push(only),
                }
            }
        }
        scratch.left.sort_unstable();
        let bodies = &self.bodies;
        each_of(
            team,
            &mut self.colliders,
            &scratch.left,
            &mut scratch.boxes,
            None,
            size_of::<Collider>().div_ceil(64),
            |collider| {
                fetch(&bodies[collider.body as usize], 0..1);
            },
            |collider| {
                let pose = &bodies[collider.body as usize].pose;
                collider.fat = near(&collider.shape, pose).expand(collider.margin);
                (collider.leaf, collider.fat)
            },
        );
        self.broad.set_all(&scratch.boxes);
    }

    /// Puts islands to sleep in which everything was still for long enough.
    fn fall_asleep(&mut self, scratch: &mut Scratch) {
        scratch.left.clear();
        for place in 0..self.awake.len() {
            if scratch.bodies[place].island == NONE {
                let index = self.awake[place];
                let body = &self.bodies[index as usize];
                if (body.velocity, body.spin) == (Vec3::ZERO, Vec3::ZERO) {
                    scratch.left.push(index);
                } else {
                    self.keep_awake(index, &mut scratch.bodies);
                }
            }
        }
        if self.config.sleep {
            self.rest_islands(scratch);
        }
        for &index in &scratch.left {
            self.rest_kinematic(index);
        }
    }

    fn rest_islands(&mut self, scratch: &mut Scratch) {
        let alone = self.config.rest_alone;
        let islands = &mut scratch.islands;
        islands.clear();
        islands.resize(
            self.islands.end(),
            Resting {
                all: true,
                longest: -1.0,
            },
        );
        for finished in &scratch.bodies {
            if finished.island != NONE {
                let island = &mut islands[finished.island as usize];
                island.all &= finished.still >= 0.0;
                // Who can rest alone does not wait for an island to be split.
                if !alone || finished.jointed {
                    island.longest = island.longest.max(finished.still);
                }
            }
        }
        scratch.alone.clear();
        if alone {
            for (finished, &index) in scratch.bodies.iter().zip(&self.awake) {
                if finished.still >= 0.0
                    && finished.island != NONE
                    && (islands[finished.island as usize].all || !finished.jointed)
                {
                    scratch.alone.push(index);
                }
            }
        }
        scratch.could_split.clear();
        for (id, resting) in islands.iter().enumerate() {
            let island = self.islands.get(id as u32);
            if !island.awake || island.bodies.is_empty() {
                continue;
            }
            if alone && resting.all {
                // Whoever of it is still awake rests below.
                self.islands.set_awake(id as u32, false);
            } else if island.parted && island.bodies.len() > 1 {
                if resting.longest >= 0.0 {
                    scratch.could_split.push((resting.longest, id as u32));
                }
            } else if resting.all {
                self.rest_island(id as u32);
            }
        }
        // Those first that waited longest.
        let split = &mut scratch.could_split;
        split.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        let mut looked = 0;
        for &(_, id) in scratch.could_split.iter() {
            looked += self.islands.get(id).bodies.len();
            self.split_island(id);
            if looked >= SPLIT {
                break;
            }
        }
        for &index in &scratch.alone {
            self.rest_alone(index);
        }
    }

    fn split_island(&mut self, id: u32) {
        let (contacts, joints) = (&self.contacts, &self.joints);
        self.islands
            .split(id, &mut self.bodies, |bodies, body, other| {
                for &index in &bodies[body as usize].contacts {
                    let one = &contacts[index as usize];
                    // Each has two sides, and one is enough.
                    if one.bodies[0] == body
                        && one.is_touching()
                        && one.flags & contact::SENSOR == 0
                    {
                        other(one.bodies[1]);
                    }
                }
                for &joint in &bodies[body as usize].joints {
                    let joint = &joints[joint as usize];
                    if joint.bodies[0] == body {
                        other(joint.bodies[1]);
                    }
                }
            });
    }

    /// What touches something that moves by itself, or hangs on it, stays awake.
    fn keep_awake(&self, index: u32, finished: &mut [Finished]) {
        let mut keep = |bodies: [u32; 2]| {
            let other = self
                .bodies
                .get(bodies[usize::from(bodies[0] == index)] as usize);
            if let Some(finished) = other.and_then(|b| finished.get_mut(b.awake as usize)) {
                finished.still = -1.0;
            }
        };
        let body = &self.bodies[index as usize];
        for &touched in &body.contacts {
            let touched = &self.contacts[touched as usize];
            if touched.is_touching() && touched.flags & contact::SENSOR == 0 {
                keep(touched.bodies);
            }
        }
        for &joint in &body.joints {
            keep(self.joints[joint as usize].bodies);
        }
    }
}

/// Whether one of its colliders may be outside of its box, so that it needs another one.
fn left_boxes(body: &mut Body) -> bool {
    let left = body.roam < 0.0;
    if left {
        body.boxes_changed();
    }
    left
}

/// How far the points of a body may move before one of its colliders can be outside of the box that the
/// tree has of it. Below zero if one is.
fn room(body: &Body, colliders: &[Collider]) -> f32 {
    let mut room = f32::INFINITY;
    for &c in &body.colliders {
        let collider = &colliders[c as usize];
        let (fat, is) = (&collider.fat, near(&collider.shape, &body.pose));
        for d in [is.min - fat.min, fat.max - is.max] {
            room = room.min(d.x).min(d.y).min(d.z);
        }
    }
    // Far away from the middle of the world places are rounded.
    room - 4.0 * f32::EPSILON * body.centre.length()
}
