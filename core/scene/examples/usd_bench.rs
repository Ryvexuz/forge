//! Headless OpenUSD benchmark comparing `PureRustUsdBackend` (`openusd 0.9.0`) and
//! `PixarNativeUsdBackend` (when `BROADSWORD_USD_BRIDGE_DLL` is set) across composition,
//! load/save throughput (`.usda`/`.usdc`/`.usdz`), 50k+ prim stress scenes, animation
//! `timeSamples`, Peak RSS memory, and multi-thread scaling.

#[cfg(feature = "openusd")]
mod app {
    use foundation::native::{NativeLib, resolve_from_manifest_or_cwd};
    use scene::hierarchy::Node;
    use scene::math::{Quat, Vec3};
    use scene::openusd_bridge::{
        export_scene, load_stage, package_usdz, sample_world_transforms_at, UsdLoadOptions,
    };
    use scene::scene::{Mesh, Scene};
    use scene::transform::Transform;
    use scene::usd_backend::{
        PixarNativeUsdBackend, PureRustUsdBackend, UsdBackend, UsdBackendKind,
    };
    use std::fmt::Write as _;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::thread;
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    #[cfg(windows)]
    fn peak_rss_mb() -> f64 {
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
            fn GetCurrentProcess() -> *mut core::ffi::c_void;
        }
        #[link(name = "psapi")]
        unsafe extern "system" {
            fn K32GetProcessMemoryInfo(
                process: *mut core::ffi::c_void,
                ppsmem_counters: *mut ProcessMemoryCounters,
                cb: u32,
            ) -> i32;
        }
        let mut pmc = ProcessMemoryCounters {
            cb: core::mem::size_of::<ProcessMemoryCounters>() as u32,
            ..Default::default()
        };
        // SAFETY: `GetCurrentProcess()` returns the current process pseudo-handle and `pmc` is initialized with `cb`.
        let ok = unsafe {
            K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb)
        };
        if ok != 0 {
            pmc.peak_working_set_size as f64 / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }

    #[cfg(any(target_os = "linux", test))]
    fn parse_proc_status_vm_hwm_mb(status: &str) -> Option<f64> {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmHWM:") {
                let mut parts = rest.split_whitespace();
                let kb: u64 = parts.next()?.parse().ok()?;
                // Linux `/proc/<pid>/status` reports `VmHWM` in kB; treat a unitless value as kB.
                if let Some(unit) = parts.next()
                    && !unit.eq_ignore_ascii_case("kB")
                {
                    return None;
                }
                return Some(kb as f64 / 1024.0);
            }
        }
        None
    }

    #[cfg(target_os = "linux")]
    fn peak_rss_mb() -> f64 {
        fs::read_to_string("/proc/self/status")
            .ok()
            .as_deref()
            .and_then(parse_proc_status_vm_hwm_mb)
            .unwrap_or(0.0)
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    fn peak_rss_mb() -> f64 {
        0.0
    }

    fn temp_dir(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "bsw_usd_bench_{prefix}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).expect("create temp bench dir");
        dir
    }

    fn build_stress_scene(dir: &Path, num_props: usize) -> PathBuf {
        fs::create_dir_all(dir).expect("create stress dir");
        // 1. Payload asset with a small mesh + material binding
        let payload_path = dir.join("prop_payload.usda");
        fs::write(
            &payload_path,
            r#"#usda 1.0
(
    defaultPrim = "PropGeo"
)

def Xform "PropGeo"
{
    def Mesh "Body"
    {
        int[] faceVertexCounts = [4]
        int[] faceVertexIndices = [0, 1, 2, 3]
        point3f[] points = [(-0.5, 0, -0.5), (0.5, 0, -0.5), (0.5, 0, 0.5), (-0.5, 0, 0.5)]
        normal3f[] normals = [(0, 1, 0), (0, 1, 0), (0, 1, 0), (0, 1, 0)] (
            interpolation = "vertex"
        )
    }
}
"#,
        )
        .expect("write prop_payload");

        // 2. Reference asset with variants + payload
        let ref_path = dir.join("prop_ref.usda");
        fs::write(
            &ref_path,
            r#"#usda 1.0
(
    defaultPrim = "Prop"
)

def Xform "Prop" (
    prepend variantSets = "lod"
    variants = {
        string lod = "High"
    }
)
{
    variantSet "lod" = {
        "High" {
            def Xform "Payload" (
                prepend payload = @./prop_payload.usda@</PropGeo>
            )
            {
            }
        }
        "Low" {
            def Mesh "Proxy"
            {
                int[] faceVertexCounts = [3]
                int[] faceVertexIndices = [0, 1, 2]
                point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 1, 0)]
            }
        }
    }
}
"#,
        )
        .expect("write prop_ref");

        // 3. Root stage with `num_props` prims (each Xform -> Ref -> Variant -> Payload -> Body = 4 prims/prop)
        //    plus animated root transforms, camera, lights, and material.
        let mut usda = String::with_capacity(num_props * 240 + 4096);
        usda.push_str(
            r#"#usda 1.0
(
    defaultPrim = "StressWorld"
    upAxis = "Y"
    metersPerUnit = 1
    startTimeCode = 0
    endTimeCode = 48
    timeCodesPerSecond = 24
)

def Xform "StressWorld"
{
    def Camera "MainCam"
    {
        float focalLength = 50
        float horizontalAperture = 36
    }

    def DistantLight "Sun"
    {
        float inputs:intensity = 2.0
    }

    def Material "Mat"
    {
        token outputs:surface.connect = </StressWorld/Mat/Preview.outputs:surface>
        def Shader "Preview"
        {
            uniform token info:id = "UsdPreviewSurface"
            color3f inputs:diffuseColor = (0.6, 0.65, 0.7)
            float inputs:roughness = 0.4
            token outputs:surface
        }
    }
"#,
        );
        for i in 0..num_props {
            let x = (i % 128) as f64 * 2.0;
            let z = (i / 128) as f64 * 2.0;
            writeln!(
                usda,
                "    def Xform \"P_{i:05}\" (\n        prepend references = @./prop_ref.usda@</Prop>\n    )\n    {{\n        double3 xformOp:translate.timeSamples = {{\n            0: ({x:.1}, 0, {z:.1}),\n            48: ({x:.1}, 5, {z:.1}),\n        }}\n        uniform token[] xformOpOrder = [\"xformOp:translate\"]\n    }}"
            )
            .unwrap();
        }
        usda.push_str("}\n");
        let root_path = dir.join("stress_50k.usda");
        fs::write(&root_path, usda).expect("write stress_50k.usda");
        root_path
    }

    fn build_synthetic_mesh_scene(node_count: usize) -> Scene {
        let mut scene = Scene::default();
        scene.meshes.push(Mesh {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
            ],
            indices: vec![0, 1, 2, 0, 2, 3],
        });
        for i in 0..node_count {
            scene.hierarchy.nodes.push(Node {
                parent: (i > 0).then_some(0),
                mesh: Some(0),
                transform: Transform {
                    translation: Vec3::new(i as f32 * 0.5, 0.0, 0.0),
                    rotation: Quat::IDENTITY,
                    scale: Vec3::new(1.0, 1.0, 1.0),
                },
            });
        }
        scene
    }

    fn bench_single_load(backend_kind: UsdBackendKind, path: &Path, runs: usize) {
        let opts = UsdLoadOptions {
            time_code: Some(12.0),
            ..Default::default()
        };
        let backend: Box<dyn UsdBackend> = match backend_kind {
            UsdBackendKind::PureRust => Box::new(PureRustUsdBackend::new(false)),
            UsdBackendKind::PixarNative => Box::new(PixarNativeUsdBackend::new(false)),
        };
        let mut times_ms = Vec::with_capacity(runs);
        let mut prims = 0usize;
        let mut meshes = 0usize;
        let mut tris = 0usize;
        for _ in 0..runs {
            let t0 = Instant::now();
            let scene = backend
                .load_render_scene(path, &opts)
                .expect("load_render_scene");
            times_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            prims = scene.prims.len();
            meshes = scene.meshes.len();
            tris = scene.total_triangle_count();
        }
        times_ms.sort_by(f64::total_cmp);
        let median = times_ms[times_ms.len() / 2];
        println!(
            "SINGLE backend={backend_kind:?} path={} runs={runs} median_ms={median:.2} min_ms={:.2} max_ms={:.2} prims={prims} meshes={meshes} tris={tris} peak_rss_mb={:.2}",
            path.file_name().and_then(|s| s.to_str()).unwrap_or("?"),
            times_ms[0],
            times_ms[times_ms.len() - 1],
            peak_rss_mb()
        );
    }

    fn bench_save(dir: &Path) {
        fs::create_dir_all(dir).expect("create save dir");
        let scene = build_synthetic_mesh_scene(1000);
        for ext in ["usda", "usdc", "usdz"] {
            let out = dir.join(format!("save_1k.{ext}"));
            let t0 = Instant::now();
            export_scene(&scene, &out).expect("export_scene");
            let write_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let bytes = fs::metadata(&out).expect("stat").len();
            let t1 = Instant::now();
            let snap = load_stage(&out, &UsdLoadOptions::default()).expect("reload");
            let read_ms = t1.elapsed().as_secs_f64() * 1000.0;
            println!(
                "SAVE_LOAD ext={ext} nodes={} prims={} bytes={bytes} write_ms={write_ms:.2} read_ms={read_ms:.2}",
                scene.hierarchy.nodes.len(),
                snap.prims.len()
            );
        }
    }

    fn bench_multithread(backend_kind: UsdBackendKind, path: &Path, thread_counts: &[usize]) {
        let opts = UsdLoadOptions::default();
        for &n in thread_counts {
            let t0 = Instant::now();
            thread::scope(|s| {
                for _ in 0..n {
                    s.spawn(|| {
                        let backend: Box<dyn UsdBackend> = match backend_kind {
                            UsdBackendKind::PureRust => Box::new(PureRustUsdBackend::new(false)),
                            UsdBackendKind::PixarNative => {
                                Box::new(PixarNativeUsdBackend::new(false))
                            }
                        };
                        let scene = backend.load_render_scene(path, &opts).expect("mt load");
                        assert!(!scene.prims.is_empty());
                    });
                }
            });
            let wall_ms = t0.elapsed().as_secs_f64() * 1000.0;
            println!(
                "MT backend={backend_kind:?} threads={n} wall_ms={wall_ms:.2} per_thread_avg_ms={:.2}",
                wall_ms / n as f64
            );
        }
    }

    pub fn run() {
        let mut args = std::env::args().skip(1);
        let mut mode = "all".to_owned();
        let mut custom_path: Option<PathBuf> = None;
        let mut backend_kind = UsdBackendKind::PureRust;
        let mut runs = 3usize;
        let mut stress_out: Option<PathBuf> = None;

        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--mode" => mode = args.next().expect("--mode value"),
                "--path" => custom_path = Some(PathBuf::from(args.next().expect("--path value"))),
                "--backend" => {
                    let v = args.next().expect("--backend value");
                    backend_kind = match v.as_str() {
                        "pure-rust" => UsdBackendKind::PureRust,
                        "pixar-native" => UsdBackendKind::PixarNative,
                        other => panic!("unknown backend: {other}"),
                    };
                }
                "--runs" => runs = args.next().expect("--runs value").parse().expect("runs usize"),
                "--gen-stress-dir" => {
                    stress_out = Some(PathBuf::from(args.next().expect("--gen-stress-dir value")))
                }
                other => panic!("unknown arg: {other}"),
            }
        }

        if let Some(dir) = stress_out {
            let p = build_stress_scene(&dir, 17_000);
            println!("STRESS_GENERATED {}", p.display());
            return;
        }

        if mode == "single" {
            let p = custom_path.expect("--path required for --mode single");
            bench_single_load(backend_kind, &p, runs);
            return;
        }
        if mode == "mt" {
            let p = custom_path.expect("--path required for --mode mt");
            bench_multithread(backend_kind, &p, &[1, 2, 4, 8]);
            return;
        }
        if mode == "parity" {
            let p = custom_path.expect("--path required for --mode parity");
            let opts = UsdLoadOptions {
                time_code: Some(12.0),
                ..Default::default()
            };
            let rust_s = PureRustUsdBackend::new(true)
                .load_render_scene(&p, &opts)
                .expect("pure rust load");
            let nat_s = PixarNativeUsdBackend::new(true)
                .load_render_scene(&p, &opts)
                .expect("pixar native load");
            let mut max_diff = 0.0_f64;
            for rp in &rust_s.prims {
                if let Some(np) = nat_s.prims.iter().find(|x| x.path == rp.path) {
                    for r in 0..4 {
                        for c in 0..4 {
                            max_diff = max_diff.max(
                                (rp.world_transform_f64[r][c] - np.world_transform_f64[r][c]).abs(),
                            );
                        }
                    }
                }
            }
            println!(
                "BRIDGE_PARITY path={} prims=({} vs {}) meshes=({} vs {}) tris=({} vs {}) cams=({} vs {}) lights=({} vs {}) mats=({} vs {}) skels=({} vs {}) tracks=({} vs {}) max_xform_diff={max_diff:.3e}",
                p.file_name().and_then(|s| s.to_str()).unwrap_or("?"),
                rust_s.prims.len(),
                nat_s.prims.len(),
                rust_s.meshes.len(),
                nat_s.meshes.len(),
                rust_s.total_triangle_count(),
                nat_s.total_triangle_count(),
                rust_s.cameras.len(),
                nat_s.cameras.len(),
                rust_s.lights.len(),
                nat_s.lights.len(),
                rust_s.materials.len(),
                nat_s.materials.len(),
                rust_s.skeletons.len(),
                nat_s.skeletons.len(),
                rust_s.skel_tracks.len(),
                nat_s.skel_tracks.len(),
            );
            return;
        }

        let fixtures_dir = resolve_from_manifest_or_cwd(
            NativeLib::UsdFixtures,
            Some(env!("CARGO_MANIFEST_DIR")),
        )
        .expect("resolve openusd-fixtures");
        let kitchen = fixtures_dir.join("Kitchen_set.usd");
        let kitchen_inst = fixtures_dir.join("Kitchen_set_instanced.usd");

        bench_single_load(backend_kind, &kitchen, runs);
        bench_single_load(backend_kind, &kitchen_inst, runs);

        let dir = temp_dir("all");
        let stress = build_stress_scene(&dir.join("stress"), 17_000);
        bench_single_load(backend_kind, &stress, runs);

        // Multi-frame timeSamples animation check
        let t0 = Instant::now();
        let frames = sample_world_transforms_at(
            &stress,
            &["/StressWorld/P_00000", "/StressWorld/P_08500", "/StressWorld/P_16999"],
            &[0.0, 12.0, 24.0, 36.0, 48.0],
            &UsdLoadOptions::default(),
        )
        .expect("sample 5 frames");
        println!(
            "ANIM_SAMPLE frames={} prims_per_frame={} ms={:.2}",
            frames.len(),
            frames[0].len(),
            t0.elapsed().as_secs_f64() * 1000.0
        );

        bench_save(&dir.join("save"));
        let usdz_out = dir.join("kitchen_pkg.usdz");
        let t_pkg = Instant::now();
        let skipped = package_usdz(&kitchen, &usdz_out).expect("package kitchen usdz");
        println!(
            "USDZ_PKG kitchen_bytes={} skipped={} ms={:.2}",
            fs::metadata(&usdz_out).expect("stat").len(),
            skipped.len(),
            t_pkg.elapsed().as_secs_f64() * 1000.0
        );

        bench_multithread(backend_kind, &kitchen, &[1, 2, 4, 8]);
        println!("FINAL_PEAK_RSS_MB={:.2}", peak_rss_mb());

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parse_proc_status_vm_hwm_mb_handles_valid_and_malformed_inputs() {
            let sample = "\
Name:\tusd_bench
State:\tR (running)
VmPeak:\t  524288 kB
VmSize:\t  400000 kB
VmHWM:\t  131072 kB
VmRSS:\t   98304 kB
";
            let mb = parse_proc_status_vm_hwm_mb(sample).expect("parse VmHWM");
            assert!((mb - 128.0).abs() < 1e-9, "got {mb}");

            assert_eq!(parse_proc_status_vm_hwm_mb("VmHWM:   2048  \n"), Some(2.0));
            assert_eq!(parse_proc_status_vm_hwm_mb("VmHWM:\t0 kB\n"), Some(0.0));
            assert_eq!(parse_proc_status_vm_hwm_mb("VmRSS:\t4096 kB\n"), None);
            assert_eq!(parse_proc_status_vm_hwm_mb("VmHWM:\tinvalid kB\n"), None);
            assert_eq!(parse_proc_status_vm_hwm_mb("VmHWM:\t1024 MB\n"), None);
            assert_eq!(parse_proc_status_vm_hwm_mb(""), None);
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn linux_peak_rss_mb_reads_live_proc_self_status() {
            let mb = peak_rss_mb();
            assert!(
                mb.is_finite() && mb > 0.0,
                "expected positive finite Linux peak_rss_mb from /proc/self/status VmHWM, got {mb}"
            );
        }
    }
}

fn main() {
    #[cfg(feature = "openusd")]
    app::run();
    #[cfg(not(feature = "openusd"))]
    println!("openusd feature disabled");
}
