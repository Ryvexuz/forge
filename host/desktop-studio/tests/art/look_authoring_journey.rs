//! CPU source, editor, export and agent checks use ordinary public paths.
//! Run the gpu_ case separately on a capable adapter. The headless box scene
//! below is built explicitly. Agent renders do not consume a Studio viewport.
use crate::scratch;

use adaptive_geom::{ClusterDag, DagScene, SourceMesh};
use agent_api::{
    AgentOperation as Op, AgentRequest, AgentSession, ControlledComparisonSpec, FidelityMode,
    PermissionScope, PolicyBudget, ResponsePayload, ResponseStatus,
};
use asset_db::{AssetKind, sha256_hex};
use desktop_studio::{
    CapabilityPipeline, DesktopStudioApp as App, VisBufferSceneSource,
    background_actions::MAX_GLB_BYTES,
    live_viewport::user_scene::{USER_OBJECT_ID_BASE, UserScene},
    model_agent::{ModelAction, ModelAgent, ModelAgentError, ModelReceipt, ModelRequest},
    session::StudioSessionData,
    studio_shell::{ImageDocument, StudioId},
    viewport::VIEWPORT_RECT,
};
use editor_shell::viewport_state::{
    ViewportAovMode,
    ViewportQualityMode::{PathTraced, Preview},
};
use mediaio::{limits::DecodeLimits, png::decode_png_raw};
use raster::layer::BlendMode;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "look-journey",
        ))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn session(&self) -> PathBuf {
        self.file("edit.bssession")
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cpu() -> App {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Dcc);
    app.paused = true;
    app.hero_anim_playing = false;
    app.set_viewport_lighting(None, None, Some(false));
    assert!(app.gpu_vis.is_none() && app.live_viewport.is_none());
    app
}

fn report(app: &mut App, line: &str) -> String {
    let out = app.run_script_text(line).unwrap();
    assert_eq!(out.queries.len(), 1);
    out.queries.into_iter().next().unwrap().1
}

fn pixel(app: &App, dx: i32, dy: i32) -> u32 {
    let (left, top, width, height) = VIEWPORT_RECT;
    let x = (left + width / 2 + dx) as usize;
    let y = (top + height / 2 + dy) as usize;
    let fb = app.framebuffer();
    fb.pixels()[y * fb.width() + x]
}

fn model(app: &mut App) -> ModelReceipt {
    ModelAgent::new(PermissionScope::ReadOnly, 1)
        .execute_json(
            app,
            r#"{"version":1,"request_id":"read","action":"query"}"#,
            &AtomicBool::new(false),
        )
        .unwrap()
}

fn scene_bounds(app: &App, triangles: usize, low: [f32; 3], high: [f32; 3]) {
    assert_eq!(app.vis_scene_source, VisBufferSceneSource::ImportedMesh);
    let scene = UserScene::from_dag("Mesh", app.dag(), triangles).unwrap();
    assert_eq!(scene.triangle_count, triangles);
    assert_eq!(scene.objects.len(), 1);
    assert_eq!(scene.objects[0].transform.object_id, USER_OBJECT_ID_BASE);
    for (found, expected) in [(scene.bounds_min, low), (scene.bounds_max, high)] {
        for (a, b) in found.into_iter().zip(expected) {
            assert!((a - b).abs() < 0.001, "{found:?} vs {expected:?}");
        }
    }
}

fn rgba(bytes: &[u8], width: u32, height: u32) -> Vec<u8> {
    let image = decode_png_raw(bytes, &DecodeLimits::standard_4k()).unwrap();
    assert_eq!(
        (image.width, image.height, image.bit_depth),
        (width, height, 8)
    );
    assert_eq!(image.data.len(), (width * height * 4) as usize);
    image.data
}

// With the camera looking down -Z, the short box covers the first ray and the
// tower covers the second. Both rays point above the reference floor grid.
// Compare each renderer against its own empty view, since the CPU job uses
// face-average diffuse shading and a separate display transform.
fn model_views(app: &mut App, path: &Path, revision: &ModelReceipt, tall: bool) -> Vec<u8> {
    app.orbit_pitch = 0.;
    app.orbit_yaw = 0.;
    app.camera_zoom = 1.;
    app.set_viewport_lighting(None, None, Some(false));
    let frame = |app: &mut App, path: &Path| {
        app.step_and_render().unwrap();
        let h = VIEWPORT_RECT.3;
        let visible = [pixel(app, h / 10, -h / 32), pixel(app, h / 56, -3 * h / 20)];
        let id = app
            .spawn_background_cpu_render_job(128, 96, 2, Some(path.to_owned()))
            .unwrap();
        let result = app.bg_pool.take_job(id).unwrap().wait();
        assert!(result.succeeded && result.completed, "{result:?}");
        let bytes = fs::read(path).unwrap();
        for field in [
            format!("source=model model_sha256={}", revision.sha256),
            format!("triangles={} ", revision.triangles),
            "shading=diffuse-face-average".into(),
            "renderer=cpu-reference adapter=none fallback=false color=AcesFilmic".into(),
            format!("png_sha256={}", sha256_hex(&bytes)),
        ] {
            assert!(
                result.summary.contains(&field),
                "missing {field} in {}",
                result.summary
            );
        }
        let data = rgba(&bytes, 128, 96);
        let rendered = [(9_usize, 3_usize), (1, 14)].map(|(x, y)| {
            let i = ((48 - y) * 128 + 64 + x) * 4;
            u32::from_le_bytes(data[i..i + 4].try_into().unwrap())
        });
        (visible, rendered, data)
    };
    app.camera_pan_offset = [0.; 3];
    let (visible, rendered, data) = frame(app, path);
    app.camera_pan_offset = [400., 0., 0.];
    let (sky, empty, _) = frame(app, &path.with_extension("empty.png"));
    app.camera_pan_offset = [0.; 3];
    let expected = [!tall, tall];
    assert_eq!(
        [0, 1].map(|i| visible[i] != sky[i]),
        expected,
        "viewport {visible:?} vs {sky:?}"
    );
    assert_eq!(
        [0, 1].map(|i| rendered[i] != empty[i]),
        expected,
        "PNG {rendered:?} vs {empty:?}"
    );
    data
}

