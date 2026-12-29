//! The threads that compute, for the whole program.
//!
//! - [`Pool::shared`] is for whatever a frame waits for: physics, navigation, minds, and every tool
//!   that computes while somebody looks on.
//! - [`Pool::beside`] is small and for what may take longer than a frame while a game runs, such as
//!   unpacking pictures. A thread that waits in Rayon does whatever else its pool has to do, so a
//!   frame must not share one with long jobs.
//!
//! Neither is for waiting: files, the network, devices and other programs have threads of their own.
//! Those for loading begin with [`spawn_beside`], and what they compute then goes to the second pool
//! by itself.
//!
//! Results never depend on the number of threads. Items are independent, results come in the order
//! of the items, and whoever adds numbers up does so in that order or in parts of a fixed size.
//!
//! Games call [`for_frames`] first of all, which leaves the shared pool fewer threads.
//! `FORGE_THREADS=4` sets the size of the shared pool, for measuring.

mod graph;
mod later;
mod pool;

pub use graph::{GraphBuildError, TaskGraph, TaskId, TaskOutcome};
pub use later::Later;
pub use pool::{Pool, Scope, each, for_frames, is_beside, scope, spawn_beside};
/// Parallel iterators, for inside of [`Pool::run`].
pub use rayon::prelude;
