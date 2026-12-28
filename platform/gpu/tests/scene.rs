//! Properties of `gpu::scene`, checked on small synthetic scenes.
use gpu::GpuError;
use gpu::scene::{
    Adapt, Air, Blade, Camera, CapturedImage, CloudLayer, Clouds, Cone, Cover, Detail, Environment,
    Focus, Frame, Instance, LightVolume, Material, Mesh, Mist, Moon, PointLight, Projection,
    Quality, SceneCapture, Smoothing, Soup, Sprite, Surface, SurfaceTexture, Texture, Vertex,
    World,
};
use std::f32::consts::PI;
use std::sync::{Mutex, MutexGuard, PoisonError};

#[path = "scene/bounce.rs"]
mod bounce;
#[path = "scene/clouds.rs"]
mod clouds;
#[path = "scene/decals.rs"]
mod decals;
#[path = "scene/deep.rs"]
mod deep;
#[path = "scene/eyes.rs"]
mod eyes;
#[path = "scene/figures.rs"]
mod figures;
#[path = "scene/focus.rs"]
mod focus;
#[path = "scene/glances.rs"]
mod glances;
#[path = "scene/glare.rs"]
mod glare;
#[path = "scene/glows.rs"]
mod glows;
#[path = "scene/grade.rs"]
mod grade;
#[path = "scene/graphs.rs"]
mod graphs;
#[path = "scene/ground.rs"]
mod ground;
#[path = "scene/hiding.rs"]
mod hiding;
#[path = "scene/kept.rs"]
mod kept;
#[path = "scene/lakes.rs"]
mod lakes;
#[path = "scene/levels.rs"]
mod levels;
#[path = "scene/lights.rs"]
mod lights;
#[path = "scene/marks.rs"]
mod marks;
#[path = "scene/mirrors.rs"]
mod mirrors;
#[path = "scene/mist.rs"]
mod mist;
#[path = "scene/models.rs"]
mod models;
#[path = "scene/moon.rs"]
mod moon;
#[path = "scene/outlooks.rs"]
mod outlooks;
#[path = "scene/packed.rs"]
mod packed;
#[path = "scene/particles.rs"]
mod particles;
#[path = "scene/pieces.rs"]
mod pieces;
#[path = "scene/plants.rs"]
mod plants;
#[path = "scene/shutter.rs"]
mod shutter;
#[path = "scene/sky.rs"]
mod sky;
#[path = "scene/started.rs"]
mod started;
#[path = "scene/temporal.rs"]
mod temporal;
#[path = "scene/views.rs"]
mod views;
#[path = "scene/wakes.rs"]
mod wakes;
#[path = "scene/water.rs"]
mod water;

type Vec3 = [f32; 3];

/// Error scopes belong to the device, which all tests share, and one GPU job at a time is plenty.
fn serial() -> MutexGuard<'static, ()> {
    static GPU: Mutex<()> = Mutex::new(());
    GPU.lock().unwrap_or_else(PoisonError::into_inner)
}

fn capture(world: &World) -> SceneCapture {
    let mut scene = SceneCapture::new().expect("a Vulkan or DX12 adapter");
    scene.load(world).expect("load");
    scene
}

/// No sky light, fog, bloom or occlusion: only what a test adds.
fn dark() -> Environment {
    let mut env = Environment::default();
    env.sun.color = [0.0; 3];
    env.sky.ambient = 0.0;
    env.sky.glow_strength = 0.0;
    env.sky.disc = 0.0;
    env.sky.clouds = None;
    env.fog.limit = 0.0;
    env.post.bloom = 0.0;
    env.post.occlusion = 0.0;
    env
}

/// The same radiance from every direction.
fn uniform(radiance: f32) -> Environment {
    let mut env = dark();
    let c = [radiance; 3];
    let sky = &mut env.sky;
    (sky.zenith, sky.horizon, sky.below, sky.haze, sky.ground) = (c, c, c, c, c);
    sky.ambient = 1.0;
    env
}

fn sunny(direction: Vec3, irradiance: f32) -> Environment {
    let mut env = dark();
    env.sun.direction = direction;
    env.sun.color = [irradiance; 3];
    env.sun.shadow_distance = 40.0;
    env
}

fn plane(half: f32) -> Mesh {
    let corner = |x: f32, z: f32| Vertex {
        uv: [x, z],
        ..Vertex::new([x * half, 0.0, z * half], [0.0, 1.0, 0.0])
    };
    Mesh {
        vertices: vec![
            corner(-1.0, -1.0),
            corner(1.0, -1.0),
            corner(1.0, 1.0),
            corner(-1.0, 1.0),
        ],
        indices: vec![0, 2, 1, 0, 3, 2],
    }
}

/// Straight down from `height`, with -Z at the top of the image.
fn overhead(x: f32, z: f32, height: f32) -> Camera {
    Camera {
        eye: [x, height, z],
        forward: [0.0, -1.0, 0.0],
        up: [0.0, 0.0, -1.0],
        fov_y: 2.0 * 0.5_f32.atan(),
        near: 0.1,
        parallel: None,
    }
}

fn grey(value: f32, roughness: f32) -> Material {
    Surface {
        base_color: [value; 3],
        roughness,
        ..Surface::default()
    }
    .into()
}

fn mean(image: &CapturedImage, x: std::ops::Range<u32>, y: std::ops::Range<u32>) -> [f32; 3] {
    let count = (x.len() * y.len()) as f32;
    let mut sum = [0.0; 3];
    for (x, y) in y.flat_map(|y| x.clone().map(move |x| (x, y))) {
        let p = image.pixel(x, y);
        for k in 0..3 {
            sum[k] += f32::from(p[k]) / count;
        }
    }
    sum
}

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn unit(v: Vec3) -> Vec3 {
    v.map(|c| c / dot(v, v).sqrt())
}

/// Khronos PBR Neutral, then sRGB, as `domains/render/render/src/color.rs` defines them.
fn shown(light: Vec3) -> Vec3 {
    let start = 0.76;
    let x = light[0].min(light[1]).min(light[2]);
    let offset = if x < 0.08 { x - 6.25 * x * x } else { 0.04 };
    let mut c = light.map(|v| v - offset);
    let peak = c[0].max(c[1]).max(c[2]);
    if peak >= start {
        let d = 1.0 - start;
        let rolled = 1.0 - d * d / (peak + d - start);
        let g = 1.0 - 1.0 / (0.15 * (peak - rolled) + 1.0);
        c = c.map(|v| v * rolled / peak * (1.0 - g) + rolled * g);
    }
    c.map(|v| {
        255.0
            * if v <= 0.003_130_8 {
                v * 12.92
            } else {
                1.055 * v.powf(1.0 / 2.4) - 0.055
            }
    })
}

