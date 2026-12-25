//! IW1-B / IW2 acceptance tests: headless save -> drop -> reopen roundtrip for
//! all 9 persisted Studio project documents (`image_doc`, `cad`, `dcc_stage`,
//! `media`, `sim_analysis`, `dev_workspace`, `eda_board`, `audio_daw`,
//! `geo_scene`),
//! dirty-tracking baselines, absent-doc reset, and fail-closed corruption with
//! zero partial mutation of an existing valid project.

use crate::scratch;

use std::fs;
use std::path::PathBuf;

use asset_db::sha256_hex;
use color::{ColorPipelineSpec, ocio::WorkingSpace};
use compositor::ColorWheelsGrade;
use desktop_studio::{
    DesktopStudioApp, StudioDoc, StudioSessionData,
    cad_workspace::{
        ActiveCadPart, CadWorkspace, DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
        DEFAULT_CAD_TESS_LIN_DEFLECTION_MM, DeferredCadPart, OcctBrepPreset, is_occt_available,
    },
    dcc_stage::{DccIkTarget, DccStageState},
    eda_board_doc::EdaBoardDocument,
    media_workspace::MediaWorkspaceConfig,
    project_docs,
    studio_shell::{ImageDocument, ImagePreviewChannel, StudioId},
};
use live_link::level::LevelBiome;
use parametric_cad::{
    codec::encode_document,
    history::CommandHistory,
    occt::{FLANGE_SKETCH_ID, FlangedBracketParams, build_flanged_bracket_document},
    settings::ParametricConfig,
};
use raster::layer::BlendMode;
use raster::paint::{BrushOptions, StylusDab};
use raster::tile::TILE_SIZE;
use timeline::{
    edit::Edit,
    time::{TICKS_PER_SECOND, Time},
};

fn test_dir(name: &str) -> PathBuf {
    scratch::create_dir(foundation::native::resolve_scratch_dir(None), name)
}

fn assert_image_docs_bit_exact(actual: &ImageDocument, expected: &ImageDocument) {
    assert_eq!(actual.width(), expected.width());
    assert_eq!(actual.height(), expected.height());
    assert_eq!(actual.stroke_count(), expected.stroke_count());
    assert_eq!(actual.layer_count(), expected.layer_count());

    let tiles_x = (expected.width() as usize).div_ceil(TILE_SIZE) as i32;
    let tiles_y = (expected.height() as usize).div_ceil(TILE_SIZE) as i32;

    for (idx, (a, e)) in actual
        .layers()
        .iter()
        .zip(expected.layers().iter())
        .enumerate()
    {
        assert_eq!(a.name, e.name, "layer {idx} name");
        assert_eq!(a.visible, e.visible, "layer {idx} visible");
        assert_eq!(
            a.opacity.to_bits(),
            e.opacity.to_bits(),
            "layer {idx} opacity"
        );
        assert_eq!(a.blend_mode, e.blend_mode, "layer {idx} blend_mode");
        assert_eq!(
            a.default_roughness.to_bits(),
            e.default_roughness.to_bits(),
            "layer {idx} default_roughness"
        );
        assert_eq!(
            a.default_metallic.to_bits(),
            e.default_metallic.to_bits(),
            "layer {idx} default_metallic"
        );

        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                match (a.tiles.tile_at(tx, ty), e.tiles.tile_at(tx, ty)) {
                    (Some(at), Some(et)) => {
                        for (p_idx, (ap, ep)) in
                            at.pixels().iter().zip(et.pixels().iter()).enumerate()
                        {
                            for c in 0..4 {
                                assert_eq!(
                                    ap[c].to_bits(),
                                    ep[c].to_bits(),
                                    "layer {idx} tile ({tx},{ty}) px {p_idx} ch {c}"
                                );
                            }
                        }
                    }
                    (None, None) => {}
                    (Some(at), None) => assert!(at.is_empty(), "unexpected tile ({tx},{ty})"),
                    (None, Some(et)) => assert!(et.is_empty(), "missing tile ({tx},{ty})"),
                }
            }
        }

        assert_eq!(
            a.mask.is_some(),
            e.mask.is_some(),
            "layer {idx} mask presence"
        );
        if let (Some(am), Some(em)) = (&a.mask, &e.mask) {
            for ty in 0..tiles_y {
                for tx in 0..tiles_x {
                    match (am.tile_at(tx, ty), em.tile_at(tx, ty)) {
                        (Some(at), Some(et)) => {
                            assert_eq!(at.len(), et.len());
                            for (p_idx, (av, ev)) in at.iter().zip(et.iter()).enumerate() {
                                assert_eq!(
                                    av.to_bits(),
                                    ev.to_bits(),
                                    "layer {idx} mask tile ({tx},{ty}) px {p_idx}"
                                );
                            }
                        }
                        (None, None) => {}
                        _ => panic!("layer {idx} mask tile ({tx},{ty}) presence mismatch"),
                    }
                }
            }
        }
    }
}

