//! Real CPU path traces exercising auxiliary-plane reuse and controlled comparisons.
use std::collections::BTreeMap;

use agent_api::{
    AgentOperation, AgentRequest, AgentSession, ComparisonReport, ControlledComparisonSpec,
    FidelityMode, PolicyBudget, ResponsePayload, ResponseStatus,
};
use asset_db::{AssetId, AssetKind, AssetRecord};
use desktop_studio::CapabilityPipeline;
use mediaio::denoise::{AovBuffer, DenoiseInput, ImageDenoiser, JointATrousDenoiser};

const SIZE: u32 = 24;
const CROP: [u32; 4] = [3, 4, 17, 16];
const TALL: [f64; 3] = [0.55, 2.8, 0.7];
const WIDE: [f64; 3] = [2.8, 0.5, 1.7];

fn execute(session: &mut AgentSession, op: AgentOperation) -> ResponsePayload {
    let reply =
        CapabilityPipeline::new().execute_agent_request(session, AgentRequest::new("probe", op));
    assert_eq!(reply.status, ResponseStatus::Ok, "{:?}", reply.error);
    reply.payload.unwrap()
}

fn pose(session: &mut AgentSession, x: f64, scale: [f64; 3]) {
    execute(
        session,
        AgentOperation::ConfigureScene {
            entity_id: "object".into(),
            role: "hero".into(),
            position: [x, 1.4, 0.0],
            scale,
            rotation_deg: [0.0; 3],
            visible: true,
        },
    );
}

fn scene() -> AgentSession {
    let mut session = AgentSession::new(PolicyBudget::default());
    pose(&mut session, 0.0, TALL);
    session
}

fn render(uri: &str, seed: u64, spp: u32, planes: &[&str]) -> AgentOperation {
    AgentOperation::InvokeRender {
        output_uri: uri.into(),
        width: SIZE,
        height: SIZE,
        samples_per_pixel: spp,
        seed,
        aovs: planes.iter().map(|p| (*p).into()).collect(),
    }
}

fn enhance(source: &str, out: &str) -> AgentOperation {
    AgentOperation::InvokeEnhancement {
        input_uri: source.into(),
        output_uri: out.into(),
        scale_factor: 1,
        fidelity_mode: FidelityMode::FaithfulReconstruction,
        algorithm: "lanczos3".into(),
        denoise: true,
    }
}

fn asset<'a>(session: &'a AgentSession, uri: &str) -> &'a AssetRecord {
    session.doc.db.get_by_uri(uri).unwrap()
}

fn pixels(session: &AgentSession, uri: &str) -> Vec<f32> {
    let bytes = asset(session, uri).payload.as_slice();
    assert_eq!(&bytes[..8], b"BSHDRF32");
    assert_eq!(&bytes[8..12], &SIZE.to_le_bytes());
    assert_eq!(&bytes[12..16], &SIZE.to_le_bytes());
    assert_eq!(bytes.len(), 16 + (SIZE * SIZE * 16) as usize);
    bytes[16..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|v| f32::from_le_bytes(*v))
        .collect()
}

fn denoised(beauty: &[f32], albedo: Option<&[f32]>, normal: Option<&[f32]>) -> Vec<f32> {
    JointATrousDenoiser::default()
        .denoise(&DenoiseInput {
            width: SIZE,
            height: SIZE,
            beauty_rgba32f: beauty,
            albedo: albedo.map(AovBuffer::rgba32f),
            normal: normal.map(AovBuffer::rgba32f),
            temporal_variance: None,
            prev_denoised_rgba32f: None,
        })
        .unwrap()
        .rgba32f
}

fn dependencies(session: &AgentSession, uri: &str) -> Vec<AssetId> {
    session.doc.db.dependencies(asset(session, uri).id)
}

