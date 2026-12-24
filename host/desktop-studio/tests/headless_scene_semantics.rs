//! Real scene edits through the v1 wire protocol, CPU renderers and AssetDb.
use agent_api::{
    AgentOperation as Op, AgentRequest, AgentResponse, AgentSession, JsonValue, LightKind,
    PolicyBudget, ResponsePayload, ResponseStatus,
};
use asset_db::AssetKind;
use desktop_studio::CapabilityPipeline;
use std::collections::BTreeMap;

const SIZE: usize = 64;
const FRAME: &str = "renders/scene.hdr";
const TEX: &str = "textures/check.png";

struct Fixture {
    pipeline: CapabilityPipeline,
    session: AgentSession,
}

impl Fixture {
    fn new() -> Self {
        Self {
            pipeline: CapabilityPipeline::new(),
            session: AgentSession::new(PolicyBudget::default()),
        }
    }
    fn request(&mut self, op: Op, dry_run: bool) -> AgentResponse {
        let mut request = AgentRequest::new("scene-test", op);
        request.dry_run = dry_run;
        let decoded = AgentRequest::from_json(&request.to_json().unwrap()).unwrap();
        self.pipeline
            .execute_agent_request(&mut self.session, decoded)
    }
    fn apply(&mut self, op: Op) -> ResponsePayload {
        let response = self.request(op, false);
        assert_eq!(response.status, ResponseStatus::Ok, "{:?}", response.error);
        response.payload.unwrap()
    }
    fn refuse(&mut self, op: Op, dry_run: bool) -> String {
        let before = self.session.doc.db.records().cloned().collect::<Vec<_>>();
        let entities = self.session.entities().clone();
        let materials = self.session.materials().clone();
        let lights = self.session.lights().clone();
        let edges = before
            .iter()
            .map(|r| (r.id, self.session.doc.db.dependencies(r.id)))
            .collect::<Vec<_>>();
        let response = self.request(op, dry_run);
        assert_eq!(
            response.status,
            ResponseStatus::Error,
            "{:?}",
            response.payload
        );
        assert!(response.payload.is_none());
        assert_eq!(
            self.session.doc.db.records().cloned().collect::<Vec<_>>(),
            before
        );
        assert_eq!(self.session.entities(), &entities);
        assert_eq!(self.session.materials(), &materials);
        assert_eq!(self.session.lights(), &lights);
        for (id, old) in edges {
            assert_eq!(self.session.doc.db.dependencies(id), old);
        }
        response.error.unwrap().message
    }
    fn frame(&self, suffix: &str) -> Vec<[f32; 4]> {
        let rec = self
            .session
            .doc
            .db
            .get_by_uri(&format!("{FRAME}{suffix}"))
            .unwrap();
        let bytes = &rec.payload;
        assert_eq!(&bytes[..8], b"BSHDRF32");
        for word in [&bytes[8..12], &bytes[12..16]] {
            assert_eq!(u32::from_le_bytes(word.try_into().unwrap()) as usize, SIZE);
        }
        assert_eq!(bytes.len(), 16 + 16 * SIZE * SIZE);
        bytes[16..]
            .as_chunks::<16>()
            .0
            .iter()
            .map(|pixel| {
                std::array::from_fn(|i| {
                    let v = f32::from_le_bytes(pixel[4 * i..4 * i + 4].try_into().unwrap());
                    assert!(v.is_finite());
                    v
                })
            })
            .collect()
    }
    fn texture(&mut self, rgba: &[u8]) {
        let png = mediaio::png::export_rgba_png_bytes(2, 1, rgba).unwrap();
        self.session
            .doc
            .db
            .upsert(TEX, AssetKind::Texture, png, BTreeMap::new());
    }
}