fn author_rich_image_doc(app: &mut DesktopStudioApp, variant: u8) {
    let doc = app
        .workspace
        .interactive
        .ensure_image_doc(128, 128)
        .expect("init image doc");
    let bg = if variant == 0 {
        [36, 72, 128, 255]
    } else {
        [140, 48, 32, 255]
    };
    doc.fill_layer_srgb(0, bg).expect("fill layer 0");
    doc.set_layer_pbr_params(0, 0.45, 0.15)
        .expect("layer 0 PBR");

    let ink = doc
        .add_layer(
            if variant == 0 {
                "Ink Glaze"
            } else {
                "Alt Overlay"
            },
            BlendMode::Multiply,
            if variant == 0 { 0.62 } else { 0.78 },
        )
        .expect("add layer 1");
    doc.set_layer_pbr_params(ink, 0.28, 0.84)
        .expect("layer 1 PBR");
    doc.paint_stylus_stroke(
        ink,
        &[
            StylusDab {
                center: [18.0, 22.0],
                pressure: 0.75,
                tilt_x: 0.1,
                tilt_y: -0.05,
                rotation: 0.0,
            },
            StylusDab {
                center: [84.0, 76.0],
                pressure: 0.95,
                tilt_x: 0.2,
                tilt_y: 0.1,
                rotation: 0.3,
            },
        ],
        [235, 110, 40, 255],
        BrushOptions::default(),
    )
    .expect("paint stylus stroke");
    doc.set_layer_mask_rect(ink, 12, 16, 64, 48, 0.65, 0.0)
        .expect("set mask rect");

    let spec = doc
        .add_solid_layer_srgb(
            "Hidden Specular",
            BlendMode::Screen,
            0.35,
            [220, 240, 255, 200],
            0.91,
            0.12,
        )
        .expect("add layer 2");
    doc.set_layer_visible(spec, false).expect("hide layer 2");

    app.workspace.interactive.image_active_layer = ink;
    app.workspace.interactive.image_preview_channel = if variant == 0 {
        ImagePreviewChannel::Orm
    } else {
        ImagePreviewChannel::Normal
    };
    app.workspace.interactive.image_stabilize = variant == 0;
}

fn sample_pcad_v1(flange_width_mm: f64, flange_depth_mm: f64) -> String {
    let cfg = ParametricConfig::default_config().expect("default parametric config");
    let params = FlangedBracketParams {
        flange_width_mm,
        flange_depth_mm,
        flange_thickness_mm: 15.0,
        ..FlangedBracketParams::default()
    };
    let doc = build_flanged_bracket_document(params).expect("flanged bracket doc");
    let hist = CommandHistory::new();
    encode_document(&doc, &hist, &cfg).expect("encode PCAD_V1")
}

fn author_rich_cad(app: &mut DesktopStudioApp, variant: u8) {
    let cad = &mut app.workspace.interactive.cad;
    if variant == 0 {
        cad.solid_kind_idx = 2;
        cad.dims_m = [0.24, 0.16, 0.09];
        cad.fillet_r_m = 0.011;
        cad.last_step_bytes = 2048;
        cad.last_tri_count = 420;
        cad.last_vert_count = 212;
        cad.last_step_face_count = 14;
    } else {
        cad.solid_kind_idx = 1;
        cad.dims_m = [0.31, 0.19, 0.13];
        cad.fillet_r_m = 0.008;
        cad.last_step_bytes = 3072;
        cad.last_tri_count = 640;
        cad.last_vert_count = 322;
        cad.last_step_face_count = 18;
    }

    let width_mm = if variant == 0 { 142.0 } else { 156.0 };
    if is_occt_available() {
        let mut ws = CadWorkspace::flanged_bracket(
            if variant == 0 {
                "bracket_roundtrip_a"
            } else {
                "bracket_roundtrip_b"
            },
            FlangedBracketParams::default(),
        )
        .expect("build live OCCT flanged bracket");
        ws.edit_dimension(FLANGE_SKETCH_ID, "flange_w", width_mm)
            .expect("edit flange_w dimension");
        app.set_cad_workspace(ws);
    } else {
        let pcad = sample_pcad_v1(width_mm, if variant == 0 { 96.0 } else { 104.0 });
        let deferred = DeferredCadPart::from_pcad_str(
            if variant == 0 {
                "bracket_deferred_a"
            } else {
                "bracket_deferred_b"
            },
            Some(OcctBrepPreset::FlangedBracketBrep),
            &pcad,
            DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
            DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
        )
        .expect("deferred PCAD_V1 part");
        app.set_active_cad_part(Some(ActiveCadPart::deferred(deferred)));
    }
}

fn author_rich_dcc_stage(app: &mut DesktopStudioApp, variant: u8) {
    app.dcc_stage_toggle_foot_ik().expect("toggle foot IK");
    app.dcc_stage_scrub_pose(if variant == 0 { 0.42 } else { 0.77 })
        .expect("scrub pose");
    app.workspace.interactive.dcc.scrub_step_sec = if variant == 0 { 0.125 } else { 0.5 };
    let session = app.dcc_stage_session().expect("dcc session");
    session.state.stage_name = if variant == 0 {
        "hero_lookdev_stage".to_owned()
    } else {
        "alt_dcc_stage".to_owned()
    };
    session.state.foot_ik.slope_deg = if variant == 0 { 14.5 } else { 6.0 };
    session.state.foot_ik.sole_offset = if variant == 0 { 0.04 } else { 0.09 };
    session.state.ik_targets = vec![DccIkTarget {
        effector: "left_arm".to_owned(),
        target: if variant == 0 {
            [0.35, 1.25, 0.42]
        } else {
            [-0.25, 1.10, 0.18]
        },
        pole: [0.0, 0.0, -1.0],
        enabled: true,
    }];
    session.state.lookdev.lighting_preset = if variant == 0 {
        "sunset_rim".to_owned()
    } else {
        "overcast_diffused".to_owned()
    };
    session.state.lookdev.resolution = [160, 120];
    session.state.lookdev.spp = 4;
    session.state.lookdev.turntable_frames = 8;
    session.state.lookdev.turntable_yaw_deg = if variant == 0 { 32.5 } else { -45.0 };
    session.state.lookdev.elevation_deg = 18.0;
    session.state.lookdev.distance_scale = 2.25;
    session.state.lookdev.focal_length_mm = 50.0;
}