#[test]
fn omitted_planes_do_not_guide_a_different_scene_at_the_same_resolution() {
    let mut s = scene();
    execute(&mut s, render("frame", 7, 1, &["albedo", "normal"]));
    let first = pixels(&s, "frame");
    let prior_normal = pixels(&s, "frame.aov.normal");
    let prior_albedo = pixels(&s, "frame.aov.albedo");
    execute(&mut s, enhance("frame", "clean"));
    assert_eq!(
        pixels(&s, "clean"),
        denoised(&first, Some(&prior_albedo), Some(&prior_normal))
    );

    pose(&mut s, 0.0, WIDE);
    execute(&mut s, render("frame", 7, 1, &["albedo"]));
    let second = pixels(&s, "frame");
    let new_albedo = pixels(&s, "frame.aov.albedo");
    assert_ne!(first, second);
    assert_ne!(prior_albedo, new_albedo);
    let expected = denoised(&second, Some(&new_albedo), None);
    assert_ne!(
        expected,
        denoised(&second, Some(&new_albedo), Some(&prior_normal))
    );
    execute(&mut s, enhance("frame", "clean"));
    assert_eq!(pixels(&s, "clean"), expected);
    assert_eq!(
        dependencies(&s, "clean"),
        [asset(&s, "frame").id, asset(&s, "frame.aov.albedo").id]
    );

    // The new beauty is byte-identical, but this invocation requested neither guide.
    execute(&mut s, render("frame", 7, 1, &[]));
    assert_eq!(pixels(&s, "frame"), second);
    execute(&mut s, enhance("frame", "clean"));
    assert_eq!(pixels(&s, "clean"), denoised(&second, None, None));
    assert_eq!(dependencies(&s, "clean"), [asset(&s, "frame").id]);
}

#[test]
fn replaced_plane_bytes_or_a_missing_parent_edge_invalidate_the_guide() {
    let mut s = scene();
    execute(&mut s, render("frame", 7, 1, &["albedo", "normal"]));
    let beauty = pixels(&s, "frame");
    let normal = asset(&s, "frame.aov.normal").clone();
    let albedo = asset(&s, "frame.aov.albedo").clone();
    s.doc.db.upsert(
        &normal.uri,
        normal.kind,
        albedo.payload.to_vec(),
        normal.metadata,
    );
    let frame = asset(&s, "frame").id;
    assert!(s.doc.db.remove_dependency(albedo.id, frame));
    execute(&mut s, enhance("frame", "clean"));
    assert_eq!(pixels(&s, "clean"), denoised(&beauty, None, None));
    assert_eq!(dependencies(&s, "clean"), [frame]);
}

fn snapshot(s: &AgentSession) -> Vec<(AssetRecord, Vec<AssetId>)> {
    s.doc
        .db
        .records()
        .map(|r| (r.clone(), s.doc.db.dependencies(r.id)))
        .collect()
}

fn refused_without_mutation(s: &mut AgentSession, op: AgentOperation) {
    let before = snapshot(s);
    let subscriber = s.doc.db.subscribe("publication", None);
    for dry in [true, false] {
        let mut request = AgentRequest::new("refuse", op.clone());
        request.dry_run = dry;
        let result = CapabilityPipeline::new().execute_agent_request(s, request);
        assert_eq!(result.status, ResponseStatus::Error, "{:?}", result.payload);
        assert_eq!(snapshot(s), before);
        assert!(s.doc.db.drain_events(subscriber).is_empty());
    }
}

#[test]
fn late_aov_edge_cycle_preserves_earlier_assets_and_versions() {
    let mut s = scene();
    execute(&mut s, render("frame", 31, 1, &[]));
    let frame = asset(&s, "frame").id;
    let linked = s.doc.db.upsert(
        "frame.aov.normal",
        AssetKind::Texture,
        b"previous".to_vec(),
        BTreeMap::new(),
    );
    s.doc.db.add_dependency(frame, linked).unwrap();
    refused_without_mutation(&mut s, render("frame", 32, 2, &["albedo", "normal"]));
    assert!(s.doc.db.get_by_uri("frame.aov.albedo").is_none());
    assert!(s.doc.db.remove_dependency(frame, linked));
    execute(&mut s, render("frame", 32, 2, &["albedo", "normal"]));
    assert_eq!(dependencies(&s, "frame.aov.normal"), [frame]);
}

#[test]
fn self_output_and_enhancement_dependency_cycles_are_refused_without_upserts() {
    let mut s = scene();
    execute(&mut s, render("frame", 11, 1, &["albedo", "normal"]));
    refused_without_mutation(&mut s, enhance("frame", "frame"));
    refused_without_mutation(&mut s, enhance("frame", "frame.aov.normal"));
    let frame = asset(&s, "frame").id;
    let out = s.doc.db.upsert(
        "result",
        AssetKind::Texture,
        b"earlier output".to_vec(),
        BTreeMap::new(),
    );
    s.doc.db.add_dependency(frame, out).unwrap();
    refused_without_mutation(&mut s, enhance("frame", "result"));
    assert!(s.doc.db.remove_dependency(frame, out));
    execute(&mut s, enhance("frame", "result"));
    assert!(dependencies(&s, "result").contains(&frame));
}

