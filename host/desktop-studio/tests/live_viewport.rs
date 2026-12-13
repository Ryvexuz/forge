use desktop_studio::DesktopStudioApp;
use desktop_studio::live_viewport::{LiveViewportEngine, StudioAssetSync};
use desktop_studio::viewport::{VIEWPORT_3D_H, VIEWPORT_3D_W, VIEWPORT_HEIGHT, VIEWPORT_RECT, VIEWPORT_WIDTH};
use desktop_studio::win32_host::{HostEvent, Placement, Win32Window};
use editor_shell::viewport_state::{
    TransformGizmoMode, ViewportAovMode, ViewportQualityMode,
};
use gpu::rt_types::RayTracingBackend;

fn extract_3d_vp(app: &DesktopStudioApp) -> Vec<u32> {
    let fb = app.framebuffer();
    let w = fb.width();
    let px = fb.pixels();
    let (vx, vy, vw, vh) = (
        VIEWPORT_RECT.0 as usize,
        VIEWPORT_RECT.1 as usize,
        VIEWPORT_RECT.2 as usize,
        (VIEWPORT_RECT.3 - 36).max(1) as usize,
    );
    (vy..vy + vh)
        .flat_map(|row| px[row * w + vx..row * w + vx + vw].iter().copied())
        .collect()
}

