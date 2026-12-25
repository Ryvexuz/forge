//! Renders a PBR sphere with `GpuPbrRenderer` and compares against CPU `Renderer::render_pbr`.
//!
//!   cargo run --release --example gpu_sphere
//!   cargo run --release --example gpu_sphere -- --corrupt-light

use render::{
    diff_srgb, uv_sphere_mesh, AntiAlias, Camera, Framebuffer, GpuPbrRenderer, ImageLight, Mat4,
    PbrLight, PbrMaterial, PbrObject, PbrScene, Renderer, Vec3,
};
use std::env;
use std::process;

fn main() {
    let mut corrupt_light = false;
    for arg in env::args().skip(1) {
        match arg.as_str() {
            "--corrupt-light" => corrupt_light = true,
            other => {
                eprintln!("gpu_sphere: unknown argument {other}");
                process::exit(2);
            }
        }
    }

    let width = 256u32;
    let height = 256u32;
    let sphere = uv_sphere_mesh(48, 64).expect("sphere mesh");
    let material = PbrMaterial::metal([210, 170, 90], 0.28);

    let cam = Camera {
        position: Vec3::new(0.0, 0.0, 3.2),
        yaw: 0.0,
        pitch: 0.0,
        fov_y: 40f32.to_radians(),
        aspect: width as f32 / height as f32,
        near: 0.1,
        far: 50.0,
        move_speed: 1.0,
        turn_speed: 1.0,
    };

    let objects = [PbrObject {
        mesh: &sphere,
        model: Mat4::IDENTITY,
        material,
        casts_shadow: false,
    }];
    let light_cpu = PbrLight {
        to_light: Vec3::new(0.45, 0.70, 0.80).normalize_recip(),
        color: [3.2, 3.0, 2.8],
    };
    let light_gpu = if corrupt_light {
        PbrLight {
            to_light: -light_cpu.to_light,
            color: [0.0, 0.0, 0.0],
        }
    } else {
        light_cpu
    };

    let image = ImageLight::procedural();
    let cpu_scene = PbrScene {
        objects: &objects,
        light: light_cpu,
        shadow: None,
        pcf_radius: 0,
        image: image.clone(),
        background_srgb: 0x0018_202C,
        exposure: 1.0,
        aa: AntiAlias::None,
    };
    let gpu_scene = PbrScene {
        objects: &objects,
        light: light_gpu,
        shadow: None,
        pcf_radius: 0,
        image,
        background_srgb: 0x0018_202C,
        exposure: 1.0,
        aa: AntiAlias::None,
    };

    let mut cpu_fb = Framebuffer::new(width as usize, height as usize).expect("cpu fb");
    Renderer::new()
        .render_pbr(&mut cpu_fb, &cam, &cpu_scene)
        .expect("cpu render_pbr");

    let gpu = GpuPbrRenderer::new().expect("GpuPbrRenderer::new");
    gpu::require_named_adapter(gpu.adapter_summary()).expect("the adapter named in WGPU_ADAPTER_NAME");
    let gpu_fb_1 = gpu
        .render_pbr(&gpu_scene, &cam, width, height)
        .expect("gpu render_pbr 1");
    let gpu_fb_2 = gpu
        .render_pbr(&gpu_scene, &cam, width, height)
        .expect("gpu render_pbr 2");

    let repeat_diff = diff_srgb(gpu_fb_1.pixels(), gpu_fb_2.pixels(), width as usize, height as usize)
        .expect("repeat diff_srgb");
    if repeat_diff.max != 0 {
        eprintln!("gpu_sphere: non-deterministic GPU render (max={})", repeat_diff.max);
        process::exit(1);
    }

    let diff = diff_srgb(cpu_fb.pixels(), gpu_fb_1.pixels(), width as usize, height as usize)
        .expect("diff_srgb");
    if diff.mean > 2.0 || diff.p99 > 16.0 {
        eprintln!(
            "gpu_sphere: GPU vs CPU mismatch mean={:.4} p99={:.4} max={} backend={}",
            diff.mean,
            diff.p99,
            diff.max,
            gpu.adapter_summary()
        );
        process::exit(1);
    }

    println!(
        "gpu_sphere: ok mean={:.4} p99={:.4} max={} backend={}",
        diff.mean,
        diff.p99,
        diff.max,
        gpu.adapter_summary()
    );
}
