//! Broadsword Node 3.4 Destruction (`destruction`).
//!
//! Strict Rust `std`-only 3D convex Voronoi fracture, exact polyhedral mass/inertia integration,
//! transactional debris handoff, weld/bolt threshold breaking, and deterministic chunk settling.

pub mod config;
pub mod convex_plane_slice;
pub mod fragment_distribution;
pub mod griffith_fracture;
pub mod handoff;
pub mod impact_impulse;
pub mod joints;
pub mod mass_props;
pub mod quickhull;
pub mod settle;
pub mod support_graph;
pub mod voronoi;
