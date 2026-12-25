//! Sessions, projects, packages and publishing: one program, so the Studio is linked into it once.

#[path = "../../src/asset_merge.rs"]
mod asset_merge;
#[path = "../../src/bridge_support.rs"]
mod bridge_support_source;
#[path = "../child_test/mod.rs"]
mod child_test;
#[allow(dead_code)]
#[path = "../material_continuity/fixture.rs"]
mod fixture;
#[path = "../scratch/mod.rs"]
mod scratch;
#[path = "../workspace_bin/mod.rs"]
mod workspace_bin;

mod action_generation;
mod artifact_relocation;
mod background_actions;
mod background_import;
mod background_jobs;
mod background_render;
mod bridge_commit_outcome;
mod bridge_support;
mod bridge_support_publish;
mod deliverables_sources;
mod derived_replacement;
mod document_undo;
mod exit_document_matrix;
mod f9_publication;
mod file_commit_outcome;
mod iw1b_hardening;
mod iw4_cross_studio_e2e;
mod iw5_cross_studio_e2e;
mod iw6_cross_studio_e2e;
mod iw7_cross_studio_e2e;
mod iw8_cross_studio_e2e;
mod mixed_session_recovery;
mod multi_studio_cli_e2e;
mod outside_repo_e2e;
mod outside_repo_import_e2e;
mod package_members;
mod package_privacy;
mod package_transaction;
mod path_kind_equivalence;
mod portable_artifacts;
mod portable_project_cli;
mod portable_sources;
mod profile_install_inert;
mod project_budget;
mod project_doc_artifact_index;
mod project_doc_audio_daw;
mod project_doc_geo_scene;
mod project_docs_roundtrip;
mod project_lifecycle_user_path;
mod project_members;
mod project_recovery;
mod session_create_conflict;
mod session_generation;
mod special_publish_recovery;
mod stage6_consolidation;
mod user_journey_cad_eda_e2e;
mod user_journey_e2e;
mod watch_retry;