// Inspect actual exported coordinates and face indices. The building consists
// of four separate 4 × 3 × 4 boxes. Shared planes must retain distinct vertices.
fn check_tower_obj(path: &Path) {
    let mut positions: Vec<[f64; 3]> = Vec::new();
    let mut faces: Vec<[usize; 3]> = Vec::new();
    for line in fs::read_to_string(path).unwrap().lines() {
        let mut words = line.split_whitespace();
        match words.next() {
            Some("v") => positions.push(std::array::from_fn(|_| {
                words.next().unwrap().parse().unwrap()
            })),
            Some("f") => faces.push(std::array::from_fn(|_| {
                words.next().unwrap().parse::<usize>().unwrap() - 1
            })),
            _ => continue,
        }
        assert!(words.next().is_none());
    }
    assert_eq!((positions.len(), faces.len()), (32, 48));
    for x in [-2., 2.] {
        for z in [-2., 2.] {
            for y in 0..=4 {
                let copies = positions
                    .iter()
                    .filter(|p| **p == [x, f64::from(y * 3), z])
                    .count();
                assert_eq!(copies, if y == 0 || y == 4 { 1 } else { 2 });
            }
        }
    }
    let mut adjacency = vec![Vec::new(); positions.len()];
    for [a, b, c] in &faces {
        adjacency[*a].extend([*b, *c]);
        adjacency[*b].extend([*a, *c]);
        adjacency[*c].extend([*a, *b]);
    }
    let mut seen = vec![false; positions.len()];
    let mut ranges = Vec::new();
    for root in 0..positions.len() {
        if seen[root] {
            continue;
        }
        let mut frontier = vec![root];
        let mut levels = Vec::new();
        while let Some(i) = frontier.pop() {
            if !std::mem::replace(&mut seen[i], true) {
                levels.push(positions[i][1] as i32);
                frontier.extend(&adjacency[i]);
            }
        }
        levels.sort_unstable();
        ranges.push(levels);
    }
    ranges.sort();
    assert_eq!(
        ranges,
        (0..4)
            .map(|floor| {
                let y = floor * 3;
                vec![y, y, y, y, y + 3, y + 3, y + 3, y + 3]
            })
            .collect::<Vec<_>>()
    );
}

#[test]
fn cpu_edited_floors_reach_preview_model_session_offline_png_and_exported_geometry() {
    let project = Project::new();
    let mut app = cpu();
    app.run_script_text("model_new\nmodel_set floors 1")
        .unwrap();
    let first = model(&mut app);
    assert_eq!(first.triangles, 12);
    scene_bounds(&app, 12, [-2., 0., -2.], [2., 3., 2.]);
    let short = model_views(&mut app, &project.file("short.png"), &first, false);
    let mut editor = ModelAgent::new(PermissionScope::SceneMutate, 2);
    let floors = |n, rev: &ModelReceipt| ModelRequest {
        request_id: format!("floors-{n}"),
        action: ModelAction::SetFloors(n),
        expected_sha256: Some(rev.sha256.clone()),
    };
    let edited = editor
        .execute(&mut app, floors(4, &first), &AtomicBool::new(false))
        .unwrap();
    assert_eq!(edited.prior_sha256.as_ref(), Some(&first.sha256));
    assert_ne!(edited.sha256, first.sha256);
    assert_eq!((edited.triangles, edited.undo, edited.redo), (48, 2, 0));
    let prior = model(&mut app);
    let invalid = editor.execute(&mut app, floors(1000, &edited), &AtomicBool::new(false));
    assert!(
        matches!(invalid, Err(ModelAgentError::Editor(_))),
        "{invalid:?}"
    );
    assert_eq!(model(&mut app), prior);
    scene_bounds(&app, 48, [-2., 0., -2.], [2., 12., 2.]);
    let tall = model_views(&mut app, &project.file("tall.png"), &edited, true);
    assert!(short != tall);
    let primary = project.file("tower.model");
    app.run_script_text(&format!("model_save {}", primary.display()))
        .unwrap();
    let source = fs::read_to_string(&primary).unwrap();
    assert_eq!(sha256_hex(source.as_bytes()), edited.sha256);
    assert!(source.contains("floors 4\n"));
    app.save_project_as(&project.session()).unwrap();
    let body = fs::read_to_string(project.session()).unwrap();
    assert!(body.starts_with(&format!("BSSESSION 4\nmodel=1 {}\n{source}", source.len())));
    let lod = report(&mut app, "dcc_live_lod tower 0.75");
    assert!(lod.contains("lods=2;triangles=48/"), "{lod}");
    let dir = project.file("edit_artifacts/live/dcc/tower");
    check_tower_obj(&dir.join("base.obj"));
    check_tower_obj(&dir.join("lod0.obj"));
    app.save_project().unwrap();
    // Publishing the LOD adds an artifact index. Its v6 envelope must
    // preserve the entire checksummed v4 model and its editable history.
    let published = fs::read_to_string(project.session()).unwrap();
    let data = StudioSessionData::from_text(&published).unwrap();
    let index = data.studio_doc("artifact_index").unwrap();
    assert!(index.contains("lod_manifest.json"), "{index}");
    let envelope = format!(
        "BSSESSION 6\ndoc=artifact_index {}\n{index}\ndocs_end\n{body}",
        index.len()
    );
    assert_eq!(
        published,
        format!(
            "{envelope}session_sha256={}\n",
            sha256_hex(envelope.as_bytes())
        )
    );
    drop(app);
    fs::remove_file(primary).unwrap();

    let mut reopened = cpu();
    reopened.open_project(&project.session()).unwrap();
    assert_eq!(model(&mut reopened), prior);
    scene_bounds(&reopened, 48, [-2., 0., -2.], [2., 12., 2.]);
    assert!(model_views(&mut reopened, &project.file("cold.png"), &edited, true) == tall);
    reopened.run_script_text("model_undo").unwrap();
    scene_bounds(&reopened, 12, [-2., 0., -2.], [2., 3., 2.]);
    reopened.run_script_text("model_redo").unwrap();
    assert_eq!(model(&mut reopened), prior);
}

