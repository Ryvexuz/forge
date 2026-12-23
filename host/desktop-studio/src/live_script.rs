//! Script verbs that run bridges on the open live documents.
//!
//! | verb | live document | bridge |
//! |---|---|---|
//! | `eda_live_thermal <name> <refdes=watts:height_mm\|@net=amps>...` | open `.bspcb2` board | [`eda_cad_thermal_bridge`] |
//! | `geo_live_terrain <name> [dem.tif]` | imported GeoTIFF (or active Geo preset) | [`geo_terrain_bridge`] |
//! | `dcc_live_bundle <name> [ticks]` | open level | [`game_bundle_bridge`] |
//! | `daw_live_mixdown <name> [target_lufs]` | open DAW song | [`daw_mixdown_bridge`] |
//! | `image_live_pbr <name> [layer=channel]...` | painted image layers | [`pbr_texture_bridge`] |
//! | `media_live_delivery <name> [target_lufs]` | media timeline | [`nle_delivery_bridge`] |
//! | `dcc_live_lod <name> [ratio]...` | open model | [`dcc_lod_bridge`] |
//! | `cad_live_fem <name> <material> <fix=side\|side=fx:fy:fz\|cells=n>...` | open CAD part | `live_adapters::cad_solid` |
//! | `sim_live_case <name> [check_mesh]` | open Sim case/document | `live_adapters::sim_case` |
//!
//! The names keep each studio's prefix, so a workflow manifest can use them.
//!
//! A verb goes through three steps, and only the first is its own:
//!
//! 1. A `prepare_*` function adapts the live document into a [`LiveRun`]. It
//!    only reads, so bad input is refused before anything exists on disk.
//! 2. [`DesktopStudioApp::run_live`] runs the bridge as a `BridgeJob` against a
//!    private `AssetDb` and a private staging folder. Scripts and agents wait
//!    for it. The UI does not (see [`live_runs`](crate::live_runs)).
//! 3. The staged files move to `<project stem>_artifacts/live/<area>/<name>/`
//!    and are recorded in the project's artifact index. The project's `AssetDb`
//!    is replaced last. On failure, restore the previous files or report where
//!    to recover any backups that could not be restored.
//!
//! `media_live_delivery` and `media_deliver` play the files that media clips are
//! bound to, and refuse to start while one of them cannot be used.
//!
//! To add a verb, register it under `VerbArea::Live`, name it in [`LIVE_VERBS`]
//! and give it a `prepare_*` function and an arm in `prepare_live`.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use asset_db::AssetDb;
use foundation::sha256::sha256_reader;

use crate::DesktopStudioApp;
use crate::bridge_support::is_windows_reserved_name;
use crate::cad_authoring::approximate_fem_status;
use crate::cad_fem_bridge::StructuralMaterialSpec;
use crate::cad_workspace::CadWorkspace;
use crate::daw_mixdown_bridge::{self, DawMixdownSpec};
use crate::dcc_lod_bridge::{self, DccMeshLodSpec};
use crate::eda_cad_thermal_bridge::{self, EdaThermalBridgeSpec};
use crate::game_bundle_bridge::{self, GameBundleEntitySpec, GameBundleSpec};
use crate::geo_real_import::{self, GEO_IMPORTED_TERRAIN_DOC_KEY, RememberedGeoTerrain};
use crate::geo_terrain_bridge::{self, GeoTerrainSpec};
use crate::iw6_script::{clean, parse_count, parse_f64, safe_name};
use crate::media_delivery::audio_mixdown::MixdownSpec;
use crate::media_delivery::deliver::{DeliveryConfig, DeliveryJob, DeliveryReport};
use crate::media_delivery::manifest_path_for;
use crate::media_delivery::movie_sink::MovieAudioCodec;
use crate::media_workspace::{MediaWorkspace, MediaWorkspaceConfig, workspace_with_footage};
use crate::nle_delivery_bridge;
use crate::pbr_texture_bridge::{self, PbrLayerChannel, PbrLayersBridgeSpec};
use crate::project_docs::artifact_index::{ArtifactIndex, ArtifactRecord, normalize_path};
use crate::verb_registry;

use crate::live_adapters::cad_solid::{
    BoxSide, CadSolidFemSpec, Load, OpenCadPart, Region, Support, run_cad_surface_fem,
    tessellate_open_part,
};
use crate::live_adapters::daw_mixdown::{LiveMixdownOptions, live_mixdown_spec};
use crate::live_adapters::eda_thermal::{
    ComponentThermalInput, EdaThermalAdapterConfig, eda_thermal_spec_from_document,
};
use crate::live_adapters::geo_terrain::{self, DEFAULT_PRESET_GRID_DIM, PresetTerrain};
use crate::live_adapters::level_bundle::{self, LevelBundleOptions, adapt_level_to_bundle};
use crate::live_adapters::media_delivery::{MediaDeliveryOptions, deliver_media_workspace};
use crate::live_adapters::model_lod::{LiveModelMesh, extract_from_model_scene};
use crate::live_adapters::pbr_layers::{
    PbrLayerExtractConfig, extract_pbr_layers_spec_from_interactive,
};
use crate::live_adapters::sim_case::{self, SimCaseSpec};

/// Script verbs handled by [`DesktopStudioApp::live_command`].
pub(crate) const LIVE_VERBS: &[&str] = &[
    "eda_live_thermal",
    "geo_live_terrain",
    "dcc_live_bundle",
    "daw_live_mixdown",
    "image_live_pbr",
    "media_live_delivery",
    "dcc_live_lod",
    "cad_live_fem",
];

/// Attempts at an unused staging folder name.
const MAX_STAGING_ATTEMPTS: usize = 64;

pub(crate) type BridgeCall =
    Box<dyn FnOnce(&Path, &mut AssetDb) -> Result<LiveOutput, String> + Send>;

/// A bridge run on validated input that no longer borrows the live document.
pub(crate) struct LiveRun {
    /// Folder under `<project stem>_artifacts/live/`, one per bridge.
    pub(crate) area: &'static str,
    /// Checked by [`run_name`].
    pub(crate) name: String,
    /// Writes its files below the given folder and publishes into the database.
    pub(crate) bridge: BridgeCall,
}

/// What a bridge produced.
pub(crate) struct LiveOutput {
    /// Asset URI and staged path of every file to keep.
    pub(crate) files: Vec<(String, PathBuf)>,
    /// `key=value` pairs joined by `;` for the script output.
    pub(crate) reply: String,
    pub(crate) status: String,
}

/// A name usable as a path segment on every platform and inside a URI.
fn run_name(name: &str) -> Result<String, String> {
    let name = safe_name(name, "name")?;
    if name.starts_with('-') || is_windows_reserved_name(name) {
        return Err(format!(
            "bad name '{name}' (reserved, or starts with a dash)"
        ));
    }
    Ok(name.to_owned())
}

fn prepare_eda_thermal(
    app: &DesktopStudioApp,
    name: &str,
    loads: &[&str],
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    let board = app
        .eda_board_doc()
        .ok_or("no board document is open (use eda_doc_open or eda_doc_new_reference)")?;
    let mut config = EdaThermalAdapterConfig::for_board_size(board.width_mm, board.height_mm);
    config.name_override = Some(name.clone());
    for load in loads {
        add_board_load(&mut config, load)?;
    }
    let spec = eda_thermal_spec_from_document(board, &config).map_err(|e| e.to_string())?;
    Ok(LiveRun {
        area: "eda",
        name,
        bridge: Box::new(move |dir, db| run_eda_thermal(&spec, dir, db)),
    })
}

