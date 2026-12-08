//! Before/after pictures of graphics v2.
//!
//!   pbr_preview --out DIR
//!
//! Writes binary PPM files into DIR:
//!   before_lambert.ppm   the stage-4 Lambert car (hard shadow, no gamma)
//!   after_pbr.ppm        the same camera and light direction, metallic-roughness, soft shadows
//!   sphere_grid.ppm      roughness across, materials down
//!   shadow_hard.ppm      a box, one shadow-map sample
//!   shadow_pcf.ppm       the same box with a 5×5 percentage-closer filter
//!
//! The Lambert picture is `Renderer::render`. The others are `Renderer::render_pbr`.

use render::{
    car_body_mesh, car_wheel_centres, caster_sphere, ground_plane_mesh, uv_sphere_mesh, wheel_mesh, AntiAlias, Camera,
    Framebuffer, ImageLight, Light, Mat4, Object, PbrLight, PbrMaterial, PbrObject, PbrScene, Renderer, Scene,
    ShadowSettings, Vec3,
};
use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let mut args = env::args().skip(1);
    let mut out = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => out = args.next().map(PathBuf::from),
            other => fail(&format!("unknown argument {other}")),
        }
    }
    let out = out.unwrap_or_else(|| fail("--out DIR is required"));
    fs::create_dir_all(&out).unwrap_or_else(|e| fail(&e.to_string()));

    let width = 480usize;
    let height = 270usize;
    let cam = car_camera(width, height);
    let angle = 0.55f32;
    write(&out, "before_lambert.ppm", &lambert_car(width, height, &cam, angle));
    write(&out, "after_pbr.ppm", &pbr_car(width, height, &cam, angle));
    write(&out, "sphere_grid.ppm", &sphere_grid());
    let (hard, soft) = shadows();
    write(&out, "shadow_hard.ppm", &hard);
    write(&out, "shadow_pcf.ppm", &soft);
    println!("pbr_preview: wrote 5 pictures to {}", out.display());
}

fn fail(msg: &str) -> ! {
    eprintln!("pbr_preview: {msg}");
    std::process::exit(1);
}

fn write(dir: &PathBuf, name: &str, fb: &Framebuffer) {
    let path = dir.join(name);
    fs::write(&path, fb.to_ppm()).unwrap_or_else(|e| fail(&format!("{}: {e}", path.display())));
}

fn car_camera(width: usize, height: usize) -> Camera {
    let position = Vec3::new(-4.6, 2.6, 5.4);
    let f = (Vec3::new(0.0, 0.5, 0.0) - position).normalize_recip();
    Camera {
        position,
        yaw: f.x.atan2(-f.z),
        pitch: f.y.asin(),
        fov_y: 60f32.to_radians(),
        aspect: width as f32 / height as f32,
        near: 0.1,
        far: 200.0,
        move_speed: 4.0,
        turn_speed: 1.5,
    }
}

fn lambert_car(width: usize, height: usize, cam: &Camera, angle: f32) -> Framebuffer {
    let body = car_body_mesh();
    let wheel = wheel_mesh(16).unwrap();
    let ground = ground_plane_mesh(30.0);
    let car = Mat4::rotation_y(angle);
    let only = [Object { mesh: &body, model: Mat4::IDENTITY, color: 0, casts_shadow: true }];
    let (centre, radius) = caster_sphere(&only).unwrap();
    let shadow = ShadowSettings::new(256, Vec3::new(0.0, centre.y, 0.0), radius.max(2.2));
    let mut objects = vec![
        Object { mesh: &ground, model: Mat4::IDENTITY, color: 0x0070_A060, casts_shadow: false },
        Object { mesh: &body, model: car, color: 0x00B0_2020, casts_shadow: true },
    ];
    for c in car_wheel_centres() {
        objects.push(Object { mesh: &wheel, model: car.mul(&Mat4::translation(c)), color: 0x0020_2020, casts_shadow: true });
    }
    let scene = Scene {
        objects: &objects,
        light: Light { to_light: Vec3::new(-0.5, 1.0, 0.45), ambient: 0.25, diffuse: 0.75 },
        shadow: Some(shadow),
        background: 0x0070_90C0,
    };
    let mut fb = Framebuffer::new(width, height).unwrap();
    Renderer::new().render(&mut fb, cam, &scene).unwrap();
    fb
}

