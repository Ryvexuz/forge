//! All tests of whole worlds in one program: they share six threads, and a long one does not keep the others
//! waiting. Only `memory.rs` has to be alone.

#[path = "../common/bench.rs"]
mod bench;
#[path = "../common/mod.rs"]
mod common;
#[path = "../common/fuzz.rs"]
mod fuzz_play;
#[path = "../common/soak.rs"]
mod soak;

mod alone;
mod calm;
mod change;
mod fuzz;
mod ghosts;
mod hanging;
mod heaps;
mod joints;
mod jumps;
mod limbs;
mod motors;
mod placed;
mod pulled;
mod rolling;
mod scenes;
mod sinking;
mod sizes;
mod spin;
mod stones;
mod structures;
mod surfaces;
mod thin;
mod together;
mod whole;
mod world;
