//! Our own rigid-body engine. `DESIGN.md` says how it is put together and what comes from whom.
//!
//! Parts that read and write bodies from several threads, and the vector instructions, need
//! `unsafe`; it lives in [`simd`], [`shared`] and the solver, and nowhere else.

pub mod axle;
mod bits;
// Tests in here and in `tests/` share the scenes of the benchmark, which say `bodies`.
#[cfg(test)]
extern crate self as bodies;

pub mod body;
pub mod broad;
pub mod cast;
pub mod collide;
pub mod collider;
pub mod contact;
mod depth;
pub mod distance;
mod eights;
pub mod events;
pub mod graph;
mod hidden;
pub mod hull;
pub mod island;
pub mod joint;
mod known;
pub mod manifold;
pub mod math;
pub mod query;
pub mod refresh;
pub mod round;
pub mod shape;
pub mod shared;
pub mod simd;
pub mod solver;
pub mod step;
pub mod surface;
pub mod sweep;
pub mod team;
pub mod tree;
pub mod tuning;
pub mod world;

/// No body, contact, collider, island…: indices are `u32`, and this one is never used.
pub const NONE: u32 = u32::MAX;