/// glTF 2.0 Appendix B with height-correlated Smith masking, written independently of the shader.
/// One bounce off the facets.
fn reflect(n: Vec3, v: Vec3, l: Vec3, base: Vec3, metallic: f32, roughness: f32) -> Vec3 {
    let (matte, shine) = reflect_apart(n, v, l, base, metallic, roughness);
    std::array::from_fn(|k| matte[k] + shine[k])
}

fn reflect_apart(
    n: Vec3,
    v: Vec3,
    l: Vec3,
    base: Vec3,
    metallic: f32,
    roughness: f32,
) -> (Vec3, Vec3) {
    let (nl, nv) = (dot(n, l), dot(n, v));
    if nl <= 0.0 {
        return ([0.0; 3], [0.0; 3]);
    }
    let h = unit(std::array::from_fn(|k| l[k] + v[k]));
    let (nh, vh) = (dot(n, h), dot(v, h));
    let a2 = roughness.powi(4);
    let d = a2 / (PI * (nh * nh * (a2 - 1.0) + 1.0).powi(2));
    let lambda = |c: f32| (c * c * (1.0 - a2) + a2).sqrt();
    let vis = 0.5 / (nl * lambda(nv) + nv * lambda(nl));
    let f: Vec3 = std::array::from_fn(|k| {
        let f0 = 0.04 + (base[k] - 0.04) * metallic;
        f0 + (1.0 - f0) * (1.0 - vh).powi(5)
    });
    (
        std::array::from_fn(|k| (1.0 - f[k]) * base[k] * (1.0 - metallic) / PI * nl),
        f.map(|f| f * d * vis * nl),
    )
}

/// Share of even light that one bounce off facets without any loss sends towards `v`. The rest
/// meets more facets and leaves later.
fn first_bounce(n: Vec3, v: Vec3, roughness: f32) -> f32 {
    let whole = |l| reflect(n, v, l, [1.0; 3], 1.0, roughness)[0];
    over_all(n, v, whole)
}

/// The sum over all directions above a surface.
fn over_all(n: Vec3, v: Vec3, sent: impl Fn(Vec3) -> f32) -> f32 {
    let (tall, round) = (200, 200);
    let side = unit(std::array::from_fn(|k| {
        v[k] - n[k] * dot(n, v) + 1e-4 * n[(k + 1) % 3]
    }));
    let up = [
        n[1] * side[2] - n[2] * side[1],
        n[2] * side[0] - n[0] * side[2],
        n[0] * side[1] - n[1] * side[0],
    ];
    let mut sum = 0.0;
    for i in 0..tall {
        let z = (i as f32 + 0.5) / tall as f32;
        let s = (1.0 - z * z).sqrt();
        for j in 0..round {
            let (sin, cos) = ((j as f32 + 0.5) / round as f32 * 2.0 * PI).sin_cos();
            let l = std::array::from_fn(|k| n[k] * z + (side[k] * cos + up[k] * sin) * s);
            sum += sent(l);
        }
    }
    sum * 2.0 * PI / (tall * round) as f32
}

#[test]
fn a_lit_sphere_matches_the_reference_brdf() {
    let _gpu = serial();
    let base = [0.7, 0.35, 0.15];
    let light = unit([0.5, 0.6, 1.0]);
    let camera = Camera::look_at([0.0, 0.0, 6.0], [0.0; 3], 0.5);
    let (w, h) = (400, 400);
    for (metallic, roughness) in [(0.0, 0.4), (0.0, 1.0), (1.0, 0.4), (1.0, 0.7), (0.5, 0.55)] {
        let surface = Surface {
            base_color: base,
            metallic,
            roughness,
            ..Surface::default()
        };
        let mut scene = capture(&World {
            meshes: vec![Mesh::sphere(1.0, 128)],
            materials: vec![surface.into()],
            instances: vec![Instance::at(0, 0, [0.0; 3])],
            ..World::default()
        });
        let image = scene
            .capture(&Frame::new(camera, sunny(light, 2.0)), w, h)
            .expect("render");
        let tan = 0.25_f32.tan();
        for (x, y) in [
            (200, 200),
            (235, 160),
            (260, 200),
            (200, 140),
            (165, 170),
            (240, 240),
        ] {
            // Meet the unit sphere along the ray through the pixel's centre.
            let ndc = |p: u32, n: u32| (p as f32 + 0.5) / n as f32 * 2.0 - 1.0;
            let ray = unit([ndc(x, w) * tan, -ndc(y, h) * tan, -1.0]);
            let eye = camera.eye;
            let b = dot(eye, ray);
            let t = -b - (b * b - dot(eye, eye) + 1.0).sqrt();
            let n: Vec3 = std::array::from_fn(|k| eye[k] + ray[k] * t);
            let v = ray.map(|v| -v);
            let (matte, shine) = reflect_apart(n, v, light, base, metallic, roughness);
            // Later bounces lose what the metal absorbs each time (Turquin 2019).
            let later = 1.0 / first_bounce(n, v, roughness) - 1.0;
            let expected = shown(std::array::from_fn(|k| {
                let f0 = 0.04 + (base[k] - 0.04) * metallic;
                2.0 * (matte[k] + shine[k] * (1.0 + f0 * later))
            }));
            let got = image.pixel(x, y).map(f32::from);
            for k in 0..3 {
                assert!(
                    (got[k] - expected[k]).abs() <= 2.5,
                    "metallic {metallic} roughness {roughness} at {x},{y}: {got:?} not {expected:?}"
                );
            }
        }
    }
}

#[test]
fn an_even_environment_lights_a_sphere_evenly() {
    let _gpu = serial();
    let world = |metallic, roughness| World {
        meshes: vec![Mesh::sphere(1.0, 96)],
        materials: vec![
            Surface {
                base_color: [1.0; 3],
                metallic,
                roughness,
                ..Surface::default()
            }
            .into(),
        ],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    };
    let camera = Camera::look_at([0.0, 0.0, 6.0], [0.0; 3], 0.5);
    let render = |metallic, roughness| {
        let mut scene = capture(&world(metallic, roughness));
        scene
            .capture(&Frame::new(camera, uniform(0.5)), 200, 200)
            .expect("render")
    };
    let sky = shown([0.5; 3])[0];
    // What absorbs nothing disappears into an even environment, however rough it is.
    for (metallic, roughness) in [
        (1.0, 0.05),
        (1.0, 0.5),
        (1.0, 1.0),
        (0.0, 0.05),
        (0.0, 0.5),
        (0.0, 1.0),
    ] {
        let image = render(metallic, roughness);
        for p in image.rgba.as_chunks::<4>().0 {
            assert!(
                (f32::from(p[0]) - sky).abs() < 4.0,
                "metallic {metallic} roughness {roughness}: {} not {sky}",
                p[0]
            );
        }
    }
}

