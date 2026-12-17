//! End-to-end integration tests for GAP2-04 (DCC Stage + OpenUSD + Rig/IK/DQS + OpenHuman + Lookdev).
//!
//! Proves the real, non-stubbed pipeline end-to-end:
//! 1. Real OpenUSD stage inspection via `scene::usd_backend` (`PixarNative` when staged + `PureRust`).
//! 2. Real `rigged_biped.gltf` + `WalkClip` + `animation_core::ik` + `rigging_tools::deform_dqs` skinning
//!    with strictly distinct, finite skinned AABB bounds across 3 timestamps.
//! 3. Real `open_human::load_open_character` `.glb`/`.vrm` ingest plus procedural fallback.
//! 4. Real non-blank lookdev PNG + multi-angle turnaround via `studio-render` (`dcc_lookdev`)
//!    with real PNG decode verification and pose/angle pixel diffs.
//! 5. Faithful `DccStageSession` / `DccStageState` JSON save/reload round-trip and live Studio UI wiring.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::AssetKind;
use desktop_studio::DesktopStudioApp;
use desktop_studio::dcc_lookdev::{
    LookdevLightingPreset, LookdevTurnaroundConfig, compare_rendered_pngs,
    render_stage_geometry_png, render_stage_turnaround, verify_rendered_png,
};
use desktop_studio::dcc_stage::{
    DccFootIkSettings, DccGeometrySourceKind, DccIkTarget, DccLookdevCameraState, DccStageSession,
    DccStageState, OpenMaterialRole, UsdBackendKind, default_biped_rig_project,
    extract_open_character_geometry, extract_procedural_character_geometry, inspect_usd_stage,
    inspect_usd_stage_with_policy, load_open_character_asset, load_rigged_gltf,
    load_usd_stage_with_geometry, probe_usd_backends, scrub_gltf_rig_pose, scrub_rig_project_pose,
};
use desktop_studio::modes_ui::ModeUiAction;
use desktop_studio::studio_shell::StudioId;
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png;
use scene::openusd_bridge::UsdLoadOptions;
use scene::usd_backend::{UsdSelectionPolicy, UsdWorkloadHints};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TestTempDir {
    path: PathBuf,
}

