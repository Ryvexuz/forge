//! The solver: finds the pushes that keep bodies apart, at rest and together. Follows Box3D's
//! `solver.c` and `contact_solver.c` (MIT, © Erin Catto).
//!
//! A step is cut into substeps. In each, contacts and joints are first pushed like stiff springs that
//! also correct what is wrong already, then bodies move, then the same is solved once more without
//! correcting, so that the correction leaves no speed behind.

mod joints;
mod many;
mod moves;
mod plain;
mod sym;
mod team;
#[cfg(test)]
mod tests;
mod wide;

use std::ops::Range;
use std::time::Instant;

use threads::Pool;

use crate::NONE;
use crate::body::{Body, State, flag};
use crate::contact::{Contact, flag as contact_flag};
use crate::graph::{Graph, OVERFLOW};
use crate::joint::{Joint, world_body};
use crate::math::Vec3;
use crate::shared::Shared;
use crate::step::Step;
use crate::tuning::{HEAP, SLOP, SURFACE_REST};
use many::Tumble;
use moves::Drive;
pub(crate) use moves::{free, free_to_turn, short_way, swing};
use plain::Plain;
use sym::Sym;
use team::{Lead, Mark};
pub use wide::brief;

/// A body that was stopped on its way in stands this far off what stopped it, so that it is held but
/// not pushed back…
const STOPPED_GAP: f32 = 0.01 * SLOP;
/// …unless it overlaps by more than this already.
const STOPPED_FROM: f32 = -SURFACE_REST - SLOP;
/// How much a point that is far away still counts for the middle of friction. Not zero, so that there
/// always is one.
const LEAST_WEIGHT: f32 = 1e-10;
/// Four less the square of how far the tip of an axle has gone is taken as this at least. Zero would be an
/// axle that points the other way now, to which there is no shortest turn.
const LEAST_TURNED: f32 = 0.01;
/// The points of a contact first get what they share: one after the other they would give a box that lands
/// flat a spin. Between two loose bodies they only do if what they want differs by less than this part of
/// it. Where it differs more that pushes less in each pass, and heaps would be squeezed more.
const ALIKE: f32 = 0.1;
/// How often bounces are gone through, so that they reach through stacks.
const BOUNCE_ROUNDS: usize = 2;
/// Solver-local bit on [`State::flags`]: a jointed body took a hard contact impulse in this
/// substep (or is linked to one), so its joints get extra push/hold passes.
const HIT: u32 = 1 << 29;
/// Squared contact velocity jump (m/s)^2 above which a jointed body triggers extra joint passes.
/// Well above resting gravity per substep (0.04 m/s), so calm ragdolls pay nothing.
const HARD_HIT_SQ: f32 = 0.35 * 0.35;
/// Extra joint push passes after contacts for impacted jointed chains (propagates across a 2-link
/// arm/leg and 10:1 torso-to-arm mass ratio).
const HIT_PUSH_ROUNDS: usize = 3;

/// All that a step needs.
pub struct Solving<'a> {
    pub step: &'a Step,
    pub pool: &'a Pool,
    pub bodies: &'a mut [Body],
    /// Indices of bodies; [`Body::awake`] is the place in here.
    pub awake: &'a [u32],
    /// Bodies that contacts name and that stay where they are, but still count with their mass, in
    /// other places than the awake. If they were as good as nailed down, whoever leans on them would
    /// be held twice as stiffly from one step to the next.
    pub resting: &'a [u32],
    pub contacts: &'a mut [Contact],
    pub joints: &'a mut [Joint],
    /// Has every contact and joint that is to be solved.
    pub graph: &'a Graph,
    pub scratch: &'a mut Scratch,
}

/// What pushing a body does to it. Kept beside the states because the many contacts of a body share
/// it and it stays the same through the step.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[repr(C, align(32))]
struct Weight {
    inverse_inertia: Sym,
    inverse_mass: f32,
    flags: u32,
}