#[test]
fn a_caster_darkens_only_the_ground_in_its_shadow() {
    let _gpu = serial();
    let world = World {
        meshes: vec![plane(20.0), Mesh::cuboid([1.0; 3])],
        materials: vec![grey(0.6, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    };
    let mut scene = capture(&world);
    // The sun stands 45 degrees up on the +X side, so shadows fall towards -X.
    let mut env = sunny([1.0, 1.0, 0.0], 3.0);
    env.sky.ambient = 0.5;
    let caster = [Instance::at(1, 0, [0.0, 3.0, 0.0])];
    let frame = Frame::new(overhead(0.0, 0.0, 16.0), env);
    let open = scene.capture(&frame, 320, 320).expect("render");
    let shaded = scene
        .capture(
            &Frame {
                instances: &caster,
                ..frame
            },
            320,
            320,
        )
        .expect("render");
    // Twenty pixels to a metre. The box is centred over the origin and its shadow at x = -3.
    let shadow = |image| mean(image, 95..105, 155..165)[0];
    let beside = |image| mean(image, 260..270, 155..165)[0];
    assert!(
        shadow(&shaded) < 0.6 * shadow(&open),
        "{} {}",
        shadow(&shaded),
        shadow(&open)
    );
    assert!(shadow(&shaded) > 5.0, "sky light still reaches the shadow");
    assert_eq!(beside(&shaded), beside(&open));

    // A static caster has to reach the far cascade as well.
    let mut still = world;
    still.instances.extend(caster);
    scene.load(&still).expect("load");
    let baked = scene.capture(&frame, 320, 320).expect("render");
    assert!((shadow(&baked) - shadow(&shaded)).abs() < 2.0);
}

#[test]
fn every_cascade_casts_shadows() {
    let _gpu = serial();
    // Posts at rising distances, each seen from above by a camera whose shadow range covers it.
    let world = World {
        meshes: vec![plane(100.0), Mesh::cuboid([0.5, 1.0, 0.5])],
        materials: vec![grey(0.6, 1.0)],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 0, [0.0, 1.0, 0.0]),
        ],
        ..World::default()
    };
    let mut scene = capture(&world);
    let sizes = [Quality::LOW, Quality::HIGH];
    for (height, quality) in [6.0, 15.0, 35.0]
        .into_iter()
        .flat_map(|h| sizes.map(|q| (h, q)))
    {
        scene.renderer_mut().set_quality(quality);
        let frame = Frame::new(overhead(0.0, 0.0, height), sunny([1.0, 1.0, 0.0], 3.0));
        let image = scene.capture(&frame, 300, 300).expect("render");
        let at = |x: f32| {
            let px = (150.0 + x / height * 300.0) as u32;
            f32::from(image.pixel(px, 150)[0])
        };
        // The shadow of the two metre post covers x from -2.5 to -0.5.
        assert!(
            at(-1.6) < 0.3 * at(-3.2),
            "height {height}, {quality:?}: {} {}",
            at(-1.6),
            at(-3.2)
        );
        assert!(at(-3.2) > 100.0);
    }
}

fn detailed_ground() -> World {
    let texture = |index| {
        Some(SurfaceTexture {
            index,
            projection: Projection::World,
            tile: 2.0,
            relief: 1.0,
        })
    };
    let turf = Surface {
        base_color: [0.10, 0.22, 0.05],
        accent: Some([0.25, 0.25, 0.10]),
        roughness: 1.0,
        texture: texture(0),
        ..Surface::default()
    };
    let rock = Surface {
        base_color: [0.4; 3],
        roughness: 1.0,
        texture: texture(1),
        ..turf
    };
    World {
        meshes: vec![plane(40.0), Mesh::cuboid([0.7, 0.7, 0.7])],
        materials: vec![
            Material {
                surface: turf,
                // The plane is level at zero, inside this border, so noise decides which one shows.
                covers: vec![Cover {
                    surface: rock,
                    height: Some([-1.0, 1.0]),
                    ragged: 6.0,
                    ..Cover::default()
                }],
                ..Material::default()
            },
            grey(0.5, 1.0),
        ],
        textures: vec![Texture::turf(128), Texture::rock(128)],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 1, [0.4, 0.7, -0.3]),
        ],
        ..World::default()
    }
}

#[test]
fn ground_detail_and_shadows_stay_put_when_the_camera_moves() {
    let _gpu = serial();
    let mut scene = capture(&detailed_ground());
    let (height, size) = (10.0, 256_u32);
    // The camera sees `height` metres, so this moves the picture by whole pixels.
    let step = height / size as f32;
    let render = |scene: &mut SceneCapture, dx: i32, dz: i32| {
        let camera = overhead(dx as f32 * step, dz as f32 * step, height);
        let env = sunny([0.6, 1.0, 0.3], 3.0);
        scene
            .capture(&Frame::new(camera, env), size, size)
            .expect("render")
    };
    let still = render(&mut scene, 0, 0);
    let spread = {
        let all: Vec<f32> = still
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| f32::from(p[1]))
            .collect();
        let mean = all.iter().sum::<f32>() / all.len() as f32;
        (all.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / all.len() as f32).sqrt()
    };
    assert!(
        spread > 8.0,
        "the ground should show a pattern, spread {spread}"
    );
    for (dx, dz) in [(1, 0), (7, -3), (40, 25)] {
        let moved = render(&mut scene, dx, dz);
        let (mut off, mut worst, mut count) = (0, 0.0_f32, 0);
        for y in 0..size as i32 {
            for x in 0..size as i32 {
                let (tx, ty) = (x - dx, y - dz);
                // The box is not flat, so perspective moves its sides. Skip it.
                let world = [
                    (x as f32 - 128.0) * step - 0.4,
                    (y as f32 - 128.0) * step + 0.3,
                ];
                let on_box = world[0].abs() < 1.1 && world[1].abs() < 1.1;
                if !(0..size as i32).contains(&tx) || !(0..size as i32).contains(&ty) || on_box {
                    continue;
                }
                let a = still.pixel(x as u32, y as u32);
                let b = moved.pixel(tx as u32, ty as u32);
                let gap = (0..3)
                    .map(|k| f32::from(a[k].abs_diff(b[k])))
                    .fold(0.0, f32::max);
                count += 1;
                off += u32::from(gap > 4.0);
                worst = worst.max(gap);
            }
        }
        assert!(count > 20_000);
        assert!(
            off * 500 < count,
            "{dx},{dz}: {off} of {count} pixels changed, worst {worst}"
        );
    }
}

