//! Games, levels and racing: one program, so the Studio is linked into it once.

#[path = "../child_test/mod.rs"]
mod child_test;
#[path = "../run_tmp/mod.rs"]
mod run_tmp;
#[path = "../scratch/mod.rs"]
mod scratch;
#[path = "../workspace_bin/mod.rs"]
mod workspace_bin;

mod ai_params;
mod ai_race;
mod ai_race_save_guard;
mod contact_position_follow_lockstep;
mod crash_io_bridge;
mod crash_race_bridge;
mod crash_telemetry_bridge;
mod derby;
mod game_bundle_bridge;
mod game_journey_matrix;
mod grid_slot;
mod habit_art_budget;
mod habit_authoring_e2e;
mod habit_brief;
mod habit_editor;
mod habit_history;
mod heat;
mod level_adoption;
mod level_save_identity;
mod lockstep_race;
mod net_reference;
mod oval_pinch;
mod pass;
mod pre_follow_capture;
mod pre_follow_snapshots;
mod race_cli_evidence;
mod race_core;
mod race_lap_stats;
mod race_near;
mod race_rollback;
mod sprint;
mod study_level;
mod telemetry_rollback;
mod timed_lap;
mod track_mesh;
mod two_car_penetration;
mod two_car_sweep;
mod two_player;