const BLUE: [u8; 4] = [42, 136, 216, 255];
const RED: [u8; 4] = [219, 51, 35, 255];

fn baked(app: &mut App, project: &Project, name: &str, left: [u8; 4]) -> Vec<u8> {
    let info = report(app, &format!("image_live_pbr {name} 0=albedo 1=albedo"));
    for label in [
        "size=8x8;layers=2;maps=3;source=native-layers",
        "1:explicit:albedo:srgb:masked:visible:coverage=0.500000",
    ] {
        assert!(info.contains(label), "{info}");
    }
    let path = project.file(&format!("edit_artifacts/live/image/{name}/albedo.png"));
    let png = fs::read(path).unwrap();
    let pixels = rgba(&png, 8, 8);
    for (i, p) in pixels.as_chunks::<4>().0.iter().enumerate() {
        assert_eq!(*p, if i % 8 < 4 { left } else { BLUE }, "texel {i}");
    }
    let doc = app.workspace.interactive.editable_image_doc().unwrap();
    assert_eq!(doc.composite_rgba8().unwrap(), pixels);
    png
}

fn request(session: &mut AgentSession, operation: Op) -> agent_api::AgentResponse {
    let wire = AgentRequest::new("look", operation).to_json().unwrap();
    CapabilityPipeline::new()
        .execute_agent_request(session, AgentRequest::from_json(&wire).unwrap())
}

fn apply(session: &mut AgentSession, operation: Op) -> ResponsePayload {
    let response = request(session, operation);
    assert_eq!(response.status, ResponseStatus::Ok, "{:?}", response.error);
    response.payload.unwrap()
}

const SIZE: usize = 64;
const TEXTURE: &str = "textures/wall.png";
const CROP: [u32; 4] = [20, 26, 24, 12];

fn hdr(session: &AgentSession, uri: &str) -> Vec<[f32; 4]> {
    let bytes = &session.doc.db.get_by_uri(uri).unwrap().payload;
    assert_eq!(&bytes[..8], b"BSHDRF32");
    assert_eq!(&bytes[8..12], &(SIZE as u32).to_le_bytes());
    assert_eq!(&bytes[12..16], &(SIZE as u32).to_le_bytes());
    assert_eq!(bytes.len(), 16 + 16 * SIZE * SIZE);
    bytes[16..]
        .as_chunks::<16>()
        .0
        .iter()
        .map(|p| {
            let pixel = std::array::from_fn(|i| {
                f32::from_le_bytes(p[i * 4..i * 4 + 4].try_into().unwrap())
            });
            assert!(pixel.iter().all(|v| v.is_finite()));
            assert_eq!(pixel[3], 1.);
            pixel
        })
        .collect()
}