/// How a body moved before contacts pushed it in this substep. What it moves otherwise at the end is
/// from them, and the next substep begins with giving it just that again: a warm start that does not
/// have to go through the contacts.
#[derive(Debug, Clone, Copy, Default)]
#[repr(C, align(32))]
struct Before {
    velocity: Vec3,
    zero: f32,
    spin: Vec3,
    zero_too: f32,
}

/// What the solver keeps between steps, so that it does not ask for memory in each.
#[derive(Debug, Default)]
pub struct Scratch {
    /// One for each awake body, and [`State::STILL`] behind them for all that stands.
    states: Vec<State>,
    weights: Vec<Weight>,
    drives: Vec<Drive>,
    tumbles: Vec<Tumble>,
    before: Vec<Before>,
    /// Places among the awake, by the index of the body. [`NONE`] outside of a step.
    places: Vec<u32>,
    /// By the index of the contact, see [`Self::tell`]. Zero for what is not known. Nothing is known
    /// after a step.
    briefs: Vec<u32>,
    colours: Vec<wide::Colour>,
    joint_groups: joints::Store,
    overflow: Plain,
    blocks: Vec<Block>,
    marks: Vec<Mark>,
    times: Times,
}

/// How long the parts of a step took, in milliseconds, all substeps together.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Times {
    /// Reading the bodies.
    pub begin: f32,
    /// Sorting contacts into eights.
    pub arrange: f32,
    pub prepare: f32,
    /// Gravity and the warm start.
    pub drive: f32,
    pub push: f32,
    pub advance: f32,
    pub hold: f32,
    pub bounce: f32,
    /// Writing back to contacts and joints.
    pub store: f32,
    /// And to bodies.
    pub end: f32,
}

impl Times {
    pub fn all(&self) -> [(&'static str, f32); 10] {
        [
            ("begin", self.begin),
            ("arrange", self.arrange),
            ("prepare", self.prepare),
            ("drive", self.drive),
            ("push", self.push),
            ("advance", self.advance),
            ("hold", self.hold),
            ("bounce", self.bounce),
            ("store", self.store),
            ("end", self.end),
        ]
    }
}

impl Scratch {
    /// Tells what [`brief`] says of some of the contacts, by their indices, as they are when they are
    /// solved next. Whoever has just worked on them knows it for nothing. The solver looks at the
    /// others by itself.
    pub fn tell(&mut self, contacts: usize, briefs: impl Iterator<Item = (u32, u32)>) {
        self.briefs.clear();
        resize(&mut self.briefs, contacts);
        for (contact, brief) in briefs {
            self.briefs[contact as usize] = brief;
        }
    }

    /// Of the last step.
    pub fn times(&self) -> &Times {
        &self.times
    }
}

struct Clock(Instant);

impl Clock {
    /// Adds what has passed since the last time.
    fn lap(&mut self, to: &mut f32) {
        let now = Instant::now();
        *to += (now - self.0).as_secs_f32() * 1000.0;
        self.0 = now;
    }
}

/// The bodies for those that prepare contacts.
struct Bodies<'a> {
    states: &'a [State],
    weights: &'a [Weight],
    /// Those of bodies with [`flag::ROUND`].
    tumbles: &'a [Tumble],
    places: &'a [u32],
}

impl Bodies<'_> {
    /// Where the state of a body is, or [`NONE`].
    #[inline]
    fn place(&self, body: u32) -> u32 {
        self.places[body as usize]
    }

    #[inline]
    fn weight(&self, place: u32) -> Weight {
        if place == NONE {
            Weight::default()
        } else {
            self.weights[place as usize]
        }
    }
}