fn scene(rotation_deg: [f64; 3], visible: bool) -> Op {
    Op::ConfigureScene {
        entity_id: "hero".into(),
        role: "beam".into(),
        position: [0., 1.6, 0.],
        scale: [2.6, 0.45, 0.6],
        rotation_deg,
        visible,
    }
}
fn material(color: [f64; 4], texture: Option<&str>) -> Op {
    Op::ConfigureMaterial {
        entity_id: "hero".into(),
        material_name: "Paint".into(),
        base_color: color,
        roughness: 0.6,
        metallic: 0.,
        albedo_texture_uri: texture.map(str::to_owned),
    }
}
fn light(id: &str, kind: LightKind, color: [f64; 3]) -> Op {
    Op::ConfigureLighting {
        light_id: id.into(),
        light_type: kind,
        direction_or_pos: [-0.3, -0.7, -0.9],
        color_rgb: color,
        intensity: 3.,
        environment_hdri_uri: None,
    }
}
fn render(destination: &str) -> Op {
    Op::InvokeRender {
        output_uri: destination.into(),
        width: SIZE as u32,
        height: SIZE as u32,
        samples_per_pixel: 1,
        aovs: vec!["albedo".into(), "normal".into()],
        seed: 7,
    }
}
fn backend(id: &str, sky: bool) -> Op {
    let mut params = BTreeMap::from([
        ("width".into(), JsonValue::Int(SIZE as i64)),
        ("height".into(), JsonValue::Int(SIZE as i64)),
        ("samples_per_pixel".into(), JsonValue::Int(2)),
        ("seed".into(), JsonValue::Int(7)),
        ("output_uri".into(), JsonValue::String(FRAME.into())),
    ]);
    let action = if id == "bvh_reference" {
        "render_candidate"
    } else {
        params.insert("sky_lighting".into(), JsonValue::Bool(sky));
        "trace_rt_scene"
    };
    Op::InvokeBackend {
        capability_id: "rendering.invoke_headless".into(),
        backend_id: Some(id.into()),
        action: action.into(),
        params,
    }
}
fn coverage(image: &[[f32; 4]]) -> (usize, usize) {
    let mut min = [SIZE; 2];
    let mut max = [0; 2];
    for (i, p) in image.iter().enumerate() {
        if p[0] > 0.95 && p[1] < 0.05 && p[2] < 0.05 {
            min[0] = min[0].min(i % SIZE);
            max[0] = max[0].max(i % SIZE);
            min[1] = min[1].min(i / SIZE);
            max[1] = max[1].max(i / SIZE);
        }
    }
    if min[0] == SIZE {
        (0, 0)
    } else {
        (max[0] + 1 - min[0], max[1] + 1 - min[1])
    }
}

#[test]
fn a_quarter_turn_swaps_the_long_axis_and_hidden_geometry_has_no_coverage() {
    let mut f = Fixture::new();
    f.apply(render(FRAME));
    let empty = f.frame("");
    f.apply(scene([0.; 3], true));
    f.apply(material([1., 0., 0., 1.], None));
    f.apply(render(FRAME));
    let (w, h) = coverage(&f.frame(".aov.albedo"));
    assert!(w > 3 * h && h > 2, "{w}x{h}");
    f.apply(scene([0., 0., 90.], true));
    f.apply(render(FRAME));
    let (w, h) = coverage(&f.frame(".aov.albedo"));
    assert!(h > 3 * w && w > 2, "{w}x{h}");
    f.apply(scene([0., 0., 90.], false));
    f.apply(render(FRAME));
    assert_eq!(coverage(&f.frame(".aov.albedo")), (0, 0));
    assert_eq!(
        f.frame(""),
        empty,
        "hidden entities must not steer the camera"
    );
}

#[test]
fn both_named_backends_respect_hidden_entities_and_rotation() {
    for id in ["studio_bvh", "bvh_reference"] {
        let mut f = Fixture::new();
        f.apply(backend(id, true));
        let empty = f.frame("");
        f.apply(scene([0.; 3], true));
        f.apply(backend(id, true));
        let flat = f.frame("");
        assert_ne!(flat, empty, "{id}");
        f.apply(scene([20., 38., 55.], true));
        f.apply(backend(id, true));
        assert!(flat != f.frame(""), "{id} ignored XYZ rotation");
        f.apply(scene([20., 38., 55.], false));
        let ResponsePayload::BackendCompleted(report) = f.apply(backend(id, true)) else {
            panic!("missing backend report")
        };
        if id == "studio_bvh" {
            assert_eq!(report.metrics["triangle_count"], 12.);
        }
        assert!(empty == f.frame(""), "{id} emitted hidden geometry");
    }
}

#[test]
fn changing_only_the_directional_light_changes_the_rendered_channel() {
    for op in [
        render(FRAME),
        backend("studio_bvh", false),
        backend("bvh_reference", true),
    ] {
        let mut f = Fixture::new();
        f.apply(scene([0.; 3], true));
        let mut sums = Vec::new();
        for rgb in [[1., 0., 0.], [0., 1., 0.]] {
            f.apply(light("key", LightKind::Directional, rgb));
            f.apply(op.clone());
            let pixels = f.frame("");
            sums.push([0, 1].map(|c| pixels.iter().map(|p| p[c] as f64).sum::<f64>()));
        }
        assert!(
            sums[0][0] > sums[1][0] && sums[1][1] > sums[0][1],
            "{op:?}: {sums:?}"
        );
    }
}