fn render_texture(
    session: &mut AgentSession,
    uri: &str,
    png: &[u8],
    left: [u8; 4],
) -> Vec<[f32; 4]> {
    let texture = session
        .doc
        .db
        .upsert(TEXTURE, AssetKind::Texture, png.to_vec(), BTreeMap::new());
    apply(
        session,
        Op::ConfigureMaterial {
            entity_id: "wall".into(),
            material_name: "Paint".into(),
            base_color: [1.; 4],
            roughness: 0.6,
            metallic: 0.,
            albedo_texture_uri: Some(TEXTURE.into()),
        },
    );
    let material = session.doc.db.get_by_uri("materials://wall/Paint").unwrap();
    assert_eq!(session.doc.db.dependencies(material.id), [texture]);
    let ResponsePayload::RenderCompleted(metrics) = apply(
        session,
        Op::InvokeRender {
            output_uri: uri.into(),
            width: SIZE as u32,
            height: SIZE as u32,
            samples_per_pixel: 2,
            aovs: vec!["albedo".into(), "normal".into()],
            seed: 41,
        },
    ) else {
        panic!("expected render metrics")
    };
    let record = session.doc.db.get_by_uri(uri).unwrap();
    assert_eq!(metrics.backend_label, "cpu:path-tracer::render_candidate");
    assert!(!metrics.is_software_fallback);
    assert_eq!(record.metadata["display_transform"], "linear-srgb-to-srgb");
    assert_eq!(metrics.output_sha256, sha256_hex(record.payload.as_slice()));
    assert_eq!(metrics.byte_len, record.payload.len());
    let albedo = hdr(session, &format!("{uri}.aov.albedo"));
    let normal = hdr(session, &format!("{uri}.aov.normal"));
    for (x, color) in [(27, left), (37, BLUE)] {
        let i = SIZE * 32 + x;
        for (actual, encoded) in albedo[i][..3].iter().zip(color) {
            let s = f64::from(encoded) / 255.;
            let expected = ((s + 0.055) / 1.055).powf(2.4);
            assert!(
                (f64::from(*actual) - expected).abs() < 1e-6,
                "{uri} {x}: {actual} vs {expected}"
            );
        }
        assert_eq!(normal[i], [0., 0., 1., 1.]);
    }
    hdr(session, uri)
}

fn display_rmse(reference: &[[f32; 4]], candidate: &[[f32; 4]]) -> f64 {
    let display = |v: f32| {
        let x = f64::from(v).clamp(0., 1.);
        if x <= 0.0031308 {
            x * 12.92
        } else {
            1.055 * x.powf(1. / 2.4) - 0.055
        }
    };
    let [x, y, w, h] = CROP;
    let mut sum = 0.;
    for row in y..y + h {
        for column in x..x + w {
            let i = row as usize * SIZE + column as usize;
            for (&a, &b) in reference[i][..3].iter().zip(&candidate[i][..3]) {
                sum += (display(a) - display(b)).powi(2);
            }
        }
    }
    (sum / f64::from(w * h * 3)).sqrt()
}

#[test]
fn cpu_masked_layer_survives_reopen_and_changes_linear_planes_and_measured_crop_error() {
    let project = Project::new();
    let mut app = cpu();
    app.select_studio(StudioId::ImageTexture);
    let mut doc = ImageDocument::with_background_srgb(8, 8, BLUE).unwrap();
    let index = doc.add_layer("Stripe", BlendMode::Normal, 1.).unwrap();
    doc.fill_layer_srgb(index, BLUE).unwrap();
    doc.set_layer_mask_rect(index, 0, 0, 4, 8, 1., 0.).unwrap();
    app.workspace.interactive.image_doc = Some(doc);
    app.save_project_as(&project.session()).unwrap();
    let original = baked(&mut app, &project, "original", BLUE);
    app.workspace
        .interactive
        .image_doc
        .as_mut()
        .unwrap()
        .fill_layer_srgb(index, RED)
        .unwrap();
    let changed = baked(&mut app, &project, "changed", RED);
    assert!(original != changed);
    let hero = project.file("panel.glb");
    app.export_dcc_hero_glb(&hero).unwrap();
    let image = project.file("resampled.png");
    app.export_image_png_to_path(&image).unwrap();
    let canvas = rgba(&fs::read(image).unwrap(), 64, 64);
    for (x, expected) in [(8_usize, RED), (55, BLUE)] {
        let i = (64 * 32 + x) * 4;
        assert_eq!(&canvas[i..i + 4], &expected);
    }
    let glb = scene::gltf::import_glb(&fs::read(hero).unwrap()).unwrap();
    let mat = glb.meshes[0].primitives[0].material.unwrap();
    let albedo = glb.materials[mat].base_color_texture.unwrap();
    let embedded = glb.textures[albedo.index].unwrap();
    assert!(rgba(&glb.images[embedded].data.read().unwrap(), 64, 64) == canvas);
    app.save_project().unwrap();
    drop(app);
    let mut cold = cpu();
    cold.open_project(&project.session()).unwrap();
    let reopened = baked(&mut cold, &project, "reopened", RED);
    assert!(changed == reopened);

    // A new agent session explicitly binds the native map to an opaque test
    // wall. The hero's resampled texture above has a different resolution.
    let mut session = AgentSession::new(PolicyBudget::default());
    apply(
        &mut session,
        Op::ConfigureScene {
            entity_id: "wall".into(),
            role: "panel".into(),
            position: [0., 1.6, 0.],
            scale: [2.6, 1.6, 0.6],
            rotation_deg: [0.; 3],
            visible: true,
        },
    );
    let before = render_texture(&mut session, "prior", &original, BLUE);
    let after = render_texture(&mut session, "edited", &changed, RED);
    let replay = render_texture(&mut session, "reopened", &reopened, RED);
    assert!(after == replay);
    let expected = display_rmse(&after, &before);
    assert!(expected > 0.);
    let mut spec = ControlledComparisonSpec {
        comparison_id: "stripe".into(),
        reference_uri: "edited".into(),
        candidate_uris: vec!["reopened".into(), "prior".into()],
        metrics: vec!["rmse".into(), "psnr_db".into()],
        locked_seed: 41,
        locked_camera_id: Some(
            session.doc.db.get_by_uri("edited").unwrap().metadata["camera_id"].clone(),
        ),
        roi_crop: Some(CROP),
        fidelity_mode: FidelityMode::FaithfulReconstruction,
        pass_thresholds: BTreeMap::new(),
    };
    let ResponsePayload::ComparisonCompleted(result) = apply(
        &mut session,
        Op::RunControlledComparison { spec: spec.clone() },
    ) else {
        panic!("expected comparison report")
    };
    assert!(!result.all_passed);
    let same = &result.candidates[0];
    assert!(same.passed && same.candidate_uri == "reopened");
    assert_eq!(same.metrics["rmse"], 0.);
    let old = &result.candidates[1];
    assert!(!old.passed && old.failed_checks.iter().any(|msg| msg.contains("scene")));
    assert!((old.metrics["rmse"] - expected).abs() < 1e-6);
    assert!((old.metrics["psnr_db"] + 20. * expected.log10()).abs() < 0.001);
    let prior = session.doc.db.records().cloned().collect::<Vec<_>>();
    spec.candidate_uris.push("absent".into());
    let failed = request(&mut session, Op::RunControlledComparison { spec });
    assert_eq!(failed.status, ResponseStatus::Error);
    assert!(failed.payload.is_none());
    assert!(failed.error.unwrap().message.contains("absent"));
    assert_eq!(prior, session.doc.db.records().cloned().collect::<Vec<_>>());
}

