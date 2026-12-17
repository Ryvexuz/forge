//! All 9 first-class Broadsword Studio presets & verification pipelines (Nodes 4.3–4.11).

use std::collections::BTreeMap;

use asset_db::AssetKind;
use live_link::MaterialSpec;

use super::shell::{StudioMode, StudioWorkspace};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StudioId {
    Dcc,
    ImageTexture,
    Cad,
    Media,
    Audio,
    SimAnalysis,
    DevSelfHost,
    Eda,
    Geo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudioPreset {
    pub id: StudioId,
    pub roadmap_node: &'static str,
    pub title: &'static str,
    pub default_mode: StudioMode,
    pub panels: &'static [&'static str],
    pub done_when: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowOutcome {
    pub studio: StudioId,
    pub node: &'static str,
    pub artifact_uri: String,
    pub asset_version: u64,
    pub content_hash: u64,
}

pub fn all_studio_presets() -> Vec<StudioPreset> {
    vec![
        StudioPreset {
            id: StudioId::Dcc,
            roadmap_node: "4.3",
            title: "DCC Studio",
            default_mode: StudioMode::Model,
            panels: &["Outliner", "SculptViewport", "RigTree", "ShaderGraph"],
            done_when: "Model, rig, animate and render a character from nothing",
        },
        StudioPreset {
            id: StudioId::ImageTexture,
            roadmap_node: "4.4",
            title: "Image and Texture Studio",
            default_mode: StudioMode::Paint,
            panels: &["Canvas", "Layers", "BrushRack", "PbrExport"],
            done_when: "A hero asset is painted, textured and exported",
        },
        StudioPreset {
            id: StudioId::Cad,
            roadmap_node: "4.5",
            title: "CAD Studio",
            default_mode: StudioMode::Cad,
            panels: &["FeatureTree", "SketchConstraints", "AssemblyMates", "CamGcode"],
            done_when: "A real part is designed and then 3D printed or milled",
        },
        StudioPreset {
            id: StudioId::Media,
            roadmap_node: "4.6",
            title: "Media Studio",
            default_mode: StudioMode::Media,
            panels: &["TimelineNle", "NodeCompositor", "ColorWheels", "Delivery"],
            done_when: "A finished video with a mixed soundtrack is delivered",
        },
        StudioPreset {
            id: StudioId::Audio,
            roadmap_node: "4.7",
            title: "Audio Studio",
            default_mode: StudioMode::Audio,
            panels: &["Tracks", "PianoRoll", "MixerRack", "MasterBus"],
            done_when: "A finished mixed track",
        },
        StudioPreset {
            id: StudioId::SimAnalysis,
            roadmap_node: "4.8",
            title: "Sim and Analysis Studio",
            default_mode: StudioMode::Sim,
            panels: &["FemMesh", "CfdField", "BlockDiagram", "MatrixNotebook"],
            done_when: "The whole benchmark suite passes from one app",
        },
        StudioPreset {
            id: StudioId::DevSelfHost,
            roadmap_node: "4.9",
            title: "Dev Studio",
            default_mode: StudioMode::Dev,
            panels: &["CodeEditor", "SemanticIndex", "DapDebugger", "Flamegraph"],
            done_when: "You develop Broadsword inside Broadsword (the self-hosting milestone)",
        },
        StudioPreset {
            id: StudioId::Eda,
            roadmap_node: "4.10",
            title: "EDA Studio",
            default_mode: StudioMode::Eda,
            panels: &["Schematic", "PcbLayout", "DrcChecker", "GerberPreview"],
            done_when: "A board gets manufactured and works",
        },
        StudioPreset {
            id: StudioId::Geo,
            roadmap_node: "4.11",
            title: "Geo Studio",
            default_mode: StudioMode::Geo,
            panels: &["MapCanvas", "OsmLayers", "DemElevation", "GameTerrainBridge"],
            done_when: "A printed map is produced, and real terrain feeds into the game engine",
        },
    ]
}

pub fn execute_studio_preset(
    ws: &mut StudioWorkspace,
    studio: StudioId,
) -> Result<WorkflowOutcome, String> {
    let preset = all_studio_presets()
        .into_iter()
        .find(|p| p.id == studio)
        .ok_or_else(|| format!("unknown studio preset {studio:?}"))?;

    if !matches!((studio, ws.active_mode),
        (StudioId::ImageTexture, StudioMode::Engine) | (StudioId::Media, StudioMode::Edit))
    {
        ws.switch_mode(preset.default_mode);
    }
    let mut meta = BTreeMap::new();
    meta.insert("studio".into(), preset.title.to_string());
    meta.insert("node".into(), preset.roadmap_node.to_string());

    let (uri, kind, payload): (String, AssetKind, Vec<u8>) = match studio {
        StudioId::Dcc | StudioId::ImageTexture => {
            let paint = &mut ws.interactive.paint;
            let db = &mut ws.context.doc.db;
            let uri = if studio == StudioId::Dcc {
                paint.bind_dcc_preview(db)?;
                super::interactive::PREVIEW
            } else {
                if paint.stroke_count == 0 {
                    paint.begin_stroke();
                    paint.paint_dab(0.5, 0.5);
                }
                paint.commit_to_asset_db(db)?;
                crate::session::SOURCE
            };
            ws.context.selected_uri = Some(crate::session::SOURCE.into());
            return outcome(ws, &preset, uri.into());
        }
        StudioId::Cad => {
            let (step_uri, step_txt) = ws.interactive.cad.export_step_and_publish(&mut ws.context.doc)?;
            let summary = live_link::step_brep_summary(&step_txt);
            let rec = ws
                .context
                .doc
                .publish_cad_part(
                    "motor_mount_v1",
                    [0.12, 0.08, 0.03],
                    MaterialSpec::aluminum_6061(),
                    summary.vertex_count.max(1),
                    summary.triangle_count.max(1),
                )
                .map_err(|e| e.to_string())?;
            let (gcode_uri, gcode_txt) = ws
                .interactive
                .cad
                .export_gcode_and_publish(&mut ws.context.doc)?;
            if let Some(step_rec) = ws.context.doc.db.get_by_uri(&step_uri).map(|r| r.id) {
                let _ = ws.context.doc.db.add_dependency(step_rec, rec.asset_id);
            }
            if let Some(gcode_rec) = ws.context.doc.db.get_by_uri(&gcode_uri).map(|r| r.id) {
                let _ = ws.context.doc.db.add_dependency(gcode_rec, rec.asset_id);
            }
            (gcode_uri, AssetKind::Generic, gcode_txt.into_bytes())
        }
        StudioId::Media => {
            let (uri, edl) = ws
                .interactive
                .media
                .export_edl_and_publish(&mut ws.context.doc)?;
            (uri, AssetKind::Generic, edl.into_bytes())
        }
        StudioId::Audio => {
            let wav = ws.interactive.audio.synthesize_wav();
            (
                "audio://masters/track_01_master.wav".to_string(),
                AssetKind::Audio,
                wav,
            )
        }
        StudioId::SimAnalysis => {
            // This preset is a preview. Keep it separate from the published study.
            let mut preview = ws.interactive.sim.clone();
            preview.solve_fem();
            let sf = preview.safety_factor.map_or_else(|| "null".into(), |v| v.to_string());
            let hz = preview.natural_freq_hz.map_or_else(|| "null".into(), |v| v.to_string());
            (
                "sim://benchmarks/suite_report".to_string(),
                AssetKind::Generic,
                format!(
                    "model=1d_euler_bernoulli_analytic;full_3d_fem=not_run;cfd=not_run;preset={};load_kn={};E_gpa={};length_m={};sf={sf};freq_hz={hz}",
                    preview.preset_name(), preview.load_kn, preview.stiffness_gpa, preview.length_m
                )
                .into_bytes(),
            )
        }
        StudioId::DevSelfHost => (
            "dev://workspace/broadsword_selfhost".to_string(),
            AssetKind::Script,
            format!(
                "workspace=projects/forge;crates_scanned={};editing={}",
                ws.interactive.dev.crates.len(),
                ws.interactive.dev.editing
            )
            .into_bytes(),
        ),
        StudioId::Eda => {
            let (uri, gbr, _drl) = ws
                .interactive
                .eda
                .export_gerber_and_publish(&mut ws.context.doc)?;
            (uri, AssetKind::Generic, gbr.into_bytes())
        }
        StudioId::Geo => {
            let level = ws.interactive.geo.build_playable_level(&mut ws.context.doc)?;
            let (nx, nz) = ws.interactive.geo.last_dem_dims;
            let verts = nx * nz;
            let tris = nx.saturating_sub(1) * nz.saturating_sub(1) * 2;
            let _ = ws
                .context
                .doc
                .publish_cad_part(
                    "geo_terrain_patch",
                    [
                        f64::from(level.terrain_world_size),
                        f64::from(ws.interactive.geo.elevation_scale),
                        f64::from(level.terrain_world_size),
                    ],
                    MaterialSpec::structural_steel(),
                    verts,
                    tris,
                )
                .map_err(|e| e.to_string())?;
            let (svg_uri, svg_txt) = ws
                .interactive
                .geo
                .export_contour_svg_and_publish(&mut ws.context.doc)?;
            (svg_uri, AssetKind::Generic, svg_txt.into_bytes())
        }
    };

    ws.context.doc.db.upsert(&uri, kind, payload, meta);
    ws.context.selected_uri = Some(uri.clone());
    outcome(ws, &preset, uri)
}

fn outcome(ws: &StudioWorkspace, preset: &StudioPreset, uri: String) -> Result<WorkflowOutcome, String> {
    let rec = ws.context.doc.db.get_by_uri(&uri).ok_or("missing stored studio artifact")?;
    Ok(WorkflowOutcome {
        studio: preset.id,
        node: preset.roadmap_node,
        artifact_uri: uri,
        asset_version: rec.version,
        content_hash: rec.content_hash,
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StudioAction {
    CadCycleSolid,
    CadExportStep,
    CadOcctBrepExportStep(crate::cad_workspace::OcctBrepPreset),
    CadOcctBrepExportGcode(crate::cad_workspace::OcctBrepPreset),
    GeoCyclePreset,
    GeoBuildLevel,
    GeoExportContourSvg,
    GeoImportRealPrintMap,
    PaintDabAndCommit { u: f32, v: f32 },
    AudioToggleStep { track: usize, step: usize },
    AudioSynthesizeWav,
    MediaExportEdl,
    EdaExportGerber,
    SimRunSolve,
    SimRunSuite,
    SimRunSuiteFault(sim_studio::FaultTarget),
}

pub fn apply_studio_action(ws: &mut StudioWorkspace, action: StudioAction) -> Result<String, String> {
    match action {
        StudioAction::CadCycleSolid => {
            ws.switch_mode(StudioMode::Cad);
            ws.interactive.cad.cycle_solid();
            Ok(ws.interactive.cad.solid_name().to_string())
        }
        StudioAction::CadExportStep => {
            ws.switch_mode(StudioMode::Cad);
            let (uri, _) = ws.interactive.cad.export_step_and_publish(&mut ws.context.doc)?;
            ws.context.selected_uri = Some(uri.clone());
            Ok(uri)
        }
        StudioAction::CadOcctBrepExportStep(preset) => {
            let (uri, _) = ws
                .interactive
                .cad
                .export_occt_brep_step_and_publish(preset, &mut ws.context.doc)?;
            ws.switch_mode(StudioMode::Cad);
            ws.context.selected_uri = Some(uri.clone());
            Ok(uri)
        }
        StudioAction::CadOcctBrepExportGcode(preset) => {
            let (uri, _) = ws.interactive.cad.export_occt_brep_gcode_and_publish(
                preset,
                &mut ws.context.doc,
                crate::cad_workspace::CamPlanMode::Auto,
            )?;
            ws.switch_mode(StudioMode::Cad);
            ws.context.selected_uri = Some(uri.clone());
            Ok(uri)
        }
        StudioAction::GeoCyclePreset => {
            ws.switch_mode(StudioMode::Geo);
            ws.interactive.geo.cycle_preset();
            Ok(ws.interactive.geo.loaded_dem_name.clone())
        }
        StudioAction::GeoBuildLevel => {
            ws.switch_mode(StudioMode::Geo);
            let level = ws.interactive.geo.build_playable_level(&mut ws.context.doc)?;
            let uri = format!("geo://levels/{}.bslevel", level.name);
            ws.context.selected_uri = Some(uri.clone());
            Ok(uri)
        }
        StudioAction::GeoExportContourSvg => {
            ws.switch_mode(StudioMode::Geo);
            let (uri, _) = ws
                .interactive
                .geo
                .export_contour_svg_and_publish(&mut ws.context.doc)?;
            ws.context.selected_uri = Some(uri.clone());
            Ok(uri)
        }
        StudioAction::GeoImportRealPrintMap => {
            ws.switch_mode(StudioMode::Geo);
            let cfg = crate::geo_real_import::default_fixture_config_auto().ok_or_else(|| {
                "no real GeoTIFF fixture found in domains/geo/gis-core/test_data".to_string()
            })?;
            let (_dataset, _map, _handoff, summary) = crate::geo_real_import::run_geo_real_pipeline(
                &cfg,
                &crate::geo_real_import::PrintMapOptions::default(),
                &mut ws.context.doc,
            )?;
            ws.interactive.geo.loaded_dem_name = summary.name;
            ws.interactive.geo.last_dem_dims = summary.dims;
            ws.interactive.geo.last_svg_bytes = summary.svg_bytes;
            ws.context.selected_uri = Some(summary.svg_uri.clone());
            Ok(summary.svg_uri)
        }
        StudioAction::PaintDabAndCommit { u, v } => {
            ws.switch_mode(StudioMode::Paint);
            ws.interactive.paint.begin_stroke();
            ws.interactive.paint.paint_dab(u, v);
            let ver = ws.interactive.paint.commit_to_asset_db(&mut ws.context.doc.db)?;
            let uri = "textures://hero/painted_albedo.png".to_string();
            ws.context.selected_uri = Some(uri.clone());
            Ok(format!("{uri}@v{ver}"))
        }
        StudioAction::AudioToggleStep { track, step } => {
            ws.switch_mode(StudioMode::Audio);
            ws.interactive.audio.toggle_step(track, step);
            Ok(format!("track={track};step={step}"))
        }
        StudioAction::AudioSynthesizeWav => {
            ws.switch_mode(StudioMode::Audio);
            let _ = ws
                .interactive
                .audio
                .synthesize_wav_and_publish(&mut ws.context.doc.db);
            let uri = "audio://masters/track_01_master.wav".to_string();
            ws.context.selected_uri = Some(uri.clone());
            Ok(uri)
        }
        StudioAction::MediaExportEdl => {
            ws.switch_mode(StudioMode::Media);
            let (uri, _) = ws
                .interactive
                .media
                .export_edl_and_publish(&mut ws.context.doc)?;
            ws.context.selected_uri = Some(uri.clone());
            Ok(uri)
        }
        StudioAction::EdaExportGerber => {
            ws.switch_mode(StudioMode::Eda);
            let (uri, _, _) = ws
                .interactive
                .eda
                .export_gerber_and_publish(&mut ws.context.doc)?;
            ws.context.selected_uri = Some(uri.clone());
            Ok(uri)
        }
        StudioAction::SimRunSolve => {
            ws.switch_mode(StudioMode::Sim);
            let uri = ws
                .interactive
                .sim
                .publish_fem_to_live_doc(&mut ws.context.doc)?;
            ws.context.selected_uri = Some(uri.clone());
            Ok(uri)
        }
        StudioAction::SimRunSuite => {
            ws.switch_mode(StudioMode::Sim);
            let receipt = ws
                .interactive
                .sim_suite
                .run_suite(&mut ws.context.doc, None)?;
            ws.context.selected_uri = Some(receipt.report_uri.clone());
            Ok(receipt.report_uri)
        }
        StudioAction::SimRunSuiteFault(target) => {
            ws.switch_mode(StudioMode::Sim);
            let _ = ws
                .interactive
                .sim_suite
                .run_suite(&mut ws.context.doc, Some(target))?;
            Err(format!("injected fault for {target} unexpectedly succeeded"))
        }
    }
}
