//! Simulation, studies and terrain: one program, so the Studio is linked into it once.

#[path = "../child_test/mod.rs"]
mod child_test;
#[path = "../agent_protocol/client.rs"]
pub mod client;
#[path = "../../src/live_adapters/geo_terrain.rs"]
pub mod geo_terrain;
#[path = "../scratch/mod.rs"]
mod scratch;

mod analysis_journeys;
mod analysis_worker;
mod beam_evidence;
mod control_sim_bridge;
mod destruction_fracture_bridge;
mod fem_equilibrium;
mod fem_publication;
mod fem_viewport;
mod fluid_rollback;
mod fluid_sim_bridge;
mod fracture_rollback;
mod geo_real_e2e;
mod geo_reference_identity;
mod geo_restore_after_publish;
mod geo_terrain_bridge;
mod gis_cam_bridge;
mod high_elevation_edit;
mod io_rollback;
mod mesh_study_identity;
mod motor_panel;
mod msh_study;
mod physics_sandbox_bridge;
mod preset_extent;
mod sim_analysis_roundtrip;
mod sim_case_publication;
mod sim_field_bridge;
mod sim_matrix_sweep_bridge;
mod sim_notebook;
mod sim_notebook_guards;
mod sim_suite_e2e;
mod study_cam;
mod study_edit_jobs;
mod study_panel;
mod study_rollback;
