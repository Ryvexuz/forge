//! `RayQueryService` hardware picking and TLAS transform updates under the Khronos validation
//! layer (`vkval`) with synchronization validation on: picks must be right and the TLAS
//! build/update must raise zero `SYNC-HAZARD` (or any other Vulkan/wgpu error) records.
//!
//! The layer is found at `$BROADSWORD_SDK_PREFIX/tools/vkval/root` (default
//! `~/.local/share/broadsword-sdk`), or at `FORGE_VKVAL_ROOT`. This file is its own test binary
//! so the validated Vulkan instance is the only one in the process.
#![cfg(target_os = "linux")]

use gpu::BackendKind;
use gpu::ray_query::{RayQueryHit, RayQueryInput, RayQueryInstance, RayQueryService};
use gpu::rt_types::{RayTracingBackend, RtScene};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static ERRORS: AtomicUsize = AtomicUsize::new(0);
static SYNC_HAZARDS: AtomicUsize = AtomicUsize::new(0);
static SYNC_VALIDATION: AtomicBool = AtomicBool::new(false);
static FIRST_ERRORS: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct ValidationLogger;
impl log::Log for ValidationLogger {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, r: &log::Record<'_>) {
        let msg = r.args().to_string();
        if msg.contains("SYNC-HAZARD") {
            SYNC_HAZARDS.fetch_add(1, Ordering::Relaxed);
        }
        if r.level() == log::Level::Error {
            ERRORS.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut first) = FIRST_ERRORS.lock()
                && first.len() < 8
            {
                first.push(msg.clone());
            }
        }
        if r.target().starts_with("wgpu_hal::vulkan") && msg.contains("SYNCHRONIZATION_VALIDATION")
        {
            SYNC_VALIDATION.store(true, Ordering::Relaxed);
        }
        if r.level() <= log::Level::Warn {
            eprintln!("[{} {}] {msg}", r.level(), r.target());
        }
    }
    fn flush(&self) {}
}

fn vkval_layer_dir() -> Option<PathBuf> {
    let root = match std::env::var_os("FORGE_VKVAL_ROOT").filter(|v| !v.is_empty()) {
        Some(root) => PathBuf::from(root),
        None => {
            let prefix = std::env::var_os("BROADSWORD_SDK_PREFIX")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME")
                        .map(|h| PathBuf::from(h).join(".local/share/broadsword-sdk"))
                })?;
            prefix.join("tools/vkval/root")
        }
    };
    let dir = root.join("usr/share/vulkan/explicit_layer.d");
    dir.join("VkLayer_khronos_validation.json")
        .is_file()
        .then_some(dir)
}

/// A unit quad in the z = 0 plane centred on the origin, facing +z.
fn unit_quad() -> Vec<gpu::rt_types::GpuRtTriangle> {
    let mut s = RtScene::new();
    s.add_material(gpu::rt_types::GpuRtMaterial::diffuse([1.0; 3]));
    s.add_quad(
        [-0.5, -0.5, 0.0],
        [0.5, -0.5, 0.0],
        [0.5, 0.5, 0.0],
        [-0.5, 0.5, 0.0],
        0,
    );
    s.triangles
}

fn placed(mesh_id: u32, x: f32, z: f32, custom_index: u32, mask: u8) -> RayQueryInstance {
    RayQueryInstance {
        mesh_id,
        transform: [1.0, 0.0, 0.0, x, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, z],
        custom_index,
        mask,
    }
}

/// One straight-down (-z) pick ray at each x.
fn pick_rays(xs: &[f32]) -> Vec<RayQueryInput> {
    xs.iter()
        .map(|&x| RayQueryInput {
            origin: [x, 0.0, 5.0],
            t_min: 1e-4,
            dir: [0.0, 0.0, -1.0],
            t_max: 100.0,
        })
        .collect()
}

fn picks(svc: &mut RayQueryService, xs: &[f32]) -> Vec<RayQueryHit> {
    let out = svc
        .batch_closest_hit(&pick_rays(xs))
        .expect("batch_closest_hit");
    assert_eq!(out.active_backend, RayTracingBackend::HardwareRayQuery);
    out.results
}

fn assert_pick(hit: &RayQueryHit, custom_index: u32, t: f32, what: &str) {
    assert_eq!(hit.hit, 1, "{what}: expected a hit, got {hit:?}");
    assert_eq!(
        hit.instance_index, custom_index,
        "{what}: wrong instance picked: {hit:?}"
    );
    assert!((hit.t - t).abs() < 1e-3, "{what}: t={} expected {t}", hit.t);
}

fn assert_miss(hit: &RayQueryHit, what: &str) {
    assert_eq!(hit.hit, 0, "{what}: expected a miss, got {hit:?}");
}

