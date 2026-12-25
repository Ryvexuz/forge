//! With the Khronos validation layer installed, run
//! `VK_KHRONOS_VALIDATION_VALIDATE_SYNC=1 cargo run -p gpu --example mixed_geometry`.
//! The default requires hardware ray query. `--compute-only` also works on software Vulkan.
use gpu::{BackendKind, compute_rt::*, reference::fnv1a64};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static ERRORS: AtomicUsize = AtomicUsize::new(0);
static SYNC_VALIDATION: AtomicBool = AtomicBool::new(false);

struct GpuLogger;
impl log::Log for GpuLogger {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, r: &log::Record<'_>) {
        // Vulkan calls this over FFI, so fail after polling and dropping the device.
        if r.level() == log::Level::Error {
            ERRORS.fetch_add(1, Ordering::Relaxed);
        }
        if r.level() <= log::Level::Warn {
            eprintln!("[{} {}] {}", r.level(), r.target(), r.args());
        } else if r.target().starts_with("wgpu_hal::vulkan")
            && r.args().to_string().contains("SYNCHRONIZATION_VALIDATION")
        {
            SYNC_VALIDATION.store(true, Ordering::Relaxed);
            println!("{}", r.args());
        }
    }
    fn flush(&self) {}
}

fn quad(s: &mut RtScene, x: f32, mat: u32) {
    s.add_quad(
        [x - 0.6, -0.7, 0.],
        [x + 0.6, -0.7, 0.],
        [x + 0.6, 0.7, 0.],
        [x - 0.6, 0.7, 0.],
        mat,
    );
}
fn scene(mode: &str) -> RtScene {
    let mut s = RtScene::new();
    for emission in [[1., 0., 0.], [0., 1., 0.]] {
        s.add_material(GpuRtMaterial {
            material_type: MAT_EMISSIVE,
            emission,
            ..Default::default()
        });
    }
    if mode == "flat" {
        quad(&mut s, -1., 1);
        quad(&mut s, 1., 0);
        return s;
    }
    if matches!(mode, "instances" | "updated") {
        // Distinct local origins and materials exercise BLAS selection,
        // the instance custom index and the second prototype's offset.
        let (green_x, red_x) = if mode == "updated" {
            (1., -1.)
        } else {
            (-1., 1.)
        };
        for (origin, material, x) in [(0., 1, green_x), (1., 0, red_x)] {
            let mut proto = RtScene::new();
            quad(&mut proto, origin, material);
            let mut inst = RtInstance::identity(s.add_prototype(&proto.triangles));
            inst.transform[3] = x - origin;
            s.add_instance(inst);
        }
        return s;
    }
    let mut proto = RtScene::new();
    quad(&mut proto, 0., 0);
    let id = s.add_prototype(&proto.triangles);
    let mut inst = RtInstance::identity(id);
    inst.transform[3] = -1.;
    inst.material_id = 1;
    if mode == "first" {
        quad(&mut s, 1., 0);
    }
    s.add_instance(inst);
    if mode == "last" {
        quad(&mut s, 1., 0);
    }
    s
}
fn main() {
    let compute_only = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [flag] if flag == "--compute-only" => true,
        _ => panic!("usage: mixed_geometry [--compute-only]"),
    };
    // SAFETY: single-threaded startup, before constructing the Vulkan instance.
    unsafe {
        std::env::set_var("WGPU_VALIDATION", "1");
        // wgpu also gates VK_EXT_debug_utils on DEBUG. Without its callback
        // GpuLogger cannot verify synchronization validation or count errors.
        std::env::set_var("WGPU_DEBUG", "1");
        std::env::set_var("VK_LAYER_MESSAGE_ID_FILTER", "");
    }
    log::set_logger(&GpuLogger).unwrap();
    // wgpu passes the layer's information messages, which confirm what it checks, on as debug ones.
    log::set_max_level(log::LevelFilter::Debug);
    let mut pt = GpuPathTracer::with_backend(BackendKind::Vulkan).unwrap();
    let info = pt.context().adapter.get_info();
    gpu::require_named_adapter(&info.name).unwrap();
    println!(
        "adapter={:?} backend={:?} software_fallback={} driver={} version={}",
        info.name,
        info.backend,
        pt.is_software_fallback(),
        info.driver,
        info.driver_info
    );
    assert_eq!(pt.backend(), BackendKind::Vulkan);
    if !compute_only {
        assert!(
            !pt.is_software_fallback() && pt.supports_hardware_ray_query(),
            "hardware qualification requires a hardware Vulkan ray-query adapter, got {}",
            info.name
        );
    }
    let cam = RtCamera::look_at(
        [0., 0., 3.],
        [0.; 3],
        [0., 1., 0.],
        40f32.to_radians(),
        0.,
        3.,
    );
    let env = RtEnvironment::default();
    let params = RtRenderParams {
        width: 64,
        height: 32,
        samples_per_dispatch: 4,
        max_bounces: 2,
        ..Default::default()
    };
    let mut flat = Vec::new();
    let mut swapped = Vec::new();
    let methods: &[&str] = if compute_only {
        &["cpu", "compute"]
    } else {
        &["cpu", "compute", "hardware"]
    };
    for &method in methods {
        for layout in ["flat", "first", "last", "instances", "updated"] {
            let mut s = scene(layout);
            let updated = layout == "updated";
            let instanced = layout == "instances" || updated;
            let result = if method == "cpu" {
                cpu_trace_scene(&mut s, &cam, &env, None, &params).unwrap()
            } else {
                let backend = if method == "hardware" {
                    RayTracingBackend::HardwareRayQuery
                } else {
                    RayTracingBackend::ComputeBvh
                };
                pt.set_rt_backend(backend).unwrap();
                // Keep the two BLASes from "instances" and move both emitters.
                // CPU and ComputeBvh render the same edit from scratch.
                let update_tlas = method == "hardware" && updated;
                if update_tlas {
                    pt.update_tlas_instances(&s.instances).unwrap();
                } else {
                    pt.upload_scene(&mut s).unwrap();
                }
                let stats = pt.last_accel_build_stats().unwrap();
                assert_eq!(stats.tri_count, 4);
                assert_eq!(stats.backend, backend);
                let expected = match (backend, instanced) {
                    (RayTracingBackend::HardwareRayQuery, true) => (2, 2),
                    (RayTracingBackend::HardwareRayQuery, false) => (1, 1),
                    _ => (0, 0),
                };
                assert_eq!((stats.blas_count, stats.instance_count), expected);
                if update_tlas {
                    assert_eq!(stats.blas_build_ms, 0.0);
                } else if layout != "flat" && !instanced {
                    assert!(pt.update_tlas_instances(&s.instances).is_err());
                }
                let result = pt.render(&cam, &env, &params).unwrap();
                assert_eq!(result.active_backend, backend);
                result
            };
            // The only surfaces are emitters, so each sample ends on its first ray.
            assert_eq!(result.total_rays, 64 * 32 * 4, "{method} {layout}");
            let image = result.hdr_rgba32f.unwrap();
            let bytes: &[u8] = bytemuck::cast_slice(&image);
            println!(
                "{method} {layout} hdr_fnv1a64={:016x} left={:?} right={:?} gap={:?}",
                fnv1a64(bytes),
                image[16 * 64 + 17],
                image[16 * 64 + 46],
                image[16 * 64 + 32]
            );
            let (green, red) = if updated { (46, 17) } else { (17, 46) };
            for (x, expected) in [
                (green, [0., 1., 0.]),
                (red, [1., 0., 0.]),
                (32, [0., 0., 0.]),
            ] {
                assert_eq!(image[16 * 64 + x][..3], expected);
            }
            if method == "cpu" && layout == "flat" {
                flat = image;
                // The two quads have identical world-space footprints after
                // the edit, with red and green exchanged at every sample.
                swapped = flat.clone();
                for pixel in &mut swapped {
                    pixel.swap(0, 1);
                }
            } else {
                let expected = if updated { &swapped } else { &flat };
                assert!(
                    bytes == bytemuck::cast_slice(expected),
                    "{method} {layout} differs from flat CPU HDR"
                );
            }
        }
    }
    drop(pt);
    assert_eq!(
        ERRORS.load(Ordering::Relaxed),
        0,
        "Vulkan/wgpu error log records"
    );
    assert!(
        SYNC_VALIDATION.load(Ordering::Relaxed),
        "Khronos synchronization validation was not confirmed"
    );
}