/// What is done with a block, and in which kind of block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Stage {
    // Bodies.
    Begin,
    Drive,
    /// The same, with the push that contacts gave in the last substep.
    DriveOn,
    Advance,
    End,
    // Contacts as they lie in a list of the graph.
    Brief,
    // A whole colour.
    Arrange,
    // Joints or contacts of a colour.
    Prepare,
    Warm,
    Push,
    PushHit,
    Hold,
    HoldHit,
    Bounce,
    Store,
}

const STAGES: [Stage; 15] = [
    Stage::Begin,
    Stage::Drive,
    Stage::DriveOn,
    Stage::Advance,
    Stage::End,
    Stage::Brief,
    Stage::Arrange,
    Stage::Prepare,
    Stage::Warm,
    Stage::Push,
    Stage::PushHit,
    Stage::Hold,
    Stage::HoldHit,
    Stage::Bounce,
    Stage::Store,
];

/// Some things that lie next to each other and are done in one go.
#[derive(Debug, Clone, Copy)]
struct Block {
    of: Of,
    colour: u8,
    start: u32,
    end: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Of {
    Bodies,
    /// Places in one of the lists of a colour.
    Contacts,
    Surfaces,
    /// Everything of a colour.
    Colour,
    Joints,
    /// Eights of Ball, Hinge, or SwingTwist joints.
    WideJoints,
    /// Eights of contacts.
    Heads,
}

/// Appends blocks for `count` things, each of at least `least`, and at most `most` blocks.
fn cut(
    blocks: &mut Vec<Block>,
    of: Of,
    colour: usize,
    count: usize,
    least: usize,
    most: usize,
) -> Range<usize> {
    let first = blocks.len();
    let size = least.max(count.div_ceil(most)).max(1);
    for start in (0..count).step_by(size) {
        blocks.push(Block {
            of,
            colour: colour as u8,
            start: start as u32,
            end: (start + size).min(count) as u32,
        });
    }
    first..blocks.len()
}

/// Everything that the threads of a step share.
struct Run<'a> {
    step: &'a Step,
    graph: &'a Graph,
    awake: &'a [u32],
    bodies: Shared<'a, Body>,
    contacts: Shared<'a, Contact>,
    joints: Shared<'a, Joint>,
    states: Shared<'a, State>,
    weights: Shared<'a, Weight>,
    drives: Shared<'a, Drive>,
    tumbles: Shared<'a, Tumble>,
    before: Shared<'a, Before>,
    places: Shared<'a, u32>,
    briefs: Shared<'a, u32>,
    colours: Shared<'a, wide::Colour>,
    /// What the colours hold, once it is arranged.
    works: Shared<'a, wide::Work<'a>>,
    joint_works: &'a [joints::Work<'a>; OVERFLOW],
    blocks: &'a [Block],
    /// What joints that hold on to the world are given as a body.
    world: Body,
}