fn compare(
    s: &mut AgentSession,
    candidates: &[&str],
    seed: u64,
    camera: Option<&str>,
) -> ComparisonReport {
    let spec = ControlledComparisonSpec {
        comparison_id: "visual".into(),
        reference_uri: "ref".into(),
        candidate_uris: candidates.iter().map(|s| (*s).into()).collect(),
        metrics: vec!["rmse".into(), "psnr_db".into()],
        locked_seed: seed,
        locked_camera_id: camera.map(str::to_owned),
        roi_crop: Some(CROP),
        fidelity_mode: FidelityMode::FaithfulReconstruction,
        pass_thresholds: BTreeMap::new(),
    };
    let ResponsePayload::ComparisonCompleted(report) =
        execute(s, AgentOperation::RunControlledComparison { spec })
    else {
        panic!("missing controlled comparison")
    };
    report
}

/// Independent display-space RMSE over just the requested crop, excluding alpha.
fn rmse(a: &[f32], b: &[f32]) -> f64 {
    let srgb = |x: f32| {
        let c = f64::from(x).clamp(0.0, 1.0);
        if c <= 0.0031308 {
            12.92 * c
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        }
    };
    let [x0, y0, w, h] = CROP;
    let mut sum = 0.0;
    for y in y0..y0 + h {
        for x in x0..x0 + w {
            let index = ((y * SIZE + x) * 4) as usize;
            for c in index..index + 3 {
                sum += (srgb(a[c]) - srgb(b[c])).powi(2);
            }
        }
    }
    (sum / f64::from(w * h * 3)).sqrt()
}

fn unverified(report: &ComparisonReport, index: usize, field: &str) {
    let candidate = &report.candidates[index];
    assert!(!candidate.passed && !report.all_passed, "{candidate:?}");
    assert!(
        candidate
            .failed_checks
            .iter()
            .any(|e| e.contains("unverified") && e.contains(field)),
        "{candidate:?}"
    );
}

#[test]
fn metrics_are_measured_even_when_scene_camera_or_seed_disagree() {
    let mut s = scene();
    execute(&mut s, render("ref", 17, 4, &[]));
    execute(&mut s, render("low", 17, 1, &[]));
    execute(&mut s, render("new-seed", 18, 4, &[]));
    pose(&mut s, 0.0, WIDE);
    execute(&mut s, render("new-transform", 17, 4, &[]));
    // Moving the camera and object toward the ground edge changes even the
    // center crop, while the preceding scale change leaves the camera fixed.
    pose(&mut s, 11.7, TALL);
    execute(&mut s, render("new-camera", 17, 4, &[]));
    let names = ["ref", "low", "new-seed", "new-transform", "new-camera"];
    let before = snapshot(&s);
    let report = compare(&mut s, &names, 17, None);
    assert!(report.candidates[0].passed && report.candidates[1].passed);
    unverified(&report, 2, "seed");
    unverified(&report, 3, "scene");
    unverified(&report, 4, "camera");
    let camera = &asset(&s, "ref").metadata["camera_id"];
    assert_eq!(camera, &asset(&s, "new-transform").metadata["camera_id"]);
    assert_ne!(camera, &asset(&s, "new-camera").metadata["camera_id"]);
    let reference = pixels(&s, "ref");
    for (i, name) in names.iter().enumerate() {
        let expected = rmse(&reference, &pixels(&s, name));
        let candidate = &report.candidates[i];
        assert!(
            (expected - candidate.metrics["rmse"]).abs() < 1e-6,
            "{candidate:?}"
        );
        if i == 0 {
            assert_eq!(candidate.metrics["psnr_db"], 99.0);
        } else {
            assert!(expected > 0.0, "{name}");
            assert!(
                ((-20.0 * expected.log10()).min(99.0) - candidate.metrics["psnr_db"]).abs() < 0.001
            );
        }
    }
    assert_eq!(snapshot(&s), before);
}

