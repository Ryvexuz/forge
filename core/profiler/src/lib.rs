//! Shows live where the time of a frame goes, with [Tracy](https://github.com/wolfpld/tracy).
//!
//! ```
//! fn step(bodies: &[f32]) {
//!     profiler::zone!("physics");
//!     profiler::plot!("bodies", bodies.len());
//!     // Until the end of the block.
//! }
//! # step(&[1.0]);
//! ```
//!
//! Without the feature `tracy` the macros stand for nothing at all, and the functions are empty.
//! See `docs/PROFILING.md` for how to use it.

#[cfg(feature = "tracy")]
mod on;
#[cfg(feature = "tracy")]
pub use on::*;

#[cfg(not(feature = "tracy"))]
mod off;
#[cfg(not(feature = "tracy"))]
pub use off::*;

/// What a pass of the GPU was for, and its beginning and end in ticks of the GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuPass {
    pub name: &'static str,
    pub begin: u64,
    pub end: u64,
}