fn pbr_car(width: usize, height: usize, cam: &Camera, angle: f32) -> Framebuffer {
    let body = car_body_mesh();
    let wheel = wheel_mesh(16).unwrap();
    let ground = ground_plane_mesh(30.0);
    let car = Mat4::rotation_y(angle);
    let shadow = ShadowSettings::new(256, Vec3::new(0.0, 0.7, 0.0), 3.2);
    let mut objects = vec![
        PbrObject {
            mesh: &ground,
            model: Mat4::IDENTITY,
            material: PbrMaterial::dielectric([0x70, 0xA0, 0x60], 0.92),
            casts_shadow: false,
        },
        PbrObject {
            mesh: &body,
            model: car,
            material: PbrMaterial::metal([0xB0, 0x20, 0x20], 0.32),
            casts_shadow: true,
        },
    ];
    for c in car_wheel_centres() {
        objects.push(PbrObject {
            mesh: &wheel,
            model: car.mul(&Mat4::translation(c)),
            material: PbrMaterial::dielectric([0x20, 0x20, 0x20], 0.72),
            casts_shadow: true,
        });
    }
    let mut image = ImageLight::procedural();
    image.intensity = 0.85;
    let scene = PbrScene {
        objects: &objects,
        light: PbrLight { to_light: Vec3::new(-0.5, 1.0, 0.45), color: [5.5, 5.2, 4.6] },
        shadow: Some(shadow),
        pcf_radius: 2,
        image,
        background_srgb: 0x0070_90C0,
        exposure: 1.0,
        aa: AntiAlias::Ssaa2,
    };
    let mut fb = Framebuffer::new(width, height).unwrap();
    Renderer::new().render_pbr(&mut fb, cam, &scene).unwrap();
    fb
}

fn sphere_grid() -> Framebuffer {
    let sphere = uv_sphere_mesh(10, 16).unwrap();
    let roughness = [0.08f32, 0.25, 0.45, 0.7, 1.0];
    let kinds = [
        PbrMaterial::dielectric([190, 40, 40], 0.5),
        PbrMaterial::metal([212, 175, 55], 0.5),
        PbrMaterial::dielectric([230, 230, 230], 0.5),
    ];
    let mut objects = Vec::new();
    for (row, kind) in kinds.iter().enumerate() {
        for (col, rough) in roughness.iter().enumerate() {
            let mut material = kind.clone();
            material.roughness = *rough;
            let x = (col as f32 - 2.0) * 1.35;
            let y = (1 - row as i32) as f32 * 1.35;
            objects.push(PbrObject {
                mesh: &sphere,
                model: Mat4::translation(Vec3::new(x, y, 0.0)),
                material,
                casts_shadow: false,
            });
        }
    }
    let mut image = ImageLight::procedural();
    image.intensity = 1.0;
    let scene = PbrScene {
        objects: &objects,
        light: PbrLight { to_light: Vec3::new(-0.3, 0.8, 1.0), color: [4.0, 3.8, 3.4] },
        shadow: None,
        pcf_radius: 0,
        image,
        background_srgb: 0x0018_1A22,
        exposure: 1.05,
        aa: AntiAlias::Ssaa2,
    };
    let mut fb = Framebuffer::new(520, 320).unwrap();
    let eye = Vec3::new(0.0, 0.2, 7.2);
    let f = (Vec3::new(0.0, 0.0, 0.0) - eye).normalize_recip();
    let cam = Camera {
        position: eye,
        yaw: f.x.atan2(-f.z),
        pitch: f.y.asin(),
        fov_y: 32f32.to_radians(),
        aspect: 520.0 / 320.0,
        near: 0.05,
        far: 40.0,
        move_speed: 1.0,
        turn_speed: 1.0,
    };
    Renderer::new().render_pbr(&mut fb, &cam, &scene).unwrap();
    fb
}