impl TestTempDir {
    fn new(label: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "broadsword_dcc_stage_e2e_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create e2e temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn forge_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("host/desktop-studio sits two levels below forge root")
        .to_path_buf()
}

fn assert_all_finite_vec3(label: &str, verts: &[[f32; 3]]) {
    assert!(!verts.is_empty(), "{label} must not be empty");
    for (idx, v) in verts.iter().enumerate() {
        assert!(
            v[0].is_finite() && v[1].is_finite() && v[2].is_finite(),
            "{label}[{idx}] has non-finite coordinates: {v:?}"
        );
    }
}

/// Appends a closed 8-vertex, 12-triangle axis-aligned box into `positions` and `indices`.
fn append_box_mesh(
    positions: &mut Vec<[f32; 3]>,
    indices: &mut Vec<u16>,
    min: [f32; 3],
    max: [f32; 3],
) {
    let base = positions.len() as u16;
    let corners = [
        [min[0], min[1], min[2]],
        [max[0], min[1], min[2]],
        [max[0], max[1], min[2]],
        [min[0], max[1], min[2]],
        [min[0], min[1], max[2]],
        [max[0], min[1], max[2]],
        [max[0], max[1], max[2]],
        [min[0], max[1], max[2]],
    ];
    positions.extend_from_slice(&corners);
    let tris: [[u16; 3]; 12] = [
        [4, 5, 6],
        [4, 6, 7], // +Z
        [1, 0, 3],
        [1, 3, 2], // -Z
        [5, 1, 2],
        [5, 2, 6], // +X
        [0, 4, 7],
        [0, 7, 3], // -X
        [7, 6, 2],
        [7, 2, 3], // +Y
        [0, 1, 5],
        [0, 5, 4], // -Y
    ];
    for [a, b, c] in tris {
        indices.push(base + a);
        indices.push(base + b);
        indices.push(base + c);
    }
}

/// Synthesizes a valid self-contained GLB 2.0 humanoid asset (2 primitives: skin head/limbs +
/// cloth torso, 36 triangles total) with optional VRM 0.0 metadata.
fn build_character_glb_bytes(with_vrm_ext: bool) -> Vec<u8> {
    let mut skin_pos = Vec::new();
    let mut skin_idx = Vec::new();
    // Head
    append_box_mesh(
        &mut skin_pos,
        &mut skin_idx,
        [-0.12, 1.45, -0.12],
        [0.12, 1.72, 0.14],
    );
    // Legs
    append_box_mesh(
        &mut skin_pos,
        &mut skin_idx,
        [-0.16, 0.0, -0.09],
        [0.16, 0.85, 0.09],
    );

    let mut cloth_pos = Vec::new();
    let mut cloth_idx = Vec::new();
    // Torso tunic
    append_box_mesh(
        &mut cloth_pos,
        &mut cloth_idx,
        [-0.24, 0.85, -0.12],
        [0.24, 1.44, 0.12],
    );

    let mut bin = Vec::new();

    let skin_pos_off = bin.len();
    for p in &skin_pos {
        for c in p {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let skin_pos_len = bin.len() - skin_pos_off;

    let skin_idx_off = bin.len();
    for i in &skin_idx {
        bin.extend_from_slice(&i.to_le_bytes());
    }
    let skin_idx_len = bin.len() - skin_idx_off;
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }

    let cloth_pos_off = bin.len();
    for p in &cloth_pos {
        for c in p {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let cloth_pos_len = bin.len() - cloth_pos_off;

    let cloth_idx_off = bin.len();
    for i in &cloth_idx {
        bin.extend_from_slice(&i.to_le_bytes());
    }
    let cloth_idx_len = bin.len() - cloth_idx_off;
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }

    let vrm_block = if with_vrm_ext {
        r#","extensions":{"VRM":{"specVersion":"0.0","meta":{"title":"BroadswordE2eHero","author":"ForgeE2e","licenseName":"CC0"},"humanoid":{"humanBones":[{"bone":"hips","node":0}]}}}"#
    } else {
        ""
    };

    let mut json = format!(
        r#"{{"asset":{{"version":"2.0"}},"buffers":[{{"byteLength":{}}}],"bufferViews":[{{"buffer":0,"byteOffset":{},"byteLength":{}}},{{"buffer":0,"byteOffset":{},"byteLength":{}}},{{"buffer":0,"byteOffset":{},"byteLength":{}}},{{"buffer":0,"byteOffset":{},"byteLength":{}}}],"accessors":[{{"bufferView":0,"componentType":5126,"count":{},"type":"VEC3","min":[-0.16,0.0,-0.12],"max":[0.16,1.72,0.14]}},{{"bufferView":1,"componentType":5123,"count":{},"type":"SCALAR"}},{{"bufferView":2,"componentType":5126,"count":{},"type":"VEC3","min":[-0.24,0.85,-0.12],"max":[0.24,1.44,0.12]}},{{"bufferView":3,"componentType":5123,"count":{},"type":"SCALAR"}}],"materials":[{{"name":"F00_Face_SKIN","pbrMetallicRoughness":{{"baseColorFactor":[0.82,0.64,0.56,1.0],"metallicFactor":0.0,"roughnessFactor":0.44}}}},{{"name":"C00_Tunic_CLOTH","pbrMetallicRoughness":{{"baseColorFactor":[0.22,0.34,0.52,1.0],"metallicFactor":0.0,"roughnessFactor":0.72}}}}],"meshes":[{{"name":"HeroBody","primitives":[{{"attributes":{{"POSITION":0}},"indices":1,"material":0}},{{"attributes":{{"POSITION":2}},"indices":3,"material":1}}]}}],"nodes":[{{"name":"HeroRoot","mesh":0}}],"scenes":[{{"nodes":[0]}}],"scene":0{}}}"#,
        bin.len(),
        skin_pos_off,
        skin_pos_len,
        skin_idx_off,
        skin_idx_len,
        cloth_pos_off,
        cloth_pos_len,
        cloth_idx_off,
        cloth_idx_len,
        skin_pos.len(),
        skin_idx.len(),
        cloth_pos.len(),
        cloth_idx.len(),
        vrm_block,
    )
    .into_bytes();
    while !json.len().is_multiple_of(4) {
        json.push(b' ');
    }

    let total_len = 12 + 8 + json.len() + 8 + bin.len();
    let mut glb = Vec::with_capacity(total_len);
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2_u32.to_le_bytes());
    glb.extend_from_slice(&(total_len as u32).to_le_bytes());
    glb.extend_from_slice(&(json.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x4E4F_534A_u32.to_le_bytes());
    glb.extend_from_slice(&json);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x004E_4942_u32.to_le_bytes());
    glb.extend_from_slice(&bin);
    glb
}

fn assert_decoded_png_valid_and_non_blank(path: &Path, expected_w: u32, expected_h: u32) {
    let raw = fs::read(path).expect("read rendered PNG from disk");
    assert!(
        raw.len() > 64 && raw.starts_with(b"\x89PNG\r\n\x1a\n"),
        "expected valid PNG signature at {}",
        path.display()
    );
    let img = decode_png(&raw, &DecodeLimits::standard_4k()).expect("decode PNG with mediaio");
    assert_eq!(img.width, expected_w, "PNG width mismatch");
    assert_eq!(img.height, expected_h, "PNG height mismatch");
    assert!(img.channels >= 3, "PNG must have at least 3 channels");

    let ver = verify_rendered_png(path).expect("verify rendered PNG");
    assert_eq!((ver.width, ver.height), (expected_w, expected_h));
    assert!(
        ver.is_non_blank,
        "rendered PNG {} failed non-blank verification: {ver:?}",
        path.display()
    );
    assert!(
        ver.foreground_pixel_count > 0 && ver.foreground_fraction > 0.01,
        "expected visible foreground silhouette in {}: {ver:?}",
        path.display()
    );
    assert!(ver.distinct_color_buckets >= 4);
    assert!(ver.luma_std_dev > 1.0);
}

#[test]
fn e2e_openusd_stage_inspection_and_backend_policy() {
    let root = forge_root();
    let probe = probe_usd_backends();
    assert!(
        probe.pure_rust.available,
        "PureRust USD backend must be available"
    );

    // When GAP-01 native OpenUSD bridge is staged in shared/native, verify PixarNative is active.
    let staged_bridge = root.join("shared/native/bridges/openusd-native/libpxr_usd_c_bridge.so");
    if staged_bridge.is_file() {
        assert!(
            probe.pixar_native.available,
            "staged OpenUSD bridge {} exists on disk, so PixarNative must probe available",
            staged_bridge.display()
        );
        assert_eq!(probe.preferred_backend, UsdBackendKind::PixarNative);
    }

    // 1. Tracked transforms.usda: auto-selected policy + explicit PureRust.
    let transforms_usda = root.join("core/scene/tests/fixtures/usd/transforms.usda");
    assert!(
        transforms_usda.is_file(),
        "expected tracked fixture {}",
        transforms_usda.display()
    );

    let (auto_insp, auto_geom) = load_usd_stage_with_geometry(&transforms_usda, None, None)
        .expect("auto inspect transforms.usda");
    assert_eq!(auto_insp.active_backend, probe.preferred_backend);
    if probe.pixar_native.available {
        assert_eq!(auto_insp.active_backend, UsdBackendKind::PixarNative);
        assert!(auto_insp.native_provisioned);
        assert!(!auto_insp.fallback_used);
    }
    assert!(auto_insp.composition_errors.is_empty());
    assert!(auto_insp.prims.iter().any(|p| p.name == "trs"));
    assert!(auto_insp.prims.iter().any(|p| p.name == "oriented"));
    assert!(auto_insp.prims.iter().any(|p| p.name == "quad"));
    assert!(auto_insp.mesh_count >= 1);
    assert!(auto_insp.total_triangles >= 2);
    assert!(auto_insp.total_vertices >= 4);
    assert!(
        auto_insp
            .bounds
            .expect("transforms.usda bounds")
            .is_finite()
    );
    assert_eq!(auto_geom.source_kind, DccGeometrySourceKind::UsdStage);
    assert!(auto_geom.total_triangles >= 2);
    assert!(auto_geom.bounds.is_finite());

    let pure_insp = inspect_usd_stage(&transforms_usda, Some(UsdBackendKind::PureRust), None)
        .expect("explicit PureRust inspect transforms.usda");
    assert_eq!(pure_insp.active_backend, UsdBackendKind::PureRust);
    assert!(!pure_insp.fallback_used);
    assert!(pure_insp.prims.iter().any(|p| p.name == "quad"));
    assert!(pure_insp.mesh_count >= 1);
    assert!(pure_insp.total_triangles >= 2);

    // 2. Tracked hierarchy.usda: inspect prim hierarchy & explicit policy API.
    let hierarchy_usda = root.join("core/scene/tests/fixtures/usd/hierarchy.usda");
    assert!(
        hierarchy_usda.is_file(),
        "expected tracked fixture {}",
        hierarchy_usda.display()
    );

    for backend in [None, Some(UsdBackendKind::PureRust)] {
        let insp =
            inspect_usd_stage(&hierarchy_usda, backend, None).expect("inspect hierarchy.usda");
        assert!(insp.prims.iter().any(|p| p.name == "root"));
        let arm = insp
            .prims
            .iter()
            .find(|p| p.name == "arm")
            .expect("hierarchy.usda must contain /root/arm");
        assert_eq!(arm.parent_path.as_deref(), Some("/root"));
        let tri = insp
            .prims
            .iter()
            .find(|p| p.name == "tri")
            .expect("hierarchy.usda must contain /root/arm/tri");
        assert_eq!(tri.parent_path.as_deref(), Some("/root/arm"));
        assert!(insp.prims.iter().any(|p| p.name == "empty"));
        assert!(insp.prims.iter().any(|p| p.name == "other"));
        assert!(insp.mesh_count >= 1);
        assert!(insp.total_triangles >= 1);
        assert!(insp.bounds.expect("hierarchy.usda bounds").is_finite());
    }

    let policy = UsdSelectionPolicy {
        forced_backend: Some(UsdBackendKind::PureRust),
        allow_fallback_to_pure_rust: true,
        ..UsdSelectionPolicy::default()
    };
    let (pol_insp, pol_scene) = inspect_usd_stage_with_policy(
        &hierarchy_usda,
        &UsdLoadOptions::default(),
        &policy,
        &UsdWorkloadHints::default(),
    )
    .expect("inspect_usd_stage_with_policy PureRust");
    assert_eq!(pol_insp.active_backend, UsdBackendKind::PureRust);
    assert_eq!(pol_scene.backend, UsdBackendKind::PureRust);
    assert!(pol_scene.total_triangle_count() >= 1);

    // 3. Staged native OpenUSD asset (Ball.usd) when present on disk.
    let staged_ball = root.join("shared/native/openusd-fixtures/assets/Ball/Ball.usd");
    if staged_ball.is_file() {
        let (ball_insp, ball_geom) =
            load_usd_stage_with_geometry(&staged_ball, None, None).expect("load staged Ball.usd");
        if probe.pixar_native.available {
            assert_eq!(ball_insp.active_backend, UsdBackendKind::PixarNative);
            assert!(ball_insp.native_provisioned);
            assert!(!ball_insp.fallback_used);
        }
        assert!(!ball_insp.prims.is_empty());
        assert!(ball_insp.mesh_count >= 1);
        assert!(ball_insp.total_triangles >= 1);
        assert!(ball_insp.bounds.expect("Ball.usd bounds").is_finite());
        assert_eq!(ball_geom.source_kind, DccGeometrySourceKind::UsdStage);
        assert!(ball_geom.total_triangles >= 1);
        assert!(ball_geom.bounds.is_finite());
    }
}

#[test]
fn e2e_rigged_biped_gltf_walk_clip_ik_and_dqs_skinning() {
    let gltf_path =
        forge_root().join("domains/model/animation-core/tests/fixtures/rigged_biped.gltf");
    assert!(
        gltf_path.is_file(),
        "expected tracked fixture {}",
        gltf_path.display()
    );

    // 1. Real rigged_biped.gltf + foot-IK + DQS skinning across 3 timestamps.
    let asset = load_rigged_gltf(&gltf_path).expect("load rigged_biped.gltf");
    let clips = asset.clip_names();
    assert!(
        clips.contains(&"walk".to_owned()),
        "missing walk clip: {clips:?}"
    );
    assert!(
        clips.contains(&"run".to_owned()),
        "missing run clip: {clips:?}"
    );
    assert!(!asset.rest_mesh.positions.is_empty());
    assert!(!asset.rest_mesh.indices.is_empty());

    let foot_ik = DccFootIkSettings {
        enabled: true,
        slope_deg: 4.5,
        sole_offset: 0.0,
    };
    let gltf_times = [0.0_f64, 0.25, 0.55];
    let gltf_samples: Vec<_> = gltf_times
        .iter()
        .map(|&t| {
            let sample = scrub_gltf_rig_pose(&asset, Some("walk"), t, Some(&foot_ik), &[])
                .unwrap_or_else(|e| panic!("scrub rigged_biped.gltf at t={t} failed: {e}"));
            assert_all_finite_vec3("gltf skinned_positions", &sample.skinned_positions);
            assert_all_finite_vec3("gltf skinned_normals", &sample.skinned_normals);
            assert!(!sample.indices.is_empty());
            assert!(sample.bounds.is_finite(), "non-finite glTF bounds at t={t}");
            let rep = sample.ik_report.as_ref().expect("foot IK report");
            assert!(rep.max_ground_error.is_finite());
            assert!(rep.max_stance_slip.is_finite());
            assert!(rep.pelvis_offset_y.is_finite());
            assert!(rep.left_foot_pos.is_some());
            assert!(rep.right_foot_pos.is_some());
            sample
        })
        .collect();

    for (i, j) in [(0, 1), (1, 2), (0, 2)] {
        assert_ne!(
            gltf_samples[i].bounds, gltf_samples[j].bounds,
            "rigged_biped.gltf skinned AABB bounds must be strictly distinct between t={} and t={}",
            gltf_times[i], gltf_times[j]
        );
        let delta = gltf_samples[i].max_vertex_delta(&gltf_samples[j]);
        assert!(
            delta > 0.01,
            "expected measurable DQS vertex deformation between t={} and t={}, got {delta}",
            gltf_times[i],
            gltf_times[j]
        );
    }

    // 2. RigProject + WalkClip + explicit 2-bone IK target + DQS skinning across 3 timestamps.
    let (project, rest_mesh) =
        default_biped_rig_project(1.0).expect("default biped RigProject + WalkClip");
    let walk_times = [0.0_f64, 0.25, 0.55];
    let walk_samples: Vec<_> = walk_times
        .iter()
        .map(|&t| {
            let sample = scrub_rig_project_pose(&project, &rest_mesh, t, &[])
                .unwrap_or_else(|e| panic!("scrub WalkClip at t={t} failed: {e}"));
            assert_all_finite_vec3("WalkClip skinned_positions", &sample.skinned_positions);
            assert_all_finite_vec3("WalkClip skinned_normals", &sample.skinned_normals);
            assert!(!sample.indices.is_empty());
            assert!(sample.bounds.is_finite());
            sample
        })
        .collect();

    for (i, j) in [(0, 1), (1, 2), (0, 2)] {
        assert_ne!(
            walk_samples[i].bounds, walk_samples[j].bounds,
            "WalkClip skinned AABB bounds must be strictly distinct between t={} and t={}",
            walk_times[i], walk_times[j]
        );
        let delta = walk_samples[i].max_vertex_delta(&walk_samples[j]);
        assert!(
            delta > 0.02,
            "expected measurable WalkClip DQS deformation between t={} and t={}, got {delta}",
            walk_times[i],
            walk_times[j]
        );
    }

    // Explicit 2-bone IK override on foot_l must solve and visibly deform the skinned mesh.
    let ik_targets = vec![DccIkTarget {
        effector: "foot_l".to_owned(),
        target: [-0.15, 0.34, 0.32],
        pole: [0.0, 0.0, 1.0],
        enabled: true,
    }];
    let ik_sample = scrub_rig_project_pose(&project, &rest_mesh, 0.25, &ik_targets)
        .expect("WalkClip + 2-bone IK override");
    assert!(ik_sample.bounds.is_finite());
    assert_eq!(ik_sample.ik_report.as_ref().unwrap().solved_targets, 1);
    assert!(
        ik_sample.max_vertex_delta(&walk_samples[1]) > 0.02,
        "2-bone IK override should deform skinned pose"
    );
}

#[test]
fn e2e_open_human_glb_vrm_ingest_and_procedural_fallback() {
    let dir = TestTempDir::new("open_human");

    // 1. Synthesized self-contained .glb character via open_human::load_open_character.
    let glb_path = dir.path().join("hero_character.glb");
    fs::write(&glb_path, build_character_glb_bytes(false)).expect("write temp .glb");
    let (glb_asset, glb_summary) =
        load_open_character_asset(&glb_path).expect("ingest synthesized .glb");
    assert_eq!(glb_summary.mesh_count, 1);
    assert_eq!(glb_summary.primitive_count, 2);
    assert_eq!(glb_summary.triangle_count, 36);
    assert_eq!(glb_summary.vertex_count, 24);
    assert!(!glb_summary.has_vrm_metadata);
    assert!(glb_summary.bounds.is_finite());
    assert_eq!(
        glb_summary.material_roles,
        vec![OpenMaterialRole::Skin, OpenMaterialRole::Cloth]
    );
    let glb_geom = extract_open_character_geometry(&glb_asset, Some(&glb_path))
        .expect("extract .glb geometry");
    assert_eq!(glb_geom.source_kind, DccGeometrySourceKind::OpenCharacter);
    assert_eq!(glb_geom.total_triangles, 36);
    assert!(glb_geom.bounds.is_finite());
    for mesh in &glb_geom.meshes {
        assert_all_finite_vec3("glb mesh positions", &mesh.positions);
        assert_all_finite_vec3("glb mesh normals", &mesh.normals);
    }

    // 2. Synthesized self-contained .vrm character via open_human::load_open_character.
    let vrm_path = dir.path().join("hero_character.vrm");
    fs::write(&vrm_path, build_character_glb_bytes(true)).expect("write temp .vrm");
    let (vrm_asset, vrm_summary) =
        load_open_character_asset(&vrm_path).expect("ingest synthesized .vrm");
    assert!(vrm_summary.has_vrm_metadata);
    assert_eq!(vrm_summary.vrm_title.as_deref(), Some("BroadswordE2eHero"));
    assert_eq!(vrm_summary.vrm_author.as_deref(), Some("ForgeE2e"));
    assert_eq!(vrm_summary.vrm_license.as_deref(), Some("CC0"));
    assert_eq!(vrm_summary.triangle_count, 36);
    assert!(vrm_summary.bounds.is_finite());
    let vrm_geom = extract_open_character_geometry(&vrm_asset, Some(&vrm_path))
        .expect("extract .vrm geometry");
    assert_eq!(vrm_geom.source_kind, DccGeometrySourceKind::OpenCharacter);
    assert_eq!(vrm_geom.total_triangles, 36);

    // 3. Tracked Khronos Box.glb fixture via open_human::load_open_character.
    let box_glb = forge_root().join("domains/render/render/tests/fixtures/khronos/Box/Box.glb");
    assert!(
        box_glb.is_file(),
        "expected tracked fixture {}",
        box_glb.display()
    );
    let (_, box_summary) = load_open_character_asset(&box_glb).expect("ingest tracked Box.glb");
    assert!(box_summary.triangle_count >= 12);
    assert!(box_summary.bounds.is_finite());

    // 4. Procedural character fallback path remains intact and valid.
    let (proc_geom, proc_summary) =
        extract_procedural_character_geometry(0, 0).expect("procedural character fallback");
    assert_eq!(
        proc_geom.source_kind,
        DccGeometrySourceKind::ProceduralCharacter
    );
    assert!(proc_geom.total_triangles > 0);
    assert!(proc_geom.bounds.is_finite());
    assert_eq!(proc_summary.triangle_count, proc_geom.total_triangles);
}

#[test]
fn e2e_headless_lookdev_png_and_turnaround_via_studio_render() {
    let dir = TestTempDir::new("lookdev");
    let gltf_path =
        forge_root().join("domains/model/animation-core/tests/fixtures/rigged_biped.gltf");

    let mut session = DccStageSession::new().expect("new DccStageSession");
    session
        .load_rig_gltf(&gltf_path)
        .expect("load rigged_biped.gltf");
    session.state.foot_ik.enabled = true;

    // 1. Render two distinct walk poses of the DQS-skinned character through studio-render.
    session.scrub_pose(0.0).expect("scrub pose t=0.0");
    let geom_t0 = session
        .extract_rig_geometry()
        .expect("extract geometry t=0.0");
    session.scrub_pose(0.45).expect("scrub pose t=0.45");
    let geom_t1 = session
        .extract_rig_geometry()
        .expect("extract geometry t=0.45");

    let single_cfg = LookdevTurnaroundConfig::single_angle(96, 96, 30.0);
    let png_t0 = dir.path().join("walk_pose_t0.png");
    let png_t1 = dir.path().join("walk_pose_t1.png");

    let res_t0 =
        render_stage_geometry_png(&geom_t0, &single_cfg, &png_t0).expect("render lookdev t=0.0");
    let res_t1 =
        render_stage_geometry_png(&geom_t1, &single_cfg, &png_t1).expect("render lookdev t=0.45");
    assert!(res_t0.active_backend.contains("studio-render"));
    assert!(res_t1.active_backend.contains("studio-render"));
    assert_decoded_png_valid_and_non_blank(&png_t0, 96, 96);
    assert_decoded_png_valid_and_non_blank(&png_t1, 96, 96);

    let pose_diff = compare_rendered_pngs(&png_t0, &png_t1).expect("compare walk pose PNGs");
    assert!(
        !pose_diff.pixel_sha256_equal && pose_diff.changed_pixel_count > 16,
        "walk poses t=0.0 vs t=0.45 must produce distinct pixels: {pose_diff:?}"
    );
    assert!(pose_diff.mean_abs_diff_rgb > 0.0);

    // 2. Render a 4-angle turnaround + stitched sheet of the skinned character.
    let mut turn_cfg = LookdevTurnaroundConfig::fast_preview(80, 80, 4);
    turn_cfg.emit_stitched_sheet = true;
    turn_cfg.lighting_preset = LookdevLightingPreset::WarmKeyCoolFill;

    let turn_dir = dir.path().join("turnaround");
    let turn_res =
        render_stage_turnaround(&geom_t1, &turn_cfg, &turn_dir).expect("render 4-angle turnaround");
    assert_eq!(turn_res.frames.len(), 4);
    assert!(
        turn_res.all_non_blank(),
        "every turnaround frame and stitched sheet must pass non-blank verification"
    );
    for frame in &turn_res.frames {
        assert_decoded_png_valid_and_non_blank(&frame.path, 80, 80);
    }
    let sheet = turn_res
        .stitched_sheet
        .as_ref()
        .expect("expected stitched turnaround sheet");
    assert_decoded_png_valid_and_non_blank(&sheet.path, 320, 80);

    let angle_diff = compare_rendered_pngs(&turn_res.frames[0].path, &turn_res.frames[1].path)
        .expect("compare 0° vs 90° turnaround PNGs");
    assert!(
        !angle_diff.pixel_sha256_equal && angle_diff.changed_pixel_fraction > 0.01,
        "0° vs 90° turnaround angles must produce distinct pixels: {angle_diff:?}"
    );

    // 3. Render an ingested open-character .vrm through studio-render as well.
    let vrm_path = dir.path().join("lookdev_hero.vrm");
    fs::write(&vrm_path, build_character_glb_bytes(true)).expect("write lookdev .vrm");
    let (vrm_asset, _) = load_open_character_asset(&vrm_path).expect("load lookdev .vrm");
    let vrm_geom =
        extract_open_character_geometry(&vrm_asset, Some(&vrm_path)).expect("extract .vrm geom");
    let vrm_png = dir.path().join("vrm_lookdev.png");
    let vrm_res = render_stage_geometry_png(&vrm_geom, &single_cfg, &vrm_png)
        .expect("render .vrm lookdev PNG");
    assert!(vrm_res.verification.is_non_blank);
    assert_decoded_png_valid_and_non_blank(&vrm_png, 96, 96);
}

#[test]
fn e2e_stage_state_json_round_trip() {
    let dir = TestTempDir::new("roundtrip");
    let root = forge_root();
    let usda = root.join("core/scene/tests/fixtures/usd/transforms.usda");
    let gltf = root.join("domains/model/animation-core/tests/fixtures/rigged_biped.gltf");
    let vrm_path = dir.path().join("persisted_hero.vrm");
    fs::write(&vrm_path, build_character_glb_bytes(true)).expect("write persisted .vrm");

    let mut session = DccStageSession::new().expect("new DccStageSession");
    session.state.stage_name = "gap2_04_hero_stage".to_owned();
    let _ = session
        .open_usd_stage(&usda, Some(UsdBackendKind::PureRust), Some(12.0))
        .expect("open USD stage");
    let _ = session
        .load_rig_gltf(&gltf)
        .expect("load rigged_biped.gltf");
    session.set_active_clip("walk").expect("select walk clip");
    session.state.foot_ik = DccFootIkSettings {
        enabled: true,
        slope_deg: 4.0,
        sole_offset: 0.015,
    };
    session.state.ik_targets.push(DccIkTarget {
        effector: "foot_l".to_owned(),
        target: [-0.12, 0.18, 0.24],
        pole: [0.0, 0.25, 1.0],
        enabled: true,
    });
    session.state.lookdev = DccLookdevCameraState {
        resolution: [320, 240],
        spp: 6,
        turntable_frames: 4,
        turntable_yaw_deg: 35.0,
        elevation_deg: 14.0,
        distance_scale: 1.8,
        focal_length_mm: 65.0,
        lighting_preset: "warm_key_cool_fill".to_owned(),
    };
    session.state.last_lookdev_output_png = Some("turnaround/frame_000.png".to_owned());
    let _ = session.load_open_character(&vrm_path).expect("load .vrm");
    let _ = session.scrub_pose(0.35).expect("scrub pose t=0.35");

    let saved_descriptor = session.deterministic_mesh_descriptor_bytes();
    let state_json = dir.path().join("dcc_stage_state.json");
    session
        .save_state(&state_json)
        .expect("save DccStageSession state");

    // Verify DccStageState raw JSON file reload fidelity.
    let reloaded_state =
        DccStageState::load_from_file(&state_json).expect("load DccStageState JSON");
    assert_eq!(reloaded_state, session.state);

    // Verify full DccStageSession re-hydration from disk.
    let reloaded = DccStageSession::load_state(&state_json).expect("reload DccStageSession");
    assert_eq!(reloaded.state, session.state);
    assert_eq!(
        reloaded.state.usd_stage_path.as_deref(),
        Some(usda.to_string_lossy().as_ref())
    );
    assert_eq!(
        reloaded.state.usd_backend_preference,
        Some(UsdBackendKind::PureRust)
    );
    assert_eq!(
        reloaded.state.usd_active_backend,
        Some(UsdBackendKind::PureRust)
    );
    assert_eq!(reloaded.state.usd_time_code, Some(12.0));
    assert_eq!(
        reloaded.state.rig_asset_path.as_deref(),
        Some(gltf.to_string_lossy().as_ref())
    );
    assert!((reloaded.state.scrub_time_sec - 0.35).abs() < 1e-9);
    assert_eq!(reloaded.state.foot_ik, session.state.foot_ik);
    assert_eq!(reloaded.state.ik_targets, session.state.ik_targets);
    assert_eq!(
        reloaded.state.character_asset_path.as_deref(),
        Some(vrm_path.to_string_lossy().as_ref())
    );
    assert_eq!(reloaded.state.lookdev, session.state.lookdev);
    assert_eq!(
        reloaded.state.last_lookdev_output_png.as_deref(),
        Some("turnaround/frame_000.png")
    );

    assert!(reloaded.usd_inspection.is_some());
    assert!(reloaded.gltf_rig.is_some());
    assert!(reloaded.open_character.is_some());
    assert!(reloaded.character_summary.is_some());
    let orig_pose = session.last_pose.as_ref().expect("orig pose");
    let reloaded_pose = reloaded.last_pose.as_ref().expect("reloaded pose");
    assert!(
        orig_pose.max_vertex_delta(reloaded_pose) < 1e-5,
        "reloaded session must reproduce identical DQS skinned vertices"
    );
    assert_eq!(
        reloaded.deterministic_mesh_descriptor_bytes(),
        saved_descriptor,
        "reloaded session must produce byte-identical mesh descriptor"
    );
}

#[test]
fn e2e_studio_app_dcc_preset_and_ui_wiring() {
    let dir = TestTempDir::new("studio_ui");
    let root = forge_root();
    let transforms_usda = root.join("core/scene/tests/fixtures/usd/transforms.usda");
    let rigged_gltf = root.join("domains/model/animation-core/tests/fixtures/rigged_biped.gltf");
    let vrm_path = dir.path().join("ui_hero.vrm");
    fs::write(&vrm_path, build_character_glb_bytes(true)).expect("write ui_hero.vrm");

    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.use_gpu_two_pass = false;
    app.select_studio(StudioId::Dcc);

    // 1. run_active_preset() writes real deterministic DCC stage descriptor bytes (NOT placeholder).
    app.run_active_preset().expect("run DCC active preset");
    let mesh_uri = "dcc://hero/character_mesh";
    let preview_uri = "dcc://hero/albedo_preview";
    let source_uri = "textures://hero/painted_albedo.png";

    let mesh_first = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri(mesh_uri)
        .expect("dcc://hero/character_mesh must exist after DCC preset")
        .clone();
    assert_eq!(mesh_first.kind, AssetKind::Mesh);
    let payload_str = std::str::from_utf8(&mesh_first.payload)
        .expect("DCC stage mesh descriptor must be valid UTF-8");
    assert!(
        !payload_str.contains("preset=dcc_placeholder"),
        "dcc://hero/character_mesh must not contain placeholder bytes: {payload_str}"
    );
    assert!(
        payload_str.starts_with("dcc_stage=v1;"),
        "expected dcc_stage=v1 descriptor, got: {payload_str}"
    );
    assert!(payload_str.contains("bones="));
    assert!(payload_str.contains("verts="));
    assert!(payload_str.contains("tris="));

    let preview = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri(preview_uri)
        .expect("dcc://hero/albedo_preview must exist");
    let source = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri(source_uri)
        .expect("textures://hero/painted_albedo.png must exist");
    let deps = app.workspace.context.doc.db.dependencies(preview.id);
    assert_eq!(deps.len(), 2);
    assert!(deps.contains(&source.id));
    assert!(deps.contains(&mesh_first.id));

    // Re-running preset and apply_session must leave MESH byte-identical (zero churn).
    app.run_active_preset().expect("re-run DCC preset");
    assert_eq!(
        app.workspace.context.doc.db.get_by_uri(mesh_uri).unwrap(),
        &mesh_first
    );
    let saved_session = app.capture_project().expect("capture project session");
    app.apply_session(&saved_session)
        .expect("apply_session reload");
    assert_eq!(
        app.workspace.context.doc.db.get_by_uri(mesh_uri).unwrap(),
        &mesh_first
    );

    // 2. Exercise new DCC Stage ModeUiAction variants and button hit-test.
    // Toggle foot IK BEFORE session initialization to verify default state consistency (true -> false -> true).
    assert!(app.workspace.interactive.dcc.foot_ik_enabled());
    app.execute_mode_ui_action(ModeUiAction::DccStageToggleFootIk)
        .expect("DccStageToggleFootIk first toggle");
    assert!(!app.workspace.interactive.dcc.foot_ik_enabled());
    app.execute_mode_ui_action(ModeUiAction::DccStageToggleFootIk)
        .expect("DccStageToggleFootIk restore");
    assert!(app.workspace.interactive.dcc.foot_ik_enabled());

    let t_before = app
        .dcc_stage_session()
        .expect("dcc stage session")
        .state
        .scrub_time_sec;
    app.execute_mode_ui_action(ModeUiAction::DccStageScrubNext)
        .expect("DccStageScrubNext action");
    let t_after_action = app
        .dcc_stage_session()
        .expect("dcc stage session")
        .state
        .scrub_time_sec;
    assert!(
        (t_after_action - t_before).abs() > 1e-6,
        "DccStageScrubNext must advance scrub_time_sec ({t_before} -> {t_after_action})"
    );

    // Click the DCC Stage Scrub button directly via click_mode_ui (DCC_STAGE_SCRUB_BTN: 32,274,66,20).
    assert!(
        app.click_mode_ui(65, 284)
            .expect("click DCC stage scrub btn"),
        "clicking DCC_STAGE_SCRUB_BTN should hit DCC stage control"
    );
    let t_after_click = app
        .dcc_stage_session()
        .expect("dcc stage session")
        .state
        .scrub_time_sec;
    assert!(
        (t_after_click - t_after_action).abs() > 1e-6,
        "clicking DCC_STAGE_SCRUB_BTN must advance scrub_time_sec"
    );

    let ik_before = app.workspace.interactive.dcc.foot_ik_enabled();
    app.execute_mode_ui_action(ModeUiAction::DccStageToggleFootIk)
        .expect("DccStageToggleFootIk action");
    assert_eq!(app.workspace.interactive.dcc.foot_ik_enabled(), !ik_before);
    app.execute_mode_ui_action(ModeUiAction::DccStageToggleFootIk)
        .expect("DccStageToggleFootIk restore");
    assert_eq!(app.workspace.interactive.dcc.foot_ik_enabled(), ik_before);

    app.execute_mode_ui_action(ModeUiAction::DccStageInspectUsd)
        .expect("DccStageInspectUsd action");
    assert!(
        app.workspace
            .interactive
            .dcc
            .session()
            .and_then(|s| s.usd_inspection.as_ref())
            .is_some(),
        "DccStageInspectUsd must populate usd_inspection"
    );

    app.execute_mode_ui_action(ModeUiAction::DccStageRenderLookdev)
        .expect("DccStageRenderLookdev action");
    let scratch_png = app
        .workspace
        .interactive
        .dcc
        .last_lookdev_png
        .clone()
        .expect("DccStageRenderLookdev must record last_lookdev_png");
    let scratch_ver = verify_rendered_png(&scratch_png).expect("verify UI-triggered lookdev PNG");
    assert!(
        scratch_ver.is_non_blank,
        "UI-triggered lookdev PNG must be non-blank: {scratch_ver:?}"
    );
    let _ = fs::remove_file(&scratch_png);

    // 3. Exercise DesktopStudioApp DCC stage helper methods end-to-end.
    let insp = app
        .dcc_stage_inspect_usd(&transforms_usda, None, None)
        .expect("app.dcc_stage_inspect_usd");
    assert!(insp.mesh_count >= 1);

    let rig_status = app
        .dcc_stage_load_rig_gltf(&rigged_gltf)
        .expect("app.dcc_stage_load_rig_gltf");
    assert!(rig_status.contains("verts="));

    let scrub_status = app
        .dcc_stage_scrub_pose(0.25)
        .expect("app.dcc_stage_scrub_pose");
    assert!(scrub_status.contains("t=0.25s"));

    let char_summary = app
        .dcc_stage_load_open_character(&vrm_path)
        .expect("app.dcc_stage_load_open_character");
    assert!(char_summary.has_vrm_metadata);
    assert_eq!(char_summary.triangle_count, 36);

    let explicit_png = dir.path().join("app_helper_lookdev.png");
    let lookdev_cfg = LookdevTurnaroundConfig::single_angle(80, 80, 20.0);
    let frame_res = app
        .dcc_stage_render_lookdev_png(&explicit_png, Some(&lookdev_cfg))
        .expect("app.dcc_stage_render_lookdev_png");
    assert!(frame_res.verification.is_non_blank);
    assert_decoded_png_valid_and_non_blank(&explicit_png, 80, 80);

    let state_path = dir.path().join("app_stage_state.json");
    app.dcc_stage_save_state(&state_path)
        .expect("app.dcc_stage_save_state");
    let expected_state = app
        .dcc_stage_session()
        .expect("session before reload")
        .state
        .clone();

    let mut fresh_app = DesktopStudioApp::new();
    fresh_app.paused = true;
    fresh_app.use_gpu_two_pass = false;
    fresh_app
        .dcc_stage_load_state(&state_path)
        .expect("fresh_app.dcc_stage_load_state");
    let loaded_state = fresh_app
        .dcc_stage_session()
        .expect("reloaded session")
        .state
        .clone();
    assert_eq!(loaded_state, expected_state);
}

/// 7. E2E regression test for OP-G204 blocking fixes:
///    - Rejects out-of-bounds `resolution`, `spp`, and `turntable_frames` when loading state JSON.
///    - Refuses symlinked targets and symlinked parent directories on state and lookdev writes.
#[test]
fn e2e_stage_state_bounds_and_symlink_write_guards() {
    let dir = TestTempDir::new("bounds_and_symlinks");
    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.use_gpu_two_pass = false;

    let valid_path = dir.path().join("valid_state.json");
    app.dcc_stage_save_state(&valid_path)
        .expect("save valid initial stage state");
    let valid_json = fs::read_to_string(&valid_path).expect("read valid stage JSON");

    for (label, needle, replacement) in [
        (
            "bad_res.json",
            "\"resolution\": [\n      512,\n      512\n    ]",
            "\"resolution\": [16384, 512]",
        ),
        ("bad_spp.json", "\"spp\": 8", "\"spp\": 9999"),
        (
            "bad_frames.json",
            "\"turntable_frames\": 4",
            "\"turntable_frames\": 128",
        ),
    ] {
        assert!(
            valid_json.contains(needle),
            "expected `{needle}` in saved stage JSON"
        );
        let bad_path = dir.path().join(label);
        fs::write(&bad_path, valid_json.replacen(needle, replacement, 1))
            .expect("write crafted stage JSON");
        let err = app
            .dcc_stage_load_state(&bad_path)
            .expect_err(&format!("expected {label} to be rejected"));
        assert!(
            err.contains("out of bounds"),
            "{label}: expected out of bounds error, got: {err}"
        );
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).expect("create outside dir");
        let sentinel = outside.join("protected.txt");
        fs::write(&sentinel, b"PROTECTED_BYTES").expect("write sentinel");

        let state_link = dir.path().join("state_link.json");
        symlink(&sentinel, &state_link).expect("symlink state file");
        let err = app
            .dcc_stage_save_state(&state_link)
            .expect_err("app.dcc_stage_save_state must refuse symlink target");
        assert!(err.contains("symlink"), "{err}");

        let png_link = dir.path().join("lookdev_link.png");
        symlink(&sentinel, &png_link).expect("symlink lookdev png");
        let cfg = LookdevTurnaroundConfig::single_angle(48, 48, 0.0);
        let err = app
            .dcc_stage_render_lookdev_png(&png_link, Some(&cfg))
            .expect_err("app.dcc_stage_render_lookdev_png must refuse symlink target");
        assert!(err.contains("symlink"), "{err}");

        let linked_dir = dir.path().join("linked_out");
        symlink(&outside, &linked_dir).expect("symlink output dir");
        let err = app
            .dcc_stage_render_lookdev_png(&linked_dir.join("dcc_stage_lookdev.png"), Some(&cfg))
            .expect_err("app.dcc_stage_render_lookdev_png must refuse symlinked parent dir");
        assert!(err.contains("symlink"), "{err}");
        let err = app
            .dcc_stage_render_turnaround(&linked_dir, Some(&cfg))
            .expect_err("app.dcc_stage_render_turnaround must refuse symlinked dir");
        assert!(err.contains("symlink"), "{err}");

        assert_eq!(
            fs::read(&sentinel).expect("read sentinel"),
            b"PROTECTED_BYTES"
        );
        assert!(!outside.join("dcc_stage_lookdev.png").exists());
        assert!(!outside.join("frame_000.png").exists());
    }
}
