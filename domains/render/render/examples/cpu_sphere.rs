//! Renders a unit sphere with CPU `Renderer::render_pbr` and verifies interior pixels against
//! analytic ray-sphere PBR shading.
//!
//!   cargo run --release --example cpu_sphere
//!   cargo run --release --example cpu_sphere -- --corrupt-light

use render::color::encode_srgb;
use render::pbr::shade;
use render::{
    uv_sphere_mesh, AntiAlias, Camera, Framebuffer, ImageLight, Mat4, PbrLight, PbrMaterial,
    PbrObject, PbrScene, Renderer, Vec3,
};
use std::env;
use std::process;

fn main() {
    let mut corrupt_light = false;
    for arg in env::args().skip(1) {
        match arg.as_str() {
            "--corrupt-light" => corrupt_light = true,
            other => {
                eprintln!("cpu_sphere: unknown argument {other}");
                process::exit(2);
            }
        }
    }

    let width = 128usize;
    let height = 128usize;
    let sphere = uv_sphere_mesh(48, 64).expect("sphere mesh");
    let material = PbrMaterial::dielectric([200, 120, 80], 0.35);

    let ref_light = PbrLight {
        to_light: Vec3::new(0.45, 0.70, 0.80).normalize_recip(),
        color: [3.2, 3.0, 2.8],
    };
    let render_light = if corrupt_light {
        PbrLight {
            to_light: -ref_light.to_light,
            color: [0.0, 0.0, 0.0],
        }
    } else {
        ref_light
    };

    let image = ImageLight::procedural();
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
        material: material.clone(),
        casts_shadow: false,
    }];
    let scene = PbrScene {
        objects: &objects,
        light: render_light,
        shadow: None,
        pcf_radius: 0,
        image: image.clone(),
        background_srgb: 0x0018_202C,
        exposure: 1.0,
        aa: AntiAlias::None,
    };

    let mut fb = Framebuffer::new(width, height).expect("framebuffer");
    Renderer::new()
        .render_pbr(&mut fb, &cam, &scene)
        .expect("render_pbr");

    let fwd = cam.forward();
    let right = fwd.cross(Vec3::new(0.0, 1.0, 0.0)).normalize_recip();
    let up = right.cross(fwd);
    let tan_half = (cam.fov_y * 0.5).tan();

    let mut checked = 0usize;
    let mut max_err = 0u32;
    let pixels = fb.pixels();
    for y in 0..height {
        for x in 0..width {
            let nx = (x as f32 / width as f32) * 2.0 - 1.0;
            let ny = 1.0 - (y as f32 / height as f32) * 2.0;
            let dir = (right * (nx * cam.aspect * tan_half) + up * (ny * tan_half) + fwd).normalize_recip();
            let b = cam.position.dot(dir);
            let c = cam.position.dot(cam.position) - 1.0;
            let disc = b * b - c;
            if disc <= 0.08 {
                continue;
            }
            let t = -b - disc.sqrt();
            if t <= cam.near || t >= cam.far {
                continue;
            }
            let hit = cam.position + dir * t;
            let n = hit.normalize_recip();
            let v = (cam.position - hit).normalize_recip();
            let expected = encode_srgb(
                shade(n, v, [0.0, 0.0], &material, &ref_light, 1.0, &image),
                scene.exposure,
            );
            let got = pixels[y * width + x];
            for shift in [16, 8, 0] {
                let ec = (expected >> shift) & 255;
                let gc = (got >> shift) & 255;
                max_err = max_err.max(ec.abs_diff(gc));
            }
            checked += 1;
        }
    }

    assert!(checked > 1000, "expected >1000 interior pixels, got {checked}");
    const MAX_ALLOWED_ERR: u32 = 8;
    if max_err > MAX_ALLOWED_ERR {
        eprintln!("cpu_sphere: error {max_err} exceeds tolerance {MAX_ALLOWED_ERR}");
        process::exit(1);
    }
    println!("cpu_sphere: ok max_err={max_err}");
}