fn busy_world() -> World {
    let mut world = detailed_ground();
    world.meshes.push(Mesh::sphere(0.6, 24));
    world.materials.push(Material {
        opacity: 0.5,
        ..grey(0.8, 0.2)
    });
    world.instances.push(Instance::at(2, 2, [-1.0, 1.0, 0.0]));
    world.grass = (0..200)
        .map(|i| Blade {
            root: [
                (i % 20) as f32 * 0.2 - 2.0,
                0.0,
                (i / 20) as f32 * 0.2 + 0.5,
            ],
            yaw: i as f32,
            height: 0.3,
            lean: 0.2,
            color: [0.2, 0.4, 0.1],
        })
        .collect();
    world.light_volume = Some(LightVolume {
        origin: [-10.0, 0.0, -10.0],
        spacing: 10.0,
        size: [3, 2, 3],
        samples: vec![[0.05, 0.04, 0.03, 0.8]; 18],
    });
    world
}

/// Every feature at once.
fn with_busy_frame<T>(draw: impl FnOnce(&Frame) -> T) -> T {
    let soup = Soup {
        material: 1,
        vertices: [[0.0, 0.0, 2.0], [1.0, 0.0, 2.0], [0.5, 1.5, 2.0]]
            .map(|p| Vertex::new(p, [0.0, 0.0, 1.0]))
            .to_vec(),
    };
    let lights = [
        PointLight {
            position: [1.0, 1.0, 1.0],
            color: [4.0, 1.0, 0.5],
            ..PointLight::default()
        },
        PointLight {
            position: [-2.0, 3.0, 0.0],
            cone: Some(Cone {
                direction: [0.0, -1.0, 0.0],
                inner: 0.3,
                outer: 0.5,
            }),
            ..PointLight::default()
        },
    ];
    let sprites = [
        Sprite {
            position: [0.0, 2.0, 0.0],
            radius: 0.4,
            color: [2.0, 1.0, 0.2],
            cover: 0.0,
        },
        Sprite {
            position: [1.5, 0.5, 1.0],
            radius: 0.5,
            color: [0.5; 3],
            cover: 0.6,
        },
    ];
    let mut environment = Environment::default();
    environment.sky.clouds = Some(Clouds {
        layer: None,
        color: [0.9; 3],
        cover: 0.6,
    });
    draw(&Frame {
        time: 1.25,
        instances: &[Instance::at(1, 1, [2.0, 0.7, 0.0])
            .turned(0.4)
            .scaled([1.0, 0.5, 2.0])],
        soups: &[soup],
        lights: &lights,
        sprites: &sprites,
        ..Frame::new(
            Camera::look_at([0.0, 2.5, 6.0], [0.0, 0.5, 0.0], 1.0),
            environment,
        )
    })
}

