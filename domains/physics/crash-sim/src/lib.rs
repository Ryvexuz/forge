//! Thin ADR 0005 physics facade over `crash-sim-core` and `crash-sim-io`, with a solver whose crushed
//! beams keep their force and with debris on our own engine, `platform/bodies`.

pub mod debris;
pub mod sim_compat;
pub mod solver_plateau;

pub use crash_sim_core::{
    analysis, broadphase, cad, car_contact, collide, cora, multi_car, physics, pulse, race_hash,
    reference, runner, settle, sim, solver, solver_implicit, solver_m5, sparse, statehash,
    structural, structural_shell, thin_shell, tune, vec3, vehicle, Sim,
};
pub use crash_sim_io::{
    diagnostic, format, gltf_export, input, lsdyna, mesh, pipeline, replay, sculpt, skin, studio,
    trajectory,
};

pub use crash_sim_core::sim::{
    split_events_text, Beam, BreakEvent, Config, Cut, DebrisChunk, DebrisFragment, FractureEvent,
    FractureKind, Sample, SplitEvent, Weld,
};
pub use crash_sim_core::{
    damped_step_error, events_text, fracture_events_text, max_stable_step,
    physics::{max_strain_unbroken, YIELD_EPS},
    run, run_body_checked_with_contact, run_body_report, run_checked,
    run_checked_with_contact, stable_step_limit, stable_step_limit_with_cause, step_count, to_csv,
    to_csv_with_broken, Binding, Body, Plane, Report, BEAM_DAMPING, BEAM_STIFFNESS, CSV_HEADER,
    CSV_HEADER_BROKEN, FRICTION_RATE, GRAVITY, MAX_STRAIN_LIMIT, MIN_DT, NODE_MASS, RESTITUTION,
    REST_SPEED, STIFFEST_MODE_EIGENVALUE, TILT_DEG,
};

pub use sim_compat::world;
pub use world::{Action, Backend, Observation, World};
