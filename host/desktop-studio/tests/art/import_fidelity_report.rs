//! The same GLB has the same displayed subset and loss report through every ingress.
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agent_api::asset_gen::adapters::base64_encode;
use desktop_studio::background_actions::{MAX_GLB_BYTES, MeshFormat};
use desktop_studio::{DesktopStudioApp as App, VisBufferSceneSource};
use live_link::export_glb_textured_bytes;

use crate::scratch;

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        Self(scratch::create_dir(
            std::env::temp_dir(),
            "studio-primary-mesh",
        ))
    }
    fn file(&self, name: &str, contents: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, contents).unwrap();
        path
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> Vec<u8> {
    let png = mediaio::export_rgba_png_bytes(2, 1, &[10, 50, 90, 255, 80, 70, 60, 127]).unwrap();
    export_glb_textured_bytes(
        "stage",
        &[[0., 0., 0.], [2., 0., 0.], [0., 1., 0.]],
        &[[0., 0., 1.]; 3],
        &[[0.7, 0.6, 0.5]; 3],
        &[[0., 0.], [1., 0.], [0., 1.]],
        &[[0, 1, 2]],
        Some(&png),
    )
    .unwrap()
}

fn altered(bytes: &[u8], changes: &[(&str, &str)]) -> Vec<u8> {
    let end = 20 + u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let mut json = std::str::from_utf8(&bytes[20..end]).unwrap().to_owned();
    for &(old, new) in changes {
        assert!(json.contains(old), "{old}");
        json = json.replacen(old, new, 1);
    }
    let mut out = bytes[..20].to_vec();
    out.extend_from_slice(json.as_bytes());
    out.resize(out.len().next_multiple_of(4), b' ');
    let len = (out.len() - 20) as u32;
    out[12..16].copy_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&bytes[end..]);
    let len = out.len() as u32;
    out[8..12].copy_from_slice(&len.to_le_bytes());
    out
}