#[test]
fn section17_camera_nav_ray_pick_gizmo_material_and_aovs() {
    let mut app = DesktopStudioApp::new();
    app.paused = true;

    // 1. Switch into PathTraced mode (lazy initializes GpuPathTracer + RayQueryService + OCIO ACES 2.0)
    app.handle_event(HostEvent::TogglePathTraced)
        .expect("switch to PathTraced");
    assert_eq!(
        app.viewport_inspector.quality_mode,
        ViewportQualityMode::PathTraced
    );
    let cold_ms = app
        .live_viewport
        .as_ref()
        .expect("live_viewport initialized")
        .last_cold_build_ms;
    assert!(cold_ms > 0.0);

    // First frame renders at low-res 1-spp (is_navigating / accum_dirty), then idle frames converge 1 -> 2 -> 3 spp.
    let h0 = app.step_and_render().expect("initial pathtraced frame");
    assert_ne!(h0, 0);
    assert_eq!(app.viewport_inspector.accum.accumulated_spp, 1);

    // Idle progressive accumulation increments spp without resetting!
    let _ = app.step_and_render().expect("progressive spp 2");
    assert_eq!(app.viewport_inspector.accum.accumulated_spp, 2);
    let _ = app.step_and_render().expect("progressive spp 3");
    assert_eq!(app.viewport_inspector.accum.accumulated_spp, 3);

    // 2. Smooth camera navigation (orbit, pan, zoom) resets accumulation WITHOUT rebuilding geometry/BLAS
    let vp_before_cam = extract_3d_vp(&app);
    app.handle_event(HostEvent::OrbitDelta {
        dyaw: 0.25,
        dpitch: 0.05,
    })
    .unwrap();
    app.handle_event(HostEvent::PanDelta { dx: 18.0, dy: -10.0 })
        .unwrap();
    app.handle_event(HostEvent::ZoomFactor(0.88)).unwrap();
    assert_eq!(app.viewport_inspector.accum.accumulated_spp, 0);
    let _ = app.step_and_render().expect("render after camera nav");
    assert_eq!(app.viewport_inspector.accum.accumulated_spp, 1);
    assert_ne!(extract_3d_vp(&app), vp_before_cam);
    assert_eq!(
        app.live_viewport.as_ref().unwrap().last_cold_build_ms,
        cold_ms,
        "camera nav must not trigger cold geometry/BLAS rebuild"
    );

    // Reset camera cleanly and pick SkinBust (center) & GoldSphere (left) via RayQueryService::batch_closest_hit
    app.handle_event(HostEvent::ResetViewportCamera).unwrap();
    let _ = app.step_and_render().unwrap();
    let picked_center = app
        .pick_viewport_object_at_norm(0.50, 0.50)
        .expect("ray pick center");
    assert!(
        picked_center.is_some(),
        "expected RayQueryService::batch_closest_hit to pick center object"
    );

    // Select GoldSphere (#2), cycle gizmo, translate it, and verify incremental TLAS refit + pixel change
    app.select_viewport_object(Some(2));
    assert_eq!(app.viewport_inspector.selected_object_id, Some(2));
    app.handle_event(HostEvent::CycleGizmoMode).unwrap();
    assert_eq!(app.viewport_inspector.gizmo_mode, TransformGizmoMode::Rotate);
    app.handle_event(HostEvent::CycleGizmoMode).unwrap();
    assert_eq!(app.viewport_inspector.gizmo_mode, TransformGizmoMode::Scale);
    app.handle_event(HostEvent::CycleGizmoMode).unwrap();
    assert_eq!(app.viewport_inspector.gizmo_mode, TransformGizmoMode::Select);
    app.handle_event(HostEvent::CycleGizmoMode).unwrap();
    assert_eq!(app.viewport_inspector.gizmo_mode, TransformGizmoMode::Translate);

    let vp_before_xform = extract_3d_vp(&app);
    assert!(
        app.transform_selected_object([0.55, 0.15, 0.0], [0.0, 0.3, 0.0], [0.1, 0.1, 0.1])
            .expect("transform object")
    );
    let _ = app.step_and_render().expect("render after transform");
    assert_ne!(extract_3d_vp(&app), vp_before_xform);
    assert!(
        app.live_viewport.as_ref().unwrap().last_tlas_refit_ms >= 0.0,
        "expected RayQueryService TLAS refit recorded"
    );

    // 3. Material & lighting property edits update pixels & inspector properties cleanly
    let vp_before_mat = extract_3d_vp(&app);
    assert!(
        app.set_selected_material_properties(Some([0.15, 0.85, 0.95]), Some(0.05), Some(1.0), None)
            .expect("material edit")
    );
    app.set_viewport_lighting(Some(1.8), Some(0.5), Some(true));
    let props = app.viewport_inspector.inspector_properties();
    assert!(props.iter().any(|p| p.key == "material.roughness"));
    assert!(props.iter().any(|p| p.key == "lighting.exposure_ev"));
    let _ = app.step_and_render().expect("render after material/light edit");
    assert_ne!(extract_3d_vp(&app), vp_before_mat);

    // 4. Visual AOV debug views (Beauty -> Albedo -> Normal) + OCIO toggle produce distinct images
    let vp_beauty = extract_3d_vp(&app);
    app.handle_event(HostEvent::CycleViewportAov).unwrap();
    assert_eq!(app.viewport_inspector.aov_mode, ViewportAovMode::Albedo);
    let _ = app.step_and_render().expect("render albedo AOV");
    let vp_albedo = extract_3d_vp(&app);
    assert_ne!(vp_beauty, vp_albedo, "Albedo AOV must differ from Beauty");

    app.handle_event(HostEvent::CycleViewportAov).unwrap();
    assert_eq!(app.viewport_inspector.aov_mode, ViewportAovMode::Normal);
    let _ = app.step_and_render().expect("render normal AOV");
    let vp_normal = extract_3d_vp(&app);
    assert_ne!(vp_albedo, vp_normal, "Normal AOV must differ from Albedo");
    assert_ne!(vp_beauty, vp_normal, "Normal AOV must differ from Beauty");

    app.handle_event(HostEvent::CycleViewportAov).unwrap();
    assert_eq!(app.viewport_inspector.aov_mode, ViewportAovMode::Beauty);
    app.set_viewport_lighting(None, None, Some(false));
    let _ = app.step_and_render().expect("render Filmic without OCIO LUT");
    let vp_filmic = extract_3d_vp(&app);
    assert_ne!(vp_beauty, vp_filmic, "OCIO ACES 2.0 LUT must differ from fallback filmic");

    // 5. Return to Preview mode restores fast VisBuffer mode cleanly
    app.handle_event(HostEvent::TogglePathTraced).unwrap();
    assert_eq!(app.viewport_inspector.quality_mode, ViewportQualityMode::Preview);
    assert_ne!(app.step_and_render().unwrap(), 0);
}