impl Run<'_> {
    fn block(&self, stage: Stage, block: usize) {
        let block = self.blocks[block];
        let range = block.start as usize..block.end as usize;
        // SAFETY: the stages come one after another, and in each every block is given to one thread.
        // Blocks of bodies and lists have elements of their own. Those of a colour have joints and
        // contacts of their own, and the graph sees to it that no two of a colour push the same body;
        // others are only read then.
        unsafe {
            match (block.of, stage) {
                (Of::Bodies, _) => self.bodies(stage, range),
                (Of::Contacts | Of::Surfaces, _) => {
                    let colour = &self.graph.colours()[block.colour as usize];
                    let list = if block.of == Of::Contacts {
                        &colour.contacts
                    } else {
                        &colour.surfaces
                    };
                    for &contact in &list[range] {
                        let brief = self.briefs.get_mut(contact as usize);
                        // What touches always has a manifold, so zero is for what is not known.
                        if *brief == 0 {
                            *brief = wide::brief(self.contacts.get(contact as usize));
                        }
                        debug_assert_eq!(
                            *brief << 1,
                            wide::brief(self.contacts.get(contact as usize)) << 1,
                            "the caller knows something else of a contact"
                        );
                    }
                }
                (Of::Colour, _) => {
                    let lists = &self.graph.colours()[block.colour as usize];
                    let briefs = self.briefs.all();
                    self.colours.get_mut(block.colour as usize).arrange(
                        &lists.contacts,
                        &lists.surfaces,
                        briefs,
                    );
                }
                (Of::Joints, _) => {
                    let list = self.joint_works[block.colour as usize].scalar;
                    for &joint in &list[range] {
                        self.joint(stage, joint);
                    }
                }
                (Of::WideJoints, _) => {
                    let work = self.joint_works[block.colour as usize];
                    match stage {
                        Stage::Prepare => joints::prepare(
                            work,
                            range,
                            self.joints.all(),
                            self.bodies.all(),
                            &self.world,
                            self.places.all(),
                            self.states.all(),
                            self.step,
                        ),
                        Stage::Warm => joints::warm(work, range, self.states, self.before),
                        Stage::Push => joints::solve(
                            work,
                            range,
                            self.states,
                            self.before,
                            self.step.per_h,
                            true,
                        ),
                        Stage::PushHit => joints::solve_hit(
                            work,
                            range,
                            self.states,
                            self.before,
                            self.step.per_h,
                            true,
                        ),
                        Stage::Hold => {
                            joints::weigh(work, range.clone(), self.states, self.weights);
                            joints::solve(
                                work,
                                range,
                                self.states,
                                self.before,
                                self.step.per_h,
                                false,
                            );
                        }
                        Stage::HoldHit => joints::solve_hit(
                            work,
                            range,
                            self.states,
                            self.before,
                            self.step.per_h,
                            false,
                        ),
                        Stage::Store => joints::store(work, range, self.joints),
                        _ => {}
                    }
                }
                (Of::Heads, _) => {
                    let work = *self.works.get(block.colour as usize);
                    let weights = self.weights.all();
                    let (states, step) = (self.states, self.step);
                    match stage {
                        Stage::Prepare => {
                            let bodies = Bodies {
                                states: self.states.all(),
                                weights,
                                tumbles: self.tumbles.all(),
                                places: self.places.all(),
                            };
                            wide::prepare(work, range, self.contacts, &bodies, states, step);
                        }
                        Stage::Warm => wide::warm(work, range, states, weights),
                        Stage::Push => wide::push(work, range, states, weights, step),
                        Stage::Hold => wide::hold(work, range, states, weights, step),
                        Stage::Bounce => wide::bounce(work, range, states, weights, step),
                        Stage::Store => wide::store(work, range, self.contacts),
                        _ => {}
                    }
                }
            }
        }
    }

    /// # Safety
    /// Nobody else has these bodies.
    unsafe fn bodies(&self, stage: Stage, range: Range<usize>) {
        let (start, len) = (range.start, range.len());
        // SAFETY: the awake are all different, so what the caller promises holds for all arrays.
        unsafe {
            let states = self.states.part(start, len);
            match stage {
                Stage::Begin => {
                    for (place, state) in range.zip(states) {
                        self.fetch_body(place + 4);
                        let index = self.awake[place] as usize;
                        let body = self.bodies.get(index);
                        let new = moves::begin(body, self.step);
                        *state = new.0;
                        *self.weights.get_mut(place) = new.1;
                        *self.drives.get_mut(place) = new.2;
                        if state.flags & (flag::GYROSCOPIC | flag::ROUND) != 0 {
                            *self.tumbles.get_mut(place) = Tumble::of(body);
                        }
                        *self.places.get_mut(index) = place as u32;
                    }
                }
                Stage::Drive | Stage::DriveOn => many::drive(
                    states,
                    self.drives.part(start, len),
                    self.tumbles.part(start, len),
                    self.before.part(start, len),
                    self.step,
                    stage == Stage::DriveOn,
                ),
                Stage::Advance => {
                    let (tumbles, before) =
                        (self.tumbles.part(start, len), self.before.part(start, len));
                    let in_heap = |i: usize| self.in_heap(self.awake[start + i]);
                    if many::advance(states, tumbles, before, self.step, &in_heap) {
                        let all = range.zip(states).zip(before).zip(tumbles);
                        for (((place, state), before), tumble) in all {
                            if state.flags & flag::AFRESH != 0 {
                                let weight = self.weights.get_mut(place);
                                let body = self.bodies.get(self.awake[place] as usize);
                                let before = [&mut before.velocity, &mut before.spin];
                                moves::renew(state, weight, before, body, tumble.axle, self.step);
                            }
                        }
                    }
                }
                Stage::End => {
                    for (place, state) in range.zip(states) {
                        self.fetch_body(place + 4);
                        let index = self.awake[place] as usize;
                        moves::end(self.bodies.get_mut(index), state, self.step);
                        *self.places.get_mut(index) = NONE;
                    }
                }
                _ => {}
            }
        }
    }

    /// Whether a body touches something that can be pushed and is held by others.
    fn in_heap(&self, index: u32) -> bool {
        // SAFETY: only [`Stage::Begin`] and [`Stage::End`] change what is read of a body here, and only
        // [`Stage::Store`] a contact.
        let solid = |body: u32| unsafe {
            let contacts = self.bodies.get(body as usize).contacts.iter();
            let contacts = contacts.map(|&c| self.contacts.get(c as usize));
            contacts.filter(|c| c.is_solid())
        };
        solid(index).any(|contact| {
            let other = contact.bodies[usize::from(contact.bodies[0] == index)];
            let fixed = contact.flags & contact_flag::FIXED != 0;
            !fixed && solid(other).nth(HEAP - 1).is_some()
        })
    }

    /// Asks for a body that is needed soon.
    #[inline(always)]
    fn fetch_body(&self, place: usize) {
        if let Some(&index) = self.awake.get(place) {
            // SAFETY: the awake are bodies. Of this one only the address is used.
            fetch(unsafe { self.bodies.get(index as usize) }, 0..BODY_LINES);
        }
    }

    /// # Safety
    /// Nobody else has the joint or its bodies, unless these cannot be pushed.
    unsafe fn joint(&self, stage: Stage, index: u32) {
        // SAFETY: the caller promises it for what is pushed. The rest is only read.
        unsafe {
            let joint = self.joints.get_mut(index as usize);
            if stage == Stage::Prepare {
                let [a, b] = joint.bodies.map(|body| {
                    if body == NONE {
                        &self.world
                    } else {
                        self.bodies.get(body as usize)
                    }
                });
                joint.prepare(a, b, self.step);
                return;
            }
            let places = joint.bodies.map(|body| {
                if body == NONE {
                    NONE
                } else {
                    *self.places.get(body as usize)
                }
            });
            let still = self.states.len() - 1;
            let old = places.map(|p| *self.states.get((p as usize).min(still)));
            let hit_only = matches!(stage, Stage::PushHit | Stage::HoldHit);
            if hit_only && ((old[0].flags | old[1].flags) & HIT) == 0 {
                return;
            }
            let [mut a, mut b] = old;
            match stage {
                Stage::Warm => joint.warm(&mut a, &mut b),
                Stage::Push | Stage::PushHit => joint.solve(&mut a, &mut b, self.step, true),
                Stage::Hold => {
                    if (a.flags | b.flags) & flag::AFRESH != 0 {
                        let places = places.map(|place| place as usize);
                        let now = joints::inertia_now([&a, &b], places, self.weights);
                        joint.weigh(&a, &b, now);
                    }
                    joint.solve(&mut a, &mut b, self.step, false);
                }
                Stage::HoldHit => joint.solve(&mut a, &mut b, self.step, false),
                _ => return,
            }
            for ((place, new), old) in places.into_iter().zip([a, b]).zip(old) {
                if new.flags & flag::DYNAMIC != 0 {
                    let state = self.states.get_mut(place as usize);
                    state.velocity = new.velocity;
                    state.spin = new.spin;
                    if hit_only {
                        state.flags |= HIT;
                    }
                    // A joint has a warm start of its own, so this is not from contacts.
                    let before = self.before.get_mut(place as usize);
                    before.velocity += new.velocity - old.velocity;
                    before.spin += new.spin - old.spin;
                }
            }
        }
    }
}