/// A one-crate Forge tree for the DevSelfHost crate scan.
fn synthetic_forge_root(dir: &std::path::Path) -> PathBuf {
    let root = dir.join("synthetic_forge");
    let src = root.join("core").join("smoke-crate").join("src");
    fs::create_dir_all(&src).expect("create synthetic crate");
    fs::write(
        root.join("core").join("smoke-crate").join("Cargo.toml"),
        "[package]\nname = \"smoke-crate\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write synthetic Cargo.toml");
    fs::write(src.join("lib.rs"), "pub fn smoke() -> u32 { 42 }\n").expect("write lib.rs");
    root
}

/// Authors the IW2 Sim Analysis, DevSelfHost and EDA documents.
fn author_iw2_docs(app: &mut DesktopStudioApp, forge_root: &std::path::Path) {
    let sim = &mut app.workspace.interactive.sim;
    sim.cycle_preset();
    sim.adjust_load(12.0);

    // Open the editor without typing: unsaved source edits ("Dev source")
    // belong to the source file, not the project.
    let dev = &mut app.workspace.interactive.dev;
    assert_eq!(
        dev.scan_workspace(forge_root)
            .expect("scan synthetic forge"),
        1
    );
    dev.toggle_editing();
    assert!(dev.editing && !dev.dirty);

    let eda = &mut app.workspace.interactive.eda;
    eda.toggle_layer();
    assert!(eda.toggle_trace(4, 3));
    app.set_eda_board_doc(Some(
        EdaBoardDocument::reference_regulator_sensor_board().expect("reference board"),
    ));
}

/// Authors the IW5 Audio Studio step pattern and Geo Studio scene.
fn author_audio_and_geo(app: &mut DesktopStudioApp) {
    let audio = &mut app.workspace.interactive.audio;
    audio.bpm = 97.5;
    audio.toggle_step(0, 1);
    audio.toggle_track_mute(2);
    audio.select_next_track();
    audio.cycle_master_fx();
    let geo = &mut app.workspace.interactive.geo;
    geo.cycle_preset();
    geo.adjust_elevation(13.375);
    geo.seed = 98_765_432;
    geo.last_dem_dims = (65, 65);
    geo.last_svg_bytes = 48_192;
}

fn author_rich_media(app: &mut DesktopStudioApp, variant: u8) {
    assert!(app.workspace.interactive.media.split_selected_at_playhead());
    app.workspace
        .interactive
        .media
        .trim_selected(if variant == 0 { 0.75 } else { 1.25 });
    app.workspace
        .interactive
        .media
        .adjust_gain(if variant == 0 { -3.0 } else { 2.5 });
    app.workspace.interactive.media.select_next_clip();
    app.workspace
        .interactive
        .media
        .scrub_to(if variant == 0 { 3.5 } else { 5.25 });

    let last_vid_clip = app.timeline_view.timeline.tracks[2].clips.len() - 1;
    app.apply_timeline_edit(Edit::MoveClip {
        track: 2,
        clip: last_vid_clip,
        delta: Time(if variant == 0 {
            TICKS_PER_SECOND
        } else {
            2 * TICKS_PER_SECOND
        }),
    })
    .expect("move driver timeline clip");
    app.apply_timeline_edit(Edit::MoveKey {
        track: 0,
        channel: 0,
        key: 1,
        time: Time(if variant == 0 {
            3 * TICKS_PER_SECOND
        } else {
            4 * TICKS_PER_SECOND
        }),
    })
    .expect("move driver timeline keyframe");

    let prev_studio = app.active_studio;
    app.select_studio(StudioId::Media);
    let cfg = MediaWorkspaceConfig {
        width: 128,
        height: 72,
        fps: 24,
        sample_rate: 48_000,
        cache_bytes: 4 << 20,
    };
    app.open_media_workspace_with(cfg)
        .expect("open live media workspace");
    let ws = app.media_workspace_mut().expect("live media workspace");
    ws.set_grade(ColorWheelsGrade {
        lift: if variant == 0 {
            [0.02, 0.0, -0.01]
        } else {
            [-0.01, 0.01, 0.02]
        },
        gamma: [1.08, 1.0, 0.94],
        gain: [1.04, 0.99, 0.92],
        saturation: if variant == 0 { 0.88 } else { 1.15 },
        exposure_stops: if variant == 0 { 0.35 } else { -0.2 },
    })
    .expect("set grade");
    ws.set_display(ColorPipelineSpec::ocio_aces_srgb_display(
        WorkingSpace::LinearSrgb,
    ))
    .expect("set display");
    app.select_studio(prev_studio);
}