#[test]
fn section17_asset_watcher_live_reload_derived_cache_and_persistence() {
    let base_dir = std::env::temp_dir().join(format!("bs-wave3-watch-{}", std::process::id()));
    let watch_root = base_dir.join("assets");
    let cache_root = base_dir.join("cache");
    let _ = std::fs::remove_dir_all(&base_dir);
    std::fs::create_dir_all(&watch_root).unwrap();

    // Write initial P6 PPM texture (8x8 dark blue) and material override file
    let tex_path = watch_root.join("floor_albedo.ppm");
    let mat_path = watch_root.join("hero_override.mat");
    let make_ppm = |r: u8, g: u8, b: u8| -> Vec<u8> {
        let mut buf = b"P6\n8 8\n255\n".to_vec();
        for _ in 0..64 {
            buf.extend_from_slice(&[r, g, b]);
        }
        buf
    };
    std::fs::write(&tex_path, make_ppm(20, 40, 180)).unwrap();
    std::fs::write(&mat_path, "albedo=0.85,0.25,0.15\nroughness=0.22\nexposure=0.1\n").unwrap();

    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.enable_asset_watcher(&watch_root, &cache_root)
        .expect("enable AssetWatcher");
    assert_eq!(app.viewport_inspector.watcher.tracked_files, 2);
    assert_eq!(app.viewport_inspector.watcher.db_persisted_assets, 2);

    // First PathTraced init bakes & stores ACES 2.0 LUT in DerivedCache (miss)
    app.set_viewport_quality_mode(ViewportQualityMode::PathTraced)
        .expect("init PathTraced");
    assert!(!app.live_viewport.as_ref().unwrap().aces_lut_cache_hit);

    let _ = app.step_and_render().unwrap();
    let vp_initial = extract_3d_vp(&app);

    // Modify texture + material on disk -> poll_asset_watcher reloads live without restart!
    std::fs::write(&tex_path, make_ppm(235, 195, 45)).unwrap();
    std::fs::write(&mat_path, "albedo=0.12,0.92,0.38\nroughness=0.08\nexposure=0.6\n").unwrap();
    let reloaded = app.poll_asset_watcher().expect("poll watcher");
    assert!(reloaded >= 2, "expected >= 2 reloaded assets, got {reloaded}");
    assert!(app.viewport_inspector.watcher.reload_count >= 4);

    let _ = app.step_and_render().unwrap();
    let vp_reloaded = extract_3d_vp(&app);
    assert_ne!(vp_initial, vp_reloaded, "live watched reload must update rendered viewport");

    // Verify AssetDb persisted on disk and DerivedCache hits on warm re-open
    let reopened = StudioAssetSync::open(&watch_root, &cache_root).expect("reopen sync");
    assert_eq!(reopened.db.asset_count(), 2);

    let mut cache = asset_db::DerivedCache::open(cache_root.join("derived_cache")).unwrap();
    let warm_engine = LiveViewportEngine::new(Some(&mut cache)).expect("warm engine");
    assert!(warm_engine.aces_lut_cache_hit, "expected warm DerivedCache hit for ACES LUT");

    let _ = std::fs::remove_dir_all(&base_dir);
}

#[test]
fn section17_decoupled_background_jobs_survive_window_minimize_and_close() {
    let out_dir = std::env::temp_dir().join(format!("bs-wave3-bg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out_dir);
    std::fs::create_dir_all(&out_dir).unwrap();
    let out_png = out_dir.join("bg_render.png");

    let mut app = DesktopStudioApp::new();
    app.paused = true;

    let mut window = Win32Window::open(
        "Broadsword Wave 3 BG Job Test",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        Placement::OffScreen,
    )
    .expect("open offscreen window");
    let _ = app.step_and_render().unwrap();
    window.present(app.framebuffer()).unwrap();

    // Spawn decoupled GPU path-traced render + simulation jobs while window is open
    let rt_job_id = app
        .spawn_background_render_job(256, 144, 4, Some(out_png.clone()))
        .expect("spawn bg render job");
    let sim_job_id = app
        .spawn_background_sim_job(24)
        .expect("spawn bg sim job");

    // Minimize and then close/drop the viewport window immediately!
    let mut minimized = Win32Window::open(
        "Broadsword Wave 3 Minimized",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        Placement::Minimised,
    )
    .expect("open minimized window");
    minimized.present(app.framebuffer()).unwrap();
    drop(minimized);
    drop(window);

    // Both background jobs survive window minimization/closure and finish cleanly
    let rt_handle = app.bg_pool.take_job(rt_job_id).expect("rt handle");
    let sim_handle = app.bg_pool.take_job(sim_job_id).expect("sim handle");
    let rt_res = rt_handle.wait();
    let sim_res = sim_handle.wait();
    assert!(rt_res.completed && rt_res.succeeded, "rt_res={rt_res:?}");
    assert!(sim_res.completed && sim_res.succeeded, "sim_res={sim_res:?}");
    assert!(out_png.is_file(), "expected background render PNG on disk");
    let png_bytes = std::fs::read(&out_png).unwrap();
    assert_eq!(&png_bytes[0..8], b"\x89PNG\r\n\x1a\n");

    let _ = std::fs::remove_dir_all(&out_dir);
}

#[cfg(windows)]
fn process_rss_mib() -> (f64, f64) {
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(
            process: isize,
            counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    let mut counters = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        ..Default::default()
    };
    // SAFETY: `GetCurrentProcess()` returns the current process pseudo-handle and `counters` is initialized with `cb`.
    unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb);
    }
    (
        counters.working_set_size as f64 / (1024.0 * 1024.0),
        counters.peak_working_set_size as f64 / (1024.0 * 1024.0),
    )
}

