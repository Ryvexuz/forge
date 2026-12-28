//! Reference pictures of `gpu::scene`: the Khronos metal-rough spheres and a studio-lit set of
//! test objects. Usage: `scene_materials <directory> [MetalRoughSpheres.glb]`.
//!
//! Writes PNGs and `scene_materials.txt`, which records camera, light, exposure and tone curve.
use gpu::scene::{
    Camera, Environment, Frame, Instance, Material, Mesh, PointLight, Projection, SceneCapture,
    Surface, SurfaceTexture, Texture, Vertex, World,
};
use mediaio::limits::DecodeLimits;
use mediaio::png::{decode_png_raw, export_rgba_png_bytes};
use std::error::Error;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1).map(PathBuf::from);
    let dir = args.next().ok_or("expected an output directory")?;
    std::fs::create_dir_all(&dir)?;
    let mut scene = SceneCapture::new()?;
    let adapter = &scene.renderer().context().adapter_info;
    gpu::require_named_adapter(&adapter.name)?;
    let mut notes = format!(
        "Rendered by platform/gpu/examples/scene_materials.rs through gpu::scene.\n\
         Adapter: {} ({})\n\
         Units: metres, +Y up, right-handed. Light colours are linear irradiance.\n\
         Tone curve: Khronos PBR Neutral, then sRGB. 4x MSAA, weighted resolve.\n",
        adapter.name, adapter.backend
    );
    studio(&mut scene, &dir, &mut notes)?;
    if let Some(glb) = args.next() {
        spheres(&mut scene, &glb, &dir, &mut notes)?;
    }
    std::fs::write(dir.join("scene_materials.txt"), notes)?;
    Ok(())
}

fn save(
    scene: &mut SceneCapture,
    frame: &Frame,
    (w, h): (u32, u32),
    path: &Path,
    notes: &mut String,
) -> Result<()> {
    let image = scene.capture(frame, w, h)?;
    std::fs::write(path, export_rgba_png_bytes(w, h, &image.rgba)?)?;
    let env = &frame.environment;
    writeln!(
        notes,
        "\n{} ({w}x{h})\nCamera: {:?}\nSun: {:?}\nSky: {:?}\nFog: {:?}\nPost: {:?}\nLights: {:#?}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        frame.camera,
        env.sun,
        env.sky,
        env.fog,
        env.post,
        frame.lights,
    )?;
    if let Some(t) = scene.renderer_mut().take_gpu_times() {
        println!("{}: GPU {:.2} ms {t:?}", path.display(), t.total_ms);
    }
    Ok(())
}

/// A soft grey room: key from the upper left, wide cool fill, bright rim from behind.
fn studio_light() -> (Environment, Vec<PointLight>) {
    let mut env = Environment::default();
    env.sun.direction = [-0.55, 0.95, 0.75];
    env.sun.color = [2.3, 2.2, 2.08];
    env.sun.shadow_distance = 14.0;
    env.sun.size = 0.05;
    let sky = &mut env.sky;
    sky.zenith = [0.80, 0.81, 0.83];
    sky.horizon = [0.50, 0.50, 0.50];
    sky.haze = [0.44, 0.44, 0.44];
    sky.below = [0.44, 0.44, 0.44];
    sky.ground = [0.30, 0.30, 0.30];
    sky.glow_strength = 0.0;
    sky.disc = 0.0;
    sky.clouds = None;
    sky.ambient = 0.85;
    env.fog.limit = 1.0;
    env.fog.start = 7.0;
    env.fog.range = 9.0;
    env.fog.falloff = 0.0;
    env.post.bloom = 0.02;
    let lights = vec![
        PointLight {
            position: [4.5, 2.6, 4.0],
            color: [7.0, 7.4, 8.2],
            range: 20.0,
            radius: 1.2,
            shadow: true,
            ..PointLight::default()
        },
        PointLight {
            position: [2.5, 3.8, -4.5],
            color: [16.0, 15.6, 15.0],
            range: 20.0,
            radius: 0.8,
            shadow: true,
            ..PointLight::default()
        },
    ];
    (env, lights)
}

/// A weave with a normal, for cloth.
fn weave(size: usize) -> Texture {
    let threads = 32.0;
    let at = |i: usize| (i as f32 + 0.5) / size as f32 * threads;
    let height = |x: usize, y: usize| {
        let (u, v) = (at(x % size), at(y % size));
        let over = (u.floor() + v.floor()) as i32 % 2 == 0;
        let (along, across) = if over { (u, v) } else { (v, u) };
        let arch = |t: f32| (t.fract() * std::f32::consts::PI).sin();
        0.4 + 0.6 * arch(along) * arch(across).sqrt()
    };
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    let (mut color, mut detail) = (Vec::new(), Vec::new());
    for (x, y) in (0..size).flat_map(|y| (0..size).map(move |x| (x, y))) {
        let h = height(x, y);
        let dx = height(x + size - 1, y) - height(x + 1, y);
        let dy = height(x, y + size - 1) - height(x, y + 1);
        let len = (dx * dx + dy * dy + 1.0).sqrt();
        let tone = byte(0.88 + 0.12 * h);
        color.push([tone, tone, tone, byte(h)]);
        detail.push([
            byte(0.5 + 0.5 * dx / len),
            byte(0.5 + 0.5 * dy / len),
            255,
            255,
        ]);
    }
    Texture::new(size, color, detail).expect("a power of two")
}