/// Replaces the `doc=<target_key> <len>\n<payload>\n` entry inside a saved
/// `BSSESSION 6` file and recomputes the outer `session_sha256=` so the file
/// passes `StudioSessionData::from_text` and genuinely exercises the document
/// deserializer inside `project_docs::prepare_all`.
fn corrupt_session_doc_on_disk(
    session_text: &str,
    target_key: &str,
    corrupt_payload: &str,
) -> String {
    assert!(
        session_text.starts_with("BSSESSION 6\n"),
        "expected BSSESSION 6 envelope"
    );
    let (body, _) = session_text
        .rsplit_once("session_sha256=")
        .expect("outer session_sha256");
    let mut rest = &body["BSSESSION 6\n".len()..];
    let mut rebuilt = String::from("BSSESSION 6\n");
    let mut replaced = false;

    while let Some(entry) = rest.strip_prefix("doc=") {
        let (fields, payload) = entry.split_once('\n').expect("doc header");
        let (name, size_str) = fields.split_once(' ').expect("doc size");
        let size: usize = size_str.parse().expect("valid size");
        let (doc_body, after) = payload.split_at(size);
        rest = after.strip_prefix('\n').expect("doc trailing newline");
        if name == target_key {
            rebuilt.push_str(&format!(
                "doc={name} {}\n{corrupt_payload}\n",
                corrupt_payload.len()
            ));
            replaced = true;
        } else {
            rebuilt.push_str(&format!("doc={name} {}\n{doc_body}\n", doc_body.len()));
        }
    }
    assert!(replaced, "key '{target_key}' not found in saved session");
    assert!(rest.starts_with("docs_end\n"), "missing docs_end");
    rebuilt.push_str(rest);
    format!(
        "{rebuilt}session_sha256={}\n",
        sha256_hex(rebuilt.as_bytes())
    )
}

#[test]
fn image_doc_roundtrip_via_saved_project() {
    let dir = test_dir("image-roundtrip");
    let path = dir.join("image_project.bssession");

    let mut app = DesktopStudioApp::new_cpu_preview();
    author_rich_image_doc(&mut app, 0);
    assert!(app.dirty_documents().contains(&StudioDoc::ImageDoc));

    let expected_doc = app
        .workspace
        .interactive
        .image_doc
        .clone()
        .expect("authored image doc");
    let expected_active = app.workspace.interactive.image_active_layer;
    let expected_channel = app.workspace.interactive.image_preview_channel;
    let expected_stabilize = app.workspace.interactive.image_stabilize;
    let expected_composite = expected_doc.composite_rgba8().expect("composite expected");

    app.save_project_as(&path).expect("save project");
    assert!(!app.project_is_dirty(), "{:?}", app.dirty_documents());
    drop(app);

    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened.open_project(&path).expect("open saved project");
    assert!(
        !reopened.project_is_dirty(),
        "{:?}",
        reopened.dirty_documents()
    );

    let restored = reopened
        .workspace
        .interactive
        .image_doc
        .as_ref()
        .expect("restored image doc");
    assert_image_docs_bit_exact(restored, &expected_doc);
    assert_eq!(
        reopened.workspace.interactive.image_active_layer,
        expected_active
    );
    assert_eq!(
        reopened.workspace.interactive.image_preview_channel,
        expected_channel
    );
    assert_eq!(
        reopened.workspace.interactive.image_stabilize,
        expected_stabilize
    );
    assert_eq!(
        restored.composite_rgba8().expect("composite restored"),
        expected_composite
    );
}

#[test]
fn cad_part_roundtrip_via_saved_project() {
    let dir = test_dir("cad-roundtrip");
    let path = dir.join("cad_project.bssession");

    let mut app = DesktopStudioApp::new_cpu_preview();
    author_rich_cad(&mut app, 0);
    assert!(app.dirty_documents().contains(&StudioDoc::Cad));

    let expected_solid = app.workspace.interactive.cad.solid_kind_idx;
    let expected_dims = app.workspace.interactive.cad.dims_m;
    let expected_fillet = app.workspace.interactive.cad.fillet_r_m;
    let expected_step_bytes = app.workspace.interactive.cad.last_step_bytes;
    let expected_digest = project_docs::cad_part::state_digest(&app).expect("cad digest");
    let expected_part_id = app
        .active_cad_part()
        .expect("active cad part")
        .part_id()
        .to_owned();
    let expected_features = app
        .active_cad_part()
        .expect("active cad part")
        .document()
        .features
        .len();
    let expected_live_metrics = app.cad_workspace().map(|ws| {
        let mass = ws.mass_properties().expect("orig mass properties");
        let counts = ws.counts().expect("orig counts");
        let step = ws.export_step_ap214().expect("orig STEP");
        (mass.volume_mm3, counts.faces, step.step_bytes.len())
    });

    app.save_project_as(&path).expect("save project");
    assert!(!app.project_is_dirty(), "{:?}", app.dirty_documents());
    drop(app);

    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened.open_project(&path).expect("open saved project");
    assert!(
        !reopened.project_is_dirty(),
        "{:?}",
        reopened.dirty_documents()
    );

    assert_eq!(
        reopened.workspace.interactive.cad.solid_kind_idx,
        expected_solid
    );
    assert_eq!(reopened.workspace.interactive.cad.dims_m, expected_dims);
    assert_eq!(
        reopened.workspace.interactive.cad.fillet_r_m.to_bits(),
        expected_fillet.to_bits()
    );
    assert_eq!(
        reopened.workspace.interactive.cad.last_step_bytes,
        expected_step_bytes
    );
    assert_eq!(
        project_docs::cad_part::state_digest(&reopened).expect("reopened cad digest"),
        expected_digest
    );

    let restored_part = reopened
        .active_cad_part()
        .expect("restored active cad part");
    assert_eq!(restored_part.part_id(), expected_part_id);
    assert_eq!(restored_part.document().features.len(), expected_features);

    if let Some((orig_vol, orig_faces, orig_step_len)) = expected_live_metrics {
        let ws = reopened
            .cad_workspace()
            .expect("live OCCT workspace must restore when OCCT is available");
        let mass = ws.mass_properties().expect("restored mass properties");
        let counts = ws.counts().expect("restored counts");
        let step = ws.export_step_ap214().expect("restored STEP");
        assert!(
            (mass.volume_mm3 - orig_vol).abs() <= 1e-3,
            "volume mismatch: {} vs {}",
            mass.volume_mm3,
            orig_vol
        );
        assert_eq!(counts.faces, orig_faces);
        assert!(orig_step_len > 0 && !step.step_bytes.is_empty());
    }
}