#[cfg(not(windows))]
fn process_rss_mib() -> (f64, f64) {
    (0.0, 0.0)
}

#[cfg(windows)]
#[test]
fn section17_interactive_viewport_benchmark_1280x720() {
    let mut engine = LiveViewportEngine::new(None).expect("init LiveViewportEngine");
    let mut cam = editor_shell::viewport_state::OrbitCameraState::default();

    // Verify Win32 SurfacePresenter mode (`wgpu-surface`)
    let window = Win32Window::open(
        "Broadsword Bench Window",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        Placement::OffScreen,
    )
    .expect("open offscreen window");
    let presenter_mode = window.presenter_mode().as_str().to_string();
    let presenter_adapter = window
        .presenter_adapter_name()
        .unwrap_or("gdi")
        .to_string();
    drop(window);

    // Warmup 1280x720 dispatch (compiles/caches driver pipelines)
    let _ = engine
        .render_benchmark_pass(&cam, 1280, 720, 1, true, 0, true)
        .expect("warmup 1280x720");

    // 1. Interactive camera move 1-spp @ 1280x720 (average over 4 frames, zero BLAS/BVH rebuild)
    let mut cam_ms_total = 0.0_f64;
    let mut cam_mrays_total = 0.0_f64;
    for _ in 0..4 {
        cam.orbit_immediate(0.15, 0.0);
        let out = engine
            .render_benchmark_pass(&cam, 1280, 720, 1, true, 0, true)
            .expect("1280x720 1spp cam move");
        cam_ms_total += out.wall_ms;
        cam_mrays_total += out.mrays_per_sec;
    }
    let cam_move_1spp_ms = cam_ms_total / 4.0;
    let cam_move_mrays = cam_mrays_total / 4.0;

    // Also measure interactive half-res (640x360) 1-spp navigation latency
    let nav_half_out = engine
        .render_benchmark_pass(&cam, 640, 360, 1, true, 0, true)
        .expect("640x360 1spp nav");

    // 2. Progressive convergence timing (1 -> 16 spp @ 1280x720)
    let t_conv0 = std::time::Instant::now();
    for s in 0..16 {
        let out = engine
            .render_benchmark_pass(&cam, 1280, 720, 1, s == 0, s, true)
            .expect("progressive 1280x720 step");
        assert_eq!(out.total_samples, s + 1);
    }
    let converge_1_to_16_ms = t_conv0.elapsed().as_secs_f64() * 1e3;

    // 3. RayQueryService viewport pick latency
    let (_, pick_ms) = engine
        .pick_object_at_norm(&cam, 16.0 / 9.0, 0.50, 0.50)
        .expect("pick latency");

    // 4. Incremental TLAS refit & material update vs cold build
    engine.scene_objects[1].transform.translation[0] += 0.25;
    let (tlas_refit_ms, scene_sync_ms) = engine.sync_object_transforms().expect("tlas refit");
    let mat_update_ms = engine.sync_materials_and_lighting(1.25).expect("material update");

    // Verify Viewport3D (922x568) PathTraced render also works cleanly
    let vp_out = engine
        .render_benchmark_pass(&cam, VIEWPORT_3D_W, VIEWPORT_3D_H, 1, true, 0, true)
        .expect("viewport 3d render");
    assert_eq!(vp_out.width, VIEWPORT_3D_W);

    let (rss_mib, peak_rss_mib) = process_rss_mib();

    let is_hw = engine.active_rt_backend() == RayTracingBackend::HardwareRayQuery;
    println!(
        "WAVE3_VIEWPORT_BENCH backend={} hw_rt={} presenter_mode={} presenter_adapter=\"{}\" \
         cold_build_ms={:.3} tlas_refit_ms={:.3} scene_sync_ms={:.3} mat_update_ms={:.3} \
         pick_ms={:.3} nav_640x360_1spp_ms={:.3} cam_1280x720_1spp_ms={:.3} cam_mrays_s={:.2} \
         converge_1_to_16_spp_ms={:.3} per_spp_ms={:.3} rss_mib={:.2} peak_rss_mib={:.2}",
        engine.active_rt_backend_label(),
        is_hw,
        presenter_mode,
        presenter_adapter,
        engine.last_cold_build_ms,
        tlas_refit_ms,
        scene_sync_ms,
        mat_update_ms,
        pick_ms,
        nav_half_out.wall_ms,
        cam_move_1spp_ms,
        cam_move_mrays,
        converge_1_to_16_ms,
        converge_1_to_16_ms / 16.0,
        rss_mib,
        peak_rss_mib
    );
}