#[test]
fn small_albedo_map_changes_surface_colors_without_changing_the_shape() {
    let mut f = Fixture::new();
    f.apply(scene([0.; 3], true));
    f.texture(&[255, 0, 0, 255, 0, 0, 255, 255]);
    f.apply(material([1.; 4], Some(TEX)));
    f.apply(render(FRAME));
    let before = f.frame(".aov.albedo");
    let normal = f.frame(".aov.normal");
    let left = SIZE * (SIZE / 2) + SIZE / 2 - 5;
    let right = left + 10;
    assert_eq!(&before[left][..3], &[1., 0., 0.]);
    assert_eq!(&before[right][..3], &[0., 0., 1.]);
    f.apply(backend("studio_bvh", true));
    let rt_before = f.frame("");

    f.texture(&[0, 0, 255, 255, 255, 0, 0, 255]);
    f.apply(render(FRAME));
    let after = f.frame(".aov.albedo");
    assert_eq!(after[left], before[right]);
    assert_eq!(after[right], before[left]);
    assert_eq!(normal, f.frame(".aov.normal"));
    f.apply(backend("studio_bvh", true));
    assert!(
        rt_before != f.frame(""),
        "CPU RT ignored the changed texture"
    );
}

#[test]
fn unsupported_lighting_never_publishes_a_successful_stale_frame() {
    let mut f = Fixture::new();
    f.apply(scene([0.; 3], true));
    f.apply(light("key", LightKind::Directional, [1.; 3]));
    f.apply(render(FRAME));
    let prior = f.frame("");
    f.apply(light("rim", LightKind::Directional, [1.; 3]));
    for op in [
        render(FRAME),
        backend("studio_bvh", true),
        backend("bvh_reference", true),
    ] {
        let error = f.refuse(op, false);
        assert!(
            error.contains("directional") && error.contains("light"),
            "{error}"
        );
    }
    assert_eq!(prior, f.frame(""));
    let mut unsupported = Fixture::new();
    unsupported.apply(light("point", LightKind::Point, [1.; 3]));
    let error = unsupported.refuse(render(FRAME), false);
    assert!(error.contains("point"), "{error}");
    assert!(unsupported.session.doc.db.get_by_uri(FRAME).is_none());
}

#[test]
fn invalid_material_inputs_and_a_dependency_cycle_leave_session_and_assets_intact() {
    let mut f = Fixture::new();
    f.apply(scene([0.; 3], true));
    f.apply(material([1.; 4], None));
    let original = f.session.materials().clone();
    let mat = f
        .session
        .doc
        .db
        .get_by_uri("materials://hero/Paint")
        .unwrap()
        .id;
    let old = f.session.doc.db.dependencies(mat);
    f.texture(&[0, 0, 255, 255, 255, 0, 0, 255]);
    let texture = f.session.doc.db.get_by_uri(TEX).unwrap().id;
    f.session.doc.db.add_dependency(texture, mat).unwrap();
    for uri in [TEX, "scene://entities/hero"] {
        f.refuse(material([1., 0., 0., 1.], Some(uri)), false);
        assert_eq!(f.session.materials(), &original);
        assert_eq!(f.session.doc.db.dependencies(mat), old);
    }
}

#[test]
fn missing_texture_or_render_target_alias_fails_before_any_output_write() {
    let mut f = Fixture::new();
    f.apply(scene([0.; 3], true));
    f.texture(&[255, 0, 0, 255, 0, 0, 255, 255]);
    f.apply(material([1.; 4], Some(TEX)));
    f.apply(render(FRAME));
    let prior = f.frame("");
    f.refuse(render(TEX), false);
    f.session.doc.db.remove_by_uri(TEX).unwrap();
    for dry in [true, false] {
        let error = f.refuse(render(FRAME), dry);
        assert!(error.contains(TEX), "{error}");
    }
    assert_eq!(f.frame(""), prior);
}