#[test]
fn dcc_stage_roundtrip_via_saved_project() {
    let dir = test_dir("dcc-roundtrip");
    let path = dir.join("dcc_project.bssession");

    let mut app = DesktopStudioApp::new_cpu_preview();
    author_rich_dcc_stage(&mut app, 0);
    assert!(app.dirty_documents().contains(&StudioDoc::DccStage));

    let expected_state: DccStageState = app
        .workspace
        .interactive
        .dcc
        .session()
        .expect("dcc session")
        .state
        .clone();
    let expected_json = expected_state.to_json_string().expect("state JSON");
    let expected_step = app.workspace.interactive.dcc.scrub_step_sec;

    app.save_project_as(&path).expect("save project");
    assert!(!app.project_is_dirty(), "{:?}", app.dirty_documents());
    drop(app);

    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened.open_project(&path).expect("open saved project");
    assert!(
        !reopened.project_is_dirty(),
        "{:?}",
        reopened.dirty_documents()
    );

    let restored = reopened
        .workspace
        .interactive
        .dcc
        .session()
        .expect("restored dcc session");
    assert_eq!(restored.state, expected_state);
    assert_eq!(
        restored.state.to_json_string().expect("restored JSON"),
        expected_json
    );
    assert_eq!(
        reopened.workspace.interactive.dcc.scrub_step_sec.to_bits(),
        expected_step.to_bits()
    );
}

#[test]
fn media_workspace_roundtrip_via_saved_project() {
    let dir = test_dir("media-roundtrip");
    let path = dir.join("media_project.bssession");

    let mut app = DesktopStudioApp::new_cpu_preview();
    author_rich_media(&mut app, 0);
    assert!(app.dirty_documents().contains(&StudioDoc::Media));

    let expected_clips = app.workspace.interactive.media.clips.clone();
    let expected_selected = app.workspace.interactive.media.selected_clip_idx;
    let expected_len = app.workspace.interactive.media.timeline_len_sec;
    let expected_playhead = app.workspace.interactive.media.playhead_sec;
    let expected_timeline = app.timeline_view.timeline.clone();
    let expected_zoom = app.timeline_view.zoom();
    let expected_scroll = app.timeline_view.scroll();
    let expected_ws = app.media_workspace().expect("live media workspace");
    let expected_cfg = expected_ws.config();
    let expected_grade = expected_ws.grade();
    let expected_display = expected_ws.display().clone();

    app.save_project_as(&path).expect("save project");
    assert!(!app.project_is_dirty(), "{:?}", app.dirty_documents());
    drop(app);

    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened.open_project(&path).expect("open saved project");
    assert!(
        !reopened.project_is_dirty(),
        "{:?}",
        reopened.dirty_documents()
    );

    assert_eq!(reopened.workspace.interactive.media.clips, expected_clips);
    assert_eq!(
        reopened.workspace.interactive.media.selected_clip_idx,
        expected_selected
    );
    assert_eq!(
        reopened
            .workspace
            .interactive
            .media
            .timeline_len_sec
            .to_bits(),
        expected_len.to_bits()
    );
    assert_eq!(
        reopened.workspace.interactive.media.playhead_sec.to_bits(),
        expected_playhead.to_bits()
    );
    assert_eq!(reopened.timeline_view.timeline, expected_timeline);
    assert_eq!(reopened.timeline_view.zoom(), expected_zoom);
    assert_eq!(reopened.timeline_view.scroll(), expected_scroll);

    let restored_ws = reopened
        .media_workspace()
        .expect("restored live media workspace");
    assert_eq!(restored_ws.config(), expected_cfg);
    assert_eq!(restored_ws.grade(), expected_grade);
    assert_eq!(restored_ws.display(), &expected_display);
}

