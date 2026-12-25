//! CAD, CAM, boards and engineering projects: one program, so the Studio is linked into it once.

#[path = "../child_test/mod.rs"]
mod child_test;
#[path = "../agent_protocol/client.rs"]
pub mod client;
#[path = "../scratch/mod.rs"]
mod scratch;

mod board_output_identity;
mod board_route_atomic;
mod board_shortcuts;
mod cad_assembly_bom_bridge;
mod cad_authored_export;
mod cad_authoring;
mod cad_export_persistence;
mod cad_fem_bridge;
mod cad_fem_game_roundtrip;
mod cad_pre_gap09_golden_parity;
mod cad_single_truth;
mod cad_sketch_cam_bridge;
mod cad_voxel_comparison;
mod cam_source_identity;
mod crash_cad;
mod eda_authoring;
mod eda_board_e2e;
mod eda_board_roundtrip;
mod eda_cad_thermal_bridge;
mod eda_project;
mod engineering_history_focus;
mod engineering_production;
mod engineering_project;
mod engineering_roundtrip;
mod engineering_source_status;
mod part_identity;
mod pcb_rollback;