#[test]
fn equal_pixels_cannot_attest_to_requested_locks_or_unrecorded_transforms() {
    let mut s = scene();
    execute(&mut s, render("ref", 41, 2, &[]));
    let reference = asset(&s, "ref").clone();
    let bad_seed = compare(&mut s, &["ref"], 42, None);
    unverified(&bad_seed, 0, "seed");
    let bad_camera = compare(&mut s, &["ref"], 41, Some("unrelated-camera"));
    unverified(&bad_camera, 0, "camera");
    let camera = reference.metadata.get("camera_id").unwrap();
    assert!(!camera.is_empty());
    assert!(compare(&mut s, &["ref"], 41, Some(camera)).all_passed);

    s.doc.db.upsert(
        "unknown",
        AssetKind::Texture,
        reference.payload.to_vec(),
        BTreeMap::new(),
    );
    execute(&mut s, render("alternate", 41, 2, &[]));
    let rec = asset(&s, "alternate").clone();
    let mut metadata = rec.metadata;
    metadata.insert("display_transform".into(), "another display".into());
    s.doc
        .db
        .upsert("alternate", rec.kind, rec.payload.to_vec(), metadata);
    let report = compare(&mut s, &["unknown", "alternate"], 41, Some(camera));
    assert!(report.candidates.iter().all(|c| c.metrics["rmse"] == 0.0));
    unverified(&report, 0, "provenance");
    unverified(&report, 1, "transform");
}

#[test]
fn enhancement_carries_the_source_locks_and_checks_its_own_payload() {
    let mut s = scene();
    execute(&mut s, render("ref", 23, 1, &["albedo", "normal"]));
    execute(&mut s, enhance("ref", "filtered"));
    assert!(compare(&mut s, &["filtered"], 23, None).all_passed);
    let prior = asset(&s, "filtered").clone();
    let mut changed = prior.payload.to_vec();
    changed[16..20].copy_from_slice(&0.5f32.to_le_bytes());
    assert_ne!(changed.as_slice(), prior.payload.as_slice());
    s.doc
        .db
        .upsert("filtered", prior.kind, changed, prior.metadata);
    unverified(&compare(&mut s, &["filtered"], 23, None), 0, "provenance");
}

#[test]
fn successful_dry_runs_preserve_events_and_republication_preserves_unrelated_edges() {
    let mut s = scene();
    execute(&mut s, render("frame", 11, 1, &["normal", "albedo"]));
    execute(&mut s, enhance("frame", "clean"));
    let clean = asset(&s, "clean").id;
    let frame = asset(&s, "frame").id;
    let other = s
        .doc
        .db
        .upsert("other", AssetKind::Generic, vec![7], BTreeMap::new());
    s.doc.db.add_dependency(clean, other).unwrap();
    let before = snapshot(&s);
    let subscriber = s.doc.db.subscribe("publish", None);
    for op in [render("frame", 11, 1, &[]), enhance("frame", "out")] {
        let mut request = AgentRequest::new("dry", op);
        request.dry_run = true;
        let reply = CapabilityPipeline::new().execute_agent_request(&mut s, request);
        assert_eq!(reply.status, ResponseStatus::Ok, "{:?}", reply.error);
        assert_eq!(snapshot(&s), before);
        assert!(s.doc.db.drain_events(subscriber).is_empty());
    }
    execute(&mut s, render("frame", 11, 1, &[]));
    execute(&mut s, enhance("frame", "clean"));
    assert_eq!(dependencies(&s, "clean"), [frame, other]);
    assert!(!s.doc.db.drain_events(subscriber).is_empty());
}

#[test]
fn an_unverified_source_cannot_lend_its_camera_or_planes_to_an_enhancement() {
    let mut s = scene();
    execute(&mut s, render("ref", 13, 2, &["albedo", "normal"]));
    execute(&mut s, render("replacement", 44, 1, &[]));
    let old = asset(&s, "ref").clone();
    let changed = asset(&s, "replacement").payload.to_vec();
    assert_ne!(old.payload.as_slice(), changed.as_slice());
    s.doc.db.upsert("ref", old.kind, changed, old.metadata);
    execute(&mut s, enhance("ref", "clean"));
    assert_eq!(
        pixels(&s, "clean"),
        denoised(&pixels(&s, "ref"), None, None)
    );
    assert_eq!(dependencies(&s, "clean"), [old.id]);
    assert!(!asset(&s, "clean").metadata.contains_key("camera_id"));
    unverified(&compare(&mut s, &["clean"], 13, None), 0, "provenance");
}