/// A floor that curves up into a wall, so there is no line behind the objects.
fn backdrop() -> Mesh {
    let mut profile = vec![[0.0_f32, 9.0_f32, 0.0_f32, 1.0_f32], [0.0, -3.0, 0.0, 1.0]];
    for i in 1..=24 {
        let (s, c) = (i as f32 / 24.0 * std::f32::consts::FRAC_PI_2).sin_cos();
        profile.push([3.0 * (1.0 - c), -3.0 - 3.0 * s, s, c]);
    }
    profile.push([9.0, -6.0, 1.0, 0.0]);
    let mut mesh = Mesh::default();
    for [y, z, nz, ny] in profile {
        for x in [-14.0, 14.0] {
            mesh.vertices.push(Vertex::new([x, y, z], [0.0, ny, nz]));
        }
    }
    for row in 0..mesh.vertices.len() as u32 / 2 - 1 {
        let a = row * 2;
        mesh.indices.extend([a, a + 1, a + 2, a + 1, a + 3, a + 2]);
    }
    mesh
}

/// A hanging sheet with soft folds.
fn drape() -> Mesh {
    let (nx, ny) = (160_u32, 80_u32);
    let shape = |u: f32, v: f32| {
        let fold = (u * 21.0 + (v * 2.2).sin() * 1.1).sin() * 0.075
            + (u * 47.0 - v * 1.7).sin() * 0.016
            + (u * 9.0 + 0.6).sin() * 0.05;
        [(u - 0.5) * 1.7, 1.62 - 1.55 * v, fold * (0.35 + 0.65 * v)]
    };
    let mut mesh = Mesh::default();
    for j in 0..=ny {
        for i in 0..=nx {
            let (u, v) = (i as f32 / nx as f32, j as f32 / ny as f32);
            let p = shape(u, v);
            let (a, b) = (shape(u + 1e-3, v), shape(u, v + 1e-3));
            let [ex, ey]: [[f32; 3]; 2] = [a, b].map(|q| std::array::from_fn(|k| q[k] - p[k]));
            let n = [
                ey[1] * ex[2] - ey[2] * ex[1],
                ey[2] * ex[0] - ey[0] * ex[2],
                ey[0] * ex[1] - ey[1] * ex[0],
            ];
            mesh.vertices.push(Vertex {
                uv: [u * 1.7, v * 1.55],
                ..Vertex::new(p, n)
            });
        }
    }
    for j in 0..ny {
        for i in 0..nx {
            let a = j * (nx + 1) + i;
            mesh.indices
                .extend([a, a + nx + 1, a + 1, a + 1, a + nx + 1, a + nx + 2]);
        }
    }
    mesh
}

fn studio(scene: &mut SceneCapture, dir: &Path, notes: &mut String) -> Result<()> {
    let plain = |base_color, roughness, metallic| -> Material {
        Surface {
            base_color,
            roughness,
            metallic,
            ..Surface::default()
        }
        .into()
    };
    let textured = |base_color, roughness, index, tile, relief, projection| -> Material {
        let texture = Some(SurfaceTexture {
            index,
            projection,
            tile,
            relief,
        });
        Surface {
            base_color,
            roughness,
            texture,
            ..Surface::default()
        }
        .into()
    };
    let mut world = World {
        meshes: vec![
            backdrop(),
            Mesh::sphere(0.30, 96),
            Mesh::cuboid([0.26; 3]),
            drape(),
        ],
        materials: vec![
            plain([0.42; 3], 0.85, 0.0),
            textured([0.86, 0.86, 0.87], 0.92, 0, 0.12, 0.8, Projection::Uv),
            textured([0.30, 0.29, 0.28], 0.75, 1, 0.9, 1.0, Projection::World),
            plain([0.62, 0.30, 0.20], 0.42, 0.0),
        ],
        textures: vec![weave(512), Texture::rock(512)],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(3, 1, [0.0, 0.0, -1.7]),
            Instance::at(2, 2, [-1.75, 0.26, -0.8]).turned(0.5),
            Instance::at(2, 3, [1.75, 0.26, -0.8]).turned(-0.4),
        ],
        ..World::default()
    };
    // Roughness rises from left to right: polished metal behind, lacquer in front.
    for i in 0..6 {
        let roughness = 0.06 + i as f32 * 0.17;
        let x = (i as f32 - 2.5) * 0.74;
        for (color, metallic, z) in [
            ([0.95, 0.78, 0.48], 1.0, -0.2),
            ([0.10, 0.19, 0.34], 0.0, 0.75),
        ] {
            world
                .instances
                .push(Instance::at(1, world.materials.len() as u32, [x, 0.30, z]));
            world.materials.push(plain(color, roughness, metallic));
        }
    }
    scene.load(&world)?;
    let (env, lights) = studio_light();
    let camera = Camera::look_at([0.0, 1.55, 5.4], [0.0, 0.62, 0.0], 0.62);
    let frame = Frame {
        lights: &lights,
        ..Frame::new(camera, env)
    };
    save(
        scene,
        &frame,
        (1920, 1080),
        &dir.join("studio_materials.png"),
        notes,
    )?;
    let near = Camera::look_at([-0.5, 1.15, 0.9], [-0.15, 0.95, -1.7], 0.5);
    save(
        scene,
        &Frame {
            camera: near,
            ..frame
        },
        (1920, 1080),
        &dir.join("studio_fabric.png"),
        notes,
    )
}