/// Adds `refdes=watts:height_mm`, `refdes=watts:height_mm:width_mm:depth_mm` or
/// `@net=amps`.
fn add_board_load(config: &mut EdaThermalAdapterConfig, load: &str) -> Result<(), String> {
    let bad = || {
        format!(
            "bad load '{load}' (expected refdes=watts:height_mm[:width_mm:depth_mm] or @net=amps)"
        )
    };
    let (target, values) = load.rsplit_once('=').ok_or_else(bad)?;
    let known = if let Some(net) = target.strip_prefix('@') {
        let amps = parse_f64(values, "current")?;
        config.net_currents_a.insert(net.to_owned(), amps).is_some()
    } else {
        let values = values
            .split(':')
            .map(|value| parse_f64(value, "component load"))
            .collect::<Result<Vec<_>, _>>()?;
        let input = match values[..] {
            [watts, height] => ComponentThermalInput::new(watts, height),
            [watts, height, width, depth] => {
                ComponentThermalInput::with_body_size(watts, height, width, depth)
            }
            _ => return Err(bad()),
        };
        config
            .component_loads
            .insert(target.to_owned(), input)
            .is_some()
    };
    if known {
        return Err(format!("'{target}' is given twice"));
    }
    Ok(())
}

fn run_eda_thermal(
    spec: &EdaThermalBridgeSpec,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    let out = eda_cad_thermal_bridge::run_eda_cad_thermal_bridge(spec, dir, db)
        .map_err(|e| e.to_string())?;
    let uri = |role: &str| out.artifact(role).map_or("", |a| a.uri.as_str());
    Ok(LiveOutput {
        reply: format!(
            "manifest={};heatmap={};passed={};max_c={:.3};power_w={:.3}",
            uri("manifest"),
            uri("heatmap"),
            out.passed,
            out.thermal.max_c,
            out.thermal.total_power_w
        ),
        status: format!(
            "Live EDA thermal {}: max {:.1} C, {}",
            out.name,
            out.thermal.max_c,
            if out.passed { "pass" } else { "fail" }
        ),
        files: out
            .artifacts
            .into_iter()
            .map(|artifact| (artifact.uri, artifact.path))
            .collect(),
    })
}

enum GeoRunSource {
    File,
    Imported(String),
    Preset(String),
}

fn prepare_geo_terrain(
    app: &DesktopStudioApp,
    name: &str,
    dem: Option<&&str>,
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    let (spec, source) = if let Some(dem) = dem {
        let mut terrain =
            geo_terrain::terrain_from_geotiff_path(Path::new(dem)).map_err(|e| e.to_string())?;
        terrain.asset_name.clone_from(&name);
        (
            geo_terrain::geo_terrain_spec!(geo_terrain_bridge, terrain),
            GeoRunSource::File,
        )
    } else if let Some(remembered) = app.remembered_geo_terrain()? {
        let cached_grid = geo_real_import::last_imported_terrain_grid(&app.workspace.context.doc)?;
        let mut terrain = geo_real_import::load_terrain_from_remembered(&remembered, cached_grid)?;
        terrain.asset_name.clone_from(&name);
        (
            geo_terrain::geo_terrain_spec!(geo_terrain_bridge, terrain),
            GeoRunSource::Imported(remembered.name),
        )
    } else {
        let geo = &app.workspace.interactive.geo;
        let preset_name = geo.preset_name().to_owned();
        let preset = PresetTerrain {
            asset_name: name.clone(),
            preset_name: preset_name.clone(),
            elevation_scale: f64::from(geo.elevation_scale),
            seed: geo.seed,
            ncols: DEFAULT_PRESET_GRID_DIM,
            nrows: DEFAULT_PRESET_GRID_DIM,
        };
        let terrain = geo_terrain::terrain_from_preset(&preset).map_err(|e| e.to_string())?;
        (
            geo_terrain::geo_terrain_spec!(geo_terrain_bridge, terrain),
            GeoRunSource::Preset(preset_name),
        )
    };
    Ok(LiveRun {
        area: "geo",
        name,
        bridge: Box::new(move |dir, db| run_geo_terrain(&spec, &source, dir, db)),
    })
}

fn run_geo_terrain(
    spec: &GeoTerrainSpec,
    source: &GeoRunSource,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    let out =
        geo_terrain_bridge::run_geo_terrain_bridge(spec, dir, db).map_err(|e| e.to_string())?;
    let files = out.artifacts;
    let base_reply = format!(
        "mesh={};metadata={};cells={}x{};triangles={};relief_m={:.3}",
        files.mesh_uri,
        files.metadata_uri,
        out.ncols,
        out.nrows,
        out.mesh.triangle_count,
        out.elevation_stats.relief_m
    );
    let (reply, status) = match source {
        GeoRunSource::File => (
            base_reply,
            format!(
                "Live terrain {}: {}x{} cells, {:.1} m relief",
                out.asset_name, out.ncols, out.nrows, out.elevation_stats.relief_m
            ),
        ),
        GeoRunSource::Imported(imported_name) => (
            format!(
                "{base_reply};source=imported;imported={}",
                clean(imported_name)
            ),
            format!(
                "Live terrain {} (imported {}): {}x{} cells, {:.1} m relief",
                out.asset_name, imported_name, out.ncols, out.nrows, out.elevation_stats.relief_m
            ),
        ),
        GeoRunSource::Preset(preset_name) => (
            format!("{base_reply};source=preset;preset={}", clean(preset_name)),
            format!(
                "Live terrain {} (preset {}; no imported terrain): {}x{} cells, {:.1} m relief",
                out.asset_name, preset_name, out.ncols, out.nrows, out.elevation_stats.relief_m
            ),
        ),
    };
    Ok(LiveOutput {
        reply,
        status,
        files: vec![
            (files.mesh_uri, files.mesh_path),
            (files.png_uri, files.png_path),
            (files.csv_uri, files.csv_path),
            (files.metadata_uri, files.metadata_path),
        ],
    })
}

fn prepare_sim_case(
    app: &DesktopStudioApp,
    name: &str,
    option: Option<&&str>,
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    let check_mesh = match option {
        None => false,
        Some(&"check_mesh") => true,
        Some(other) => {
            return Err(format!(
                "bad sim_live_case option '{other}' (expected check_mesh)"
            ));
        }
    };
    let spec = sim_case::extract_sim_case_spec(&name, &app.workspace.interactive.sim, check_mesh)
        .map_err(|e| e.to_string())?;
    Ok(LiveRun {
        area: "sim",
        name,
        bridge: Box::new(move |dir, db| run_sim_case_live(&spec, dir, db)),
    })
}