/// What a body is long.
const BODY_LINES: usize = size_of::<Body>().div_ceil(64);

/// Asks for some lines, of 64 bytes, of what is needed soon.
#[inline(always)]
fn fetch<T>(thing: &T, lines: Range<usize>) {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
        let start: *const i8 = std::ptr::from_ref(thing).cast();
        for line in lines {
            // SAFETY: SSE belongs to x86-64, and asking for memory in advance does nothing else.
            unsafe { _mm_prefetch::<_MM_HINT_T0>(start.wrapping_add(64 * line)) };
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = thing;
}

/// Makes a list as long as `len`, whatever is in it.
fn resize<T: Clone + Default>(list: &mut Vec<T>, len: usize) {
    list.resize(len, T::default());
}

/// Where the blocks of each kind are.
#[derive(Default)]
struct Plan {
    bodies: Range<usize>,
    lists: Range<usize>,
    colours: Range<usize>,
    /// Joints and contacts of all colours, one colour after the other…
    all: Range<usize>,
    /// …and of each that has any, those of its joints and all of them.
    each: [(Range<usize>, Range<usize>); OVERFLOW],
    used: usize,
}

/// Moves the awake bodies through one step.
///
/// It leaves new velocities, centres, poses and inertias in the bodies, where they were before in
/// `last_centre` and `last_turn`, and what was pushed in the contacts and joints. Forces and torques
/// are used up. Boxes, sweeping and sleep are left to the world.
///
/// The result does not depend on how many threads the pool has.
pub fn solve(solving: Solving) {
    let Solving {
        step,
        pool,
        bodies,
        awake,
        resting,
        contacts,
        joints,
        graph,
        scratch,
    } = solving;
    if awake.is_empty() || step.h <= 0.0 {
        scratch.briefs.clear();
        return;
    }
    let Scratch {
        states,
        weights,
        drives,
        tumbles,
        before,
        places,
        briefs,
        colours,
        joint_groups,
        overflow,
        blocks,
        marks,
        times,
    } = scratch;
    *times = Times::default();
    let clock = Clock(Instant::now());
    let count = awake.len();
    let still = count + resting.len();
    states.resize(still + 1, State::STILL);
    states[still] = State::STILL;
    resize(weights, still + 1);
    weights[still] = Weight::default();
    resize(drives, count);
    resize(tumbles, count);
    resize(before, count);
    places.resize(places.len().max(bodies.len()), NONE);
    for (place, &index) in (count..).zip(resting) {
        let (mut state, mut weight, _) = moves::begin(&bodies[index as usize], step);
        // Nobody writes what is not dynamic, and what stays does not spin.
        state.flags &= !(flag::DYNAMIC | flag::ROUND);
        weight.flags &= !(flag::DYNAMIC | flag::ROUND);
        (states[place], weights[place]) = (state, weight);
        places[index as usize] = place as u32;
    }
    resize(briefs, contacts.len());
    colours.resize_with(OVERFLOW, wide::Colour::default);
    joint_groups.sync(graph, joints, bodies);

    let work: usize = count
        + (graph.colours().iter())
            .map(|c| c.contacts.len() + 4 * c.surfaces.len() + 4 * c.joints.len())
            .sum::<usize>();
    // Waking others takes longer than doing so little.
    let helpers = if work < LEAST_SHARED {
        0
    } else {
        (pool.size() - 1).min(MOST_HELPERS)
    };
    let most = BLOCKS_EACH * (helpers + 1);
    blocks.clear();
    let mut plan = Plan {
        bodies: cut(blocks, Of::Bodies, 0, count, 32, most),
        ..Plan::default()
    };
    let start = blocks.len();
    for (i, colour) in graph.colours()[..OVERFLOW].iter().enumerate() {
        cut(blocks, Of::Contacts, i, colour.contacts.len(), 64, most);
        cut(blocks, Of::Surfaces, i, colour.surfaces.len(), 32, most);
    }
    plan.lists = start..blocks.len();
    let start = blocks.len();
    for (i, colour) in graph.colours()[..OVERFLOW].iter().enumerate() {
        if !colour.is_empty() {
            cut(blocks, Of::Colour, i, 1, 1, 1);
        }
    }
    plan.colours = start..blocks.len();
    let start = blocks.len();
    for (i, colour) in graph.colours()[..OVERFLOW].iter().enumerate() {
        if !colour.is_empty() {
            let j_start = blocks.len();
            cut(blocks, Of::Joints, i, joint_groups.scalar_len(i), 4, most);
            cut(blocks, Of::WideJoints, i, joint_groups.wide_len(i), 2, most);
            let j_end = blocks.len();
            let heads = wide::heads(&colour.contacts, &colour.surfaces);
            let heads = cut(blocks, Of::Heads, i, heads, 4, most);
            plan.each[plan.used] = (j_start..j_end, j_start..heads.end);
            plan.used += 1;
        }
    }
    plan.all = start..blocks.len();
    marks.resize_with(marks.len().max(blocks.len()), Mark::default);

    let mut works = [wide::Work::default(); OVERFLOW];
    let joint_works = joint_groups.works();
    let run = Run {
        step,
        graph,
        awake,
        bodies: Shared::new(bodies),
        contacts: Shared::new(contacts),
        joints: Shared::new(joints),
        states: Shared::new(states),
        weights: Shared::new(weights),
        drives: Shared::new(drives),
        tumbles: Shared::new(tumbles),
        before: Shared::new(before),
        places: Shared::new(places),
        briefs: Shared::new(briefs),
        colours: Shared::new(colours),
        works: Shared::new(&mut works),
        joint_works: &joint_works,
        blocks,
        world: world_body(),
    };
    let work = |kind: u8, block: usize| run.block(STAGES[kind as usize], block);
    team::together(pool, helpers, marks, &work, |lead| {
        go(lead, &run, &plan, overflow, clock, times);
    });
    for &index in resting {
        places[index as usize] = NONE;
    }
    briefs.clear();
}

/// Fewer bodies, contacts and joints than this are solved by the thread that asks.
const LEAST_SHARED: usize = 256;
/// More threads than this only wait for each other.
const MOST_HELPERS: usize = 31;
/// Blocks for each thread, so that who is done early finds something to take over.
const BLOCKS_EACH: usize = 4;

/// The stages of a step in their order. The overflow is solved by this thread between them, before
/// the colours, so that everything else has the last word.
fn go(
    lead: &mut Lead,
    run: &Run,
    plan: &Plan,
    overflow: &mut Plain,
    mut clock: Clock,
    times: &mut Times,
) {
    let step = run.step;
    let mut stage = |stage: Stage, blocks: &Range<usize>| lead.stage(stage as u8, blocks.clone());
    let last = &run.graph.colours()[OVERFLOW];
    let joints = |stage: Stage| {
        for &joint in &last.joints {
            // SAFETY: this thread is the only one that does something between the stages.
            unsafe { run.joint(stage, joint) };
        }
    };
    let colours = || plan.each[..plan.used].iter();

    stage(Stage::Begin, &plan.bodies);
    clock.lap(&mut times.begin);
    stage(Stage::Brief, &plan.lists);
    stage(Stage::Arrange, &plan.colours);
    // SAFETY: this thread is the only one that does something between the stages.
    let (arranged, works) = unsafe {
        let colours = run.colours.part(0, OVERFLOW);
        (colours, run.works.part(0, OVERFLOW))
    };
    let mut bounces = false;
    for (work, colour) in works.iter_mut().zip(arranged) {
        bounces |= colour.bounces();
        *work = colour.work();
    }
    clock.lap(&mut times.arrange);
    stage(Stage::Prepare, &plan.all);
    joints(Stage::Prepare);
    let which = last.contacts.iter().chain(&last.surfaces).copied();
    // SAFETY: as above, here and below.
    bounces |= unsafe {
        let bodies = Bodies {
            states: run.states.all(),
            weights: run.weights.all(),
            tumbles: run.tumbles.all(),
            places: run.places.all(),
        };
        overflow.prepare(which, run.contacts.all(), &bodies, step)
    };
    clock.lap(&mut times.prepare);
    // SAFETY: as above. It is only used between the stages.
    let states = || unsafe { run.states.part(0, run.states.len()) };

    let has_joints = !last.joints.is_empty() || colours().any(|(joints, _)| !joints.is_empty());

    for substep in 0..step.substeps {
        if substep == 0 {
            stage(Stage::Drive, &plan.bodies);
            joints(Stage::Warm);
            overflow.warm(states());
            colours().for_each(|(_, all)| stage(Stage::Warm, all));
        } else {
            stage(Stage::DriveOn, &plan.bodies);
            joints(Stage::Warm);
            colours().for_each(|(joints, _)| stage(Stage::Warm, joints));
        }
        clock.lap(&mut times.drive);
        joints(Stage::Push);
        overflow.push(states(), step);
        colours().for_each(|(_, all)| stage(Stage::Push, all));
        // Extra joint passes only for jointed bodies that took a hard contact impact in this
        // substep (zero cost when calm or in free fall). Each pass propagates `HIT` to neighbours
        // so the impulse reaches across a limb and heavy torso before bodies move.
        let mut any_hit = false;
        if has_joints {
            // SAFETY: this thread is the only one running between stages.
            let (awake_states, awake_before) = unsafe {
                (
                    run.states.part(0, run.awake.len()),
                    run.before.part(0, run.awake.len()),
                )
            };
            for (s, b) in awake_states.iter_mut().zip(awake_before) {
                if s.flags & flag::JOINTED != 0 {
                    if (s.velocity - b.velocity).length_sq() > HARD_HIT_SQ {
                        s.flags |= HIT;
                        any_hit = true;
                    } else {
                        s.flags &= !HIT;
                    }
                }
            }
            if any_hit {
                for _ in 0..HIT_PUSH_ROUNDS {
                    joints(Stage::PushHit);
                    colours().for_each(|(joints, _)| stage(Stage::PushHit, joints));
                }
            }
        }
        clock.lap(&mut times.push);
        stage(Stage::Advance, &plan.bodies);
        clock.lap(&mut times.advance);
        joints(Stage::Hold);
        // SAFETY: as above.
        overflow.hold(states(), unsafe { run.weights.all() }, step);
        colours().for_each(|(_, all)| stage(Stage::Hold, all));
        if any_hit {
            joints(Stage::HoldHit);
            colours().for_each(|(joints, _)| stage(Stage::HoldHit, joints));
        }
        clock.lap(&mut times.hold);
    }
    if bounces {
        for _ in 0..BOUNCE_ROUNDS {
            overflow.bounce(states(), step);
            colours().for_each(|(_, all)| stage(Stage::Bounce, all));
        }
    }
    clock.lap(&mut times.bounce);
    stage(Stage::Store, &plan.all);
    // SAFETY: as above.
    overflow.store(unsafe { run.contacts.part(0, run.contacts.len()) });
    clock.lap(&mut times.store);
    stage(Stage::End, &plan.bodies);
    clock.lap(&mut times.end);
}
