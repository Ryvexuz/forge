//! Starter crash sim: a cube of 8 nodes and 28 beams falling onto a ground plane.
//!
//! The default cube is symplectic Euler and stays byte-identical. `--solver rapier` steps
//! the same nodes and beams with Rapier's soft-body solver (Parry contact, Coulomb friction,
//! plastic edge rest lengths).

pub mod agent;
pub mod ai;
pub mod ai_params;
pub mod analysis;
pub mod broadphase;
pub mod cad;
pub mod car_contact;
pub mod collide;
pub mod cora;
pub mod diagnostic;
pub mod format;
pub mod gltf_export;
pub mod input;
pub mod lsdyna;
pub mod menu;
pub mod mesh;
pub mod multi_car;
pub mod net;
mod physics;
pub mod pipeline;
pub mod pulse;
pub mod race;
pub mod race_hash;
pub mod reference;
pub mod replay;
mod runner;
pub mod save;
pub mod sculpt;
pub mod settings;
pub mod settle;
pub mod shell;
mod sim;
pub mod skin;
pub mod solver;
pub mod solver_implicit;
pub mod solver_m5;
pub mod solver_rapier;
pub mod sparse;
pub mod speed_profile;
pub mod statehash;
pub mod structural;
pub mod structural_shell;
pub mod studio;
pub mod thin_shell;
pub mod track;
pub mod track_mesh;
pub mod trajectory;
pub mod tune;
pub mod vec3;
pub mod vehicle;
pub mod world;

pub use format::{Body, ParseError};
pub use physics::*;
pub use runner::*;
pub use sim::{
    split_events_text, Beam, BreakEvent, Config, Cut, DebrisChunk, DebrisFragment, FractureEvent,
    FractureKind, Sample, Sim, SplitEvent, Weld,
};

pub(crate) use collide::Plane;
pub(crate) use physics::clearly_within;
pub(crate) use solver::{Solver, State, SymplecticEuler};
pub(crate) use vec3::Vec3;