fn run_sim_case_live(
    spec: &SimCaseSpec,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    let out = sim_case::run_sim_case(spec, dir, db).map_err(|e| e.to_string())?;
    Ok(LiveOutput {
        reply: format!(
            "manifest={};solution={};profile={};case={};tets={};dofs={};max_deflection_mm={:.6};max_stress_mpa={:.3};check_mesh={};converged={}",
            out.manifest.uri,
            out.beam_solution.uri,
            out.profile_csv.uri,
            out.case_name,
            out.solution.tet_count,
            out.solution.dof_count,
            out.max_deflection_mm,
            out.max_stress_mpa,
            out.check_mesh,
            out.solution.mesh_convergence_verified,
        ),
        status: format!(
            "Live Sim {}: {} ({} tets, d={:.2}mm, stress={:.1}MPa)",
            out.name,
            out.case_name,
            out.solution.tet_count,
            out.max_deflection_mm,
            out.max_stress_mpa,
        ),
        files: vec![
            (out.beam_solution.uri, out.beam_solution.path),
            (out.profile_csv.uri, out.profile_csv.path),
            (out.manifest.uri, out.manifest.path),
        ],
    })
}

fn prepare_level_bundle(
    app: &DesktopStudioApp,
    name: &str,
    ticks: Option<&&str>,
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    let mut options = LevelBundleOptions::new(name.as_str());
    options.sim_ticks = parse_count(ticks, "ticks", options.sim_ticks)?;
    let level = app.export_playable_level(&name);
    let bundle = adapt_level_to_bundle(&level, &options).map_err(|e| e.to_string())?;
    let spec = level_bundle::game_bundle_spec!(bundle, GameBundleSpec, GameBundleEntitySpec);
    spec.validate().map_err(|e| e.to_string())?;
    Ok(LiveRun {
        area: "game",
        name,
        bridge: Box::new(move |dir, db| run_level_bundle(&spec, dir, db)),
    })
}

fn run_level_bundle(
    spec: &GameBundleSpec,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    let out =
        game_bundle_bridge::run_game_bundle_bridge(spec, dir, db).map_err(|e| e.to_string())?;
    Ok(LiveOutput {
        reply: format!(
            "manifest={};level={};entities={};ticks={};bit_exact={};checksum={:016x}",
            out.manifest_uri,
            out.level_uri,
            out.entities.len(),
            spec.sim_ticks,
            out.bit_exact_replay,
            out.run_a_checksum
        ),
        status: format!(
            "Live game bundle {}: {} entities, {} ticks",
            out.bundle_name,
            out.entities.len(),
            spec.sim_ticks
        ),
        files: vec![
            (out.level_uri, out.level_path),
            (out.runtime_uri, out.runtime_path),
            (out.input_tape_uri, out.input_tape_path),
            (out.replay_report_uri, out.replay_report_path),
            (out.manifest_uri, out.manifest_path),
        ],
    })
}

fn prepare_daw_mixdown(
    app: &DesktopStudioApp,
    name: &str,
    target_lufs: Option<&&str>,
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    let song = app
        .daw_workspace()
        .ok_or("no DAW song is open (use daw_open or daw_load)")?;
    let mut options = LiveMixdownOptions::new(&name);
    if let Some(target) = target_lufs {
        options.target_lufs = parse_f64(target, "target_lufs")?;
    }
    let live = live_mixdown_spec(song, &options).map_err(|e| e.to_string())?;
    Ok(LiveRun {
        area: "daw",
        name,
        bridge: Box::new(move |dir, db| run_daw_mixdown(&live.spec, dir, db)),
    })
}

fn run_daw_mixdown(
    spec: &DawMixdownSpec,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    let out =
        daw_mixdown_bridge::run_daw_mixdown_bridge(spec, dir, db).map_err(|e| e.to_string())?;
    let uri = |role: &str| out.artifact(role).map_or("", |a| a.uri.as_str());
    let loudness = &out.master_loudness;
    Ok(LiveOutput {
        reply: format!(
            "manifest={};master={};stems={};seconds={:.3};lufs={:.2};true_peak_dbtp={:.2}",
            uri("manifest"),
            uri("master_wav"),
            out.stems.len(),
            out.program_duration_secs,
            loudness.integrated_lufs,
            loudness.true_peak_dbtp
        ),
        status: format!(
            "Live mixdown {}: {} stems, {:.1} LUFS",
            out.name,
            out.stems.len(),
            loudness.integrated_lufs
        ),
        files: out
            .artifacts
            .into_iter()
            .map(|artifact| (artifact.uri, artifact.path))
            .collect(),
    })
}

/// Uses the layered image, or the paint canvas when no layered image is open.
fn prepare_pbr_layers(
    app: &DesktopStudioApp,
    name: &str,
    channels: &[&str],
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    let mut config = PbrLayerExtractConfig::new(name.as_str());
    for assignment in channels {
        let (layer, channel) = parse_layer_channel(assignment)?;
        if config.channel_overrides.insert(layer, channel).is_some() {
            return Err(format!("layer {layer} is given twice"));
        }
    }
    let spec = extract_pbr_layers_spec_from_interactive(&app.workspace.interactive, &config)
        .map_err(|e| e.to_string())?;
    Ok(LiveRun {
        area: "image",
        name,
        bridge: Box::new(move |dir, db| run_pbr_layers(&spec, dir, db)),
    })
}

/// Reads `layer=channel`, where layer 0 is the bottom one.
fn parse_layer_channel(assignment: &str) -> Result<(usize, PbrLayerChannel), String> {
    const CHANNELS: [PbrLayerChannel; 7] = [
        PbrLayerChannel::Material,
        PbrLayerChannel::Albedo,
        PbrLayerChannel::Normal,
        PbrLayerChannel::Roughness,
        PbrLayerChannel::Metallic,
        PbrLayerChannel::Height,
        PbrLayerChannel::Occlusion,
    ];
    assignment
        .split_once('=')
        .and_then(|(layer, channel)| {
            let channel = CHANNELS.into_iter().find(|c| c.as_str() == channel)?;
            Some((layer.parse().ok()?, channel))
        })
        .ok_or_else(|| {
            format!(
                "bad layer channel '{assignment}' (expected layer=channel with one of {})",
                CHANNELS.map(PbrLayerChannel::as_str).join("|")
            )
        })
}

fn run_pbr_layers(
    spec: &PbrLayersBridgeSpec,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    let out = pbr_texture_bridge::run_pbr_texture_bridge_from_layers(spec, dir, db)
        .map_err(|e| e.to_string())?;
    let mut files: Vec<_> = out
        .maps
        .into_iter()
        .map(|map| (map.uri, map.path))
        .collect();
    let reply = format!(
        "manifest={};size={}x{};layers={};maps={}",
        out.manifest_uri,
        out.width,
        out.height,
        out.layer_names.len(),
        files.len()
    );
    files.push((out.manifest_uri, out.manifest_path));
    Ok(LiveOutput {
        files,
        reply,
        status: format!(
            "Live PBR material {}: {}x{}, {} layers",
            out.material_name,
            out.width,
            out.height,
            out.layer_names.len()
        ),
    })
}

fn prepare_media_delivery(
    app: &DesktopStudioApp,
    name: &str,
    target_lufs: Option<&&str>,
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    nle_delivery_bridge::validate_delivery_name(&name).map_err(|e| e.to_string())?;
    let mut options = MediaDeliveryOptions::ebu_r128(&name);
    if let Some(target) = target_lufs {
        options.target_lufs = parse_f64(target, "target_lufs")?;
    }
    let mut workspace = media_timeline_copy(app)?;
    Ok(LiveRun {
        area: "media",
        name,
        bridge: Box::new(move |dir, db| run_media_delivery(&mut workspace, &options, dir, db)),
    })
}

