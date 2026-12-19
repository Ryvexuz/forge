//! Pure physics solvers, vehicle dynamics, contact, structural/thin-shell FEA,
//! CORA/pulse evaluation, and analytical crash-rail fold mechanics (`domains/physics/crash-sim-core`).

pub mod analysis;
pub mod broadphase;
pub mod cad;
pub mod car_contact;
pub mod collide;
pub mod cora;
pub mod drive_input;
pub mod injury;
pub mod ls_deck;
pub mod model;
pub mod multi_car;
pub mod physics;
pub mod pulse;
pub mod race_hash;
pub mod reference;
pub mod runner;
pub mod settle;
pub mod sim;
pub mod solver;
pub mod solver_implicit;
pub mod solver_m5;
pub mod sparse;
pub mod statehash;
pub mod structural;
pub mod structural_shell;
pub mod thin_shell;
pub mod tune;
pub mod vec3;
pub mod vehicle;
pub mod world;

pub use collide::Plane;
pub use model::Body;
pub use physics::{
    damped_step_error, max_stable_step, stable_step_limit, stable_step_limit_with_cause, Binding,
    BEAM_DAMPING, BEAM_STIFFNESS, FRICTION_RATE, GRAVITY, MAX_STRAIN_LIMIT, NODE_MASS,
    RESTITUTION, REST_SPEED, STIFFEST_MODE_EIGENVALUE, TILT_DEG, YIELD_EPS,
};
pub use runner::{
    events_text, fracture_events_text, run, run_body_checked_with_contact, run_body_report,
    run_checked, run_checked_with_contact, step_count, to_csv, to_csv_with_broken, Report,
    CSV_HEADER, CSV_HEADER_BROKEN, MIN_DT,
};
pub use sim::{
    split_events_text, Beam, BreakEvent, Config, Cut, DebrisChunk, DebrisFragment, FractureEvent,
    FractureKind, Sample, Sim, SplitEvent, Weld,
};
pub use solver::{Solver, State, SymplecticEuler};
pub use vec3::Vec3;
pub use world::{Action, Backend, Observation, World};