/// Something that a picture can have and others lack.
type Effect = (&'static str, fn(&mut Environment));

const EFFECTS: [Effect; 13] = [
    ("bloom", |e| e.post.bloom = 0.2),
    ("focus", |e| {
        e.post.focus = Some(Focus::default());
    }),
    ("shutter", |e| e.post.shutter = 0.5),
    ("eyes", |e| e.post.adapt = Some(Adapt::default())),
    ("dark parts", |e| e.post.even = [0.5, 0.5]),
    ("film", |e| {
        (e.post.grain, e.post.fringe, e.post.white) = (0.3, 0.3, 5000.0);
    }),
    ("corners", |e| e.post.occlusion = 0.8),
    ("fog", |e| e.fog.limit = 0.5),
    ("mist", |e| e.mist = Some(Mist::default())),
    ("bounce", |e| e.bounce = 1.0),
    ("mirrors", |e| e.mirrors = 1.0),
    ("air", |e| {
        e.sky.air = Some(Air::default());
        e.sky.moon = Some(Moon::default());
    }),
    ("clouds", |e| {
        e.sky.air = Some(Air::default());
        e.sky.clouds = Some(Clouds {
            layer: Some(CloudLayer::default()),
            color: [0.9; 3],
            cover: 0.6,
        });
    }),
];

#[test]
fn any_two_effects_go_together() {
    let _gpu = serial();
    let mut scene = capture(&busy_world());
    scene.renderer_mut().set_stills(false);
    for smoothing in [Smoothing::Samples, Smoothing::Temporal] {
        scene.renderer_mut().set_quality(Quality {
            smoothing,
            ..Quality::HIGH
        });
        with_busy_frame(|frame| {
            let mut draw = |names: &[&str], effects: &[Effect]| {
                let mut environment = dark();
                environment.sun.color = [2.0; 3];
                for (_, turn_on) in effects {
                    turn_on(&mut environment);
                }
                let frame = Frame {
                    environment,
                    ..*frame
                };
                if let Err(error) = scene.capture(&frame, 96, 64) {
                    panic!("{names:?} with {smoothing:?}: {error}");
                }
            };
            for (i, a) in EFFECTS.iter().enumerate() {
                for b in &EFFECTS[i..] {
                    draw(&[a.0, b.0], &[*a, *b]);
                }
            }
            draw(&["all"], &EFFECTS);
        });
    }
}

#[test]
fn the_same_state_gives_the_same_image() {
    let _gpu = serial();
    let world = busy_world();
    let mut scene = capture(&world);
    with_busy_frame(|frame| {
        let first = scene.capture(frame, 320, 180).expect("render");
        // Look elsewhere in between, so that nothing left over from the last frame can help.
        let away = Camera::look_at([9.0, 3.0, 9.0], [0.0; 3], 0.7);
        scene
            .capture(
                &Frame {
                    camera: away,
                    ..*frame
                },
                320,
                180,
            )
            .expect("render");
        assert_eq!(scene.capture(frame, 320, 180).expect("render"), first);
        assert_eq!(
            capture(&world).capture(frame, 320, 180).expect("render"),
            first
        );
    });
}

#[test]
fn any_size_works_and_resizing_back_restores_the_image() {
    let _gpu = serial();
    let mut scene = capture(&busy_world());
    with_busy_frame(|frame| {
        let before = scene.capture(frame, 200, 120).expect("render");
        for (w, h) in [
            (1, 1),
            (1, 9),
            (3, 2),
            (17, 33),
            (201, 121),
            (641, 7),
            (1280, 721),
        ] {
            let image = scene.capture(frame, w, h).expect("render");
            assert_eq!(image.rgba.len(), w as usize * h as usize * 4);
            assert!(image.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        }
        assert_eq!(scene.capture(frame, 200, 120).expect("render"), before);
        assert!(matches!(
            scene.capture(frame, 0, 8),
            Err(GpuError::InvalidInput(_))
        ));
        assert!(matches!(
            scene.capture(frame, 1 << 20, 8),
            Err(GpuError::InvalidInput(_))
        ));
    });
}

#[test]
fn the_overlay_lands_exactly_and_only_where_it_covers() {
    let _gpu = serial();
    let mut scene = capture(&busy_world());
    with_busy_frame(|frame| {
        let (w, h) = (151, 83);
        let bare = scene.capture(frame, w, h).expect("render");
        let mut overlay = vec![0; (w * h * 4) as usize];
        let opaque = |x: u32, y: u32| {
            (20..60).contains(&x) && (10..40).contains(&y) && !(x + y).is_multiple_of(3)
        };
        for y in 0..h {
            for x in 0..w {
                if opaque(x, y) {
                    let at = ((y * w + x) * 4) as usize;
                    overlay[at..at + 4].copy_from_slice(&[x as u8, y as u8 * 2, 200, 255]);
                }
            }
        }
        // Half cover, premultiplied.
        overlay[0..4].copy_from_slice(&[0, 0, 100, 128]);
        let drawn = Frame {
            overlay: Some(&overlay),
            ..*frame
        };
        let image = scene.capture(&drawn, w, h).expect("render");
        for y in 0..h {
            for x in 0..w {
                if opaque(x, y) {
                    assert_eq!(image.pixel(x, y), [200, y as u8 * 2, x as u8], "{x},{y}");
                } else if (x, y) != (0, 0) {
                    assert_eq!(image.pixel(x, y), bare.pixel(x, y), "{x},{y}");
                }
            }
        }
        let half = 100.0 + f32::from(bare.pixel(0, 0)[0]) * (1.0 - 128.0 / 255.0);
        assert!((f32::from(image.pixel(0, 0)[0]) - half).abs() <= 1.0);
        // Taking it away again leaves nothing behind.
        assert_eq!(scene.capture(frame, w, h).expect("render"), bare);
        let short = Frame {
            overlay: Some(&overlay[4..]),
            ..*frame
        };
        assert!(matches!(
            scene.capture(&short, w, h),
            Err(GpuError::InvalidInput(_))
        ));
    });
}

#[test]
fn a_smaller_scene_keeps_the_picture_and_a_sharp_overlay() {
    let _gpu = serial();
    let mut scene = capture(&busy_world());
    // A smaller picture has fewer and wider blades of grass. At a quarter there is one for each root in both.
    scene.renderer_mut().set_quality(Quality {
        plants: 25,
        ..Quality::HIGH
    });
    with_busy_frame(|frame| {
        let (w, h) = (320, 180);
        let mut overlay = vec![0; (w * h * 4) as usize];
        for at in (0..overlay.len()).step_by(28) {
            overlay[at..at + 4].copy_from_slice(&[9, 80, 200, 255]);
        }
        let frame = Frame {
            overlay: Some(&overlay),
            ..*frame
        };
        let full = scene.capture(&frame, w, h).expect("render");
        scene.renderer_mut().set_scale(0.6);
        let small = scene.capture(&frame, w, h).expect("render");
        let (mut off, mut count) = (0.0, 0.0);
        for i in 0..w * h {
            let [a, b] = [&full, &small].map(|image| image.pixel(i % w, i / w));
            if i % 7 == 0 {
                assert_eq!(b, [200, 80, 9]);
            } else {
                off += (0..3).map(|k| f32::from(a[k].abs_diff(b[k]))).sum::<f32>() / 3.0;
                count += 1.0;
            }
        }
        println!("{} levels apart", off / count);
        assert_ne!(full, small);
        assert!(off / count < 4.0, "{} levels apart", off / count);
        scene.renderer_mut().set_scale(1.0);
        assert_eq!(scene.capture(&frame, w, h).expect("render"), full);
    });
}

#[test]
fn a_picture_that_stays_is_drawn_at_full_size() {
    let _gpu = serial();
    let mut scene = capture(&busy_world());
    let features = scene.renderer().context().features;
    if !features.contains(wgpu::Features::TIMESTAMP_QUERY) {
        eprintln!("no adapter that measures time");
        return;
    }
    with_busy_frame(|frame| {
        let (w, h) = (320, 180);
        let full = scene.capture(frame, w, h).expect("render");
        assert!(!scene.renderer().is_rough() && !scene.renderer_mut().stays());
        // Nothing can be this fast.
        scene.renderer_mut().set_budget(1e-6);
        let mut drawn = 0;
        while !scene.renderer().is_rough() {
            scene.capture(frame, w, h).expect("render");
            drawn += 1;
            assert!(drawn < 200, "it never became smaller");
        }
        let small = scene.capture(frame, w, h).expect("render");
        assert_ne!(small, full);
        let again = |scene: &mut SceneCapture| (1..20).find(|_| scene.renderer_mut().stays());
        // Whoever keeps moving never gets there.
        assert!(!scene.renderer_mut().stays());
        scene.capture(frame, w, h).expect("render");
        assert_eq!(again(&mut scene), Some(8));
        assert_eq!(scene.capture(frame, w, h).expect("render"), full);
        assert!(!scene.renderer().is_rough());
        assert_eq!(again(&mut scene), None);
        // With the next movement it is fast again.
        assert_eq!(scene.capture(frame, w, h).expect("render"), small);
    });
}

#[test]
fn the_compact_format_shows_the_same_picture() {
    let _gpu = serial();
    let world = busy_world();
    let mut full = capture(&world);
    let ctx = full.renderer().context().clone();
    with_busy_frame(|frame| {
        let size = (320, 180);
        let a = full.capture(frame, size.0, size.1).expect("render");
        let mut compact = SceneCapture::with_context(ctx, Detail::Compact).expect("renderer");
        compact.load(&world).expect("load");
        let b = compact.capture(frame, size.0, size.1).expect("render");
        // The mean keeps its sign, so dither averages out and a shift in colour does not.
        for k in 0..3 {
            let sum = |image: &CapturedImage| -> f64 {
                let pixels = image.rgba.as_chunks::<4>().0.iter();
                pixels.map(|p| f64::from(p[k])).sum()
            };
            let shift = (sum(&a) - sum(&b)) / f64::from(size.0 * size.1);
            assert!(shift.abs() < 1.0, "channel {k} moved by {shift}");
        }
        let far = a
            .rgba
            .iter()
            .zip(&b.rgba)
            .filter(|(x, y)| x.abs_diff(**y) > 8);
        assert!(far.count() < a.rgba.len() / 200);
    });
}

#[test]
fn loading_replaces_the_geometry_and_rejects_broken_worlds() {
    let _gpu = serial();
    let world = busy_world();
    let mut scene = capture(&world);
    with_busy_frame(|frame| {
        let first = scene.capture(frame, 160, 90).expect("render");
        let triangles = scene.renderer().stats().triangles;
        let mut other = world.clone();
        other.meshes[1] = Mesh::sphere(1.3, 32);
        scene.load(&other).expect("load");
        assert_ne!(scene.capture(frame, 160, 90).expect("render"), first);
        assert!(scene.renderer().stats().triangles > triangles);
        for _ in 0..3 {
            scene.capture(frame, 160, 90).expect("render");
        }
        assert_eq!(
            scene.renderer().stats().loads,
            2,
            "frames must not upload the world"
        );

        // A world that cannot be drawn is refused and leaves the current one in place.
        scene.load(&world).expect("load");
        let broken = [
            World {
                instances: vec![Instance::at(9, 0, [0.0; 3])],
                ..world.clone()
            },
            World {
                materials: Vec::new(),
                ..world.clone()
            },
            World {
                textures: vec![Texture::turf(64), Texture::rock(128)],
                ..world.clone()
            },
            World {
                meshes: vec![Mesh {
                    indices: vec![0, 1, 7],
                    ..plane(1.0)
                }],
                instances: Vec::new(),
                ..world.clone()
            },
        ];
        for broken in &broken {
            assert!(matches!(scene.load(broken), Err(GpuError::InvalidInput(_))));
        }
        let missing = [Instance::at(0, 77, [0.0; 3])];
        let bad = Frame {
            instances: &missing,
            ..*frame
        };
        assert!(matches!(
            scene.capture(&bad, 160, 90),
            Err(GpuError::InvalidInput(_))
        ));
        assert_eq!(scene.capture(frame, 160, 90).expect("render"), first);
    });
}

#[test]
fn an_empty_world_shows_the_sky() {
    let _gpu = serial();
    let mut scene = SceneCapture::new().expect("adapter");
    let camera = Camera::look_at([0.0; 3], [0.0, 0.2, -1.0], 1.0);
    let image = scene
        .capture(&Frame::new(camera, uniform(0.3)), 64, 64)
        .expect("render");
    let sky = shown([0.3; 3])[0];
    for (x, y) in [(3, 3), (32, 32), (60, 60)] {
        assert!(
            (f32::from(image.pixel(x, y)[0]) - sky).abs() < 2.5,
            "{:?}",
            image.pixel(x, y)
        );
    }
}

#[test]
fn local_lights_colour_what_they_reach() {
    let _gpu = serial();
    let mut scene = capture(&World {
        meshes: vec![plane(20.0)],
        materials: vec![grey(0.8, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    let red = PointLight {
        position: [-3.0, 1.0, 0.0],
        color: [3.0, 0.0, 0.0],
        range: 3.0,
        ..PointLight::default()
    };
    let blue = PointLight {
        position: [3.0, 2.0, 0.0],
        color: [0.0, 0.0, 12.0],
        range: 8.0,
        cone: Some(Cone {
            direction: [0.0, -1.0, 0.0],
            inner: 0.35,
            outer: 0.45,
        }),
        ..PointLight::default()
    };
    let lights = [red, blue];
    let frame = Frame {
        lights: &lights,
        ..Frame::new(overhead(0.0, 0.0, 12.0), dark())
    };
    let image = scene.capture(&frame, 240, 240).expect("render");
    // Twenty pixels to a metre.
    let at = |x: f32, z: f32| image.pixel((120.0 + x * 20.0) as u32, (120.0 + z * 20.0) as u32);
    let [r, g, b] = at(-3.0, 0.0);
    assert!(r > 150 && g < 5 && b < 5, "{r} {g} {b}");
    // White at one metre reflects its colour over pi: 0.8 * 3 / pi, less the Fresnel share.
    let expected = shown([0.8 * 0.96 * 3.0 / PI + 0.04 * 0.25 * 3.0 / PI, 0.0, 0.0])[0];
    assert!((f32::from(r) - expected).abs() < 4.0, "{r} {expected}");
    assert_eq!(at(-3.0, 3.6), [0, 0, 0], "beyond its range");
    assert!(at(3.0, 0.0)[2] > 150);
    assert_eq!(at(3.0, 1.3), [0, 0, 0], "outside the cone");

    // Far more lights than fit still draw, and the ones nearby win.
    let mut many = vec![
        PointLight {
            position: [300.0, 1.0, 0.0],
            ..red
        };
        100
    ];
    many.push(red);
    let crowded = scene
        .capture(
            &Frame {
                lights: &many,
                ..frame
            },
            240,
            240,
        )
        .expect("render");
    assert_eq!(crowded.pixel(60, 120), image.pixel(60, 120));
}

#[test]
fn a_normal_map_turns_the_light() {
    let _gpu = serial();
    // Left half of the texture leans towards +U, right half towards -U.
    let size = 16;
    let detail = (0..size * size)
        .map(|i| [if i % size < size / 2 { 218 } else { 38 }, 128, 255, 255])
        .collect();
    let texture = Texture::new(size, vec![[255, 255, 255, 128]; size * size], detail).unwrap();
    let mapped = |projection| Surface {
        base_color: [0.6; 3],
        roughness: 1.0,
        texture: Some(SurfaceTexture {
            index: 0,
            projection,
            tile: 2.0,
            relief: 1.0,
        }),
        ..Surface::default()
    };
    for (projection, half) in [(Projection::Uv, 1.0), (Projection::World, 1.0)] {
        let mut scene = capture(&World {
            meshes: vec![plane(half)],
            materials: vec![mapped(projection).into()],
            textures: vec![texture.clone()],
            instances: vec![Instance::at(0, 0, [0.0; 3])],
            ..World::default()
        });
        let shade = |scene: &mut SceneCapture, sun: Vec3| {
            let frame = Frame::new(overhead(0.0, 0.0, 2.0), sunny(sun, 3.0));
            let image = scene.capture(&frame, 128, 128).expect("render");
            // The texture repeats every two units from zero, so x in 0..1 is its left half.
            [
                mean(&image, 75..115, 50..80)[0],
                mean(&image, 13..53, 50..80)[0],
            ]
        };
        let [plus, minus] = shade(&mut scene, [1.0, 1.0, 0.0]);
        assert!(plus > minus + 40.0, "{projection:?}: {plus} {minus}");
        let [plus, minus] = shade(&mut scene, [-1.0, 1.0, 0.0]);
        assert!(minus > plus + 40.0, "{projection:?}: {plus} {minus}");
    }
}

#[test]
fn occlusion_darkens_corners_but_not_open_ground() {
    let _gpu = serial();
    let mut scene = capture(&World {
        meshes: vec![plane(20.0), Mesh::cuboid([1.0; 3])],
        materials: vec![grey(0.7, 1.0)],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 0, [0.0, 1.0, 0.0]),
        ],
        ..World::default()
    });
    let mut env = uniform(0.5);
    let camera = Camera::look_at([0.0, 4.0, 7.0], [0.0, 0.5, 0.0], 0.9);
    let plain = scene
        .capture(&Frame::new(camera, env), 320, 240)
        .expect("render");
    env.post.occlusion = 1.0;
    let shaded = scene
        .capture(&Frame::new(camera, env), 320, 240)
        .expect("render");
    // Ground just in front of the box, and ground well away from it.
    let project = |p: Vec3| {
        let f = unit([0.0, -3.5, -7.0]);
        let rel = [p[0], p[1] - 4.0, p[2] - 7.0];
        let (z, up) = (dot(rel, f), dot(rel, [0.0, -f[2], f[1]]));
        let scale = 120.0 / 0.45_f32.tan() / z;
        ((160.0 + rel[0] * scale) as u32, (120.0 - up * scale) as u32)
    };
    let around = |image: &CapturedImage, p: Vec3| {
        let (x, y) = project(p);
        mean(image, x - 2..x + 3, y..y + 2)[0]
    };
    let corner = [0.0, 0.0, 1.12];
    let open = [2.6, 0.0, 1.5];
    assert!(around(&shaded, corner) < around(&plain, corner) - 12.0);
    assert!((around(&shaded, open) - around(&plain, open)).abs() < 3.0);
}

/// A long step up from flat ground hides a share of the sky that is known exactly.
#[test]
fn occlusion_is_as_strong_as_the_corner_makes_it() {
    let _gpu = serial();
    // What is dark sends hardly anything on. The side of a bright step sends some of its light to the ground.
    for bright in [0.7, 0.1] {
        assert_corner(bright);
    }
}

fn assert_corner(bright: f32) {
    let high = 0.3;
    let mut scene = capture(&World {
        meshes: vec![plane(20.0), Mesh::cuboid([10.0, 0.5 * high, 0.5])],
        materials: vec![grey(bright, 1.0)],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 0, [0.0, 0.5 * high, -0.5]),
        ],
        ..World::default()
    });
    let mut env = uniform(0.5);
    let camera = Camera::look_at([0.0, 2.0, 2.0], [0.0, 0.0, 0.4], 0.7);
    let plain = (scene.capture(&Frame::new(camera, env), 640, 480)).expect("render");
    env.post.occlusion = 1.0;
    let shaded = (scene.capture(&Frame::new(camera, env), 640, 480)).expect("render");
    let (f, up) = (unit([0.0, -2.0, -1.6]), unit([0.0, 1.6, -2.0]));
    let mut worst = 0.0_f32;
    for x in [0.06, 0.12, 0.2, 0.35, 0.6, 0.9] {
        let rel = [0.0, -2.0, x - 2.0];
        let row = 240.0 - dot(rel, up) / dot(rel, f) * 240.0 / 0.35_f32.tan();
        let row = row as u32;
        let at = |image: &CapturedImage| bounce::light_of(mean(image, 280..360, row..row + 1)[0]);
        let open = at(&shaded) / at(&plain);
        let exact = 0.5 + 0.5 * x / x.hypot(high);
        // The side gets half of its light from the sky and half from the ground, which is about 0.8 open there.
        let side = bright * (0.5 + 0.5 * bright * 0.8);
        let exact = exact + (1.0 - exact) * side;
        println!("{bright}, {x} from the step: {open:.3} open, {exact:.3} would be right");
        worst = worst.max((open - exact).abs());
    }
    assert!(worst < 0.04, "{worst} off");
}

/// A slab five centimetres high, too thin for shadow maps that reach far, and a ball beside it that must
/// not shade itself.
/// `most` is what is left right behind the slab of the light on open ground, and `around` how many in a
/// hundred pixels around the ball may be darker than they should.
fn small_things_stand_in(mut env: Environment, lights: &[PointLight], (most, around): (f32, i32)) {
    let _gpu = serial();
    let mut scene = capture(&World {
        meshes: vec![
            plane(20.0),
            Mesh::cuboid([0.5, 0.025, 0.5]),
            Mesh::sphere(0.3, 64),
        ],
        materials: vec![grey(0.7, 1.0)],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 0, [-0.5, 0.025, -0.5]),
            Instance::at(2, 0, [0.6, 0.3, 0.0]),
        ],
        ..World::default()
    });
    let camera = Camera::look_at([0.0, 2.0, 2.0], [0.0, 0.0, 0.4], 0.7);
    let mut shot = |env, lights: &[PointLight]| {
        let frame = Frame {
            lights,
            ..Frame::new(camera, env)
        };
        scene.capture(&frame, 640, 480).expect("render")
    };
    // With shadow maps one knows what a lamp should reach.
    let mapped = lights.iter().map(|light| PointLight {
        shadow: true,
        ..*light
    });
    let plain = shot(env, &mapped.collect::<Vec<_>>());
    env.post.occlusion = 1.0;
    let shaded = shot(env, lights);
    let (f, up) = (unit([0.0, -2.0, -1.6]), unit([0.0, 1.6, -2.0]));
    let row = |y: f32, z: f32| {
        let rel = [0.0, y - 2.0, z - 2.0];
        (240.0 - dot(rel, up) / dot(rel, f) * 240.0 / 0.35_f32.tan()) as u32
    };
    let at = |image: &CapturedImage, y, z| mean(image, 180..260, row(y, z)..row(y, z) + 1)[0];
    let lit = at(&plain, 0.0, 0.5);
    let near = (at(&plain, 0.0, 0.02), at(&shaded, 0.0, 0.02));
    println!(
        "lit {lit:.0}, behind the slab {:.0} before, {:.0} now",
        near.0, near.1
    );
    assert!(near.1 < most * lit, "no shadow behind the slab");
    for (y, z) in [(0.0, 0.12), (0.0, 0.5), (0.05, -0.1), (0.05, -0.3)] {
        let (a, b) = (at(&plain, y, z), at(&shaded, y, z));
        assert!((a - b).abs() < 0.03 * lit, "{y} {z}: {a} became {b}");
    }
    // Where the light shines on the ball it stays as it was, and so does the ground around it, as far as the
    // picture tells how thick the ball is.
    for (rows, most) in [(30..150, 1), (100..400, around)] {
        let (mut lost, mut seen) = (0, 0);
        for (x, y) in rows.flat_map(|y| (400..560).map(move |x| (x, y))) {
            let (a, b) = (
                f32::from(plain.pixel(x, y)[0]),
                f32::from(shaded.pixel(x, y)[0]),
            );
            if a > 0.5 * lit {
                seen += 1;
                lost += i32::from(b < 0.9 * a);
            }
        }
        println!("{lost} of {seen} lit pixels got darker on the ball or around it");
        assert!(seen > 7_000 && lost * 100 < seen * most, "{lost} of {seen}");
    }
}