/// A copy of the media timeline that a worker can render. It is built from the
/// Media Studio clip list, as opening the project does. An open media workspace
/// adds its format, grade, display transform and title. Clips bound to a file
/// play it.
fn media_timeline_copy(app: &DesktopStudioApp) -> Result<MediaWorkspace, String> {
    let Some(open) = app.media_workspace() else {
        return footage_timeline(app, MediaWorkspaceConfig::LIVE);
    };
    let mut copy = footage_timeline(app, open.config())?;
    copy.set_grade(open.grade())?;
    copy.set_display(open.display().clone())?;
    if let (Some(title), Some(start_sec)) = (open.title_comp(), open.title_start_sec()) {
        copy.set_title(title.clone(), start_sec)?;
    }
    Ok(copy)
}

/// The media clip list as a timeline that plays bound files. Fails when one of
/// them is missing or cannot be decoded.
fn footage_timeline(
    app: &DesktopStudioApp,
    config: MediaWorkspaceConfig,
) -> Result<MediaWorkspace, String> {
    if let Some(problem) = app.media_footage().into_iter().find_map(|f| f.problem) {
        return Err(problem.to_string());
    }
    let media = &app.workspace.interactive.media;
    let bound = app.media_import.bindings(&media.clips);
    workspace_with_footage(media, config, &bound)
}

fn run_media_delivery(
    workspace: &mut MediaWorkspace,
    options: &MediaDeliveryOptions,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    let out = deliver_media_workspace(workspace, options, dir, db).map_err(|e| e.to_string())?;
    let uri = |role: &str| out.artifact(role).map_or("", |a| a.uri.as_str());
    Ok(LiveOutput {
        reply: format!(
            "manifest={};edl={};events={};frames={};lufs={:.2}",
            uri("manifest"),
            uri("edl"),
            out.events.len(),
            out.program_frames,
            out.loudness.integrated_lufs
        ),
        status: format!(
            "Live delivery {}: {} events, {} frames",
            out.name,
            out.events.len(),
            out.program_frames
        ),
        files: out
            .artifacts
            .into_iter()
            .map(|artifact| (artifact.uri, artifact.path))
            .collect(),
    })
}

fn prepare_model_lod(
    app: &DesktopStudioApp,
    name: &str,
    ratios: &[&str],
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    let mut spec = DccMeshLodSpec::new(name.as_str());
    if !ratios.is_empty() {
        spec.lod_ratios = ratios
            .iter()
            .map(|ratio| parse_f64(ratio, "ratio"))
            .collect::<Result<_, _>>()?;
    }
    spec.validate().map_err(|e| e.to_string())?;
    let model = app
        .model
        .as_ref()
        .ok_or("no model is open (use model_new or model_open)")?;
    let mesh = extract_from_model_scene(model).map_err(|e| e.to_string())?;
    Ok(LiveRun {
        area: "dcc",
        name,
        bridge: Box::new(move |dir, db| run_model_lod(&spec, &mesh, dir, db)),
    })
}

fn run_model_lod(
    spec: &DccMeshLodSpec,
    mesh: &LiveModelMesh,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    let out = dcc_lod_bridge::run_dcc_lod_bridge_from_mesh(
        spec,
        &mesh.positions,
        &mesh.triangles,
        dir,
        db,
    )
    .map_err(|e| e.to_string())?;
    let triangles: Vec<_> = out
        .lods
        .iter()
        .map(|lod| lod.triangles.len().to_string())
        .collect();
    Ok(LiveOutput {
        reply: format!(
            "manifest={};lods={};triangles={}",
            out.artifact("manifest").map_or("", |a| a.uri.as_str()),
            out.lods.len(),
            triangles.join("/")
        ),
        status: format!(
            "Live LOD chain {}: {} triangles",
            out.name,
            triangles.join("/")
        ),
        files: out
            .artifacts
            .into_iter()
            .map(|artifact| (artifact.uri, artifact.path))
            .collect(),
    })
}

/// Tessellates the open part and studies it under the given supports and loads:
/// `fix=side` holds a side of the bounding box, `side=fx:fy:fz` spreads a force
/// in newtons over one, and `cells=n` sets the mesh cells along the longest axis.
fn prepare_cad_fem(
    app: &DesktopStudioApp,
    name: &str,
    material: &str,
    args: &[&str],
) -> Result<LiveRun, String> {
    use fem::voxel_mesh::VoxelResolution;

    const DEFAULT_CELLS: usize = 16;

    fn side(name: &str) -> Result<Region, String> {
        Ok(Region::Side(match name {
            "x_min" => BoxSide::XMin,
            "x_max" => BoxSide::XMax,
            "y_min" => BoxSide::YMin,
            "y_max" => BoxSide::YMax,
            "z_min" => BoxSide::ZMin,
            "z_max" => BoxSide::ZMax,
            _ => {
                return Err(format!(
                    "bad side '{name}' (expected x_min|x_max|y_min|y_max|z_min|z_max)"
                ));
            }
        }))
    }

    let name = run_name(name)?;
    let material = match material {
        "steel" => StructuralMaterialSpec::steel_1018(),
        "aluminum" => StructuralMaterialSpec::aluminum_6061(),
        "titanium" => StructuralMaterialSpec::titanium_ti6al4v(),
        _ => {
            return Err(format!(
                "bad material '{material}' (expected steel|aluminum|titanium)"
            ));
        }
    };
    let mut spec = CadSolidFemSpec {
        name: name.clone(),
        resolution: VoxelResolution::CellsAlongLongestAxis(DEFAULT_CELLS),
        material_name: material.name,
        youngs_pa: material.youngs_pa,
        poisson: material.poisson,
        supports: Vec::new(),
        loads: Vec::new(),
    };
    let mut cells = None;
    for arg in args {
        let (key, value) = arg.split_once('=').ok_or_else(|| {
            format!("bad argument '{arg}' (expected fix=side, side=fx:fy:fz or cells=n)")
        })?;
        match key {
            "fix" => spec
                .supports
                .push(Support::clamp(format!("fix_{value}"), side(value)?)),
            "cells" => {
                let count = parse_count(Some(&value), "cells", DEFAULT_CELLS)?;
                if cells.replace(count).is_some() {
                    return Err("'cells' is given twice".to_owned());
                }
                spec.resolution = VoxelResolution::CellsAlongLongestAxis(count);
            }
            _ => {
                let region = side(key)?;
                let force = value
                    .split(':')
                    .map(|axis| parse_f64(axis, "force"))
                    .collect::<Result<Vec<_>, _>>()?;
                let force_n = force
                    .try_into()
                    .map_err(|_| format!("bad force '{value}' (expected fx:fy:fz in newtons)"))?;
                spec.loads.push(Load {
                    name: format!("load_{key}"),
                    region,
                    force_n,
                });
            }
        }
    }
    spec.validate().map_err(|e| e.to_string())?;

    let part = app.active_cad_part().ok_or("no CAD part is open")?;
    let surface = tessellate_open_part(&OpenCadPart {
        part_id: part.part_id(),
        session: part.as_live().map(CadWorkspace::occt_session),
        lin_deflection_mm: part.tess_lin_deflection_mm(),
        ang_deflection_rad: part.tess_ang_deflection_rad(),
    })
    .map_err(|e| e.to_string())?;

    let bridge = move |dir: &Path, db: &mut AssetDb| {
        let out = run_cad_surface_fem(&surface, &spec, dir, db).map_err(|e| e.to_string())?;
        let solution = &out.solution;
        Ok(LiveOutput {
            // The peak stress of a voxel mesh is approximate, so the key says so.
            reply: format!(
                "report={};mesh={};tets={};max_displacement_mm={:.6};approx_peak_mpa={:.3};volume_error={:.4}",
                out.report.uri,
                out.result_mesh.uri,
                solution.mesh.tets.len(),
                solution.max_displacement_m * 1e3,
                solution.peak_von_mises_pa / 1e6,
                solution.voxel.relative_volume_error
            ),
            status: approximate_fem_status(&format!(
                "Live CAD FEM {}: {} tets, {:.4} mm",
                spec.name,
                solution.mesh.tets.len(),
                solution.max_displacement_m * 1e3
            )),
            files: vec![
                (out.report.uri, out.report.path),
                (out.result_mesh.uri, out.result_mesh.path),
            ],
        })
    };
    Ok(LiveRun {
        area: "cad",
        name,
        bridge: Box::new(bridge),
    })
}