#[test]
fn all_managed_docs_roundtrip_dirty_tracking_and_absent_doc_reset() {
    let dir = test_dir("all-managed-docs");
    let forge_root = synthetic_forge_root(&dir);
    let full_path = dir.join("full_project.bssession");
    let empty_path = dir.join("settings_only.bssession");

    let mut app = DesktopStudioApp::new_cpu_preview();
    author_rich_image_doc(&mut app, 0);
    author_rich_cad(&mut app, 0);
    author_rich_dcc_stage(&mut app, 0);
    author_rich_media(&mut app, 0);
    author_iw2_docs(&mut app, &forge_root);
    author_audio_and_geo(&mut app);
    let expected_audio = app.workspace.interactive.audio.clone();
    let expected_geo = app.workspace.interactive.geo.clone();

    let dirty = app.dirty_documents();
    for expected in [
        StudioDoc::ImageDoc,
        StudioDoc::Cad,
        StudioDoc::DccStage,
        StudioDoc::Media,
        StudioDoc::SimAnalysis,
        StudioDoc::DevWorkspace,
        StudioDoc::Eda,
        StudioDoc::Daw,
        StudioDoc::Geo,
    ] {
        assert!(
            dirty.contains(&expected),
            "{expected:?} missing from {dirty:?}"
        );
    }

    app.save_project_as(&full_path).expect("save full project");
    assert!(
        app.dirty_documents().is_empty(),
        "dirty after save: {:?}",
        app.dirty_documents()
    );
    assert!(!app.project_is_dirty());

    // Verify the saved file contains all 9 canonical keys.
    assert_eq!(project_docs::MANAGED_DOC_KEYS.len(), 9);
    let saved_data = StudioSessionData::load_from_path(&full_path).expect("load saved data");
    for key in project_docs::MANAGED_DOC_KEYS {
        assert!(
            saved_data.studio_doc(key).is_some(),
            "saved project missing doc key '{key}'"
        );
    }

    // Re-editing after save marks each document dirty again, and saving clears it.
    app.workspace
        .interactive
        .image_doc
        .as_mut()
        .unwrap()
        .set_layer_opacity(1, 0.5)
        .unwrap();
    assert!(app.dirty_documents().contains(&StudioDoc::ImageDoc));
    app.save_project().expect("resave after image edit");
    assert!(!app.project_is_dirty());

    drop(app);

    // Reopen into fresh app and confirm clean baseline.
    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened
        .open_project(&full_path)
        .expect("open full project");
    assert!(!reopened.project_is_dirty());
    assert!(reopened.workspace.interactive.image_doc.is_some());
    assert!(reopened.active_cad_part().is_some());
    assert!(reopened.workspace.interactive.dcc.session().is_some());
    assert!(reopened.media_workspace().is_some());
    assert_eq!(reopened.workspace.interactive.sim.preset_idx, 1);
    assert!(reopened.workspace.interactive.dev.editing);
    assert!(
        reopened
            .workspace
            .interactive
            .dev
            .crates
            .iter()
            .any(|c| c == "core/smoke-crate")
    );
    assert!(reopened.eda_board_doc().is_some());
    let audio = &reopened.workspace.interactive.audio;
    assert_eq!(audio.bpm.to_bits(), expected_audio.bpm.to_bits());
    assert_eq!(audio.steps, expected_audio.steps);
    assert_eq!(audio.track_muted, expected_audio.track_muted);
    assert_eq!(audio.selected_track, expected_audio.selected_track);
    assert_eq!(audio.master_fx, expected_audio.master_fx);
    let geo = &reopened.workspace.interactive.geo;
    assert_eq!(geo.preset_idx, expected_geo.preset_idx);
    assert_eq!(
        geo.elevation_scale.to_bits(),
        expected_geo.elevation_scale.to_bits()
    );
    assert_eq!(geo.seed, expected_geo.seed);
    assert_eq!(geo.loaded_dem_name, expected_geo.loaded_dem_name);
    assert_eq!(geo.last_dem_dims, expected_geo.last_dem_dims);
    assert_eq!(geo.last_svg_bytes, expected_geo.last_svg_bytes);

    // Re-editing Audio or Geo after the reopen marks only that document dirty.
    reopened.workspace.interactive.geo.seed += 1;
    assert_eq!(reopened.dirty_documents(), [StudioDoc::Geo]);
    reopened.workspace.interactive.geo.seed -= 1;
    assert!(!reopened.project_is_dirty());
    reopened.workspace.interactive.audio.select_next_track();
    assert_eq!(reopened.dirty_documents(), [StudioDoc::Daw]);
    reopened.workspace.interactive.audio.selected_track = expected_audio.selected_track;
    assert!(!reopened.project_is_dirty());

    // Opening a project with NO studio doc keys resets all 9 studios cleanly.
    let clean_app = DesktopStudioApp::new_cpu_preview();
    clean_app
        .save_session_to_path(&empty_path)
        .expect("save clean settings-only project");
    reopened
        .load_session_from_path(&empty_path)
        .expect("load settings-only over populated app");
    assert!(!reopened.project_is_dirty());
    assert!(reopened.workspace.interactive.image_doc.is_none());
    assert!(reopened.active_cad_part().is_none());
    assert!(reopened.workspace.interactive.dcc.session().is_none());
    assert!(reopened.media_workspace().is_none());
    assert_eq!(
        project_docs::sim_analysis::dirty_digest(&reopened),
        Ok(None)
    );
    assert_eq!(
        project_docs::dev_workspace::dirty_digest(&reopened),
        Ok(None)
    );
    assert_eq!(project_docs::eda_board::dirty_digest(&reopened), Ok(None));
    assert_eq!(project_docs::audio_daw::dirty_digest(&reopened), Ok(None));
    assert_eq!(project_docs::geo_scene::dirty_digest(&reopened), Ok(None));
}

/// Every project document is saved. The DevSelfHost buffer still holds a
/// typed edit, which only saving the source file clears.
fn assert_project_saved_but_dev_source(app: &DesktopStudioApp) {
    assert!(
        app.dirty_documents().is_empty(),
        "{:?}",
        app.dirty_documents()
    );
    assert_eq!(app.unsaved_documents(), ["Dev source"]);
}

