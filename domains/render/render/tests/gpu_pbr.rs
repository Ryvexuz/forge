//! Integration tests for `GpuPbrRenderer` against the CPU `Renderer::render_pbr` reference.

use render::{
    diff_srgb, load_gltf, resolve_display, uv_sphere_mesh, AntiAlias, Camera, Framebuffer,
    GltfPrimitive, GpuPbrRenderer, ImageLight, Mat4, PbrLight, PbrMaterial, PbrObject, PbrScene,
    Renderer, ToneMap, Vec3,
};
use std::path::PathBuf;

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

#[test]
fn gpu_sphere_matches_cpu_within_tolerance() {
    let gpu = GpuPbrRenderer::new().expect("GpuPbrRenderer::new");
    let width = 128u32;
    let height = 128u32;
    let sphere = uv_sphere_mesh(36, 48).expect("sphere mesh");
    let material = PbrMaterial::dielectric([200, 120, 80], 0.35);
    let cam = Camera {
        position: Vec3::new(0.0, 0.0, 3.2),
        yaw: 0.0,
        pitch: 0.0,
        fov_y: 40f32.to_radians(),
        aspect: 1.0,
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
    let scene = PbrScene {
        objects: &objects,
        light: PbrLight {
            to_light: Vec3::new(0.45, 0.70, 0.80).normalize_recip(),
            color: [3.2, 3.0, 2.8],
        },
        shadow: None,
        pcf_radius: 0,
        image: ImageLight::procedural(),
        background_srgb: 0x0018_202C,
        exposure: 1.0,
        aa: AntiAlias::None,
    };

    let mut cpu_fb = Framebuffer::new(width as usize, height as usize).unwrap();
    Renderer::new()
        .render_pbr(&mut cpu_fb, &cam, &scene)
        .unwrap();
    let gpu_fb = gpu.render_pbr(&scene, &cam, width, height).unwrap();

    let diff = diff_srgb(cpu_fb.pixels(), gpu_fb.pixels(), width as usize, height as usize).unwrap();
    assert!(
        diff.mean <= 2.0 && diff.p99 <= 16.0,
        "GPU sphere diverged from CPU: {diff:?} (backend={})",
        gpu.adapter_summary()
    );

    // Also verify HDR path matches sRGB output via resolve_display.
    let gpu_hdr = gpu.render_pbr_hdr(&scene, &cam, width, height).unwrap();
    let resolved = resolve_display(
        &gpu_hdr,
        scene.exposure,
        ToneMap::KhronosNeutral,
        scene.background_srgb,
    )
    .unwrap();
    let hdr_diff = diff_srgb(
        gpu_fb.pixels(),
        resolved.pixels(),
        width as usize,
        height as usize,
    )
    .unwrap();
    assert!(
        hdr_diff.max <= 1,
        "HDR resolve diverged from render_pbr: {hdr_diff:?}"
    );
}

#[test]
fn gpu_khronos_box_and_spheres_match_cpu_within_tolerance() {
    let gpu = GpuPbrRenderer::new().expect("GpuPbrRenderer::new");
    let light = PbrLight {
        to_light: Vec3::new(0.35, 0.55, 0.85).normalize_recip(),
        color: [3.2, 3.1, 3.0],
    };
    let image = ImageLight::procedural();

    // 1. Khronos Box.glb
    let box_prims = load_gltf(&khronos_fixture(&["Box", "Box.glb"])).expect("Box.glb");
    let box_objects: Vec<PbrObject> = box_prims
        .iter()
        .map(|p| PbrObject {
            mesh: &p.mesh,
            model: p.model,
            material: p.material.clone(),
            casts_shadow: false,
        })
        .collect();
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
    let box_scene = PbrScene {
        objects: &box_objects,
        light,
        shadow: None,
        pcf_radius: 0,
        image: image.clone(),
        background_srgb: 0x0020_2430,
        exposure: 1.0,
        aa: AntiAlias::None,
    };
    let mut cpu_box = Framebuffer::new(128, 128).unwrap();
    Renderer::new()
        .render_pbr(&mut cpu_box, &box_cam, &box_scene)
        .unwrap();
    let gpu_box = gpu.render_pbr(&box_scene, &box_cam, 128, 128).unwrap();
    let box_diff = diff_srgb(cpu_box.pixels(), gpu_box.pixels(), 128, 128).unwrap();
    assert!(
        box_diff.mean <= 2.0 && box_diff.p99 <= 16.0,
        "Khronos Box GPU vs CPU mismatch: {box_diff:?} (backend={})",
        gpu.adapter_summary()
    );

    // 2. Khronos MetalRoughSpheres.glb
    let spheres_prims =
        load_gltf(&khronos_fixture(&["MetalRoughSpheres", "MetalRoughSpheres.glb"]))
            .expect("MetalRoughSpheres.glb");
    let spheres_objects: Vec<PbrObject> = spheres_prims
        .iter()
        .map(|p| PbrObject {
            mesh: &p.mesh,
            model: p.model,
            material: p.material.clone(),
            casts_shadow: false,
        })
        .collect();
    let (lo, hi) = world_bounds(&spheres_prims);
    let spheres_cam = camera_for_bounds(lo, hi, 1.0);
    let spheres_scene = PbrScene {
        objects: &spheres_objects,
        light,
        shadow: None,
        pcf_radius: 0,
        image,
        background_srgb: 0x0020_2430,
        exposure: 1.0,
        aa: AntiAlias::None,
    };
    let mut cpu_spheres = Framebuffer::new(256, 256).unwrap();
    Renderer::new()
        .render_pbr(&mut cpu_spheres, &spheres_cam, &spheres_scene)
        .unwrap();
    let gpu_spheres = gpu
        .render_pbr(&spheres_scene, &spheres_cam, 256, 256)
        .unwrap();
    let spheres_diff = diff_srgb(cpu_spheres.pixels(), gpu_spheres.pixels(), 256, 256).unwrap();
    assert!(
        spheres_diff.mean <= 2.0 && spheres_diff.p99 <= 16.0,
        "Khronos MetalRoughSpheres GPU vs CPU mismatch: {spheres_diff:?} (backend={})",
        gpu.adapter_summary()
    );
}

#[test]
fn gpu_pbr_determinism_and_material_response() {
    let gpu = GpuPbrRenderer::new().expect("GpuPbrRenderer::new");
    let sphere = uv_sphere_mesh(32, 48).expect("sphere mesh");
    let cam = Camera {
        position: Vec3::new(0.0, 0.0, 3.0),
        yaw: 0.0,
        pitch: 0.0,
        fov_y: 40f32.to_radians(),
        aspect: 1.0,
        near: 0.1,
        far: 50.0,
        move_speed: 1.0,
        turn_speed: 1.0,
    };
    let mut black_env = ImageLight::constant([0.0, 0.0, 0.0]);
    black_env.intensity = 0.0;
    let head_on_light = PbrLight {
        to_light: Vec3::new(0.0, 0.0, 1.0),
        color: [2.0, 2.0, 2.0],
    };

    let render_hdr = |mat: PbrMaterial| {
        let objects = [PbrObject {
            mesh: &sphere,
            model: Mat4::IDENTITY,
            material: mat,
            casts_shadow: false,
        }];
        let scene = PbrScene {
            objects: &objects,
            light: head_on_light,
            shadow: None,
            pcf_radius: 0,
            image: black_env.clone(),
            background_srgb: 0,
            exposure: 1.0,
            aa: AntiAlias::None,
        };
        let fb1 = gpu.render_pbr(&scene, &cam, 64, 64).unwrap();
        let fb2 = gpu.render_pbr(&scene, &cam, 64, 64).unwrap();
        assert_eq!(fb1.pixels(), fb2.pixels(), "GPU render must be deterministic");
        gpu.render_pbr_hdr(&scene, &cam, 64, 64).unwrap()
    };

    let smooth_hdr = render_hdr(PbrMaterial::metal([220, 220, 220], 0.12));
    let rough_hdr = render_hdr(PbrMaterial::metal([220, 220, 220], 0.90));

    let center = 32 * 64 + 32;
    assert!(smooth_hdr.covered[center] && rough_hdr.covered[center]);
    let smooth_peak = smooth_hdr.radiance[center][0];
    let rough_peak = rough_hdr.radiance[center][0];
    assert!(
        smooth_peak > rough_peak * 10.0,
        "smooth metal specular peak ({smooth_peak}) should greatly exceed rough metal ({rough_peak})"
    );
}

#[test]
fn gpu_pbr_negative_control_detects_fault() {
    let gpu = GpuPbrRenderer::new().expect("GpuPbrRenderer::new");
    let sphere = uv_sphere_mesh(24, 32).expect("sphere mesh");
    let cam = Camera {
        position: Vec3::new(0.0, 0.0, 3.0),
        yaw: 0.0,
        pitch: 0.0,
        fov_y: 40f32.to_radians(),
        aspect: 1.0,
        near: 0.1,
        far: 50.0,
        move_speed: 1.0,
        turn_speed: 1.0,
    };
    let objects_ok = [PbrObject {
        mesh: &sphere,
        model: Mat4::IDENTITY,
        material: PbrMaterial::dielectric([200, 80, 60], 0.4),
        casts_shadow: false,
    }];
    let objects_fault = [PbrObject {
        mesh: &sphere,
        model: Mat4::IDENTITY,
        material: PbrMaterial::dielectric([20, 200, 220], 0.9),
        casts_shadow: false,
    }];

    let scene_ok = PbrScene {
        objects: &objects_ok,
        light: PbrLight {
            to_light: Vec3::new(0.4, 0.6, 0.8).normalize_recip(),
            color: [3.0, 3.0, 3.0],
        },
        shadow: None,
        pcf_radius: 0,
        image: ImageLight::procedural(),
        background_srgb: 0x0018_202C,
        exposure: 1.0,
        aa: AntiAlias::None,
    };
    let scene_fault = PbrScene {
        objects: &objects_fault,
        light: PbrLight {
            to_light: Vec3::new(-0.4, -0.6, -0.8).normalize_recip(),
            color: [0.0, 0.0, 0.0],
        },
        shadow: None,
        pcf_radius: 0,
        image: ImageLight::constant([0.0, 0.0, 0.0]),
        background_srgb: 0x0018_202C,
        exposure: 1.0,
        aa: AntiAlias::None,
    };

    let mut cpu_fb = Framebuffer::new(96, 96).unwrap();
    Renderer::new()
        .render_pbr(&mut cpu_fb, &cam, &scene_ok)
        .unwrap();
    let gpu_fault_fb = gpu.render_pbr(&scene_fault, &cam, 96, 96).unwrap();

    let diff = diff_srgb(cpu_fb.pixels(), gpu_fault_fb.pixels(), 96, 96).unwrap();
    assert!(
        diff.mean > 2.0 && diff.p99 > 16.0,
        "negative control failed to trigger diff_srgb rejection: {diff:?}"
    );
}
