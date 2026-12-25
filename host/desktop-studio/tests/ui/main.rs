//! The window, shell and panels: one program, so the Studio is linked into it once.

// The included sources name these through `crate::`.
use desktop_studio::background_jobs;

#[path = "../../src/asset_merge.rs"]
mod asset_merge;
#[path = "../../src/bridge_jobs.rs"]
mod bridge_jobs_source;
#[path = "../child_test/mod.rs"]
mod child_test;
#[path = "../run_tmp/mod.rs"]
mod run_tmp;
#[path = "../scratch/mod.rs"]
mod scratch;

mod authoring_ui_e2e;
mod bridge_jobs;
mod browser_stale_listing;
mod close_prompt;
mod command_palette;
mod file_browser;
mod job_load_journey;
mod job_phase_accounting;
mod jobs_panel;
mod pen_input;
mod shell;
mod shell_appearance;
mod shell_context;
mod shell_input_matrix;
mod shell_rebind_errors;
mod shell_responsive;
mod studio_reach_wave17_e2e;
mod studio_settings;
mod studio_shell_script_parity;
mod studio_shell_studios;
mod studio_shell_switch;
mod studio_smoke_matrix;
mod ui_error_containment;
mod ui_reach_e2e;
