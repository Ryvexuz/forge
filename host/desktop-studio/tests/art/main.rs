//! Images, materials, models and rendering: one program, so the Studio is linked into it once.

#[path = "../../src/asset_merge.rs"]
mod asset_merge_source;
#[path = "../child_test/mod.rs"]
mod child_test;
#[allow(dead_code)]
#[path = "../material_continuity/fixture.rs"]
mod fixture;
#[path = "../scratch/mod.rs"]
mod scratch;
#[path = "../workspace_bin/mod.rs"]
mod workspace_bin;

mod adaptive_render_bridge;
mod aov_revision;
mod art_export_commit;
mod artwork_session_generation;
mod asset_gen_bridge;
mod asset_gen_e2e;
mod asset_gen_profiles;
mod asset_gen_studio_ui;
mod asset_generation_commit;
mod asset_lineage_bridge;
mod asset_live_sync_s05;
mod asset_merge;
mod color_parity;
mod compositing;
mod dcc_character_bridge;
mod dcc_lod_bridge;
mod dcc_preview;
mod dcc_stage_e2e;
mod display_reference;
mod flagship_material_journey;
mod gpu_source_switch;
mod graph_kinds_host;
mod graph_transition;
mod headless_scene_semantics;
mod hero_albedo_transition;
mod hero_anim_cache;
mod hero_workflow;
mod image_color_sheet_bridge;
mod image_import;
mod image_pbr_studio;
mod image_studio_interactive;
mod image_toggle_history;
mod import_fidelity_report;
mod imported_mesh_session;
mod lineage_atomic_import;
mod linux_rt_denoise;
mod lod_rollback;
mod look_authoring_journey;
mod lookdev_turntable;
mod map_export_commit;
mod material_continuity;
mod material_draft_session;
mod material_graph_library;
mod material_linked_groups_host;
mod material_panel;
mod model_editor;
mod model_session;
mod model_session_generation;
mod paint_commit;
mod pbr_channel_ownership;
mod pbr_texture_bridge;
mod pixel_alpha_roundtrip;
mod raster_rollback;
mod relief_rollback;
mod scene_edit_identity;
mod sculpt_path_tracer_bridge;
mod stage_references;
mod tracer_rollback;
mod viewport_material_reset;
mod wear_material;
