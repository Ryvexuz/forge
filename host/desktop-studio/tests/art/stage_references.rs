//! Source identity at the DCC inspector, session and final lookdev boundaries.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App,
    dcc_lookdev::{LookdevTurnaroundConfig, render_stage_geometry_png},
    dcc_stage::{
        DccGeometrySourceKind, DccIkTarget, DccStageSession, DccStageState, UsdBackendKind,
        load_rigged_gltf, load_usd_stage_with_geometry, scrub_gltf_rig_pose,
    },
};
use foundation::base64_codec::{Alphabet, Padding, decode};
use std::{
    fs,
    path::{Path, PathBuf},
};

const RIG: &str =
    include_str!("../../../../platform/animation-core/tests/fixtures/rigged_biped.gltf");
const TEXTURE: &[u8] =
    include_bytes!("../../../../platform/mediaio/tests/fixtures/png/filter_0.png");
const FIN: &str = r#"#usda 1.0

def Mesh "Fin"
{
    int[] faceVertexCounts = [3, 3, 3, 3]
    int[] faceVertexIndices = [0, 1, 2, 0, 3, 1, 1, 3, 2, 2, 3, 0]
    point3f[] points = [(0, 0, 0), (4, 0, 0), (0, 2, 0), (1, 0, -1)]
}
"#;

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(
            env!("CARGO_TARGET_TMPDIR"),
            "stage references",
        ))
    }

    fn usd(&self) -> PathBuf {
        let path = self.0.join("fin.usda");
        fs::write(&path, FIN).unwrap();
        path
    }

    fn rig(&self) -> PathBuf {
        let path = self.0.join("biped.gltf");
        fs::write(&path, RIG).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn inspect(app: &mut App, path: &Path) {
    let inspection = app
        .dcc_stage_inspect_usd(path, Some(UsdBackendKind::PureRust), Some(2.0))
        .unwrap();
    assert_eq!(inspection.path, path);
    assert_eq!(inspection.total_triangles, 4);
}

fn status(app: &mut App, expected: &str) {
    let summary = app
        .dcc_stage_session()
        .unwrap()
        .status_summary()
        .to_lowercase();
    assert!(
        summary.contains(expected),
        "missing {expected:?} in {summary:?}"
    );
}

#[test]
fn only_unnamed_stages_can_inspect_the_sample() {
    let dir = Folder::new();
    let mut app = App::new_cpu_preview();
    let sample = app.dcc_stage_inspect_default_usd().unwrap();
    assert!(sample.path.is_file());
    assert!(sample.mesh_count > 0);
    let file = dir.usd();
    inspect(&mut app, &file);
    let stage = app.dcc_stage_session().unwrap().state.clone();
    fs::rename(&file, dir.0.join("offline.usda")).unwrap();
    let error = app.dcc_stage_inspect_default_usd().unwrap_err();
    assert!(error.contains("fin.usda"), "{error}");
    assert_eq!(app.dcc_stage_session().unwrap().state, stage);
    status(&mut app, "missing");
    assert!(
        app.dcc_stage_session()
            .unwrap()
            .active_lookdev_geometry()
            .is_err()
    );
    inspect(&mut app, &dir.usd());
    assert_eq!(app.dcc_stage_session().unwrap().state, stage);
}

#[test]
fn scrubbed_rig_cannot_replace_the_selected_usd_silhouette() {
    let dir = Folder::new();
    let file = dir.usd();
    let mut app = App::new_cpu_preview();
    app.dcc_stage_load_rig_gltf(&dir.rig()).unwrap();
    inspect(&mut app, &file);
    app.dcc_stage_scrub_pose(0.125).unwrap();
    let selected = app
        .dcc_stage_session()
        .unwrap()
        .active_lookdev_geometry()
        .unwrap();
    assert_eq!(selected.source_kind, DccGeometrySourceKind::UsdStage);
    assert_eq!(selected.source_path.as_deref(), Some(file.as_path()));
    assert_eq!(selected.bounds.max, [4.0, 2.0, 0.0]);
    let descriptor = app
        .dcc_stage_session()
        .unwrap()
        .deterministic_mesh_descriptor_bytes();
    assert!(
        std::str::from_utf8(&descriptor)
            .unwrap()
            .contains(";tris=4;")
    );
    let (_, usd) =
        load_usd_stage_with_geometry(&file, Some(UsdBackendKind::PureRust), Some(2.0)).unwrap();
    let cfg = LookdevTurnaroundConfig::single_angle(80, 80, 20.0);
    let expected = render_stage_geometry_png(&usd, &cfg, &dir.0.join("expected.png")).unwrap();
    let output = dir.0.join("selected.png");
    let actual = app
        .dcc_stage_render_lookdev_png(&output, Some(&cfg))
        .unwrap();
    assert_eq!(actual.triangle_count, 4);
    assert!(actual.verification.is_non_blank);
    assert_eq!(
        actual.verification.pixel_sha256,
        expected.verification.pixel_sha256
    );
    let prior = fs::read(&output).unwrap();
    fs::write(&file, FIN.replace("(4,", "(5,")).unwrap();
    assert!(
        app.dcc_stage_render_lookdev_png(&output, Some(&cfg))
            .is_err()
    );
    assert_eq!(fs::read(&output).unwrap(), prior);
    status(&mut app, "changed");
    assert!(app.dcc_stage_inspect_default_usd().is_err());
    inspect(&mut app, &file);
    assert_eq!(
        app.dcc_stage_session()
            .unwrap()
            .active_lookdev_geometry()
            .unwrap()
            .bounds
            .max[0],
        5.0
    );
}

#[test]
fn legacy_named_usd_without_rig_has_no_saved_digest_or_default_pose_override() {
    let dir = Folder::new();
    let file = dir.usd();
    let state = DccStageState {
        usd_stage_path: Some(file.to_str().unwrap().into()),
        usd_backend_preference: Some(UsdBackendKind::PureRust),
        ..Default::default()
    };
    let mut stage = DccStageSession::from_json_str(&state.to_json_string().unwrap()).unwrap();
    assert!(stage.last_pose.is_some());
    let selected = stage.active_lookdev_geometry().unwrap();
    assert_eq!(selected.source_kind, DccGeometrySourceKind::UsdStage);
    assert_eq!(selected.source_path, Some(file));
    assert!(stage.status_summary().contains("unverified"));
}

#[test]
fn moved_project_uses_local_indexed_source_without_rebinding_an_old_path() {
    let dir = Folder::new();
    let original = dir.0.join("original");
    let moved = dir.0.join("moved");
    fs::create_dir(&original).unwrap();
    let source = original.join("fin.usda");
    fs::write(&source, FIN).unwrap();
    let mut app = App::new_cpu_preview();
    inspect(&mut app, &source);
    app.set_project_doc("notes", "keep me".into()).unwrap();
    let mut index = app.artifact_index().unwrap();
    index
        .insert_file(&original, "dcc://test/fin", "fin.usda")
        .unwrap();
    app.set_artifact_index(index).unwrap();
    app.save_project_as(&original.join("art.bssession"))
        .unwrap();
    drop(app);
    fs::rename(&original, &moved).unwrap();
    fs::create_dir(&original).unwrap();
    fs::write(&source, FIN.replace("(4,", "(6,")).unwrap();
    let file = moved.join("fin.usda");
    let project = moved.join("art.bssession");
    let mut app = App::new_cpu_preview();
    app.open_project(&project).unwrap();
    let active = app
        .dcc_stage_session()
        .unwrap()
        .active_lookdev_geometry()
        .unwrap();
    assert_eq!(active.source_path, Some(file.clone()));
    assert_eq!(active.bounds.max[0], 4.0);
    assert!(!app.project_is_dirty());
    for issue in ["changed", "missing"] {
        if issue == "changed" {
            fs::write(&file, FIN.replace("(4,", "(8,")).unwrap();
        } else {
            fs::remove_file(&file).unwrap();
        }
        let mut app = App::new_cpu_preview();
        app.open_project(&project).unwrap();
        assert_eq!(app.project_doc("notes").as_deref(), Some("keep me"));
        status(&mut app, issue);
        assert!(app.workspace.interactive.dcc.status_line().contains(issue));
        assert!(app.dcc_stage_inspect_default_usd().is_err());
        let session = app.dcc_stage_session().unwrap();
        assert!(session.usd_inspection.is_none());
        assert!(session.active_lookdev_geometry().is_err());
        assert_eq!(session.state.usd_stage_path.as_deref(), file.to_str());
        app.save_project().unwrap();
    }
    fs::write(&file, FIN).unwrap();
    let mut restored = App::new_cpu_preview();
    restored.open_project(&project).unwrap();
    assert!(restored.check_project_artifacts().unwrap().is_clean());
    assert_eq!(
        restored
            .dcc_stage_session()
            .unwrap()
            .active_lookdev_geometry()
            .unwrap()
            .total_triangles,
        4
    );
}

fn sidecars(dir: &Folder) -> (PathBuf, PathBuf, PathBuf) {
    let payload = RIG
        .split_once(";base64,")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    let mut data = decode(payload, Alphabet::Standard, Padding::Required).unwrap();
    let raw = RIG
        .replace(
            &format!("data:application/octet-stream;base64,{payload}"),
            "assets/walk.bin",
        )
        .replacen(
            "\"buffers\":",
            r#""images":[{"uri":"assets/cloth.png"}],"textures":[{"source":0}],"buffers":"#,
            1,
        );
    let file = dir.0.join("biped.gltf");
    let assets = dir.0.join("assets");
    fs::create_dir(&assets).unwrap();
    let buffer = assets.join("walk.bin");
    let image = assets.join("cloth.png");
    fs::write(&file, raw).unwrap();
    fs::write(&buffer, &data).unwrap();
    fs::write(&image, TEXTURE).unwrap();
    // Same basename, also parseable, but a different first translation key.
    data[472..476].copy_from_slice(&0.55f32.to_le_bytes());
    fs::write(file.with_extension("bin"), data).unwrap();
    (file, buffer, image)
}

#[test]
fn imported_skeleton_uses_declared_buffer_and_labels_capsule_mesh_as_proxy() {
    let dir = Folder::new();
    let (file, buffer, _) = sidecars(&dir);
    let mut app = App::new_cpu_preview();
    app.dcc_stage_load_rig_gltf(&file).unwrap();
    let rig = app.dcc_stage_session().unwrap().gltf_rig.as_ref().unwrap();
    let clip = &rig.imported.clips[0];
    let half = clip.sample(&rig.imported.skeleton, 0.125, true);
    assert!((half.locals[0].translation.y - 0.845).abs() < 1e-6);
    status(&mut app, "proxy");
    assert!(
        app.workspace
            .interactive
            .dcc
            .status_line()
            .contains("proxy")
    );
    fs::remove_file(&buffer).unwrap();
    assert!(load_rigged_gltf(&file).is_err());
    let error = app
        .dcc_stage_session()
        .unwrap()
        .active_lookdev_geometry()
        .unwrap_err()
        .to_string();
    assert!(error.contains("walk.bin"), "{error}");
    status(&mut app, "missing");
}

#[test]
fn swapped_texture_and_offline_rig_cannot_be_delivered_as_unchanged() {
    let dir = Folder::new();
    let (file, _, image) = sidecars(&dir);
    let mut app = App::new_cpu_preview();
    app.dcc_stage_load_rig_gltf(&file).unwrap();
    let mut index = app.artifact_index().unwrap();
    index
        .insert_file(&dir.0, "dcc://test/cloth", "assets/cloth.png")
        .unwrap();
    app.set_artifact_index(index).unwrap();
    let project = dir.0.join("rig.bssession");
    app.save_project_as(&project).unwrap();
    fs::write(
        &image,
        include_bytes!("../../../../platform/mediaio/tests/fixtures/png/adam7_rgba8.png"),
    )
    .unwrap();
    for reopen in [false, true] {
        if reopen {
            app = App::new_cpu_preview();
            app.open_project(&project).unwrap();
        }
        let error = app
            .dcc_stage_session()
            .unwrap()
            .active_lookdev_geometry()
            .unwrap_err()
            .to_string();
        assert!(error.contains("cloth.png"), "{error}");
        status(&mut app, "texture");
        status(&mut app, "changed");
    }
    fs::remove_file(&file).unwrap();
    let mut restored = App::new_cpu_preview();
    restored.open_project(&project).unwrap();
    let stage = restored.dcc_stage_session().unwrap();
    assert!(stage.gltf_rig.is_none());
    assert!(stage.last_pose.is_some());
    assert!(stage.active_lookdev_geometry().is_err());
    status(&mut restored, "missing");
    status(&mut restored, "proxy");
}

#[test]
fn invalid_skin_or_clip_cannot_replace_a_selected_subject() {
    let dir = Folder::new();
    let mut stage = DccStageSession::new().unwrap();
    let file = dir.usd();
    stage
        .open_usd_stage(&file, Some(UsdBackendKind::PureRust), None)
        .unwrap();
    let before = stage.state.clone();
    let rig = dir.rig();
    let invalid = RIG.replace("\"name\": \"pelvis\"", "\"name\": \"pelvis\", \"skin\": 9");
    assert_ne!(invalid, RIG);
    fs::write(&rig, invalid).unwrap();
    assert!(stage.load_rig_gltf(&rig).is_err());
    assert_eq!(stage.state, before);
    assert_eq!(
        stage.active_lookdev_geometry().unwrap().source_path,
        Some(file)
    );
    stage.load_rig_gltf(&dir.rig()).unwrap();
    assert!(stage.set_active_clip("missing").is_err());
    assert!(
        scrub_gltf_rig_pose(
            stage.gltf_rig.as_ref().unwrap(),
            Some("missing"),
            0.125,
            None,
            &[]
        )
        .is_err()
    );
}

#[test]
fn biped_proxy_binds_with_normalized_weights_and_loops_with_constraints() {
    let dir = Folder::new();
    let rig = load_rigged_gltf(&dir.rig()).unwrap();
    let mesh = &rig.rest_mesh;
    assert_eq!(mesh.skin_weights.len(), mesh.positions.len());
    for (joints, weights) in mesh.skin_indices.iter().zip(&mesh.skin_weights) {
        assert!(joints.iter().all(|&i| i < rig.rest_world.len()));
        assert!(weights.iter().all(|&w| w >= 0.0));
        assert!((weights.iter().sum::<f64>() - 1.0).abs() < 1e-6);
    }
    let (bind, _) = rigging_tools::deform_dqs(
        &mesh.positions,
        &mesh.normals,
        &rig.rest_world,
        &rig.rest_world_inverse,
        &mesh.skin_indices,
        &mesh.skin_weights,
    )
    .unwrap();
    assert_eq!(bind.len(), mesh.positions.len());
    for (actual, expected) in bind.iter().zip(&mesh.positions) {
        assert!((*actual - *expected).length() < 1e-6);
    }
    let target = DccIkTarget {
        effector: "foot_l".into(),
        target: [-0.12, 0.18, 0.24],
        pole: [0.0, 0.25, 1.0],
        enabled: true,
    };
    let sample = |t| {
        scrub_gltf_rig_pose(&rig, Some("walk"), t, None, std::slice::from_ref(&target)).unwrap()
    };
    let start = sample(0.0);
    let next = sample(0.25);
    let end = sample(1.0);
    assert_eq!(start.ik_report.as_ref().unwrap().solved_targets, 1);
    assert!(start.max_vertex_delta(&next) > 0.01);
    assert!(start.max_vertex_delta(&end) < 1e-6);
}

#[test]
fn singular_bind_cannot_replace_the_loaded_rig_or_hide_other_project_data() {
    let dir = Folder::new();
    let (file, buffer, _) = sidecars(&dir);
    let mut app = App::new_cpu_preview();
    app.dcc_stage_load_rig_gltf(&file).unwrap();
    app.dcc_stage_scrub_pose(0.25).unwrap();
    app.set_project_doc("notes", "rig notes".into()).unwrap();
    let project = dir.0.join("pose.bssession");
    app.save_project_as(&project).unwrap();
    let original = app.dcc_stage_session().unwrap().last_pose.clone().unwrap();
    let mut bytes = fs::read(&buffer).unwrap();
    // The first MAT4 in this supplied file is the pelvis inverse bind.
    bytes[..64].fill(0);
    fs::write(&buffer, &bytes).unwrap();
    let error = app.dcc_stage_load_rig_gltf(&file).unwrap_err();
    assert!(error.contains("bind"), "{error}");
    let stage = app.dcc_stage_session().unwrap();
    assert_eq!(
        stage.last_pose.as_ref().unwrap().skinned_positions,
        original.skinned_positions
    );
    assert!(stage.active_lookdev_geometry().is_err());
    let mut app = App::new_cpu_preview();
    app.open_project(&project).unwrap();
    assert_eq!(app.project_doc("notes").as_deref(), Some("rig notes"));
    status(&mut app, "invalid");
    status(&mut app, "proxy");
    assert!(
        app.dcc_stage_session()
            .unwrap()
            .active_lookdev_geometry()
            .is_err()
    );
}

#[test]
fn external_character_texture_is_never_reported_as_embedded_or_replaced_by_fallback() {
    let dir = Folder::new();
    let source = dir.0.join("box.glb");
    let image = dir.0.join("cloth blue.png");
    fs::write(&image, TEXTURE).unwrap();
    // Add a local texture reference without changing the fixture's mesh or BIN.
    let original =
        include_bytes!("../../../../domains/render/render/tests/fixtures/khronos/Box/Box.glb");
    let json_end = 20 + u32::from_le_bytes(original[12..16].try_into().unwrap()) as usize;
    let mut json = std::str::from_utf8(&original[20..json_end])
        .unwrap()
        .replace(
            r#""materials":"#,
            r#""images":[{"uri":"cloth%20blue.png"}],"textures":[{"source":0}],"materials":"#,
        )
        .replace(
            r#""baseColorFactor":"#,
            r#""baseColorTexture":{"index":0},"baseColorFactor":"#,
        );
    while !json.len().is_multiple_of(4) {
        json.push(' ');
    }
    let mut glb = original[..20].to_vec();
    glb[12..16].copy_from_slice(&(json.len() as u32).to_le_bytes());
    glb.extend_from_slice(json.as_bytes());
    glb.extend_from_slice(&original[json_end..]);
    let size = glb.len() as u32;
    glb[8..12].copy_from_slice(&size.to_le_bytes());
    fs::write(&source, glb).unwrap();
    let mut stage = DccStageSession::new().unwrap();
    let summary = stage.load_open_character(&source).unwrap();
    assert_eq!(summary.triangle_count, 12);
    assert_eq!(summary.embedded_image_count, 0);
    let loaded = stage.active_lookdev_geometry().unwrap();
    assert_eq!(loaded.source_kind, DccGeometrySourceKind::OpenCharacter);
    assert_eq!(loaded.source_path.as_ref(), Some(&source));
    let file = dir.0.join("scene.json");
    stage.state.use_procedural_character_fallback = true;
    stage.save_state(&file).unwrap();
    let moved = dir.0.join("moved");
    fs::create_dir(&moved).unwrap();
    for name in ["scene.json", "box.glb", "cloth blue.png"] {
        fs::rename(dir.0.join(name), moved.join(name)).unwrap();
    }
    let mut reopened = DccStageSession::load_state(&moved.join("scene.json")).unwrap();
    assert_eq!(
        reopened.active_lookdev_geometry().unwrap().source_path,
        Some(moved.join("box.glb"))
    );
    fs::remove_file(moved.join("cloth blue.png")).unwrap();
    let error = reopened.active_lookdev_geometry().unwrap_err().to_string();
    assert!(error.contains("cloth blue.png"), "{error}");
    fs::remove_file(moved.join("box.glb")).unwrap();
    let mut offline = DccStageSession::load_state(&moved.join("scene.json")).unwrap();
    assert!(offline.active_lookdev_geometry().is_err());
    assert!(offline.status_summary().contains("missing"));
}

#[test]
fn stage_outputs_cannot_replace_inputs_or_a_referenced_texture() {
    let dir = Folder::new();
    let (rig, _, image) = sidecars(&dir);
    let mut app = App::new_cpu_preview();
    app.dcc_stage_load_rig_gltf(&rig).unwrap();
    let mut cfg = LookdevTurnaroundConfig::single_angle(64, 64, 20.0);
    let error = app
        .dcc_stage_render_lookdev_png(&image, Some(&cfg))
        .unwrap_err();
    assert!(error.contains("source"), "{error}");
    assert_eq!(fs::read(&image).unwrap(), TEXTURE);
    let stage = dir.usd();
    inspect(&mut app, &stage);
    let error = app
        .dcc_stage_render_lookdev_png(&stage, Some(&cfg))
        .unwrap_err();
    assert!(error.contains("source"), "{error}");
    assert_eq!(fs::read_to_string(&stage).unwrap(), FIN);
    cfg.emit_stitched_sheet = true;
    cfg.output_png = Some(image.clone());
    let out = dir.0.join("frames");
    let error = app
        .dcc_stage_render_turnaround(&out, Some(&cfg))
        .unwrap_err();
    assert!(error.contains("source"), "{error}");
    assert!(!out.join("frame_000.png").exists());
    assert_eq!(fs::read(image).unwrap(), TEXTURE);
    assert!(app.workspace.interactive.dcc.last_lookdev_png.is_none());
}

#[cfg(unix)]
#[test]
fn preflight_detects_a_hardlinked_later_frame_before_touching_the_first() {
    let dir = Folder::new();
    let source = dir.usd();
    let mut app = App::new_cpu_preview();
    inspect(&mut app, &source);
    fs::hard_link(&source, dir.0.join("frame_001.png")).unwrap();
    let cfg = LookdevTurnaroundConfig::single_angle(64, 64, 15.0).with_frame_count(2);
    let error = app
        .dcc_stage_render_turnaround(&dir.0, Some(&cfg))
        .unwrap_err();
    assert!(error.contains("source"), "{error}");
    assert!(!dir.0.join("frame_000.png").exists());
    assert_eq!(
        fs::read_to_string(dir.0.join("frame_001.png")).unwrap(),
        FIN
    );
}