/// Where a run's files go.
#[derive(Clone)]
pub(crate) struct Destination {
    /// The project's folder. Index paths are relative to it.
    root: PathBuf,
    /// `<project stem>_artifacts/live/<area>/<name>`, with forward slashes.
    dir: String,
}

impl Destination {
    pub(crate) fn new(project: &Path, area: &str, name: &str) -> Result<Self, String> {
        let stem = project
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(|| format!("bad project path {}", project.display()))?;
        let root = project
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let dir = format!("{stem}_artifacts/live/{area}/{name}");
        if normalize_path(&dir)? != dir {
            return Err(format!("bad project name '{stem}'"));
        }
        Ok(Self {
            root: root.to_owned(),
            dir,
        })
    }

    /// The output folder relative to the project's folder.
    pub(crate) fn relative_dir(&self) -> &str {
        &self.dir
    }

    /// The output folder.
    pub(crate) fn path(&self) -> PathBuf {
        self.root.join(&self.dir)
    }

    /// The output folder and the folders above it, up to the project's own.
    fn folders(&self) -> Vec<PathBuf> {
        self.path()
            .ancestors()
            .take_while(|dir| *dir != self.root)
            .map(Path::to_path_buf)
            .collect()
    }

    /// Check each folder below the project without traversing links. With a
    /// creation ledger, also create missing folders. During rollback and cleanup
    /// a missing or redirected parent must instead stop the affected operation.
    fn check_dirs(
        &self,
        folder: &Path,
        mut created: Option<&mut BTreeSet<PathBuf>>,
    ) -> Result<(), String> {
        let relative = folder
            .strip_prefix(&self.root)
            .map_err(|_| format!("{} is outside the project", folder.display()))?;
        let mut dir = self.root.clone();
        for segment in relative {
            dir.push(segment);
            match fs::symlink_metadata(&dir) {
                Ok(meta) if meta.is_dir() && !is_link(&meta) => {}
                Ok(_) => return Err(format!("{} is not a real folder", dir.display())),
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    let created = created.as_deref_mut().ok_or_else(|| io_error(&dir, &e))?;
                    fs::create_dir(&dir).map_err(|e| io_error(&dir, &e))?;
                    created.insert(dir.clone());
                }
                Err(e) => return Err(io_error(&dir, &e)),
            }
        }
        Ok(())
    }

    /// A worker and a failed publisher can both reach this path. Only a
    /// committed run may recursively delete the replaced folder, so a backup
    /// that could not be restored survives even if cleanup runs twice.
    fn clear_uncommitted(&self, staging: &Path) {
        if !staging.as_os_str().is_empty() && self.check_dirs(staging, None).is_ok() {
            let _ = fs::remove_dir_all(staging.join("bridge"));
            let _ = fs::remove_dir(staging.join("replaced"));
            let _ = fs::remove_dir(staging);
        }
    }

    /// Clears `staging` for a run whose worker may still be going. The worker's
    /// own [`StagedOutput`] clears whatever it writes after this. Doing it here
    /// too covers Studio exiting before the worker gets that far.
    pub(crate) fn clear_abandoned(&self, staging: &Path) {
        let created = lock_created_dirs();
        self.clear_uncommitted(staging);
        for dir in self.folders().iter().filter(|dir| created.contains(*dir)) {
            let _ = fs::remove_dir(dir);
        }
    }
}

/// Folders that live runs created and that hold no published output yet. The
/// last run to give one up removes it, whichever run created it.
///
/// Held while a run changes folders under a project, because workers clean up
/// on their own threads while other runs start and publish.
fn lock_created_dirs() -> MutexGuard<'static, BTreeSet<PathBuf>> {
    static CREATED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
    CREATED.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Return false only for an absent file. Never follow links or replace a
/// directory, device or other special file with an artifact.
fn regular_file(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !is_link(&meta) => Ok(true),
        Ok(_) => Err(format!("{} is not a regular file", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_error(path, &e)),
    }
}

fn file_digest(path: &Path) -> Result<(u64, String), String> {
    fs::File::open(path)
        .and_then(|mut file| sha256_reader(&mut file))
        .map_err(|e| io_error(path, &e))
}

/// The backup and install moves can fail independently. A target occupied
/// after a failed install belongs to someone else, never to this run.
struct FileChange {
    target: PathBuf,
    backup: Option<PathBuf>,
    installed: Option<ArtifactRecord>,
}

impl FileChange {
    fn install(&mut self, staged: &Path, record: ArtifactRecord) -> Result<(), String> {
        if regular_file(&self.target)? {
            return Err(format!(
                "{} appeared during publication",
                self.target.display()
            ));
        }
        fs::rename(staged, &self.target).map_err(|e| io_error(&self.target, &e))?;
        self.installed = Some(record);
        Ok(())
    }

    fn undo(&self, destination: &Destination) -> Result<(), String> {
        destination.check_dirs(&destination.path(), None)?;
        let occupied = regular_file(&self.target)?;
        if occupied {
            let Some(record) = &self.installed else {
                return Err("destination occupied before installation".into());
            };
            // Hash only during rollback. Even a regular file may now contain
            // someone else's edits, which must not be removed or overwritten.
            let (bytes, digest) = file_digest(&self.target)?;
            if bytes != record.bytes() || digest != record.sha256() {
                return Err("installed file has changed".into());
            }
        }
        if let Some(backup) = &self.backup {
            destination.check_dirs(backup.parent().expect("backup folder"), None)?;
            if !regular_file(backup)? {
                return Err(format!("missing backup {}", backup.display()));
            }
            // Replace our install in one move. On failure keep both files.
            fs::rename(backup, &self.target).map_err(|e| io_error(backup, &e))?;
        } else if occupied {
            fs::remove_file(&self.target).map_err(|e| io_error(&self.target, &e))?;
        }
        Ok(())
    }
}