#[test]
fn pose_revisions_preserve_subdegree_edits_and_legacy_payloads_still_render() {
    let mut f = Fixture::new();
    f.apply(scene([0.; 3], true));
    let uri = "scene://entities/hero";
    let original = f.session.doc.db.get_by_uri(uri).unwrap().clone();
    f.apply(scene([0.0001, 0., 0.], true));
    let updated = f.session.doc.db.get_by_uri(uri).unwrap();
    assert_eq!(original.payload, updated.payload);
    assert!(updated.version > original.version);
    assert_eq!(updated.metadata["rotation_deg"], "0.0001,0,0");

    f.apply(scene([0., 0., 90.], true));
    f.apply(material([1., 0., 0., 1.], None));
    let mut record = f.session.doc.db.get_by_uri(uri).unwrap().clone();
    record.metadata.remove("rotation_deg");
    let mut put = |fixture: &mut Fixture, key: &str, value: &str| {
        record.metadata.insert(key.into(), value.into());
        fixture.session.doc.db.upsert(
            uri,
            record.kind,
            record.payload.to_vec(),
            record.metadata.clone(),
        );
    };
    put(&mut f, "visible", "true");
    f.apply(render(FRAME));
    let (w, h) = coverage(&f.frame(".aov.albedo"));
    assert!(h > 3 * w && w > 2, "legacy scene bounds {w}x{h}");
    put(&mut f, "rotation_deg", "NaN,0,90");
    assert!(f.refuse(render(FRAME), false).contains("rotation_deg"));
    put(&mut f, "visible", "perhaps");
    assert!(
        f.refuse(backend("studio_bvh", true), false)
            .contains("visibility")
    );
}

#[test]
fn direct_or_plane_alias_and_dry_run_never_commit_a_scene_change() {
    let mut f = Fixture::new();
    f.apply(scene([0.; 3], true));
    f.texture(&[255, 0, 0, 255, 0, 0, 255, 255]);
    f.apply(material([1.; 4], Some(TEX)));
    let mat = f
        .session
        .doc
        .db
        .get_by_uri("materials://hero/Paint")
        .unwrap()
        .id;
    let tex = f.session.doc.db.get_by_uri(TEX).unwrap().clone();
    let plane = format!("{FRAME}.aov.albedo");
    let plane_id =
        f.session
            .doc
            .db
            .upsert(&plane, tex.kind, tex.payload.to_vec(), tex.metadata.clone());
    let original = f.session.materials().clone();
    let before = f.session.doc.db.records().cloned().collect::<Vec<_>>();
    let request = material([1.; 4], Some(&plane));
    assert_eq!(f.request(request.clone(), true).status, ResponseStatus::Ok);
    assert_eq!(f.session.materials(), &original);
    assert_eq!(
        f.session.doc.db.records().cloned().collect::<Vec<_>>(),
        before
    );
    assert_eq!(f.session.doc.db.dependencies(mat), vec![tex.id]);
    f.apply(request);
    assert_eq!(f.session.doc.db.dependencies(mat), vec![plane_id]);
    assert!(f.session.doc.db.dependents(tex.id).is_empty());
    for dry in [true, false] {
        assert!(f.refuse(render(FRAME), dry).contains(&plane));
        for id in ["studio_bvh", "bvh_reference"] {
            let mut request = backend(id, true);
            let Op::InvokeBackend { params, .. } = &mut request else {
                unreachable!()
            };
            params.insert("output_uri".into(), JsonValue::String(plane.clone()));
            assert!(f.refuse(request, dry).contains(&plane));
        }
    }
    f.apply(material([1.; 4], None));
    assert!(f.session.doc.db.dependencies(mat).is_empty());
    assert!(f.session.doc.db.dependents(plane_id).is_empty());
}

#[test]
fn linear_hdr_albedo_is_modulated_and_invalid_values_or_formats_are_refused() {
    let mut f = Fixture::new();
    f.apply(scene([0.; 3], true));
    let put = |f: &mut Fixture, pixel: [f32; 4]| {
        let mut data = b"BSHDRF32".to_vec();
        data.extend(1_u32.to_le_bytes());
        data.extend(1_u32.to_le_bytes());
        for channel in pixel {
            data.extend(channel.to_le_bytes());
        }
        f.session
            .doc
            .db
            .upsert(TEX, AssetKind::Texture, data, BTreeMap::new());
    };
    put(&mut f, [0.125, 0.5, 0.875, 1.]);
    f.apply(material([0.5, 1., 1., 1.], Some(TEX)));
    f.apply(render(FRAME));
    assert_eq!(
        &f.frame(".aov.albedo")[SIZE * (SIZE / 2) + SIZE / 2][..3],
        &[0.0625, 0.5, 0.875]
    );
    put(&mut f, [f32::NAN, 0., 0., 1.]);
    assert!(f.refuse(render(FRAME), false).contains("finite"));
    put(&mut f, [0., 0., 0., 0.5]);
    assert!(
        f.refuse(backend("studio_bvh", true), false)
            .contains("opaque")
    );
    f.session.doc.db.upsert(
        TEX,
        AssetKind::Texture,
        b"invalid texture".to_vec(),
        BTreeMap::new(),
    );
    assert!(f.refuse(render(FRAME), false).contains("PNG"));
    f.apply(material([0.5, 1., 1., 0.5], None));
    assert!(f.refuse(render(FRAME), false).contains("alpha"));
}