#[test]
fn small_things_stand_in_the_sun_where_shadow_maps_are_too_coarse() {
    let mut env = sunny(unit([0.0, 1.0, -1.0]), 2.0);
    env.sun.shadow_distance = 400.0;
    small_things_stand_in(env, &[], (0.2, 1));
}

#[test]
fn the_shadow_of_a_low_step_has_no_gaps() {
    let _gpu = serial();
    let mut scene = capture(&World {
        meshes: vec![plane(40.0), Mesh::cuboid([5.0, 0.015, 2.0])],
        materials: vec![grey(0.7, 1.0)],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 0, [0.0, 0.015, -2.0]),
        ],
        ..World::default()
    });
    // Late in the day, so far away that the shadow is as thin as a line.
    let mut env = sunny(unit([0.1, 0.2, -1.0]), 6.0);
    env.sun.shadow_distance = 400.0;
    env.post.occlusion = 1.0;
    let mut worst = 0.0_f32;
    for away in [6.0, 9.0, 12.0] {
        let camera = Camera::look_at([0.0, 1.7, away], [0.0; 3], 0.5);
        let image = scene
            .capture(&Frame::new(camera, env), 640, 480)
            .expect("render");
        let lit = mean(&image, 200..440, 300..310)[0];
        let column = |x: u32| {
            let dark = (220..260).map(|y| (lit - mean(&image, x..x + 1, y..y + 1)[0]).max(0.0));
            dark.sum::<f32>()
        };
        let dark: Vec<f32> = (200..440).map(column).collect();
        let average = dark.iter().sum::<f32>() / dark.len() as f32;
        let off = dark.iter().map(|v| (v - average).abs()).sum::<f32>() / dark.len() as f32;
        println!(
            "{away} m: {average:.0} dark, {:.3} off on average",
            off / average
        );
        assert!(average > 0.1 * lit, "no shadow");
        worst = worst.max(off / average);
    }
    assert!(worst < 0.05, "{worst}");
}

