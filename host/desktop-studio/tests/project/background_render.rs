use desktop_studio::DesktopStudioApp;
use editor_shell::viewport_state::{ViewportAovMode, ViewportQualityMode};
use mediaio::{limits::DecodeLimits, png::decode_png_raw};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn folder(name: &str) -> PathBuf {
    let dir = foundation::native::resolve_scratch_dir(None)
        .join(format!("background-{}-{name}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn preview() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    assert!(app.gpu_vis.is_none() && app.live_viewport.is_none());
    app.set_viewport_lighting(None, None, Some(false));
    app
}

fn submit(app: &mut DesktopStudioApp, path: &Path) -> u64 {
    app.spawn_background_cpu_render_job(96, 64, 2, Some(path.into()))
        .unwrap()
}

fn finish(app: &mut DesktopStudioApp, id: u64, path: &Path, source: &str) -> Vec<u8> {
    let result = app.bg_pool.take_job(id).unwrap().wait();
    assert!(result.completed && result.succeeded, "{result:?}");
    println!("{} {}", path.display(), result.summary);
    let bytes = fs::read(path).unwrap();
    assert!(result.summary.contains(source));
    assert!(
        result
            .summary
            .contains("renderer=cpu-reference adapter=none fallback=false color=AcesFilmic")
    );
    assert!(
        result
            .summary
            .contains(&format!("png_sha256={}", asset_db::sha256_hex(&bytes)))
    );
    let decoded = decode_png_raw(&bytes, &DecodeLimits::standard_4k()).unwrap();
    assert_eq!(
        (decoded.width, decoded.height, decoded.bit_depth),
        (96, 64, 8)
    );
    assert_eq!(decoded.data.len(), 96 * 64 * 4);
    decoded.data
}

fn changed(a: &[u8], b: &[u8]) -> usize {
    a.as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .filter(|(x, y)| x != y)
        .count()
}

#[test]
fn job_owns_the_model_and_view_at_submission() {
    let dir = folder("model");
    let saved = dir.join("scene.model");
    let first = dir.join("first.png");
    let edited = dir.join("edited.png");
    let reopened = dir.join("reopened.png");
    let panned = dir.join("panned.png");
    let mut app = preview();
    app.run_script_text("model_new\nmodel_set width 6.5\nmodel_set floors 1")
        .unwrap();
    app.run_script_text(&format!("model_save {}", saved.display()))
        .unwrap();
    let identity = format!(
        "source=model model_sha256={}",
        asset_db::sha256_hex(&fs::read(&saved).unwrap())
    );
    let job = submit(&mut app, &first);
    app.run_script_text("model_set floors 5").unwrap();
    let original = finish(&mut app, job, &first, &identity);
    let job = submit(&mut app, &edited);
    let other = finish(&mut app, job, &edited, "triangles=60 ");
    drop(app);
    let mut app = preview();
    app.run_script_text(&format!("model_open {}", saved.display()))
        .unwrap();
    let job = submit(&mut app, &reopened);
    app.camera_pan_offset = [40., 0., 0.];
    assert_eq!(original, finish(&mut app, job, &reopened, &identity));
    let job = submit(&mut app, &panned);
    let shifted = finish(&mut app, job, &panned, &identity);
    println!(
        "edit={} pan={}",
        changed(&original, &other),
        changed(&original, &shifted)
    );
    assert!(changed(&original, &other) > 100);
    assert!(changed(&original, &shifted) > 100);
}

#[test]
fn unsupported_source_and_bad_requests_never_enqueue_a_substitute() {
    let dir = folder("invalid");
    let path = dir.join("invalid.png");
    let mut app = preview();
    for (w, h, s) in [
        (0, 64, 1),
        (64, 0, 1),
        (64, 64, 0),
        (u32::MAX, u32::MAX, 2),
        (2048, 2048, 2),
    ] {
        assert!(
            app.spawn_background_cpu_render_job(w, h, s, Some(path.clone()))
                .is_err()
        );
    }
    app.set_viewport_aov_mode(ViewportAovMode::Normal);
    assert!(
        app.spawn_background_cpu_render_job(64, 64, 1, None)
            .unwrap_err()
            .contains("beauty")
    );
    app.set_viewport_aov_mode(ViewportAovMode::Beauty);
    app.run_script_text("model_new").unwrap();
    app.adaptive_viz = desktop_studio::AdaptiveVizMode::ClusterIds;
    assert!(
        app.spawn_background_cpu_render_job(12, 12, 1, None)
            .is_err()
    );
    app.adaptive_viz = desktop_studio::AdaptiveVizMode::LitGi;
    app.camera_pan_offset = [f32::MAX; 3];
    assert!(
        app.spawn_background_cpu_render_job(12, 12, 1, None)
            .unwrap_err()
            .contains("camera")
    );
    app.camera_pan_offset = [0.; 3];
    let model = dir.join("owned.model");
    app.run_script_text(&format!("model_save {}", model.display()))
        .unwrap();
    let before = fs::read(&model).unwrap();
    assert!(
        app.spawn_background_cpu_render_job(12, 12, 1, Some(model.clone()))
            .unwrap_err()
            .contains("new file")
    );
    assert_eq!(fs::read(model).unwrap(), before);
    assert!(
        app.set_viewport_quality_mode(ViewportQualityMode::PathTraced)
            .is_err()
    );
    assert_eq!(
        app.viewport_inspector.quality_mode,
        ViewportQualityMode::Preview
    );
    assert!(app.live_viewport.is_none());
    let mesh = dir.join("sample.obj");
    fs::write(&mesh, "v 0 0 0\nv 0 1 0\nv 1 0 0\nf 1 2 3\n").unwrap();
    app.load_obj_from_path(&mesh).unwrap();
    let err = app
        .spawn_background_cpu_render_job(64, 64, 1, Some(path.clone()))
        .unwrap_err();
    assert!(err.contains("imported"), "{err}");
    assert_eq!(app.bg_pool.total_count(), 0);
    assert!(!path.exists());
}

#[test]
fn terrain_is_the_submitted_surface_and_uses_the_selected_sun() {
    let dir = folder("terrain");
    let mut app = preview();
    let path = dir.join("morning.png");
    let job = submit(&mut app, &path);
    let a = finish(
        &mut app,
        job,
        &path,
        "source=terrain shading=diffuse-face-average sun=MORNING",
    );
    app.cycle_sun_angle();
    let path = dir.join("noon.png");
    let job = submit(&mut app, &path);
    let b = finish(&mut app, job, &path, "sun=NOON");
    assert!(changed(&a, &b) > 100);
    app.mutable_grid.mesh.indices[0][0] = u32::MAX;
    assert!(
        app.spawn_background_cpu_render_job(12, 12, 1, None)
            .unwrap_err()
            .contains("index")
    );
}