#[test]
fn matching_crop_coordinates_on_different_frame_sizes_do_not_prove_alignment() {
    let mut s = scene();
    execute(&mut s, render("ref", 4, 1, &[]));
    let mut larger = render("larger", 4, 1, &[]);
    let AgentOperation::InvokeRender { width, height, .. } = &mut larger else {
        unreachable!()
    };
    *width *= 2;
    *height *= 2;
    execute(&mut s, larger);
    let report = compare(&mut s, &["larger"], 4, None);
    assert!(report.candidates[0].metrics["rmse"] > 0.0);
    unverified(&report, 0, "crop");
}

#[test]
fn enhancement_protects_bound_scene_textures_and_non_textures_but_can_replace_a_result() {
    let mut s = scene();
    let png = mediaio::png::export_rgba_png_bytes(2, 1, &[255, 0, 0, 255, 0, 0, 255, 255]).unwrap();
    s.doc
        .db
        .upsert("paint.png", AssetKind::Texture, png, BTreeMap::new());
    execute(
        &mut s,
        AgentOperation::ConfigureMaterial {
            entity_id: "object".into(),
            material_name: "paint".into(),
            base_color: [1.0; 4],
            roughness: 0.6,
            metallic: 0.0,
            albedo_texture_uri: Some("paint.png".into()),
        },
    );
    execute(&mut s, render("ref", 7, 1, &["albedo", "normal"]));
    s.doc.db.upsert(
        "notes",
        AssetKind::Generic,
        b"keep".to_vec(),
        BTreeMap::new(),
    );
    let previous = s.doc.db.upsert(
        "result",
        AssetKind::Texture,
        b"old".to_vec(),
        BTreeMap::new(),
    );
    refused_without_mutation(&mut s, enhance("ref", "paint.png"));
    refused_without_mutation(&mut s, enhance("ref", "notes"));
    execute(&mut s, enhance("ref", "result"));
    assert_eq!(asset(&s, "result").id, previous);
    assert_eq!(asset(&s, "result").version, 2);
    assert_eq!(
        pixels(&s, "result"),
        denoised(
            &pixels(&s, "ref"),
            Some(&pixels(&s, "ref.aov.albedo")),
            Some(&pixels(&s, "ref.aov.normal"))
        )
    );
    assert!(compare(&mut s, &["result"], 7, None).all_passed);
}

#[test]
fn material_and_light_changes_invalidate_the_scene_lock_at_a_fixed_camera() {
    let mut s = scene();
    for (uri, color) in [("ref", [255, 0, 0, 255]), ("blue", [0, 0, 255, 255])] {
        let png = mediaio::png::export_rgba_png_bytes(1, 1, &color).unwrap();
        s.doc
            .db
            .upsert("paint.png", AssetKind::Texture, png, BTreeMap::new());
        if uri == "ref" {
            execute(
                &mut s,
                AgentOperation::ConfigureMaterial {
                    entity_id: "object".into(),
                    material_name: "paint".into(),
                    base_color: [1.0; 4],
                    roughness: 0.6,
                    metallic: 0.0,
                    albedo_texture_uri: Some("paint.png".into()),
                },
            );
        }
        execute(&mut s, render(uri, 11, 1, &[]));
    }
    execute(
        &mut s,
        AgentOperation::ConfigureLighting {
            light_id: "key".into(),
            light_type: agent_api::LightKind::Directional,
            direction_or_pos: [-0.3, -0.7, -0.9],
            color_rgb: [0.0, 1.0, 0.0],
            intensity: 3.0,
            environment_hdri_uri: None,
        },
    );
    execute(&mut s, render("green", 11, 1, &[]));
    let a = asset(&s, "ref");
    let b = asset(&s, "blue");
    let c = asset(&s, "green");
    for (left, right) in [(a, b), (b, c)] {
        assert_ne!(left.payload, right.payload);
        assert_ne!(
            left.metadata["scene_sha256"],
            right.metadata["scene_sha256"]
        );
        assert_eq!(left.metadata["camera_id"], right.metadata["camera_id"]);
    }
    let report = compare(&mut s, &["blue", "green"], 11, None);
    for i in 0..2 {
        unverified(&report, i, "scene");
        assert!(report.candidates[i].metrics["rmse"] > 0.0);
    }
}