fn shadows() -> (Framebuffer, Framebuffer) {
    let ground = ground_plane_mesh(6.0);
    let mut box_mesh = render::Mesh::default();
    let y = Vec3::new(0.0, 1.0, 0.0);
    let x = Vec3::new(1.0, 0.0, 0.0);
    let z = Vec3::new(0.0, 0.0, 1.0);
    push_quad(&mut box_mesh, Vec3::new(0.0, 1.0, 0.0), y, x, z);
    push_quad(&mut box_mesh, Vec3::new(0.0, 0.0, 0.0), -y, z, x);
    push_quad(&mut box_mesh, Vec3::new(0.5, 0.5, 0.0), x, z, y);
    push_quad(&mut box_mesh, Vec3::new(-0.5, 0.5, 0.0), -x, y, z);
    push_quad(&mut box_mesh, Vec3::new(0.0, 0.5, 0.5), z, y, x);
    push_quad(&mut box_mesh, Vec3::new(0.0, 0.5, -0.5), -z, x, y);
    let eye = Vec3::new(2.6, 2.0, 3.4);
    let f = (Vec3::new(0.0, 0.3, 0.0) - eye).normalize_recip();
    let cam = Camera {
        position: eye,
        yaw: f.x.atan2(-f.z),
        pitch: f.y.asin(),
        fov_y: 42f32.to_radians(),
        aspect: 360.0 / 220.0,
        near: 0.05,
        far: 40.0,
        move_speed: 1.0,
        turn_speed: 1.0,
    };
    let draw = |pcf: u32| {
        let objects = [
            PbrObject {
                mesh: &ground,
                model: Mat4::IDENTITY,
                material: PbrMaterial::dielectric([210, 210, 205], 0.9),
                casts_shadow: false,
            },
            PbrObject {
                mesh: &box_mesh,
                model: Mat4::IDENTITY,
                material: PbrMaterial::dielectric([70, 90, 140], 0.45),
                casts_shadow: true,
            },
        ];
        let mut image = ImageLight::constant([0.04, 0.045, 0.05]);
        image.hemisphere.sky = [0.08, 0.09, 0.11];
        image.hemisphere.ground = [0.03, 0.03, 0.03];
        let scene = PbrScene {
            objects: &objects,
            light: PbrLight { to_light: Vec3::new(0.15, 1.0, 0.55), color: [6.0, 5.6, 5.0] },
            shadow: Some(ShadowSettings::new(256, Vec3::new(0.0, 0.4, 0.0), 3.5)),
            pcf_radius: pcf,
            image,
            background_srgb: 0x0020_2430,
            exposure: 1.0,
            aa: AntiAlias::None,
        };
        let mut fb = Framebuffer::new(360, 220).unwrap();
        Renderer::new().render_pbr(&mut fb, &cam, &scene).unwrap();
        fb
    };
    (draw(0), draw(2))
}

fn push_quad(mesh: &mut render::Mesh, centre: Vec3, normal: Vec3, u: Vec3, v: Vec3) {
    let base = mesh.positions.len() as u32;
    let (u, v) = (u * 0.5, v * 0.5);
    for (su, sv) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        mesh.positions.push(centre + u * su + v * sv);
        mesh.normals.push(normal);
    }
    if u.cross(v).dot(normal) > 0.0 {
        mesh.triangles.push([base, base + 1, base + 2]);
        mesh.triangles.push([base, base + 2, base + 3]);
    } else {
        mesh.triangles.push([base, base + 2, base + 1]);
        mesh.triangles.push([base, base + 3, base + 2]);
    }
}