/// A run's staging folder and every change it makes under the project folder.
/// Dropping it undoes those changes unless [`Self::keep`] was called.
///
/// The worker owns it while the bridge runs, so an abandoned run is cleared
/// only once nothing writes to it any more.
pub(crate) struct StagedOutput {
    destination: Destination,
    staging: PathBuf,
    /// Staged files and the index records they will have.
    files: Vec<(ArtifactRecord, PathBuf)>,
    /// Every backup and install, including unfinished pairs.
    published: Vec<FileChange>,
    kept: bool,
}

impl StagedOutput {
    pub(crate) fn create(destination: Destination) -> Result<Self, String> {
        let mut output = Self {
            staging: PathBuf::new(),
            destination,
            files: Vec::new(),
            published: Vec::new(),
            kept: false,
        };
        // Declared after `output`, whose drop takes the same lock.
        let mut created = lock_created_dirs();
        let (parent, name) = output
            .destination
            .dir
            .rsplit_once('/')
            .ok_or("bad output folder")?;
        let parent = output.destination.root.join(parent);
        output.destination.check_dirs(&parent, Some(&mut created))?;
        output.staging = create_staging_dir(&parent, name)?;
        for folder in [output.bridge_dir(), output.replaced_dir()] {
            fs::create_dir(&folder).map_err(|e| io_error(&folder, &e))?;
        }
        drop(created);
        Ok(output)
    }

    pub(crate) fn staging(&self) -> &Path {
        &self.staging
    }

    /// Folder the bridge writes into.
    pub(crate) fn bridge_dir(&self) -> PathBuf {
        self.staging.join("bridge")
    }

    /// Folder that holds replaced files until the run is kept.
    fn replaced_dir(&self) -> PathBuf {
        self.staging.join("replaced")
    }

    /// Hashes a staged file and adds it to the ones to publish. Meant for the
    /// worker, because the files can be large.
    pub(crate) fn add_file(&mut self, uri: &str, staged: PathBuf) -> Result<(), String> {
        let file_name = staged
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("bad artifact path {}", staged.display()))?;
        if !regular_file(&staged)? {
            return Err(format!("missing artifact {}", staged.display()));
        }
        let (bytes, sha256) = file_digest(&staged)?;
        let path = format!("{}/{file_name}", self.destination.dir);
        let record = ArtifactRecord::new(uri, &path, &sha256, bytes)?;
        if record.path() != path {
            return Err(format!("bad artifact file name {file_name:?}"));
        }
        self.files.push((record, staged));
        Ok(())
    }

    /// Check the entire set before replacing anything, then recheck each
    /// destination at the move. The lock serializes Studio's file operations,
    /// not concurrent mutations by another process. `index` is the caller's
    /// private candidate and must be discarded on failure.
    pub(crate) fn publish(&mut self, index: &mut ArtifactIndex) -> Result<usize, String> {
        let mut created = lock_created_dirs();
        self.destination
            .check_dirs(&self.destination.path(), Some(&mut created))?;
        self.destination.check_dirs(&self.replaced_dir(), None)?;
        let mut names = BTreeSet::new();
        for (record, staged) in &self.files {
            if !names.insert(record.path().to_ascii_lowercase()) {
                return Err(format!("duplicate live artifact {}", record.path()));
            }
            regular_file(&self.destination.root.join(record.path()))?;
            if !regular_file(staged)? {
                return Err(format!("missing artifact {}", staged.display()));
            }
        }
        for (record, _) in &self.files {
            index.insert(record.clone())?;
        }
        self.install_files()
    }

    fn install_files(&mut self) -> Result<usize, String> {
        let files = std::mem::take(&mut self.files);
        let count = files.len();
        self.published.reserve(count);
        for (record, staged) in files {
            self.backup(&record)?.install(&staged, record)?;
        }
        Ok(count)
    }

    fn backup(&mut self, record: &ArtifactRecord) -> Result<&mut FileChange, String> {
        self.destination
            .check_dirs(&self.destination.path(), None)?;
        let target = self.destination.root.join(record.path());
        let backup = if regular_file(&target)? {
            self.destination.check_dirs(&self.replaced_dir(), None)?;
            let held = self
                .replaced_dir()
                .join(target.file_name().expect("artifact name"));
            if regular_file(&held)? {
                return Err(format!("backup path occupied: {}", held.display()));
            }
            fs::rename(&target, &held).map_err(|e| io_error(&target, &e))?;
            Some(held)
        } else {
            None
        };
        self.published.push(FileChange {
            target,
            backup,
            installed: None,
        });
        Ok(self.published.last_mut().expect("just recorded"))
    }

    /// Roll back before returning a publication or project-index error so the
    /// caller receives the original cause and every manual recovery location.
    pub(crate) fn rollback_error(mut self, mut cause: String) -> String {
        let _created = lock_created_dirs();
        for detail in self.rollback() {
            cause.push_str("; ");
            cause.push_str(&detail);
        }
        cause
    }

    fn rollback(&mut self) -> Vec<String> {
        let mut errors = Vec::new();
        for change in self.published.drain(..).rev() {
            if let Err(error) = change.undo(&self.destination) {
                let target = change.target.display();
                errors.push(match change.backup {
                    Some(backup) => format!(
                        "failed to restore {target}: {error}; recovery backup: {}",
                        backup.display()
                    ),
                    None => format!("failed to undo publication of {target}: {error}"),
                });
            }
        }
        errors
    }

    /// Makes the published files permanent.
    pub(crate) fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for StagedOutput {
    fn drop(&mut self) {
        let mut created = lock_created_dirs();
        if self.kept {
            let _ = fs::remove_dir_all(&self.staging);
        } else {
            // Fallback for unwinding. Do not panic if stderr is unavailable.
            for detail in self.rollback() {
                use std::io::Write;
                let _ = writeln!(std::io::stderr(), "live rollback: {detail}");
            }
            self.destination.clear_uncommitted(&self.staging);
        }
        for dir in self.destination.folders() {
            if self.kept {
                created.remove(&dir);
            } else if created.contains(&dir) {
                // Fails, as it should, on a folder that something else now uses.
                match fs::remove_dir(&dir) {
                    Err(e) if e.kind() != ErrorKind::NotFound => {}
                    _ => {
                        created.remove(&dir);
                    }
                }
            }
        }
    }
}

fn create_staging_dir(parent: &Path, name: &str) -> Result<PathBuf, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    for _ in 0..MAX_STAGING_ATTEMPTS {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = parent.join(format!(".{name}.staging-{}-{id}", std::process::id()));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_error(&dir, &e)),
        }
    }
    Err(format!("no free staging folder in {}", parent.display()))
}

fn io_error(path: &Path, error: &std::io::Error) -> String {
    format!("{}: {error}", path.display())
}

impl DesktopStudioApp {
    /// Runs one live verb, or answers `query artifacts`.
    pub(crate) fn live_command(&mut self, tokens: &[&str]) -> Result<String, String> {
        if let ["query", "artifacts"] = tokens {
            return self.artifacts_query();
        }
        let run = self.prepare_live(tokens)?;
        self.run_live(run)
    }