fn layered() -> Vec<u8> {
    altered(
        &fixture(),
        &[
            (r#""nodes":[0]"#, r#""nodes":[0,1,2]"#),
            (
                r#""mesh":0,"name":"stage""#,
                r#""mesh":0,"scale":[-1,1,1]},{"mesh":0,"translation":[3,0,0]},{"mesh":1"#,
            ),
            (
                r#""material":0}]}]"#,
                r#""material":0},{"attributes":{"POSITION":0},"mode":0}]},{"primitives":[{"attributes":{"POSITION":0}}]}]"#,
            ),
        ],
    )
}

fn view(app: &App) -> String {
    format!("{:?} {:?}", app.vis_scene_source, app.imported_dag)
}

fn stored(app: &App) -> String {
    app.capture_project()
        .unwrap()
        .studio_doc("imported_mesh")
        .unwrap()
        .to_owned()
}

fn worker(app: &mut App, path: &Path) {
    let job = app.start_mesh_import(MeshFormat::Glb, path).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !app.bg_pool.job_info(job).unwrap().completed {
        assert!(Instant::now() < deadline, "worker did not complete");
        std::thread::sleep(Duration::from_millis(2));
    }
    app.step_and_render().unwrap();
    assert_eq!(app.mesh_import_job(), None);
}

#[test]
fn primary_view_and_original_asset_are_distinct_across_worker_and_cold_open() {
    let folder = Directory::new();
    let bytes = layered();
    let file = folder.file("stage.glb", &bytes);
    let mut direct = App::new_cpu_preview();
    assert_eq!(direct.load_glb_from_path(&file).unwrap(), 1);
    let report = direct.imported_glb_report().unwrap().clone();
    assert_eq!(report.meshes, 2);
    assert_eq!(report.primitives, 3);
    assert_eq!(report.non_triangle_primitives, 1);
    assert_eq!(report.primary_instances, 2);
    assert_eq!(report.transformed_nodes, 2);
    assert_eq!(report.mirrored_nodes, 1);
    assert_eq!(report.omitted_attributes, ["TEXCOORD_0"]);
    assert_eq!(
        (report.textures, report.materials, report.images),
        (1, 1, 1)
    );
    for text in [
        "primary 1/3",
        "local metres",
        "reflection",
        "textures",
        "extra attributes",
    ] {
        assert!(direct.mode_status.contains(text), "{}", direct.mode_status);
    }
    let mut queued = App::new_cpu_preview();
    worker(&mut queued, &file);
    assert_eq!(queued.mode_status, direct.mode_status);
    assert_eq!(view(&queued), view(&direct));
    assert_eq!(queued.imported_glb_report(), Some(&report));
    let encoded = stored(&queued);
    assert!(encoded.ends_with(&base64_encode(&bytes)));
    let saved = folder.0.join("stage.bssession");
    queued.save_project_as(&saved).unwrap();
    fs::remove_file(&file).unwrap();
    let mut cold = App::new_cpu_preview();
    cold.open_project(&saved).unwrap();
    assert_eq!(view(&cold), view(&direct));
    assert_eq!(cold.imported_glb_report(), Some(&report));
    assert!(
        cold.mode_status.contains("reflection"),
        "{}",
        cold.mode_status
    );
    assert_eq!(stored(&cold), encoded);
    assert!(!cold.project_is_dirty());

    cold.restore_terrain_to_visbuffer();
    let hidden = cold.capture_project().unwrap();
    direct.apply_session(&hidden).unwrap();
    assert_eq!(direct.vis_scene_source, VisBufferSceneSource::Terrain);
    assert_eq!(direct.imported_glb_report(), Some(&report));
    let obj = folder.file("plain.obj", b"v 0 0 0\nv 3 0 0\nv 0 2 0\nf 1 2 3\n");
    direct.load_obj_from_path(&obj).unwrap();
    assert!(direct.imported_glb_report().is_none());
    assert!(stored(&direct).contains("format=obj"));
}

#[test]
fn malformed_primary_never_replaces_a_shown_or_hidden_project_mesh() {
    let folder = Directory::new();
    let mut app = App::new_cpu_preview();
    let original = layered();
    app.load_glb_from_path(&folder.file("current.glb", &original))
        .unwrap();
    let report = app.imported_glb_report().unwrap().clone();
    let before = view(&app);
    let document = stored(&app);
    let fixture = fixture();
    let cases = [
        (r#""indices":4"#, r#""indices":4,"mode":1"#, "mode"),
        (r#""buffer":0"#, r#""buffer":1"#, "buffer"),
        (r#""byteOffset":0"#, r#""byteOffset":99999"#, "bufferView"),
        (r#""mesh":0"#, r#""mesh":0,"scale":[-1,1]"#, "scale"),
    ];
    for (old, new, reason) in cases {
        let invalid = altered(&fixture, &[(old, new)]);
        let path = folder.file("bad.glb", &invalid);
        let err = app.load_glb_from_path(&path).unwrap_err();
        assert!(err.contains(reason), "{err}");
        assert_eq!(view(&app), before);
        worker(&mut app, &path);
        assert!(app.mode_status.contains(&err), "{}", app.mode_status);
        assert_eq!(view(&app), before);
        for shown in [0, 1] {
            let mut data = app.capture_project().unwrap();
            let text = format!(
                "BSIMPORTEDMESH 1\nshown={shown}\nformat=glb\nname=bad.glb\n{}",
                base64_encode(&invalid)
            );
            data.set_studio_doc("imported_mesh", text).unwrap();
            let failure = app.apply_session(&data).unwrap_err();
            assert!(failure.contains(&err), "{failure}");
            assert_eq!(view(&app), before);
            assert_eq!(stored(&app), document);
            assert_eq!(app.imported_glb_report(), Some(&report));
        }
    }
}

#[test]
fn external_texture_is_reported_without_reopening_it_and_oversize_is_rejected_before_queueing() {
    let folder = Directory::new();
    let bytes = altered(
        &fixture(),
        &[(
            r#""bufferView":5,"mimeType":"image/png""#,
            r#""uri":"missing.png""#,
        )],
    );
    let mut app = App::new_cpu_preview();
    app.load_glb_from_path(&folder.file("external.glb", &bytes))
        .unwrap();
    assert_eq!(app.imported_glb_report().unwrap().external_images, 1);
    assert!(app.mode_status.contains("external files"));
    let before = stored(&app);
    let large = folder.0.join("large.glb");
    fs::File::create(&large)
        .unwrap()
        .set_len(MAX_GLB_BYTES + 1)
        .unwrap();
    let err = app.load_glb_from_path(&large).unwrap_err();
    assert!(err.contains("limit"));
    assert_eq!(
        app.start_mesh_import(MeshFormat::Glb, &large).unwrap_err(),
        err
    );
    assert!(app.mesh_import_job().is_none());
    assert_eq!(stored(&app), before);
}