#[test]
fn ray_query_picking_and_tlas_updates_are_sync_hazard_free_under_vkval() {
    let Some(layer_dir) = vkval_layer_dir() else {
        eprintln!(
            "SKIP: Khronos validation layer (vkval) not installed; expected \
             tools/vkval/root/usr/share/vulkan/explicit_layer.d under BROADSWORD_SDK_PREFIX \
             (default ~/.local/share/broadsword-sdk) or FORGE_VKVAL_ROOT"
        );
        return;
    };
    let add_path = match std::env::var_os("VK_ADD_LAYER_PATH").filter(|v| !v.is_empty()) {
        Some(existing) => {
            let mut joined = layer_dir.clone().into_os_string();
            joined.push(":");
            joined.push(existing);
            joined
        }
        None => layer_dir.clone().into_os_string(),
    };
    // SAFETY: the only test in this binary sets the environment before any wgpu/Vulkan instance
    // exists and before spawning threads of its own.
    unsafe {
        std::env::set_var("VK_ADD_LAYER_PATH", add_path);
        std::env::set_var("VK_INSTANCE_LAYERS", "VK_LAYER_KHRONOS_validation");
        std::env::set_var("VK_KHRONOS_VALIDATION_VALIDATE_SYNC", "1");
        std::env::set_var("WGPU_VALIDATION", "1");
        // wgpu gates VK_EXT_debug_utils (the layer's message callback) on DEBUG.
        std::env::set_var("WGPU_DEBUG", "1");
        // An ambient message filter could hide the very SYNC-HAZARD reports this test counts.
        std::env::set_var("VK_LAYER_MESSAGE_ID_FILTER", "");
    }
    log::set_logger(&ValidationLogger).expect("set logger");
    // wgpu passes the layer's information messages, which confirm what it checks, on as debug ones.
    log::set_max_level(log::LevelFilter::Debug);

    let mut svc = {
        let probe = RayQueryService::with_backend(BackendKind::Vulkan, RayTracingBackend::Auto)
            .expect("Vulkan RayQueryService");
        if !probe.supports_hardware_ray_query() {
            eprintln!(
                "SKIP: Vulkan adapter {:?} has no hardware ray query; the TLAS sync fix only \
                 applies to the hardware path",
                probe.adapter_name()
            );
            return;
        }
        drop(probe);
        RayQueryService::with_backend(BackendKind::Vulkan, RayTracingBackend::HardwareRayQuery)
            .expect("hardware Vulkan RayQueryService")
    };
    assert_eq!(svc.active_rt_backend(), RayTracingBackend::HardwareRayQuery);
    eprintln!("adapter: {}", svc.adapter_name());

    // Two prototypes so BLAS selection matters; quad 0 at z=0 (t=5), quad 1 at z=1 (t=4).
    let meshes = [unit_quad(), unit_quad()];
    let xs = [-2.0, 0.0, 2.0];
    let stats = svc
        .upload_meshes_and_instances(
            &meshes,
            &[
                placed(0, -2.0, 0.0, 10, 0xFF),
                placed(1, 2.0, 1.0, 20, 0xFF),
            ],
        )
        .expect("rq-tlas-build");
    assert_eq!((stats.blas_count, stats.instance_count), (2, 2));
    let hits = picks(&mut svc, &xs);
    assert_pick(&hits[0], 10, 5.0, "build: left");
    assert_miss(&hits[1], "build: gap");
    assert_pick(&hits[2], 20, 4.0, "build: right");

    // Swap sides and lift instance 10: picks must follow the updated transforms.
    svc.update_tlas_instances(&[
        placed(0, 2.0, 2.0, 10, 0xFF),
        placed(1, -2.0, 1.0, 20, 0xFF),
    ])
    .expect("rq-tlas-update");
    let hits = picks(&mut svc, &xs);
    assert_pick(&hits[0], 20, 4.0, "update: left");
    assert_miss(&hits[1], "update: gap");
    assert_pick(&hits[2], 10, 3.0, "update: right");

    // Fewer instances than the TLAS capacity, a third custom index and a moved centre pick.
    svc.update_tlas_instances(&[placed(1, 0.0, 0.5, 0x00AB_CDEF, 0xFF)])
        .expect("rq-tlas-update shrink");
    let hits = picks(&mut svc, &xs);
    assert_miss(&hits[0], "shrink: left");
    assert_pick(&hits[1], 0x00AB_CDEF, 4.5, "shrink: centre");
    assert_miss(&hits[2], "shrink: right");

    // Repeated updates back to back (each one rewrites the instance records).
    for step in 0..4 {
        let x = if step % 2 == 0 { -2.0 } else { 2.0 };
        svc.update_tlas_instances(&[placed(0, x, 0.0, 30 + step, 0xFF)])
            .expect("rq-tlas-update loop");
        let hits = picks(&mut svc, &[x]);
        assert_pick(&hits[0], 30 + step, 5.0, "loop");
    }

    drop(svc);
    let first = FIRST_ERRORS.lock().unwrap().clone();
    assert!(
        SYNC_VALIDATION.load(Ordering::Relaxed),
        "Khronos synchronization validation was not confirmed active (is vkval loading?)"
    );
    assert_eq!(
        SYNC_HAZARDS.load(Ordering::Relaxed),
        0,
        "SYNC-HAZARD records from the ray-query TLAS path: {first:#?}"
    );
    assert_eq!(
        ERRORS.load(Ordering::Relaxed),
        0,
        "Vulkan/wgpu error log records: {first:#?}"
    );
}