const CORNERS: [[f32; 3]; 4] = [[7., 5., 13.], [11., 5., 13.], [11., 9., 13.], [7., 9., 13.]];
const PALETTE: [f32; 3] = [0.8, 0.125, 0.0625];

fn panel(color: [f32; 3]) -> Vec<u8> {
    // Embedded albedo is blue. The displayed subset uses vertex color in local
    // space, even though the two authored placements are reflected and shifted.
    let blue = mediaio::export_rgba_png_bytes(1, 1, &BLUE).unwrap();
    let base = live_link::export_glb_textured_bytes(
        "panel",
        &CORNERS,
        &[[0., 0., 1.]; 4],
        &[color; 4],
        &[[0., 0.], [1., 0.], [1., 1.], [0., 1.]],
        &[[0, 1, 2], [0, 2, 3]],
        Some(&blue),
    )
    .unwrap();
    let end = 20 + u32::from_le_bytes(base[12..16].try_into().unwrap()) as usize;
    let text = std::str::from_utf8(&base[20..end])
        .unwrap()
        .replacen(r#""nodes":[0]"#, r#""nodes":[0,1]"#, 1)
        .replacen(
            r#""mesh":0,"name":"panel""#,
            r#""mesh":0,"scale":[-1,1,1]},{"mesh":0,"translation":[30,0,0]"#,
            1,
        );
    let mut bytes = base[..20].to_vec();
    bytes.extend_from_slice(text.as_bytes());
    bytes.resize(bytes.len().next_multiple_of(4), b' ');
    let length = (bytes.len() - 20) as u32;
    bytes[12..16].copy_from_slice(&length.to_le_bytes());
    bytes.extend_from_slice(&base[end..]);
    let length = bytes.len() as u32;
    bytes[8..12].copy_from_slice(&length.to_le_bytes());
    bytes
}

fn check_panel(app: &App) {
    let coverage = app.imported_glb_report().unwrap();
    assert_eq!(
        (
            coverage.primary_instances,
            coverage.transformed_nodes,
            coverage.mirrored_nodes
        ),
        (2, 2, 1)
    );
    assert_eq!(coverage.omitted_attributes, ["TEXCOORD_0"]);
    for part in [
        "primary 1/1",
        "local metres",
        "scene layout",
        "reflection",
        "materials",
        "textures",
    ] {
        assert!(app.mode_status.contains(part), "{}", app.mode_status);
    }
    scene_bounds(app, 2, CORNERS[0], CORNERS[2]);
}

fn refuse_offline(app: &mut App, project: &Project, reason: &str) {
    let path = project.file("unsupported.png");
    let count = app.bg_pool.total_count();
    let err = app
        .spawn_background_cpu_render_job(64, 64, 1, Some(path.clone()))
        .unwrap_err();
    assert!(err.contains(reason), "{err}");
    assert!(!path.exists());
    assert_eq!(app.bg_pool.total_count(), count);
}

fn panel_pixel(app: &mut App) -> u32 {
    app.orbit_yaw = 0.;
    app.orbit_pitch = 0.;
    app.step_and_render().unwrap();
    pixel(app, 12, -15)
}

fn check_light(app: &App, expected: &[[f32; 3]]) {
    let found = &app.gi_grid.irradiance;
    assert_eq!(found.len(), expected.len());
    for (i, (value, reference)) in found.iter().zip(expected).enumerate() {
        assert_eq!(value, reference, "irradiance at cell {i}");
    }
}

#[test]
fn cpu_sun_uses_the_same_environment_before_import_after_import_and_on_reload() {
    let project = Project::new();
    let path = project.file("panel.glb");
    fs::write(&path, panel(PALETTE)).unwrap();
    let mut reference = cpu();
    let morning = reference.gi_grid.irradiance.clone();
    reference.cycle_sun_angle();
    let noon = reference.gi_grid.irradiance.clone();
    assert!(morning != noon);
    reference.load_glb_from_path(&path).unwrap();
    check_light(&reference, &noon);
    let red = panel_pixel(&mut reference);
    drop(reference);

    let mut app = cpu();
    app.load_glb_from_path(&path).unwrap();
    check_light(&app, &morning);
    let earlier = panel_pixel(&mut app);
    assert_ne!(red, earlier);
    app.cycle_sun_angle();
    check_light(&app, &noon);
    assert_eq!(panel_pixel(&mut app), red);
    app.save_project_as(&project.session()).unwrap();
    drop(app);
    fs::remove_file(path).unwrap();

    let mut cold = cpu();
    cold.open_project(&project.session()).unwrap();
    check_panel(&cold);
    assert_eq!(cold.sun_angle_idx, 1);
    check_light(&cold, &noon);
    assert_eq!(panel_pixel(&mut cold), red);
    for _ in 0..3 {
        cold.cycle_sun_angle();
    }
    assert_eq!(cold.sun_angle_idx, 0);
    check_light(&cold, &morning);
    assert_eq!(panel_pixel(&mut cold), earlier);
}

#[test]
fn cpu_biome_changes_keep_the_same_mesh_environment_across_reload_and_reversal() {
    use desktop_studio::sculpt::{
        TERRAIN_HEIGHT_SCALE, TERRAIN_NX, TERRAIN_NZ, TERRAIN_WORLD_SIZE,
    };

    let project = Project::new();
    let path = project.file("panel.glb");
    fs::write(&path, panel(PALETTE)).unwrap();
    let mut app = cpu();
    app.load_glb_from_path(&path).unwrap();
    fs::remove_file(path).unwrap();
    let generated = SourceMesh::terrain_grid(
        TERRAIN_NX,
        TERRAIN_NZ,
        TERRAIN_WORLD_SIZE,
        TERRAIN_HEIGHT_SCALE,
    );
    assert!(app.mutable_grid.mesh.colors == generated.colors);
    let alpine = app.gi_grid.irradiance.clone();
    let morning = panel_pixel(&mut app);
    app.cycle_biome();
    let forest = app.gi_grid.irradiance.clone();
    assert!(forest != alpine);
    let shaded = panel_pixel(&mut app);
    assert_ne!(shaded, morning);
    app.save_project_as(&project.session()).unwrap();
    let mut cold = cpu();
    cold.open_project(&project.session()).unwrap();
    check_panel(&cold);
    assert_eq!(report(&mut cold, "query biome"), "forest");
    check_light(&cold, &forest);
    assert_eq!(panel_pixel(&mut cold), shaded);

    // Change to volcanic at noon in opposite orders, then return to Alpine.
    app.cycle_sun_angle();
    app.cycle_biome();
    cold.cycle_biome();
    cold.cycle_sun_angle();
    assert_eq!(report(&mut cold, "query biome"), "volcanic");
    check_light(&cold, &app.gi_grid.irradiance);
    assert_eq!(panel_pixel(&mut cold), panel_pixel(&mut app));
    cold.cycle_biome();
    for _ in 0..3 {
        cold.cycle_sun_angle();
    }
    assert_eq!(report(&mut cold, "query biome"), "alpine");
    assert!(cold.mutable_grid.mesh.colors == generated.colors);
    check_light(&cold, &alpine);
    assert_eq!(panel_pixel(&mut cold), morning);
}

#[test]
fn cpu_level_uses_its_saved_biome_and_the_selected_sun_from_the_first_frame() {
    use live_link::level::{LevelBiome, PlayableLevel, TerrainHeightfield};

    let mut level = PlayableLevel::new("flat");
    level.biome = LevelBiome::Forest;
    level.terrain_height_scale = 18.;
    level.heightfield = Some(TerrainHeightfield {
        ncols: 2,
        nrows: 2,
        heights: vec![3.; 4],
    });
    let mut app = cpu();
    app.cycle_sun_angle();
    app.apply_playable_level(&level).unwrap();
    assert_eq!(app.active_biome, LevelBiome::Forest);
    assert_eq!(app.sun_angle_idx, 1);
    let forest = app.gi_grid.irradiance.clone();
    assert_eq!(app.mutable_grid.mesh.colors[0], [0.12, 0.34, 0.14]);
    assert_eq!(app.cycle_biome(), LevelBiome::Volcanic);
    assert_eq!(app.mutable_grid.mesh.colors[0], [0.14, 0.13, 0.15]);
    assert_eq!(app.cycle_biome(), LevelBiome::Alpine);
    let elevation = 3.0 / 18.0;
    assert_eq!(
        app.mutable_grid.mesh.colors[0],
        [0.16 + 0.14 * elevation, 0.38 + 0.12 * elevation, 0.14]
    );
    assert_eq!(app.cycle_biome(), LevelBiome::Forest);
    check_light(&app, &forest);
    for _ in 0..4 {
        app.cycle_sun_angle();
    }
    check_light(&app, &forest);
}

#[test]
fn gpu_biome_edit_relights_the_displayed_mesh_and_matches_a_cold_upload() {
    fn rendered(app: &mut App) -> u32 {
        assert!(app.gpu_vis.is_some() && app.use_gpu_visbuffer && app.use_gpu_two_pass);
        app.last_gpu_cut_stats = None;
        let value = panel_pixel(app);
        assert!(app.last_gpu_cut_stats.is_some());
        assert!(((value >> 16) & 255) > (value & 255), "{value:#x}");
        value
    }

    let project = Project::new();
    let path = project.file("panel.glb");
    fs::write(&path, panel(PALETTE)).unwrap();
    let mut app = App::new();
    app.select_studio(StudioId::Dcc);
    app.paused = true;
    app.hero_anim_playing = false;
    app.load_glb_from_path(&path).unwrap();
    fs::remove_file(path).unwrap();
    let first = rendered(&mut app);
    app.cycle_biome();
    let shaded = rendered(&mut app);
    assert_ne!(first, shaded);
    app.save_project_as(&project.session()).unwrap();
    drop(app);

    let mut cold = App::new();
    cold.paused = true;
    cold.hero_anim_playing = false;
    cold.open_project(&project.session()).unwrap();
    check_panel(&cold);
    assert_eq!(rendered(&mut cold), shaded);
    cold.cycle_biome();
    cold.cycle_biome();
    assert_eq!(rendered(&mut cold), first);
}

#[test]
fn cpu_primary_stays_local_and_editable_source_bytes_survive_a_cold_open_and_failed_replacement() {
    let project = Project::new();
    let path = project.file("panel.glb");
    let mut app = cpu();
    fs::write(&path, panel([0., 0., 1.])).unwrap();
    app.load_glb_from_path(&path).unwrap();
    let blue = panel_pixel(&mut app);
    assert!((blue & 255) > ((blue >> 16) & 255));
    let edited = panel(PALETTE);
    fs::write(&path, &edited).unwrap();
    assert_eq!(app.load_glb_from_path(&path).unwrap(), 2);
    check_panel(&app);
    let red = panel_pixel(&mut app);
    assert!(((red >> 16) & 255) > (red & 255), "{red:#x}");
    let camera = app.compute_camera_view();
    let light = app.gi_grid.irradiance.clone();
    let cluster = app.dag().clusters[0].clone();
    let cut = app.last_cut.clone();
    app.save_project_as(&project.session()).unwrap();
    drop(app);
    fs::remove_file(path).unwrap();
    let saved =
        StudioSessionData::from_text(&fs::read_to_string(project.session()).unwrap()).unwrap();
    let stored = saved.studio_doc("imported_mesh").unwrap();
    let raw =
        agent_api::asset_gen::adapters::base64_decode(stored.lines().last().unwrap()).unwrap();
    assert!(raw == edited);
    let decoded = scene::gltf::import_glb(&raw).unwrap();
    assert_eq!(decoded.nodes.len(), 2);
    assert_eq!(decoded.nodes[0].world_matrix[0][0], -1.);
    assert_eq!(decoded.nodes[1].world_matrix[0][3], 30.);
    let primary = &decoded.meshes[0].primitives[0];
    assert_eq!(primary.positions, CORNERS);
    assert_eq!(primary.indices, [0, 1, 2, 0, 2, 3]);
    assert_eq!(primary.texcoords[2], [1., 1.]);
    assert_eq!(rgba(&decoded.images[0].data.read().unwrap(), 1, 1), BLUE);

    let mut cold = cpu();
    cold.open_project(&project.session()).unwrap();
    check_panel(&cold);
    let reopened = panel_pixel(&mut cold);
    assert_eq!(cold.compute_camera_view().eye, camera.eye);
    assert_eq!(cold.compute_camera_view().forward, camera.forward);
    assert_eq!(cold.compute_camera_view().fov_y_rad, camera.fov_y_rad);
    assert_eq!(cold.dag().clusters[0].colors, cluster.colors);
    assert_eq!(cold.dag().clusters[0].verts_q, cluster.verts_q);
    assert_eq!(cold.dag().clusters[0].normals_oct, cluster.normals_oct);
    assert_eq!(cold.last_cut.hw_clusters, cut.hw_clusters);
    assert_eq!(cold.last_cut.sw_clusters, cut.sw_clusters);
    check_light(&cold, &light);
    assert_eq!(reopened, red, "first cold frame after reload");
    assert_eq!(panel_pixel(&mut cold), red);
    let big = project.file("oversized.glb");
    fs::File::create(&big)
        .unwrap()
        .set_len(MAX_GLB_BYTES + 1)
        .unwrap();
    assert!(cold.load_glb_from_path(&big).unwrap_err().contains("limit"));
    assert_eq!(
        cold.capture_project().unwrap().studio_doc("imported_mesh"),
        Some(stored)
    );
    assert_eq!(panel_pixel(&mut cold), red);
    let refused = cold.set_viewport_quality_mode(PathTraced).unwrap_err();
    assert!(refused.contains("needs the GPU viewport"), "{refused}");
    assert!(cold.gpu_vis.is_none() && cold.live_viewport.is_none());
    assert_eq!(cold.viewport_inspector.quality_mode, Preview);
    // This query identifies the trace subject. The CPU preview still shows the panel.
    assert_eq!(
        report(&mut cold, "query viewport"),
        "path_traced=false;scene=none;environment=default;material=default"
    );
    refuse_offline(&mut cold, &project, "cannot represent imported assets");
    assert_eq!(panel_pixel(&mut cold), red);
    cold.clear_hero_pose_cache();
    let before = cold.hero_pose_cache_stats();
    cold.load_hero_mesh_to_visbuffer().unwrap();
    assert_eq!(cold.hero_pose_cache_stats().builds, before.builds + 1);
    cold.load_hero_mesh_to_visbuffer().unwrap();
    assert_eq!(cold.hero_pose_cache_stats().hits, before.hits + 1);
    refuse_offline(&mut cold, &project, "unsupported preview source");
    let mut scene = DagScene::new();
    let slot = scene.add_mesh("ball", ClusterDag::build(&SourceMesh::icosphere(1, 1.)));
    scene
        .add_instance_trs(29, slot, [1., 2., 3.], 0., 1., [1.; 3])
        .unwrap();
    cold.load_instanced_scene_to_visbuffer(scene);
    refuse_offline(&mut cold, &project, "unsupported preview source");
}

fn albedo_frame(app: &mut App, expected: [f32; 3]) {
    app.set_viewport_aov_mode(ViewportAovMode::Albedo);
    app.step_and_render().unwrap();
    assert_eq!(app.viewport_inspector.quality_mode, PathTraced);
    assert_eq!(app.viewport_inspector.accum.accumulated_spp, 1);
    for (dx, dy) in [(-45, -27), (42, 23)] {
        let color = pixel(app, dx, dy);
        for (shift, linear) in [16_u32, 8, 0].into_iter().zip(expected) {
            let channel = ((color >> shift) & 255) as f32 / 255.;
            let encoded = 1.055 * linear.powf(1. / 2.4) - 0.055;
            assert!(
                (channel - encoded).abs() < 0.01,
                "pixel {dx},{dy} {color:#x} vs {expected:?}"
            );
        }
    }
}

#[test]
fn gpu_saved_primary_is_pickable_and_material_reset_recovers_its_displayed_channels() {
    use desktop_studio::live_viewport::user_scene::UserMaterial;

    let project = Project::new();
    let file = project.file("panel.glb");
    fs::write(&file, panel(PALETTE)).unwrap();
    let mut author = cpu();
    author.load_glb_from_path(&file).unwrap();
    author.save_project_as(&project.session()).unwrap();
    drop(author);
    fs::remove_file(&file).unwrap();

    let mut app = App::new();
    app.open_project(&project.session()).unwrap();
    app.paused = true;
    app.hero_anim_playing = false;
    check_panel(&app);
    let vis = app.gpu_vis.as_ref().unwrap();
    eprintln!(
        "GPU {} software={}",
        vis.backend_label(),
        vis.is_software_fallback()
    );
    app.set_viewport_quality_mode(PathTraced).unwrap();
    let engine = app.live_viewport.as_ref().unwrap();
    eprintln!("trace backend={}", engine.active_rt_backend_label());
    let limit = engine.max_user_triangles();
    assert_eq!(engine.user_scene_label(), Some("Mesh"));
    assert_eq!(engine.rt_scene.triangles.len(), 2);
    assert_eq!(app.viewport_inspector.camera.target, [9., 7., 13.]);
    let camera = &mut app.viewport_inspector.camera;
    camera.yaw = 0.;
    camera.yaw_goal = 0.;
    camera.pitch = 0.;
    camera.pitch_goal = 0.;
    camera.distance = 7.;
    camera.distance_goal = 7.;
    assert_eq!(
        app.pick_viewport_object_at_norm(0.45, 0.54).unwrap(),
        Some(USER_OBJECT_ID_BASE)
    );
    let selected = app.viewport_inspector.selected_transform.as_ref().unwrap();
    assert_eq!(selected.translation, [9., 7., 13.]);
    assert_eq!(selected.object_id, USER_OBJECT_ID_BASE);
    assert_eq!(
        report(&mut app, "query viewport"),
        "path_traced=true;scene=Mesh;environment=default;material=default"
    );
    refuse_offline(&mut app, &project, "return to Preview");
    app.select_viewport_object(None);
    albedo_frame(&mut app, PALETTE);
    let green = [0.0625, 0.75, 0.125];
    app.ensure_live_viewport()
        .unwrap()
        .set_user_material(
            Some(USER_OBJECT_ID_BASE),
            UserMaterial::default().with_base_color(green),
        )
        .unwrap();
    assert!(report(&mut app, "query viewport").contains("material=project"));
    albedo_frame(&mut app, green);
    app.run_script_text("viewport_material default").unwrap();
    assert_eq!(app.viewport_inspector.accum.accumulated_spp, 0);
    assert!(
        app.live_viewport
            .as_ref()
            .unwrap()
            .user_material(USER_OBJECT_ID_BASE)
            .is_none()
    );
    albedo_frame(&mut app, PALETTE);

    // Cross the measured device limit through placement without allocating a
    // giant source buffer. A refused replacement cannot report a cached panel.
    let sphere = SourceMesh::icosphere(4, 0.5);
    let count = sphere.indices.len();
    let mut scene = DagScene::new();
    let slot = scene.add_mesh("copies", ClusterDag::build(&sphere));
    for n in 0..=limit / count {
        scene
            .add_instance_trs(100 + n as u64, slot, [n as f32, 0., 0.], 0., 1., [1.; 3])
            .unwrap();
    }
    let total = scene.instances.len() * count;
    app.load_instanced_scene_to_visbuffer(scene);
    app.step_and_render().unwrap();
    assert_eq!(app.viewport_inspector.quality_mode, Preview);
    assert!(
        app.mode_status
            .contains(&format!("Too large to path trace: {total} triangles")),
        "{}",
        app.mode_status
    );
    assert_eq!(
        report(&mut app, "query viewport"),
        "path_traced=false;scene=none;environment=default;material=default"
    );
}