#[test]
fn sim_dev_eda_edits_mark_project_dirty_and_save_clears_them() {
    let dir = test_dir("iw2-dirty");
    let path = dir.join("iw2.bssession");
    let forge_root = synthetic_forge_root(&dir);

    let mut app = DesktopStudioApp::new_cpu_preview();
    assert!(!app.project_is_dirty(), "{:?}", app.dirty_documents());

    // Opening DevSelfHost scans the crates; that alone is not an edit.
    app.select_studio(StudioId::DevSelfHost);
    assert!(
        !app.dirty_documents().contains(&StudioDoc::DevWorkspace),
        "{:?}",
        app.dirty_documents()
    );

    app.workspace.interactive.sim.adjust_load(5.0);
    assert!(app.dirty_documents().contains(&StudioDoc::SimAnalysis));
    let dev = &mut app.workspace.interactive.dev;
    dev.scan_workspace(&forge_root)
        .expect("scan synthetic forge");
    dev.toggle_editing();
    dev.insert_char('/');
    assert!(app.dirty_documents().contains(&StudioDoc::DevWorkspace));
    assert!(app.workspace.interactive.eda.toggle_trace(4, 3));
    assert!(app.dirty_documents().contains(&StudioDoc::Eda));
    let unsaved = app.unsaved_documents();
    for label in ["Sim analysis", "Dev workspace", "EDA board"] {
        assert!(unsaved.contains(&label), "{label} missing from {unsaved:?}");
    }

    app.save_project_as(&path).expect("save project");
    assert_project_saved_but_dev_source(&app);

    // Each studio re-dirties on its own edit, and saving clears it again.
    app.workspace.interactive.sim.adjust_stiffness(10.0);
    assert_eq!(app.dirty_documents(), [StudioDoc::SimAnalysis]);
    app.save_project().expect("resave sim");
    assert_project_saved_but_dev_source(&app);

    app.workspace.interactive.dev.insert_char('/');
    assert_eq!(app.dirty_documents(), [StudioDoc::DevWorkspace]);
    app.save_project().expect("resave dev");
    assert_project_saved_but_dev_source(&app);

    app.workspace.interactive.eda.toggle_layer();
    assert!(app.workspace.interactive.eda.toggle_trace(5, 3));
    assert_eq!(app.dirty_documents(), [StudioDoc::Eda]);
    app.save_project().expect("resave eda copper");
    assert_project_saved_but_dev_source(&app);

    app.set_eda_board_doc(Some(
        EdaBoardDocument::reference_regulator_sensor_board().expect("reference board"),
    ));
    assert_eq!(app.dirty_documents(), [StudioDoc::Eda]);
    app.save_project().expect("resave eda board");
    assert_project_saved_but_dev_source(&app);
    drop(app);

    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened.open_project(&path).expect("open saved project");
    assert_project_saved_but_dev_source(&reopened);
    assert!(reopened.eda_board_doc().is_some());
    assert!(reopened.workspace.interactive.dev.dirty);
}

