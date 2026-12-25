//! Live editing of an open project: one program, so the Studio is linked into it once.

// The included sources name these through `crate::`.
use desktop_studio::{
    daw_mixdown_bridge, daw_workspace, dcc_lod_bridge, eda_board_doc, eda_cad_thermal_bridge,
    media_workspace, nle_delivery_bridge, pbr_texture_bridge, studio_shell,
};

#[path = "../child_test/mod.rs"]
mod child_test;
#[path = "../../src/live_adapters/daw_mixdown.rs"]
mod daw_mixdown;
#[path = "../../src/live_adapters/eda_thermal.rs"]
mod eda_thermal;
#[allow(dead_code)]
#[path = "../material_continuity/fixture.rs"]
mod fixture;
#[path = "../../src/live_adapters/geo_terrain.rs"]
mod geo_terrain;
#[path = "../../src/live_adapters/level_bundle.rs"]
mod level_bundle;
#[path = "../../src/live_adapters/media_delivery.rs"]
mod media_delivery;
#[path = "../../src/live_adapters/model_lod.rs"]
mod model_lod;
#[path = "../../src/live_adapters/pbr_layers.rs"]
mod pbr_layers;
#[path = "../scratch/mod.rs"]
mod scratch;

mod footage_worker;
mod live_cad_solid;
mod live_daw_mixdown;
mod live_documents_e2e;
mod live_documents_media_e2e;
mod live_eda_thermal;
mod live_generation;
mod live_geo_sim_documents;
mod live_geo_terrain;
mod live_level_bundle;
mod live_material;
mod live_media_delivery;
mod live_model_lod;
mod live_output_conflicts;
mod live_pbr_layers;
mod live_restore_errors;
mod live_runs;
mod live_staging_identity;
mod live_viewport;
mod live_viewport_env;
mod live_viewport_user_scene;
