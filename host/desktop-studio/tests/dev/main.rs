//! The Dev studio and its workers: one program, so the Studio is linked into it once.

#[path = "../child_test/mod.rs"]
mod child_test;
#[path = "../scratch/mod.rs"]
mod scratch;

mod dev_diagnostics_bridge;
mod dev_dve04;
mod dev_file_safety;
mod dev_graph_journey;
mod dev_intel_bridge;
mod dev_rename_preview;
mod dev_session;
mod dev_session_save;
mod dev_worker_lifetime;
mod dev_workspace_roundtrip;
mod queued_job_cancel;
mod worker_checkpoint;