#[test]
fn corrupt_project_docs_fail_closed_and_preserve_existing_app_state() {
    let dir = test_dir("corrupt-fail-closed");
    let valid_a_path = dir.join("valid_a.bssession");
    let valid_b_path = dir.join("valid_b.bssession");

    // Build Project A (valid baseline loaded in `app`).
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.active_biome = LevelBiome::Volcanic;
    app.select_studio(StudioId::Cad);
    app.workspace.interactive.audio.bpm = 148.0;
    author_rich_image_doc(&mut app, 0);
    author_rich_cad(&mut app, 0);
    author_rich_dcc_stage(&mut app, 0);
    author_rich_media(&mut app, 0);
    app.save_project_as(&valid_a_path).expect("save valid A");

    // Build Project B (distinct valid values for every field & all 4 docs).
    let mut other = DesktopStudioApp::new_cpu_preview();
    other.active_biome = LevelBiome::Forest;
    other.select_studio(StudioId::Media);
    other.workspace.interactive.audio.bpm = 96.0;
    author_rich_image_doc(&mut other, 1);
    author_rich_cad(&mut other, 1);
    author_rich_dcc_stage(&mut other, 1);
    author_rich_media(&mut other, 1);
    other.save_project_as(&valid_b_path).expect("save valid B");
    let valid_b_text = fs::read_to_string(&valid_b_path).expect("read valid B");
    let valid_b_data = StudioSessionData::from_text(&valid_b_text).expect("parse valid B");

    // Snapshot every piece of Project A's state before corruption attempts.
    let snap_path = app.project_path();
    let snap_biome = app.active_biome;
    let snap_studio = app.active_studio;
    let snap_bpm = app.workspace.interactive.audio.bpm;
    let snap_paint = app.workspace.interactive.paint.pixels.clone();
    let snap_image = app
        .workspace
        .interactive
        .image_doc
        .clone()
        .expect("snap image");
    let snap_image_layer = app.workspace.interactive.image_active_layer;
    let snap_image_channel = app.workspace.interactive.image_preview_channel;
    let snap_cad_dims = app.workspace.interactive.cad.dims_m;
    let snap_cad_solid = app.workspace.interactive.cad.solid_kind_idx;
    let snap_cad_digest = project_docs::cad_part::state_digest(&app).expect("snap cad digest");
    let snap_dcc_state = app
        .workspace
        .interactive
        .dcc
        .session()
        .expect("snap dcc")
        .state
        .clone();
    let snap_dcc_step = app.workspace.interactive.dcc.scrub_step_sec;
    let snap_media_clips = app.workspace.interactive.media.clips.clone();
    let snap_timeline = app.timeline_view.timeline.clone();
    let snap_media_grade = app.media_workspace().expect("snap media ws").grade();

    let assert_intact = |app: &DesktopStudioApp, context: &str| {
        assert_eq!(app.project_path(), snap_path, "{context}: project_path");
        assert_eq!(app.active_biome, snap_biome, "{context}: biome");
        assert_eq!(app.active_studio, snap_studio, "{context}: studio");
        assert_eq!(
            app.workspace.interactive.audio.bpm.to_bits(),
            snap_bpm.to_bits(),
            "{context}: audio bpm"
        );
        assert_eq!(
            app.workspace.interactive.paint.pixels, snap_paint,
            "{context}: paint pixels"
        );
        assert_image_docs_bit_exact(
            app.workspace
                .interactive
                .image_doc
                .as_ref()
                .expect("image doc still present"),
            &snap_image,
        );
        assert_eq!(
            app.workspace.interactive.image_active_layer, snap_image_layer,
            "{context}: image active layer"
        );
        assert_eq!(
            app.workspace.interactive.image_preview_channel, snap_image_channel,
            "{context}: image preview channel"
        );
        assert_eq!(
            app.workspace.interactive.cad.dims_m, snap_cad_dims,
            "{context}: cad dims"
        );
        assert_eq!(
            app.workspace.interactive.cad.solid_kind_idx, snap_cad_solid,
            "{context}: cad solid"
        );
        assert_eq!(
            project_docs::cad_part::state_digest(app).expect("cad digest"),
            snap_cad_digest,
            "{context}: cad digest"
        );
        assert_eq!(
            app.workspace
                .interactive
                .dcc
                .session()
                .expect("dcc session still present")
                .state,
            snap_dcc_state,
            "{context}: dcc state"
        );
        assert_eq!(
            app.workspace.interactive.dcc.scrub_step_sec.to_bits(),
            snap_dcc_step.to_bits(),
            "{context}: dcc scrub step"
        );
        assert_eq!(
            app.workspace.interactive.media.clips, snap_media_clips,
            "{context}: media clips"
        );
        assert_eq!(
            app.timeline_view.timeline, snap_timeline,
            "{context}: media timeline"
        );
        assert_eq!(
            app.media_workspace()
                .expect("media ws still present")
                .grade(),
            snap_media_grade,
            "{context}: media grade"
        );
    };

    let corrupt_cases: [(&str, &str); 4] = [
        (
            project_docs::image_doc::DOC_KEY,
            "BSIMG 1\nwidth=64\nheight=64\nactive_layer=99\npreview_channel=composite\nstabilize=0\nstroke_count=0\nlayers=1\nCORRUPT",
        ),
        (
            project_docs::cad_part::DOC_KEY,
            r#"{"format":"broadsword.cad_part","version":1,"cad_state":{"solid_kind_idx":99,"dims_m":[0.1,0.1,0.1],"fillet_r_m":0.01,"last_step_bytes":0,"last_stl_bytes":0,"last_gcode_bytes":0,"last_tri_count":0,"last_vert_count":0,"last_step_face_count":0},"occt_part":null}"#,
        ),
        (
            project_docs::dcc_stage::DOC_KEY,
            r#"{"schema_version":999,"stage_name":"corrupt"}"#,
        ),
        (
            project_docs::media_ws::DOC_KEY,
            "BSMEDIA 1\nselected_clip_idx=0\nplayhead_sec=NaN\ntimeline_len_sec=10.0\n",
        ),
    ];

    for (key, corrupt_payload) in corrupt_cases {
        // 1. Corrupt on-disk `.bssession` with recomputed outer `session_sha256=`
        //    so it passes the outer envelope and reaches `project_docs::<key>::prepare`.
        let corrupt_file_text = corrupt_session_doc_on_disk(&valid_b_text, key, corrupt_payload);
        // Prove outer file checksum and envelope parsing succeed:
        let parsed = StudioSessionData::from_text(&corrupt_file_text)
            .expect("recomputed outer checksum must parse as valid BSSESSION 6");
        assert_eq!(parsed.studio_doc(key), Some(corrupt_payload));

        let corrupt_path = dir.join(format!("corrupt_{key}.bssession"));
        fs::write(&corrupt_path, &corrupt_file_text).expect("write corrupt session");

        let err = app
            .load_session_from_path(&corrupt_path)
            .expect_err("load_session_from_path must reject corrupt document");
        assert!(
            !err.contains("checksum mismatch"),
            "expected document parser error, got outer checksum error: {err}"
        );
        assert!(
            err.contains(key),
            "error should identify corrupt doc '{key}': {err}"
        );
        assert_intact(&app, &format!("load_session_from_path corrupt {key}"));

        let err = app
            .open_project(&corrupt_path)
            .expect_err("open_project must reject corrupt document");
        assert!(
            err.contains(key),
            "open_project error should identify '{key}': {err}"
        );
        assert_intact(&app, &format!("open_project corrupt {key}"));

        // 2. Direct `StudioSessionData::set_studio_doc` + `apply_session`
        //    with Project B's distinct settings and valid sibling docs.
        let mut corrupt_data = valid_b_data.clone();
        corrupt_data
            .set_studio_doc(key, corrupt_payload.to_owned())
            .expect("stage corrupt payload");
        let err = app
            .apply_session(&corrupt_data)
            .expect_err("apply_session must reject corrupt document");
        assert!(
            err.contains(key),
            "apply_session error should identify '{key}': {err}"
        );
        assert_intact(&app, &format!("apply_session corrupt {key}"));
    }
}
