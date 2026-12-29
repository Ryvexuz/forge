//! The same as `on.rs`, and nothing of it does anything.

use crate::GpuPass;

/// Measures until the end of the block.
#[macro_export]
macro_rules! zone {
    ($name:literal) => {};
}

/// Begins to measure something that ends with [`Zone::end`].
#[macro_export]
macro_rules! open {
    ($name:literal) => {
        $crate::Zone
    };
}

/// Draws a number over time.
#[macro_export]
macro_rules! plot {
    ($name:literal, $value:expr) => {};
}

/// In a program, outside of all functions: follows what memory it takes.
#[macro_export]
macro_rules! follow_memory {
    () => {};
}

pub struct Zone;

impl Zone {
    #[inline(always)]
    pub fn end(self) {}
}

/// A picture is done.
#[inline(always)]
pub fn frame() {}

/// A step of the game is done.
#[inline(always)]
pub fn step() {}

/// Begins to add up from nothing.
#[inline(always)]
pub fn begin() {}

/// What each zone took since [`begin`], divided by `parts`. Only with the feature `sums`.
#[inline(always)]
pub fn summed(_: usize) -> Option<String> {
    None
}

/// Shows what a GPU does.
#[derive(Default)]
pub struct Gpu(());

impl Gpu {
    /// See the other one.
    #[inline(always)]
    pub fn follow<Ask: FnMut() -> Option<u64>>(
        &mut self,
        _: &'static str,
        _: f32,
        _: impl FnOnce() -> Ask,
    ) {
    }

    #[inline(always)]
    pub fn show(&mut self, _: impl FnOnce() -> Vec<GpuPass>) {}
}