mod watched_cache {
    use super::StudioAssetSync;
    use asset_db::{
        AdvisoryFileLock, DerivedCache, DerivedKey, LockPolicy, ProvenanceRecord, sha256_hex,
    };
    use editor_shell::viewport_state::ViewportInspectorState;
    use std::{collections::BTreeMap, fs};

    fn setup(name: &str) -> (StudioAssetSync, ViewportInspectorState) {
        let base = std::env::temp_dir().join(format!(
            "bs-watched-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut sync = StudioAssetSync::open(&base.join("src"), &base.join("cache")).unwrap();
        let mut inspector = ViewportInspectorState::default();
        fs::write(sync.root.join("a.png"), b"old").unwrap();
        assert_eq!(sync.poll_changes(&mut inspector).unwrap().len(), 1);
        (sync, inspector)
    }

    fn seed(sync: &mut StudioAssetSync, source: &[u8]) -> DerivedKey {
        let sha = sha256_hex(source);
        let key = DerivedKey::from_params(&sha, "preview", b"8x8").unwrap();
        let provenance = ProvenanceRecord::new("test", "1", "preview", vec![sha], BTreeMap::new());
        sync.derived_cache
            .put(key.clone(), b"cached preview", provenance)
            .unwrap();
        key
    }

    #[test]
    fn watched_cache_retires_only_the_outgoing_revision() {
        let (mut sync, mut inspector) = setup("replace");
        let old = seed(&mut sync, b"old");
        let incoming = seed(&mut sync, b"new revision");
        let unaffected = seed(&mut sync, b"unrelated");
        fs::write(sync.root.join("a.png"), b"new revision").unwrap();
        assert_eq!(sync.poll_changes(&mut inspector).unwrap().len(), 1);
        let mut disk = DerivedCache::open(sync.derived_cache.root()).unwrap();
        assert_eq!(
            [&old, &incoming, &unaffected].map(|k| disk.get_bytes(k).unwrap()),
            [
                None,
                Some(b"cached preview".to_vec()),
                Some(b"cached preview".to_vec())
            ]
        );
        assert!(sync.poll_changes(&mut inspector).unwrap().is_empty());
        assert_eq!(inspector.watcher.reload_count, 2);
    }

    #[test]
    fn watched_cache_preserves_a_shared_digest_until_the_last_file_is_gone() {
        let (mut sync, mut inspector) = setup("delete");
        fs::write(sync.root.join("b.png"), b"old").unwrap();
        sync.poll_changes(&mut inspector).unwrap();
        let key = seed(&mut sync, b"old");
        for (name, count) in [("a.png", 1), ("b.png", 0)] {
            fs::rename(sync.root.join(name), sync.root.join(format!(".{name}"))).unwrap();
            assert!(sync.poll_changes(&mut inspector).unwrap().is_empty());
            assert_eq!(sync.db.asset_count(), count);
            assert_eq!(
                sync.derived_cache.get_bytes(&key).unwrap().is_some(),
                count == 1
            );
        }
    }

    #[test]
    fn watched_cache_lock_failure_does_not_consume_an_edit() {
        let (mut sync, mut inspector) = setup("retry");
        let key = seed(&mut sync, b"old");
        let policy = LockPolicy {
            timeout_ms: 0,
            ..LockPolicy::default()
        };
        sync.derived_cache =
            DerivedCache::open_with_policy(sync.derived_cache.root(), policy).unwrap();
        let lock =
            AdvisoryFileLock::acquire(sync.derived_cache.root().join("cache.lock"), "test", policy)
                .unwrap();
        fs::write(sync.root.join("a.png"), b"replacement").unwrap();
        let error = sync.poll_changes(&mut inspector).unwrap_err();
        assert!(error.contains("cache.lock"), "{error}");
        assert_eq!(&*sync.db.records().next().unwrap().payload, b"old");
        assert_eq!(inspector.watcher.reload_count, 1);
        lock.release().unwrap();
        assert_eq!(sync.poll_changes(&mut inspector).unwrap().len(), 1);
        assert!(sync.derived_cache.get_bytes(&key).unwrap().is_none());
        assert_eq!(&*sync.db.records().next().unwrap().payload, b"replacement");
        assert_eq!(inspector.watcher.reload_count, 2);
    }
}