#[test]
fn reference_texture_budget_refuses_oversized_face_grids_before_publication() {
    let mut f = Fixture::new();
    f.apply(scene([0.; 3], true));
    let png = mediaio::png::export_rgba_png_bytes(128, 64, &vec![255; 128 * 64 * 4]).unwrap();
    f.session
        .doc
        .db
        .upsert(TEX, AssetKind::Texture, png, BTreeMap::new());
    f.apply(material([1.; 4], Some(TEX)));
    let error = f.refuse(render(FRAME), false);
    assert!(
        error.contains("triangles") && error.contains(TEX),
        "{error}"
    );
    assert!(f.session.doc.db.get_by_uri(FRAME).is_none());
    // The native CPU atlas handles the same map without extra triangles.
    let ResponsePayload::BackendCompleted(report) = f.apply(backend("studio_bvh", true)) else {
        panic!("missing backend report")
    };
    assert_eq!(report.metrics["triangle_count"], 24.);
}

#[test]
fn staged_metadata_and_edge_failures_do_not_overwrite_the_previous_rig() {
    let mut f = Fixture::new();
    f.apply(light("key", LightKind::Directional, [1.; 3]));
    let before = f.session.lights().clone();
    let mut invalid = light("key", LightKind::Directional, [1.; 3]);
    let Op::ConfigureLighting {
        direction_or_pos, ..
    } = &mut invalid
    else {
        unreachable!()
    };
    *direction_or_pos = [0.; 3];
    assert!(f.refuse(invalid, false).contains("direction"));
    f.texture(&[255, 0, 0, 255, 0, 0, 255, 255]);
    let asset = f.session.doc.db.get_by_uri("lighting://key").unwrap().id;
    let texture = f.session.doc.db.get_by_uri(TEX).unwrap().id;
    f.session.doc.db.add_dependency(texture, asset).unwrap();
    let mut hdri = light("key", LightKind::HdriEnvironment, [1.; 3]);
    let Op::ConfigureLighting {
        environment_hdri_uri,
        ..
    } = &mut hdri
    else {
        unreachable!()
    };
    *environment_hdri_uri = Some(TEX.into());
    f.refuse(hdri.clone(), true);
    f.refuse(hdri.clone(), false);
    assert_eq!(f.session.lights(), &before);
    assert!(f.session.doc.db.dependencies(asset).is_empty());
    f.session.doc.db.remove_dependency(texture, asset);
    f.apply(hdri);
    assert!(f.refuse(render(FRAME), false).contains("hdri_environment"));
}

#[test]
fn a_fixed_camera_shows_the_authored_translation_and_scale() {
    let mut f = Fixture::new();
    f.apply(Op::ConfigureScene {
        entity_id: "anchor".into(),
        role: "marker".into(),
        position: [0., 1.6, 0.],
        scale: [0.1; 3],
        rotation_deg: [0.; 3],
        visible: true,
    });
    let mut bounds = Vec::new();
    for (x, width) in [(-1., 0.3), (1., 0.9)] {
        f.apply(Op::ConfigureScene {
            entity_id: "hero".into(),
            role: "block".into(),
            position: [x, 1.6, 0.],
            scale: [width, 0.8, 0.4],
            rotation_deg: [0.; 3],
            visible: true,
        });
        f.apply(material([1., 0., 0., 1.], None));
        f.apply(render(FRAME));
        let albedo = f.frame(".aov.albedo");
        let xs: Vec<_> = albedo
            .iter()
            .enumerate()
            .filter(|(_, p)| p[..3] == [1., 0., 0.])
            .map(|(i, _)| i % SIZE)
            .collect();
        bounds.push((*xs.iter().min().unwrap(), *xs.iter().max().unwrap()));
    }
    let [(a, b), (c, d)] = [bounds[0], bounds[1]];
    assert!(b < SIZE / 2 && c > SIZE / 2, "{bounds:?}");
    assert!(d - c > 2 * (b - a), "{bounds:?}");
}