    fn prepare_live(&self, tokens: &[&str]) -> Result<LiveRun, String> {
        match tokens {
            ["eda_live_thermal", name, loads @ ..] if !loads.is_empty() => {
                prepare_eda_thermal(self, name, loads)
            }
            ["geo_live_terrain", name, rest @ ..] if rest.len() <= 1 => {
                prepare_geo_terrain(self, name, rest.first())
            }
            ["sim_live_case", name, rest @ ..] if rest.len() <= 1 => {
                prepare_sim_case(self, name, rest.first())
            }
            ["dcc_live_bundle", name, rest @ ..] if rest.len() <= 1 => {
                prepare_level_bundle(self, name, rest.first())
            }
            ["daw_live_mixdown", name, rest @ ..] if rest.len() <= 1 => {
                prepare_daw_mixdown(self, name, rest.first())
            }
            ["image_live_pbr", name, channels @ ..] => prepare_pbr_layers(self, name, channels),
            ["media_live_delivery", name, rest @ ..] if rest.len() <= 1 => {
                prepare_media_delivery(self, name, rest.first())
            }
            ["dcc_live_lod", name, ratios @ ..] => prepare_model_lod(self, name, ratios),
            ["cad_live_fem", name, material, args @ ..] if !args.is_empty() => {
                prepare_cad_fem(self, name, material, args)
            }
            _ => {
                let verb = tokens.first().copied().unwrap_or_default();
                Err(verb_registry::find(verb).map_or_else(
                    || format!("no handler for live verb '{verb}'"),
                    |spec| format!("usage: {}", spec.usage),
                ))
            }
        }
    }

    /// `media_deliver <out> [start end]`, playing the files clips are bound to.
    ///
    /// [`Self::deliver_media_4k`] renders generated content only, so it handles
    /// timelines without bound clips.
    pub(crate) fn deliver_media_movie(&mut self, tokens: &[&str]) -> Result<String, String> {
        if self.media_footage().is_empty() {
            return self.media_deliver_command(tokens);
        }
        let frame = |what: &str, text: &str| {
            text.parse::<u64>()
                .map_err(|_| format!("invalid {what} frame '{text}'"))
        };
        let (out, range) = match tokens {
            [_, out] => (*out, None),
            [_, out, start, end] => (*out, Some(frame("start", start)?..frame("end", end)?)),
            _ => {
                let usage = verb_registry::find("media_deliver").map_or("", |spec| spec.usage);
                return Err(format!("usage: {usage}"));
            }
        };
        let report = self.deliver_footage_movie(Path::new(out), range)?;
        let m = &report.manifest;
        Ok(format!(
            "frames={};size={}x{};video={};audio={};samples={};av_equal={};sha256={};manifest={}",
            m.frame_count,
            m.width,
            m.height,
            m.video_codec,
            m.audio_codec,
            m.audio_sample_count,
            m.av_duration_equal,
            m.sha256_hex,
            report
                .manifest_path
                .as_deref()
                .map_or_else(String::new, |p| p.display().to_string()),
        ))
    }

    /// As [`Self::deliver_media_4k`], from a timeline that plays bound files.
    fn deliver_footage_movie(
        &mut self,
        output: &Path,
        range: Option<Range<u64>>,
    ) -> Result<DeliveryReport, String> {
        let config = MediaWorkspaceConfig::LIVE;
        let timeline = footage_timeline(self, config)?;
        if timeline.frame_count() == 0 {
            return Err("Media timeline is empty".into());
        }
        let mixdown = MixdownSpec::from_media_workspace(&timeline)?;
        let codec = match output.extension() {
            Some(ext) if ext.eq_ignore_ascii_case("mov") => MovieAudioCodec::Pcm16,
            _ => MovieAudioCodec::Aac { bitrate_kbps: 256 },
        };
        let mut delivery = DeliveryConfig::uhd_4k(output, config.fps)
            .with_manifest_path(manifest_path_for(output))
            .with_audio_codec(codec);
        if let Some(range) = range {
            delivery = delivery.with_range(range);
        }
        let report = DeliveryJob::new(delivery)
            .and_then(|job| {
                job.deliver(
                    timeline.edit(),
                    timeline.source().clone(),
                    &mixdown,
                    &mut |_| {},
                )
            })
            .map_err(|e| e.to_string())?;
        self.mode_status = format!(
            "Delivered {} ({} frames)",
            report.output_path.display(),
            report.movie.frames
        );
        Ok(report)
    }

    /// Every media clip with the file it plays, for the `media_footage` verb.
    pub(crate) fn media_footage_report(&self) -> String {
        let footage = self.media_footage();
        let clips = &self.workspace.interactive.media.clips;
        let mut reply = format!("clips={};bound={}", clips.len(), footage.len());
        for clip in clips {
            let kind = if clip.track == 0 { "video" } else { "audio" };
            let content = match footage.iter().find(|f| f.clip_id == clip.id) {
                None => "generated".to_owned(),
                Some(bound) => {
                    let mut text = clean(&bound.footage.path.display().to_string());
                    if let Some(problem) = &bound.problem {
                        text.push_str(&format!(" ({})", clean(&problem.to_string())));
                    }
                    text
                }
            };
            reply.push_str(&format!(
                ";{}:{kind}:{}={content}",
                clip.id,
                clean(&clip.name)
            ));
        }
        reply
    }