/// Decodes one of the model's images to a square power of two.
fn image(document: &scene::gltf::GlbDocument, texture: usize) -> Result<(usize, Vec<[u8; 4]>)> {
    let source = document
        .textures
        .get(texture)
        .copied()
        .flatten()
        .ok_or("texture source")?;
    let png = decode_png_raw(
        &document.images[source].data.read()?,
        &DecodeLimits::standard_4k(),
    )?;
    let rgba = png.to_rgba16()?;
    let (w, h) = (png.width as usize, png.height as usize);
    let size = w.max(h).next_power_of_two().min(2048);
    let texels: Vec<_> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|t| t.map(|v| (v >> 8) as u8))
        .collect();
    // Nearest is exact for images that already fit, which these do.
    let out = (0..size * size).map(|i| texels[(i / size * h / size) * w + i % size * w / size]);
    Ok((size, out.collect()))
}

fn spheres(scene: &mut SceneCapture, glb: &Path, dir: &Path, notes: &mut String) -> Result<()> {
    let document = scene::gltf::import_glb(&std::fs::read(glb)?).map_err(|e| format!("{e:?}"))?;
    let mut world = World::default();
    for m in &document.materials {
        let index = world.textures.len() as u32;
        let base = m
            .base_color_texture
            .map(|t| image(&document, t.index))
            .transpose()?;
        let rough = m
            .metallic_roughness_texture
            .map(|t| image(&document, t.index))
            .transpose()?;
        let size = base
            .as_ref()
            .or(rough.as_ref())
            .map_or(1, |(size, _)| *size);
        let white = || vec![[255; 4]; size * size];
        let base = base.map_or_else(white, |(_, texels)| texels);
        let rough = rough.map_or_else(white, |(_, texels)| texels);
        let color = base.iter().map(|&[r, g, b, _]| [r, g, b, 255]).collect();
        // glTF keeps roughness in green and metalness in blue. The model has no normal map.
        let detail = rough.iter().map(|&[_, g, b, _]| [128, 128, g, b]).collect();
        world
            .textures
            .push(Texture::new(size, color, detail).ok_or("texture sizes differ")?);
        let [r, g, b, _] = m.base_color_factor;
        world.materials.push(
            Surface {
                base_color: [r, g, b],
                roughness: m.roughness_factor,
                metallic: m.metallic_factor,
                texture: Some(SurfaceTexture {
                    index,
                    projection: Projection::Uv,
                    tile: 1.0,
                    relief: 0.0,
                }),
                ..Surface::default()
            }
            .into(),
        );
    }
    for node in &document.nodes {
        let Some(mesh) = node.mesh else {
            continue;
        };
        // Rows of a matrix that takes column vectors.
        let m = node.world_matrix;
        let transform = std::array::from_fn(|r| std::array::from_fn(|c| m[r][c] as f32));
        for p in &document.meshes[mesh].primitives {
            let vertices = p.positions.iter().enumerate().map(|(i, &position)| {
                let uv = p.texcoords.get(i).copied().unwrap_or([0.0; 2]);
                Vertex {
                    uv,
                    ..Vertex::new(position, p.normals[i])
                }
            });
            world.instances.push(Instance {
                mesh: world.meshes.len() as u32,
                material: p.material.unwrap_or(0) as u32,
                transform,
                takes: u8::MAX,
            });
            world.meshes.push(Mesh {
                vertices: vertices.collect(),
                indices: p.indices.clone(),
            });
        }
    }
    scene.load(&world)?;
    // Straight on, as in the sample viewer's screenshot.
    let camera = Camera::look_at([0.0, 0.0, 13.5], [0.0, 0.0, 0.0], 0.75);
    let mut day = Environment::default();
    day.sun.direction = [-0.4, 0.8, 0.9];
    day.sun.shadow_distance = 40.0;
    day.fog.limit = 0.0;
    save(
        scene,
        &Frame::new(camera, day),
        (1024, 1024),
        &dir.join("metal_rough_spheres_day.png"),
        notes,
    )?;
    let (studio, _) = studio_light();
    let mut studio = studio;
    studio.fog.limit = 0.0;
    studio.sun.shadow_distance = 40.0;
    save(
        scene,
        &Frame::new(camera, studio),
        (1024, 1024),
        &dir.join("metal_rough_spheres_studio.png"),
        notes,
    )
}
