//! The solver: finds the pushes that keep bodies apart, at rest and together. Follows Box3D's
//! `solver.c` and `contact_solver.c` (MIT, © Erin Catto).
//!
//! A step is cut into substeps. In each, contacts and joints are first pushed like stiff springs that
//! also correct what is wrong already, then bodies move, then the same is solved once more without
//! correcting, so that the correction leaves no speed behind.

mod moves;
mod plain;
mod sym;
#[cfg(test)]
mod tests;

use threads::Pool;

use crate::NONE;
use crate::body::{Body, State};
use crate::contact::Contact;
use crate::graph::Graph;
use crate::step::Step;
use crate::tuning::{COLOURS, SLOP, SURFACE_REST};
use moves::Drive;
pub(crate) use moves::free_to_turn;
use plain::Plain;
use sym::Sym;

/// A body that was stopped on its way in stands this far off what stopped it, so that it is held but
/// not pushed back…
const STOPPED_GAP: f32 = 0.01 * SLOP;
/// …unless it overlaps by more than this already.
const STOPPED_FROM: f32 = -SURFACE_REST - SLOP;
/// How much a point that is far away still counts for the middle of friction. Not zero, so that there
/// always is one.
const LEAST_WEIGHT: f32 = 1e-10;
/// How often bounces are gone through, so that they reach through stacks.
const BOUNCE_ROUNDS: usize = 2;

/// All that a step needs.
pub struct Solving<'a> {
    pub step: &'a Step,
    pub pool: &'a Pool,
    pub bodies: &'a mut [Body],
    /// Indices of bodies; [`Body::awake`] is the place in here.
    pub awake: &'a [u32],
    pub contacts: &'a mut [Contact],
    /// Has every contact and joint that is to be solved.
    pub graph: &'a Graph,
    pub scratch: &'a mut Scratch,
}

/// What pushing a body does to it. Kept beside the states because the many contacts of a body share
/// it and it stays the same through the step.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[repr(C)]
struct Weight {
    inverse_inertia: Sym,
    inverse_mass: f32,
    flags: u32,
}

/// What the solver keeps between steps, so that it does not ask for memory in each.
#[derive(Debug, Default)]
pub struct Scratch {
    states: Vec<State>,
    weights: Vec<Weight>,
    drives: Vec<Drive>,
    /// Places among the awake, by the index of the body. [`NONE`] outside of a step.
    places: Vec<u32>,
    colours: Vec<Plain>,
}

/// The bodies for those that prepare contacts.
struct Bodies<'a> {
    states: &'a [State],
    weights: &'a [Weight],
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

/// Moves the awake bodies through one step.
///
/// It leaves new velocities, centres, poses and inertias in the bodies, where they were before in
/// `last_centre` and `last_turn`, and what was pushed in the contacts. Forces and torques are used
/// up. Boxes, sweeping and sleep are left to the world.
pub fn solve(solving: Solving) {
    let Solving {
        step,
        pool: _,
        bodies,
        awake,
        contacts,
        graph,
        scratch,
    } = solving;
    if awake.is_empty() || step.h <= 0.0 {
        return;
    }
    let Scratch {
        states,
        weights,
        drives,
        places,
        colours,
    } = scratch;
    states.clear();
    weights.clear();
    drives.clear();
    places.resize(places.len().max(bodies.len()), NONE);
    for (place, &body) in awake.iter().enumerate() {
        let (state, weight, drive) = moves::begin(&bodies[body as usize], step);
        states.push(state);
        weights.push(weight);
        drives.push(drive);
        places[body as usize] = place as u32;
    }
    colours.resize_with(COLOURS, Plain::default);

    let known = Bodies {
        states,
        weights,
        places,
    };
    let mut bounces = false;
    // The overflow is solved first, so everything else has the last word.
    let order = || (0..COLOURS).map(|i| (i + COLOURS - 1) % COLOURS);
    for i in order() {
        let from = &graph.colours()[i];
        let which = from.contacts.iter().chain(&from.surfaces).copied();
        bounces |= colours[i].prepare(which, contacts, &known, step);
    }

    let most_spin = moves::most_spin(step);
    for _ in 0..step.substeps {
        for (place, state) in states.iter_mut().enumerate() {
            moves::drive(state, &drives[place]);
            if state.flags & crate::body::flag::GYROSCOPIC != 0 {
                let body = &bodies[awake[place] as usize];
                moves::gyroscope(state, body.pose.turn, &body.local_inertia, step.h);
            }
        }
        for i in order() {
            colours[i].warm(states);
        }
        for i in order() {
            colours[i].push(states, step);
        }
        for state in states.iter_mut() {
            moves::advance(state, step, most_spin);
        }
        for i in order() {
            colours[i].hold(states, step);
        }
    }
    if bounces {
        for _ in 0..BOUNCE_ROUNDS {
            for i in order() {
                colours[i].bounce(states, step);
            }
        }
    }
    for colour in colours.iter() {
        colour.store(contacts);
    }
    for (state, &body) in states.iter().zip(awake) {
        moves::end(&mut bodies[body as usize], state);
        places[body as usize] = NONE;
    }
}