#[test]
fn small_things_stand_in_the_light_of_lamps_without_shadow_maps() {
    let lamp = |z: f32, light: f32| PointLight {
        position: [0.0, 4.0, z],
        color: [light; 3],
        range: 30.0,
        radius: 0.02,
        ..PointLight::default()
    };
    small_things_stand_in(dark(), &[lamp(-4.0, 60.0)], (0.2, 4));
    // Another one of a fifth of its strength from the other side still lights what is behind the slab.
    small_things_stand_in(dark(), &[lamp(-4.0, 60.0), lamp(4.5, 12.0)], (0.6, 4));
}

#[test]
fn edges_are_antialiased_and_transparent_things_blend() {
    let _gpu = serial();
    let mut glow = grey(0.0, 1.0);
    glow.surface.emissive = [0.5; 3];
    let mut veil = Material {
        opacity: 0.5,
        ..glow.clone()
    };
    veil.surface.emissive = [0.5, 0.0, 0.0];
    let mut sheet = plane(1.0);
    for v in &mut sheet.vertices {
        v.position = [v.position[0], -v.position[2], 0.0];
        v.normal = [0.0, 0.0, 1.0];
    }
    let mut scene = capture(&World {
        meshes: vec![sheet],
        materials: vec![glow, veil],
        ..World::default()
    });
    let camera = Camera::look_at([0.0, 0.0, 5.0], [0.0; 3], 0.8);
    let tilted = |material, z| {
        let (s, c) = 0.2_f32.sin_cos();
        let transform = [[c, -s, 0.0, 0.0], [s, c, 0.0, 0.0], [0.0, 0.0, 1.0, z]];
        Instance {
            mesh: 0,
            material,
            transform,
            takes: 255,
        }
    };
    let mut env = dark();
    let black = [0.0; 3];
    let sky = &mut env.sky;
    (sky.zenith, sky.horizon, sky.below, sky.haze) = (black, black, black, black);
    let solid = [tilted(0, 0.0)];
    let frame = Frame {
        instances: &solid,
        ..Frame::new(camera, env)
    };
    let image = scene.capture(&frame, 200, 200).expect("render");
    let full = image.pixel(100, 100)[0];
    let steps: std::collections::BTreeSet<u8> =
        image.rgba.as_chunks::<4>().0.iter().map(|p| p[0]).collect();
    assert!((f32::from(full) - shown([0.5; 3])[0]).abs() < 2.0);
    // Three partial coverages lie between nothing and everything.
    let between = steps.iter().filter(|&&v| v > 12 && v < full - 12).count();
    assert!(between >= 3, "{steps:?}");

    let layered = [tilted(0, 0.0), tilted(1, 1.0)];
    let veiled = scene
        .capture(
            &Frame {
                instances: &layered,
                ..frame
            },
            200,
            200,
        )
        .expect("render");
    let expected = shown([0.5, 0.25, 0.25]);
    for (got, want) in veiled.pixel(100, 100).into_iter().zip(expected) {
        assert!(
            (f32::from(got) - want).abs() < 2.5,
            "{:?} {expected:?}",
            veiled.pixel(100, 100)
        );
    }
}

#[test]
fn timestamps_cover_the_whole_frame() {
    let _gpu = serial();
    let mut scene = capture(&busy_world());
    let supported = scene
        .renderer()
        .context()
        .features
        .contains(gpu::wgpu::Features::TIMESTAMP_QUERY);
    with_busy_frame(|frame| {
        scene.capture(frame, 640, 360).expect("render");
        let times = scene.renderer_mut().take_gpu_times();
        assert_eq!(times.is_some(), supported);
        if let Some(t) = times {
            assert!(t.scene_ms > 0.0 && t.total_ms < 1000.0, "{t:?}");
            assert!(t.total_ms >= t.scene_ms && t.total_ms >= t.post_ms, "{t:?}");
            assert_eq!(
                scene.renderer_mut().take_gpu_times(),
                None,
                "handed out once"
            );
        }
    });
}
