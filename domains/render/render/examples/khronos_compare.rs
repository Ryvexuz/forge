//! Compares `GpuPbrRenderer::render_pbr` against CPU `Renderer::render_pbr` on both committed
//! official Khronos sample assets (`Box.glb` and `MetalRoughSpheres.glb`).
//!
//!   cargo run --release --example khronos_compare
//!   cargo run --release --example khronos_compare -- --inject-fault

use render::{
    diff_srgb, load_gltf, AntiAlias, Camera, Framebuffer, GltfPrimitive, GpuPbrRenderer,
    ImageLight, PbrLight, PbrObject, PbrScene, Renderer, Vec3,
};
use std::env;
use std::path::PathBuf;
use std::process;

fn khronos_fixture(parts: &[&str]) -> Vec<u8> {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("khronos");
    for p in parts {
        path.push(p);
    }
    std::fs::read(&path).unwrap_or_else(|e| panic!("missing {}: {e}", path.display()))
}

fn world_bounds(prims: &[GltfPrimitive]) -> (Vec3, Vec3) {
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for prim in prims {
        for &p in &prim.mesh.positions {
            let w = prim.model.transform_point3(p);
            let c = [w.x, w.y, w.z];
            for k in 0..3 {
                lo[k] = lo[k].min(c[k]);
                hi[k] = hi[k].max(c[k]);
            }
        }
    }
    (Vec3::new(lo[0], lo[1], lo[2]), Vec3::new(hi[0], hi[1], hi[2]))
}

fn camera_for_bounds(lo: Vec3, hi: Vec3, aspect: f32) -> Camera {
    let center = (lo + hi) * 0.5;
    let half = (hi - lo) * 0.5;
    let fov_y = 40f32.to_radians();
    let tan_half = (fov_y * 0.5).tan();
    let span = half.y.max(half.x / aspect);
    let dist = half.z + (span / tan_half) * 1.25;
    Camera {
        position: Vec3::new(center.x, center.y, center.z + dist),
        yaw: 0.0,
        pitch: 0.0,
        fov_y,
        aspect,
        near: (dist * 0.05).max(0.05),
        far: dist * 10.0,
        move_speed: 1.0,
        turn_speed: 1.0,
    }
}

fn compare_model(
    gpu: &GpuPbrRenderer,
    name: &str,
    prims: &[GltfPrimitive],
    width: u32,
    height: u32,
    camera: &Camera,
    inject_fault: bool,
) -> (f64, f64) {
    let cpu_objects: Vec<PbrObject> = prims
        .iter()
        .map(|p| PbrObject {
            mesh: &p.mesh,
            model: p.model,
            material: p.material.clone(),
            casts_shadow: false,
        })
        .collect();
    let gpu_objects: Vec<PbrObject> = prims
        .iter()
        .map(|p| {
            let mut mat = p.material.clone();
            if inject_fault {
                mat.base_color = [0.0, 0.0, 0.0];
                mat.metallic = 0.0;
            }
            PbrObject {
                mesh: &p.mesh,
                model: p.model,
                material: mat,
                casts_shadow: false,
            }
        })
        .collect();

    let ref_light = PbrLight {
        to_light: Vec3::new(0.35, 0.55, 0.85).normalize_recip(),
        color: [3.2, 3.1, 3.0],
    };
    let gpu_light = if inject_fault {
        PbrLight {
            to_light: -ref_light.to_light,
            color: [0.0, 0.0, 0.0],
        }
    } else {
        ref_light
    };

    let image = ImageLight::procedural();
    let cpu_scene = PbrScene {
        objects: &cpu_objects,
        light: ref_light,
        shadow: None,
        pcf_radius: 0,
        image: image.clone(),
        background_srgb: 0x0020_2430,
        exposure: 1.0,
        aa: AntiAlias::None,
    };
    let gpu_scene = PbrScene {
        objects: &gpu_objects,
        light: gpu_light,
        shadow: None,
        pcf_radius: 0,
        image,
        background_srgb: 0x0020_2430,
        exposure: 1.0,
        aa: AntiAlias::None,
    };

    let mut cpu_fb = Framebuffer::new(width as usize, height as usize).expect("cpu fb");
    Renderer::new()
        .render_pbr(&mut cpu_fb, camera, &cpu_scene)
        .expect("cpu render_pbr");

    let gpu_fb_1 = gpu
        .render_pbr(&gpu_scene, camera, width, height)
        .expect("gpu render_pbr 1");
    let gpu_fb_2 = gpu
        .render_pbr(&gpu_scene, camera, width, height)
        .expect("gpu render_pbr 2");

    let repeat = diff_srgb(
        gpu_fb_1.pixels(),
        gpu_fb_2.pixels(),
        width as usize,
        height as usize,
    )
    .expect("repeat diff");
    if repeat.max != 0 {
        eprintln!("khronos_compare: {name} GPU render not deterministic (max={})", repeat.max);
        process::exit(1);
    }

    let diff = diff_srgb(
        cpu_fb.pixels(),
        gpu_fb_1.pixels(),
        width as usize,
        height as usize,
    )
    .expect("cpu vs gpu diff");
    if diff.mean > 2.0 || diff.p99 > 16.0 {
        eprintln!(
            "khronos_compare: {name} mismatch mean={:.4} p99={:.4} max={} backend={}",
            diff.mean,
            diff.p99,
            diff.max,
            gpu.adapter_summary()
        );
        process::exit(1);
    }

    (diff.mean, diff.p99)
}

fn main() {
    let mut inject_fault = false;
    for arg in env::args().skip(1) {
        match arg.as_str() {
            "--inject-fault" => inject_fault = true,
            other => {
                eprintln!("khronos_compare: unknown argument {other}");
                process::exit(2);
            }
        }
    }

    let gpu = GpuPbrRenderer::new().expect("GpuPbrRenderer::new");
    gpu::require_named_adapter(gpu.adapter_summary()).expect("the adapter named in WGPU_ADAPTER_NAME");

    let box_prims = load_gltf(&khronos_fixture(&["Box", "Box.glb"])).expect("Box.glb");
    let box_cam = Camera {
        position: Vec3::new(0.0, 0.0, 2.0),
        yaw: 0.0,
        pitch: 0.0,
        fov_y: 40f32.to_radians(),
        aspect: 1.0,
        near: 0.05,
        far: 20.0,
        move_speed: 1.0,
        turn_speed: 1.0,
    };
    let (box_mean, box_p99) = compare_model(&gpu, "Box", &box_prims, 128, 128, &box_cam, inject_fault);

    let spheres_prims = load_gltf(&khronos_fixture(&["MetalRoughSpheres", "MetalRoughSpheres.glb"]))
        .expect("MetalRoughSpheres.glb");
    let (lo, hi) = world_bounds(&spheres_prims);
    let spheres_cam = camera_for_bounds(lo, hi, 1.0);
    let (spheres_mean, spheres_p99) =
        compare_model(&gpu, "MetalRoughSpheres", &spheres_prims, 256, 256, &spheres_cam, inject_fault);

    println!(
        "khronos_compare: ok models=2 box_mean={box_mean:.4} box_p99={box_p99:.4} spheres_mean={spheres_mean:.4} spheres_p99={spheres_p99:.4} backend={}",
        gpu.adapter_summary()
    );
}