    /// Returns metadata for the last imported real GeoTIFF terrain, checking
    /// the current session's `AssetDb` first and then the saved project
    /// document (`geo_imported_terrain`) when reopened from disk.
    pub fn remembered_geo_terrain(&self) -> Result<Option<RememberedGeoTerrain>, String> {
        if let Some(info) = geo_real_import::last_imported_terrain(&self.workspace.context.doc)? {
            return Ok(Some(info));
        }
        match self.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY) {
            Some(payload) => geo_real_import::decode_remembered_terrain(&payload).map(Some),
            None => Ok(None),
        }
    }

    /// Returns `true` when a real terrain has been imported in this session or
    /// remembered in the open project.
    #[must_use]
    pub fn has_imported_geo_terrain(&self) -> bool {
        self.remembered_geo_terrain().ok().flatten().is_some()
    }

    /// Stages the last imported terrain metadata into the open project's
    /// studio documents so it survives project save and reopen.
    pub fn sync_remembered_geo_terrain_doc(&mut self) -> Result<bool, String> {
        let Some(info) = geo_real_import::last_imported_terrain(&self.workspace.context.doc)?
        else {
            return Ok(false);
        };
        let encoded = geo_real_import::encode_remembered_terrain(&info)?;
        self.set_project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY, encoded)?;
        Ok(true)
    }

    /// Runs `geo_live_terrain` on an explicit GeoTIFF path, the last imported
    /// terrain by default, or Geo Studio's active preset when none was imported.
    pub fn run_geo_live_terrain(
        &mut self,
        name: &str,
        dem: Option<&Path>,
    ) -> Result<String, String> {
        let dem_str = dem
            .map(|p| {
                p.to_str()
                    .ok_or_else(|| format!("DEM path is not valid UTF-8: {}", p.display()))
            })
            .transpose()?;
        let run = prepare_geo_terrain(self, name, dem_str.as_ref())?;
        self.run_live(run)
    }

    /// Runs `sim_live_case` on the open Sim Analysis case/document, matching
    /// the Sim Studio UI solve (`check_mesh = false`) or 2x mesh check
    /// (`check_mesh = true`).
    pub fn run_sim_live_case(&mut self, name: &str, check_mesh: bool) -> Result<String, String> {
        let option = check_mesh.then_some("check_mesh");
        let run = prepare_sim_case(self, name, option.as_ref())?;
        self.run_live(run)
    }

    /// Checks the project's indexed files against the disk.
    fn artifacts_query(&self) -> Result<String, String> {
        let records = self.artifact_index()?.len();
        let report = self.check_project_artifacts()?;
        let mut reply = format!(
            "records={records};intact={};bad={}",
            report.intact,
            report.issues.len()
        );
        if let Some(issue) = report.issues.first() {
            reply.push_str(&format!(";first_bad={}", clean(&issue.to_string())));
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod restore_tests {
    use super::*;

    struct Project(PathBuf);

    // Index paths contain forward slashes, but joining path components can
    // introduce Windows separators into the same filesystem path.
    fn assert_names_path(error: &str, path: &Path) {
        let expected = path.to_string_lossy().replace('\\', "/");
        assert!(
            error.replace('\\', "/").contains(&expected),
            "missing {expected} in {error}"
        );
    }

    impl Project {
        fn new() -> Self {
            Self(crate::scratch::create_dir(
                std::env::temp_dir(),
                "live-restore",
            ))
        }

        fn stage(&self) -> StagedOutput {
            let dest = Destination::new(&self.0.join("demo.bssession"), "game", "arena").unwrap();
            let mut output = StagedOutput::create(dest).unwrap();
            for name in ["first", "second", "third"] {
                let staged = output.bridge_dir().join(name);
                fs::write(&staged, format!("new {name}")).unwrap();
                output.add_file(&format!("game://{name}"), staged).unwrap();
            }
            output
        }
    }

    impl Drop for Project {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_blocked_last_destination_is_rejected_before_moving_the_first_file() {
        let project = Project::new();
        let mut output = project.stage();
        let dest = output.destination.path();
        fs::create_dir_all(dest.join("third")).unwrap();
        fs::write(dest.join("first"), b"previous").unwrap();
        fs::write(dest.join("third/foreign"), b"untouched").unwrap();

        let mut index = ArtifactIndex::new();
        let error = output.publish(&mut index).unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");
        // Check before Drop has any chance to repair an early move.
        assert_eq!(fs::read(dest.join("first")).unwrap(), b"previous");
        assert!(!dest.join("second").exists());
        assert_eq!(fs::read(dest.join("third/foreign")).unwrap(), b"untouched");
        assert!(index.is_empty());
        assert_eq!(fs::read_dir(output.replaced_dir()).unwrap().count(), 0);
    }

    #[test]
    fn unwind_preserves_a_blocked_backup_and_restores_every_other_file() {
        let project = Project::new();
        let mut output = project.stage();
        let dest = output.destination.path();
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("first"), b"old first").unwrap();
        fs::write(dest.join("third"), b"old third").unwrap();
        let backup = output.replaced_dir().join("third");
        output.publish(&mut ArtifactIndex::new()).unwrap();
        assert_eq!(fs::read(&backup).unwrap(), b"old third");

        // Another writer occupies the last target before the index can commit.
        fs::remove_file(dest.join("third")).unwrap();
        fs::create_dir(dest.join("third")).unwrap();
        fs::write(dest.join("third/foreign"), b"untouched").unwrap();
        let result = std::panic::catch_unwind(move || {
            let _uncommitted = output;
            panic!("interrupted before index commit");
        });
        assert!(result.is_err());
        assert_eq!(fs::read(dest.join("first")).unwrap(), b"old first");
        assert!(!dest.join("second").exists());
        assert_eq!(fs::read(dest.join("third/foreign")).unwrap(), b"untouched");
        assert_eq!(fs::read(backup).expect("recoverable backup"), b"old third");
    }

    #[test]
    fn rollback_leaves_a_replaced_or_edited_install_alone() {
        let project = Project::new();
        let mut output = project.stage();
        let dest = output.destination.path();
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("first"), b"old first").unwrap();
        let backup = output.replaced_dir().join("first");
        output.publish(&mut ArtifactIndex::new()).unwrap();
        // Same length as the installed files, different bytes.
        fs::write(dest.join("first"), b"his first").unwrap();
        fs::write(dest.join("second"), b"her second").unwrap();
        drop(output);
        assert_eq!(fs::read(dest.join("first")).unwrap(), b"his first");
        assert_eq!(fs::read(dest.join("second")).unwrap(), b"her second");
        assert!(!dest.join("third").exists());
        assert_eq!(fs::read(backup).unwrap(), b"old first");
    }

    #[test]
    fn interrupted_backup_and_install_moves_undo_earlier_changes() {
        for name in ["first", "second", "third"] {
            for stop_at_backup in [true, false] {
                let project = Project::new();
                let mut output = project.stage();
                let dest = output.destination.path();
                let staging = output.staging().to_owned();
                fs::create_dir_all(&dest).unwrap();
                fs::write(dest.join(name), b"prior").unwrap();
                if stop_at_backup {
                    // Earlier entries are new, so the first backup is this one.
                    fs::remove_dir(output.replaced_dir()).unwrap();
                } else {
                    // The source disappears after preflight, so the install move
                    // fails after the original was already moved into staging.
                    fs::remove_file(output.bridge_dir().join(name)).unwrap();
                }
                let cause = output.install_files().unwrap_err();
                let failed_path = if stop_at_backup {
                    output.replaced_dir()
                } else {
                    dest.join(name)
                };
                assert_names_path(&cause, &failed_path);
                assert_eq!(output.rollback_error(cause.clone()), cause);
                assert_eq!(fs::read(dest.join(name)).unwrap(), b"prior");
                assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);
                assert!(!staging.exists());
            }
        }
    }

    #[test]
    fn failed_restore_reports_the_backup_and_keeps_the_new_occupant() {
        let project = Project::new();
        let mut output = project.stage();
        let dest = output.destination.clone();
        let target = dest.path().join("first");
        let backup = output.replaced_dir().join("first");
        let staging = output.staging().to_owned();
        fs::create_dir_all(dest.path()).unwrap();
        fs::write(&target, b"original").unwrap();

        let (record, staged) = output.files.remove(0);
        let change = output.backup(&record).unwrap();
        fs::write(&target, b"new occupant").unwrap();
        let cause = change.install(&staged, record).unwrap_err();
        let error = output.rollback_error(cause.clone());
        assert!(error.starts_with(&cause), "{error}");
        assert_names_path(&error, &backup);
        assert_names_path(&error, &target);
        dest.clear_abandoned(&staging);
        assert_eq!(fs::read(&target).unwrap(), b"new occupant");
        assert_eq!(fs::read(&backup).unwrap(), b"original");
    }

    #[cfg(unix)]
    #[test]
    fn rollback_does_not_follow_a_redirected_destination_folder() {
        let project = Project::new();
        let mut output = project.stage();
        let dest = output.destination.path();
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("first"), b"original").unwrap();
        let backup = output.replaced_dir().join("first");
        output.publish(&mut ArtifactIndex::new()).unwrap();

        let foreign = project.0.join("elsewhere");
        fs::rename(&dest, &foreign).unwrap();
        std::os::unix::fs::symlink(&foreign, &dest).unwrap();
        let error = output.rollback_error("index failure".into());
        assert_names_path(&error, &backup);
        assert_eq!(fs::read(backup).unwrap(), b"original");
        for name in ["first", "second", "third"] {
            assert_eq!(
                fs::read_to_string(foreign.join(name)).unwrap(),
                format!("new {name}")
            );
        }
    }
}
