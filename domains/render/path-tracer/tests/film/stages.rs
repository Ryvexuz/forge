//! Nine pictures for judging how well noise is cleaned: what is hard for a cleaner, each in one of
//! them. They need textures, glass and hair, which the scenes for tracing in `mod.rs` leave out.

use std::path::Path;

use foundation::rng::Rng;
use gpu::compute_rt::{
    GpuHdriEnvMap, GpuRtMaterial, GpuTextureDesc, GpuTextureFilter, GpuTextureFormat, INVALID_ID,
    MAT_EMISSIVE, RtCamera, RtEnvironment, RtScene,
};
use mediaio::image::Image;
use mediaio::jpeg::decode_jpeg;
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png;
use scene::gltf::{GlbAlphaMode, GlbDocument, GlbTextureInfo, import_gltf_file};

use crate::film::{self, Shot, V, add, cross, daylight, dot, model, paint, sub, times, unit};

pub struct Stage {
    pub shot: Shot,
    pub sky: Option<GpuHdriEnvMap>,
    pub bounces: u32,
}

pub const NAMES: [&str; 9] = [
    "room", "hall", "helmet", "cloth", "hair", "glass", "page", "dark", "person",
];

/// Nothing if the model for it is not on this computer.
pub fn stage(name: &str) -> Option<Stage> {
    let plain = |shot: Shot, bounces: u32| Stage {
        shot,
        sky: None,
        bounces,
    };
    match name {
        "room" => Some(plain(film::room(), 6)),
        "hall" => Some(plain(hall()?, 6)),
        "helmet" => helmet(),
        "cloth" => Some(plain(cloth(), 5)),
        "hair" => Some(hair()),
        "glass" => Some(plain(glass(), 12)),
        "page" => Some(plain(page(), 4)),
        "dark" => Some(plain(dark(), 10)),
        "person" => Some(plain(person()?, 5)),
        _ => None,
    }
}

// ---------- Models with their pictures ----------

fn read_with_pictures(path: &Path) -> GlbDocument {
    let bytes = std::fs::read(path).expect("model");
    let folder = path.parent().expect("folder").to_owned();
    import_gltf_file(&bytes, |uri| {
        std::fs::read(folder.join(uri)).map_err(|e| e.to_string())
    })
    .expect("glTF")
}

/// Half as large until no side is longer than `most`, each new pixel the mean of four.
fn shrink(image: &Image, most: u32) -> (u32, u32, Vec<u8>) {
    let channels = image.channels as usize;
    let (mut wide, mut high) = (image.width as usize, image.height as usize);
    let mut all: Vec<[u8; 4]> = image
        .data
        .chunks_exact(channels)
        .map(|p| match channels {
            1 => [p[0], p[0], p[0], 255],
            2 => [p[0], p[0], p[0], p[1]],
            3 => [p[0], p[1], p[2], 255],
            _ => [p[0], p[1], p[2], p[3]],
        })
        .collect();
    while wide.max(high) > most as usize {
        let (w, h) = ((wide / 2).max(1), (high / 2).max(1));
        all = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w * 2, i / w * 2);
                let (right, below) = ((x + 1).min(wide - 1), (y + 1).min(high - 1));
                let four = [(x, y), (right, y), (x, below), (right, below)]
                    .map(|(x, y)| all[y * wide + x]);
                std::array::from_fn(|c| {
                    (four.iter().map(|p| u32::from(p[c])).sum::<u32>() / 4) as u8
                })
            })
            .collect();
        (wide, high) = (w, h);
    }
    (wide as u32, high as u32, all.into_flattened())
}

struct Pictures<'a> {
    model: &'a GlbDocument,
    most: u32,
    /// What was already added: picture, whether it is a colour, and its number.
    known: Vec<(usize, bool, u32)>,
}

impl Pictures<'_> {
    fn add(
        &mut self,
        scene: &mut RtScene,
        info: Option<GlbTextureInfo>,
        color: bool,
    ) -> Option<u32> {
        let picture = self.model.textures.get(info?.index).copied().flatten()?;
        if let Some(known) = self.known.iter().find(|k| (k.0, k.1) == (picture, color)) {
            return Some(known.2);
        }
        let read = self.model.images[picture].data.read().ok()?;
        let bytes: &[u8] = &read;
        let limits = DecodeLimits::standard_4k();
        let image = if bytes.starts_with(&[0x89, b'P']) {
            decode_png(bytes, &limits).ok()?
        } else {
            decode_jpeg(bytes, &limits).ok()?
        };
        if image.data.len()
            != image.width as usize * image.height as usize * image.channels as usize
        {
            return None;
        }
        let (width, height, rgba) = shrink(&image, self.most);
        let desc = GpuTextureDesc {
            width,
            height,
            format: if color {
                GpuTextureFormat::Rgba8Srgb
            } else {
                GpuTextureFormat::Rgba8Unorm
            },
            filter: GpuTextureFilter::Trilinear,
            ..GpuTextureDesc::default()
        };
        let number = scene.texture_atlas.add_rgba8(desc, &rgba).expect("texture");
        self.known.push((picture, color, number));
        Some(number)
    }
}

/// Every triangle that the file shows with its own look. No side of a texture gets longer than `most`.
fn add_with_pictures(scene: &mut RtScene, model: &GlbDocument, most: u32, place: impl Fn(V) -> V) {
    let mut pictures = Pictures {
        model,
        most,
        known: Vec::new(),
    };
    let turn = |v: V| sub(place(v), place([0.0; 3]));
    let first = scene.materials.len() as u32;
    for m in &model.materials {
        let c = m.base_color_factor;
        let mut out = GpuRtMaterial::metallic_roughness(
            [c[0], c[1], c[2]],
            m.metallic_factor,
            m.roughness_factor.max(0.05),
        );
        if let Some(t) = pictures.add(scene, m.base_color_texture, true) {
            out = out.with_albedo_tex(t);
            if m.alpha_mode != GlbAlphaMode::Opaque {
                let soft = m.alpha_mode == GlbAlphaMode::Blend;
                out = out.with_opacity_tex(t, m.alpha_cutoff, soft);
            }
        }
        if let Some(t) = pictures.add(scene, m.metallic_roughness_texture, false) {
            // Its red channel means nothing in glTF, and light finds dark corners by itself here.
            out = GpuRtMaterial {
                ao_tex: INVALID_ID,
                ..out.with_orm_packed(t)
            };
        }
        if let Some(t) = pictures.add(scene, m.normal_texture, false) {
            out = out.with_normal_tex(t, m.normal_scale);
        }
        if let Some(t) = pictures.add(scene, m.emissive_texture, true) {
            out = out.with_emissive_tex(t);
            out.emission = m.emissive_factor;
        }
        scene.add_material(out);
    }
    let bare = scene.add_material(paint([0.7; 3], 0.6));
    for (node, shown) in model.nodes.iter().zip(&model.shown) {
        let Some(mesh) = node.mesh.filter(|_| *shown) else {
            continue;
        };
        let m = &node.world_matrix;
        let moved = |v: V, one: f64| -> V {
            let v = v.map(f64::from);
            if node.skin.is_some() {
                return v.map(|v| v as f32);
            }
            std::array::from_fn(|r| {
                (m[r][0] * v[0] + m[r][1] * v[1] + m[r][2] * v[2] + m[r][3] * one) as f32
            })
        };
        for part in &model.meshes[mesh].primitives {
            let material = part.material.map_or(bare, |at| first + at as u32);
            for t in part.indices.as_chunks::<3>().0 {
                let t = t.map(|i| i as usize);
                let [a, b, c] = t.map(|i| place(moved(part.positions[i], 1.0)));
                let flat = cross(sub(b, a), sub(c, a));
                if dot(flat, flat) == 0.0 {
                    continue;
                }
                let n = t.map(|i| {
                    let n = part.normals.get(i).map_or(flat, |n| turn(moved(*n, 0.0)));
                    if dot(n, n) > 0.0 { n } else { flat }
                });
                let uv = t.map(|i| part.texcoords.get(i).copied().unwrap_or([0.0; 2]));
                scene.add_triangle_with_uvs(
                    a, b, c, n[0], n[1], n[2], uv[0], uv[1], uv[2], material,
                );
            }
        }
    }
}

/// A sun five times as strong as the sky, as on a clear day.
fn sunny() -> RtEnvironment {
    RtEnvironment {
        sun_half_angle_rad: 0.01,
        sun_radiance: [2.5e4, 2.3e4, 2.0e4],
        ..daylight()
    }
}

fn hall() -> Option<Shot> {
    let mut s = RtScene::new();
    let model = read_with_pictures(&model("Sponza/glTF/Sponza.gltf")?);
    add_with_pictures(&mut s, &model, 512, |p| p);
    Some(Shot {
        name: "hall",
        scene: s,
        camera: RtCamera::look_at([-6.5, 1.8, -0.2], [2.0, 2.4, 0.5], UP, 1.1, 0.0, 3.0),
        env: RtEnvironment {
            sun_dir: unit([0.15, 1.0, 0.25]),
            ..sunny()
        },
        lamp: None,
    })
}

/// Bare metal, glass and scratches under soft boxes.
fn helmet() -> Option<Stage> {
    let mut s = RtScene::new();
    let model = read_with_pictures(&model("DamagedHelmet/glTF-Binary/DamagedHelmet.glb")?);
    add_with_pictures(&mut s, &model, 1024, |p| p);
    let floor = s.add_material(paint([0.35; 3], 0.35));
    s.add_quad(
        [-6.0, -1.0, 6.0],
        [6.0, -1.0, 6.0],
        [6.0, -1.0, -6.0],
        [-6.0, -1.0, -6.0],
        floor,
    );
    let shot = Shot {
        name: "helmet",
        scene: s,
        camera: RtCamera::look_at([1.3, 0.6, 2.7], [0.0, -0.05, 0.0], UP, 0.75, 0.0, 3.0),
        env: RtEnvironment {
            enabled: true,
            hdri_enabled: true,
            ..RtEnvironment::default()
        },
        lamp: None,
    };
    Some(Stage {
        shot,
        sky: Some(GpuHdriEnvMap::studio_softbox_dome(512, 256)),
        bounces: 5,
    })
}

/// Somebody in working clothes in front of a wall, in the sun.
fn person() -> Option<Shot> {
    let mut s = RtScene::new();
    let model = read_with_pictures(&model("rocketbox/out/people/Construction_Male_03.glb")?);
    // The file has the figure lying on its back.
    add_with_pictures(&mut s, &model, 1024, |p| [p[0], p[2], -p[1]]);
    let ground = s.add_material(paint([0.35, 0.33, 0.30], 0.9));
    let wall = s.add_material(paint([0.55, 0.30, 0.22], 0.85));
    s.add_quad(
        [-9.0, 0.0, 9.0],
        [9.0, 0.0, 9.0],
        [9.0, 0.0, -9.0],
        [-9.0, 0.0, -9.0],
        ground,
    );
    let mut rng = Rng::from_seed(21);
    for row in 0..34 {
        for i in -16..16 {
            let x = i as f32 * 0.26 + if row % 2 == 0 { 0.0 } else { 0.13 };
            let (y, out) = (row as f32 * 0.085, rng.range_f32(0.0, 0.012));
            s.add_box([x, y, -1.6], [x + 0.25, y + 0.075, -1.0 + out], wall);
        }
    }
    Some(Shot {
        name: "person",
        scene: s,
        camera: RtCamera::look_at([0.5, 1.45, 2.1], [0.0, 1.25, 0.0], UP, 0.65, 0.0, 2.1),
        env: RtEnvironment {
            sun_dir: unit([0.7, 0.8, 0.65]),
            ..sunny()
        },
        lamp: None,
    })
}

// ---------- Made here ----------

const UP: V = [0.0, 1.0, 0.0];

pub fn lamp(s: &mut RtScene, bright: V) -> u32 {
    s.add_material(GpuRtMaterial {
        material_type: MAT_EMISSIVE,
        emission: bright,
        ..GpuRtMaterial::default()
    })
}

pub fn texture(s: &mut RtScene, side: u32, color: bool, at: impl Fn(u32, u32) -> V) -> u32 {
    let mut bytes = Vec::with_capacity((side * side * 4) as usize);
    for y in 0..side {
        for x in 0..side {
            bytes.extend(at(x, y).map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
            bytes.push(255);
        }
    }
    let desc = GpuTextureDesc {
        width: side,
        height: side,
        format: if color {
            GpuTextureFormat::Rgba8Srgb
        } else {
            GpuTextureFormat::Rgba8Unorm
        },
        filter: GpuTextureFilter::Trilinear,
        ..GpuTextureDesc::default()
    };
    s.texture_atlas.add_rgba8(desc, &bytes).expect("texture")
}

/// A surface over a square, `at` for each corner, with smooth normals.
pub fn sheet(
    s: &mut RtScene,
    parts: usize,
    repeat: f32,
    material: u32,
    at: impl Fn(f32, f32) -> V,
) {
    let step = 1.0 / parts as f32;
    let corner = |i: usize, k: usize| {
        let (u, v) = (i as f32 * step, k as f32 * step);
        let (x, y) = (
            sub(at(u + 1e-3, v), at(u - 1e-3, v)),
            sub(at(u, v + 1e-3), at(u, v - 1e-3)),
        );
        (at(u, v), unit(cross(x, y)), [u * repeat, v * repeat])
    };
    for k in 0..parts {
        for i in 0..parts {
            let [a, b, c, d] = [
                corner(i, k),
                corner(i + 1, k),
                corner(i + 1, k + 1),
                corner(i, k + 1),
            ];
            for (a, b, c) in [(a, b, c), (a, c, d)] {
                s.add_triangle_with_uvs(a.0, b.0, c.0, a.1, b.1, c.1, a.2, b.2, c.2, material);
            }
        }
    }
}

/// What a vase or a glass looks like from the side, turned around the vertical through `middle`.
pub fn turned(s: &mut RtScene, middle: V, outline: &[(f32, f32)], around: usize, material: u32) {
    let point = |(r, y): (f32, f32), i: usize| {
        let turn = i as f32 / around as f32 * std::f32::consts::TAU;
        add(middle, [r * turn.cos(), y, r * turn.sin()])
    };
    let slope = |k: usize| {
        let (a, b) = (
            outline[k.saturating_sub(1)],
            outline[(k + 1).min(outline.len() - 1)],
        );
        (b.1 - a.1, a.0 - b.0)
    };
    let normal = |k: usize, i: usize| {
        let turn = i as f32 / around as f32 * std::f32::consts::TAU;
        let (out, up) = slope(k);
        unit([out * turn.cos(), up + 1e-6, out * turn.sin()])
    };
    for k in 0..outline.len() - 1 {
        for i in 0..around {
            let [a, b, c, d] = [(k, i), (k, i + 1), (k + 1, i + 1), (k + 1, i)];
            let p = [a, b, c, d].map(|(k, i)| point(outline[k], i));
            let n = [a, b, c, d].map(|(k, i)| normal(k, i));
            for [x, y, z] in [[0, 2, 1], [0, 3, 2]] {
                let flat = cross(sub(p[y], p[x]), sub(p[z], p[x]));
                if dot(flat, flat) > 0.0 {
                    s.add_triangle_with_normals(p[x], p[y], p[z], n[x], n[y], n[z], material);
                }
            }
        }
    }
}

/// Two yarns over and under each other, on a curtain with folds and on a cushion.
fn cloth() -> Shot {
    let mut s = RtScene::new();
    // Eight by eight threads, each 16 wide.
    let over = |x: u32, y: u32| (x / 16 + y / 16).is_multiple_of(2);
    let high = |x: u32, y: u32| {
        let across = if over(x, y) { x % 16 } else { y % 16 } as f32 / 16.0;
        let along = if over(x, y) { y % 16 } else { x % 16 } as f32 / 16.0;
        (std::f32::consts::PI * across).sin() * (0.55 + 0.45 * (std::f32::consts::PI * along).sin())
    };
    let bumps = texture(&mut s, 128, false, |x, y| {
        let slope = |dx: u32, dy: u32| high((x + dx) % 128, (y + dy) % 128) - high(x, y);
        let n = unit([-slope(1, 0) * 3.0, -slope(0, 1) * 3.0, 1.0]);
        n.map(|v| v * 0.5 + 0.5)
    });
    let two = |a: V, b: V| {
        move |x: u32, y: u32| times(if over(x, y) { a } else { b }, 0.55 + 0.45 * high(x, y))
    };
    let red = texture(
        &mut s,
        128,
        true,
        two([0.85, 0.30, 0.22], [0.93, 0.82, 0.66]),
    );
    let blue = texture(
        &mut s,
        128,
        true,
        two([0.22, 0.32, 0.55], [0.55, 0.62, 0.72]),
    );
    let yarn = |t: u32| {
        GpuRtMaterial::cloth([1.0; 3], 0.8, [0.25; 3], 0.4, 0.0, 0.0)
            .with_albedo_tex(t)
            .with_normal_tex(bumps, 1.0)
    };
    let (curtain, cushion) = (s.add_material(yarn(red)), s.add_material(yarn(blue)));
    let wood = s.add_material(paint([0.42, 0.28, 0.17], 0.35));
    let wall = s.add_material(paint([0.7, 0.7, 0.66], 0.9));
    let window = lamp(&mut s, [14.0, 13.5, 12.5]);
    s.add_quad(
        [-3.0, 0.0, 3.0],
        [3.0, 0.0, 3.0],
        [3.0, 0.0, -1.5],
        [-3.0, 0.0, -1.5],
        wood,
    );
    s.add_quad(
        [-3.0, 0.0, -1.5],
        [3.0, 0.0, -1.5],
        [3.0, 3.0, -1.5],
        [-3.0, 3.0, -1.5],
        wall,
    );
    s.add_quad(
        [2.4, 0.6, 1.6],
        [2.4, 0.6, 0.2],
        [2.4, 2.2, 0.2],
        [2.4, 2.2, 1.6],
        window,
    );
    sheet(&mut s, 260, 14.0, curtain, |u, v| {
        let fold = (u * 34.0 + (v * 3.0).sin() * 0.6).sin() * (0.05 + 0.05 * v);
        [-1.5 + 2.0 * u, 2.6 - 2.5 * v, -0.9 + fold]
    });
    sheet(&mut s, 180, 7.0, cushion, |u, v| {
        let (x, y) = (u * 2.0 - 1.0, v * 2.0 - 1.0);
        let thick = ((1.0 - x.powi(4)).max(0.0) * (1.0 - y.powi(4)).max(0.0)).sqrt();
        let dent = 0.10 * (-6.0 * (x * x + y * y)).exp();
        [0.55 + 0.38 * x, 0.02 + 0.24 * thick - dent, 0.25 - 0.38 * y]
    });
    Shot {
        name: "cloth",
        scene: s,
        camera: RtCamera::look_at([0.75, 1.15, 1.9], [0.0, 0.62, -0.4], UP, 0.7, 0.0, 2.2),
        env: RtEnvironment::default(),
        lamp: None,
    }
}

/// Six thousand strands on a ball, as ribbons that face the camera.
fn hair() -> Stage {
    let mut s = RtScene::new();
    let eye = [0.42, 1.80, 0.52];
    let brown = s.add_material(GpuRtMaterial::hair([0.36, 0.20, 0.10], 0.25, 0.35, 0.05));
    let blond = s.add_material(GpuRtMaterial::hair([0.72, 0.52, 0.28], 0.22, 0.35, 0.05));
    let head = s.add_material(paint([0.45, 0.32, 0.26], 0.6));
    s.add_uv_sphere([0.0, 1.70, 0.0], 0.0995, 64, 96, head);
    for piece in film::hair(9000) {
        let along = sub(piece.p1, piece.p0);
        let (a, b) = (sub(eye, piece.p0), sub(eye, piece.p1));
        let [wide_a, wide_b] =
            [(a, piece.r0), (b, piece.r1)].map(|(to, r)| times(unit(cross(along, to)), r * 2.2));
        let (na, nb) = (unit(cross(wide_a, along)), unit(cross(wide_b, along)));
        let t = unit(along);
        let [a0, a1] = [sub(piece.p0, wide_a), add(piece.p0, wide_a)];
        let [b0, b1] = [sub(piece.p1, wide_b), add(piece.p1, wide_b)];
        let material = if piece.strand_id % 5 == 0 {
            blond
        } else {
            brown
        };
        let (u0, u1) = (piece.u0, piece.u1);
        s.add_triangle_full(
            a0,
            a1,
            b1,
            na,
            na,
            nb,
            t,
            t,
            t,
            1.0,
            [0.0, u0],
            [1.0, u0],
            [1.0, u1],
            0,
            material,
        );
        s.add_triangle_full(
            a0,
            b1,
            b0,
            na,
            nb,
            nb,
            t,
            t,
            t,
            1.0,
            [0.0, u0],
            [1.0, u1],
            [0.0, u1],
            0,
            material,
        );
    }
    let shot = Shot {
        name: "hair",
        scene: s,
        camera: RtCamera::look_at(eye, [0.0, 1.66, 0.0], UP, 0.5, 0.0, 0.7),
        env: RtEnvironment {
            enabled: true,
            hdri_enabled: true,
            ..RtEnvironment::default()
        },
        lamp: None,
    };
    Stage {
        shot,
        sky: Some(GpuHdriEnvMap::studio_softbox_dome(512, 256)),
        bounces: 8,
    }
}

/// Glasses, a bottle and marbles on a table, with the light that they gather.
fn glass() -> Shot {
    let mut s = RtScene::new();
    let table = s.add_material(paint([0.62, 0.58, 0.52], 0.5));
    let wall = s.add_material(paint([0.32, 0.36, 0.42], 0.9));
    let clear = s.add_material(GpuRtMaterial::dielectric([1.0; 3], 1.5).with_roughness(0.0));
    let green = GpuRtMaterial::dielectric([1.0; 3], 1.5).with_roughness(0.0);
    let green = s.add_material(green.with_absorption([14.0, 3.0, 9.0]));
    let brass = s.add_material(GpuRtMaterial::metallic_roughness(
        [0.9, 0.7, 0.35],
        1.0,
        0.15,
    ));
    // Large, or what glass gathers on the table takes for ever to be free of noise.
    let bulb = lamp(&mut s, [8.5, 7.5, 6.0]);
    s.add_quad(
        [-2.0, 0.0, 1.5],
        [2.0, 0.0, 1.5],
        [2.0, 0.0, -1.0],
        [-2.0, 0.0, -1.0],
        table,
    );
    s.add_quad(
        [-2.0, 0.0, -1.0],
        [2.0, 0.0, -1.0],
        [2.0, 2.0, -1.0],
        [-2.0, 2.0, -1.0],
        wall,
    );
    s.add_uv_sphere([-0.75, 0.85, -0.35], 0.22, 24, 32, bulb);
    // A tumbler: outside up, then inside down.
    let tumbler = [
        (0.0, 0.002),
        (0.062, 0.002),
        (0.066, 0.006),
        (0.075, 0.16),
        (0.0765, 0.1625),
        (0.073, 0.16),
        (0.064, 0.022),
        (0.060, 0.018),
        (0.0, 0.018),
    ];
    turned(&mut s, [-0.12, 0.0, 0.10], &tumbler, 96, clear);
    let bottle = [
        (0.0, 0.002),
        (0.066, 0.002),
        (0.072, 0.010),
        (0.072, 0.26),
        (0.064, 0.32),
        (0.026, 0.40),
        (0.025, 0.50),
        (0.021, 0.50),
        (0.022, 0.40),
        (0.058, 0.32),
        (0.066, 0.26),
        (0.066, 0.016),
        (0.060, 0.012),
        (0.0, 0.012),
    ];
    turned(&mut s, [0.22, 0.0, -0.20], &bottle, 96, green);
    for (x, z, r, of) in [
        (0.10, 0.28, 0.035, clear),
        (0.21, 0.22, 0.028, green),
        (0.02, 0.36, 0.022, clear),
        (0.30, 0.10, 0.045, brass),
    ] {
        s.add_uv_sphere([x, r + 0.0005, z], r, 64, 96, of);
    }
    Shot {
        name: "glass",
        scene: s,
        camera: RtCamera::look_at([0.28, 0.42, 1.0], [0.05, 0.10, 0.0], UP, 0.62, 0.0, 1.1),
        env: RtEnvironment::default(),
        lamp: None,
    }
}

/// Capital letters as five columns of seven dots, the lowest bit on top.
const LETTERS: [(char, [u8; 5]); 27] = [
    ('A', [0x7E, 0x11, 0x11, 0x11, 0x7E]),
    ('B', [0x7F, 0x49, 0x49, 0x49, 0x36]),
    ('C', [0x3E, 0x41, 0x41, 0x41, 0x22]),
    ('D', [0x7F, 0x41, 0x41, 0x22, 0x1C]),
    ('E', [0x7F, 0x49, 0x49, 0x49, 0x41]),
    ('F', [0x7F, 0x09, 0x09, 0x09, 0x01]),
    ('G', [0x3E, 0x41, 0x49, 0x49, 0x7A]),
    ('H', [0x7F, 0x08, 0x08, 0x08, 0x7F]),
    ('I', [0x00, 0x41, 0x7F, 0x41, 0x00]),
    ('J', [0x20, 0x40, 0x41, 0x3F, 0x01]),
    ('K', [0x7F, 0x08, 0x14, 0x22, 0x41]),
    ('L', [0x7F, 0x40, 0x40, 0x40, 0x40]),
    ('M', [0x7F, 0x02, 0x0C, 0x02, 0x7F]),
    ('N', [0x7F, 0x04, 0x08, 0x10, 0x7F]),
    ('O', [0x3E, 0x41, 0x41, 0x41, 0x3E]),
    ('P', [0x7F, 0x09, 0x09, 0x09, 0x06]),
    ('Q', [0x3E, 0x41, 0x51, 0x21, 0x5E]),
    ('R', [0x7F, 0x09, 0x19, 0x29, 0x46]),
    ('S', [0x46, 0x49, 0x49, 0x49, 0x31]),
    ('T', [0x01, 0x01, 0x7F, 0x01, 0x01]),
    ('U', [0x3F, 0x40, 0x40, 0x40, 0x3F]),
    ('V', [0x1F, 0x20, 0x40, 0x20, 0x1F]),
    ('W', [0x3F, 0x40, 0x38, 0x40, 0x3F]),
    ('X', [0x63, 0x14, 0x08, 0x14, 0x63]),
    ('Y', [0x07, 0x08, 0x70, 0x08, 0x07]),
    ('Z', [0x61, 0x51, 0x49, 0x45, 0x43]),
    (' ', [0; 5]),
];

/// Printed pages under a lamp, some out of focus.
fn page() -> Shot {
    let mut s = RtScene::new();
    let words = "THE QUICK BROWN FOX JUMPS OVER THE LAZY DOG WHILE FIVE BOXING WIZARDS PACK MY BOX WITH A DOZEN LIQUOR JUGS AND SPHINX OF BLACK QUARTZ JUDGE MY VOW ";
    let letters: Vec<[u8; 5]> = words
        .chars()
        .map(|c| LETTERS.iter().find(|l| l.0 == c).map_or([0; 5], |l| l.1))
        .collect();
    let side = 1024;
    let print = texture(&mut s, side, true, |x, y| {
        // Dots of 2 by 2, letters of 6 by 11 dots, and a margin. The heading is four times as large.
        let ink = |x: u32, y: u32, dot: u32, first: usize| {
            let (column, row) = (x / dot / 6, y / dot / 11);
            let (dx, dy) = (x / dot % 6, y / dot % 11);
            let letter = letters[(first + column as usize + row as usize * 71) % letters.len()];
            dx < 5 && dy < 7 && letter[dx as usize] >> dy & 1 == 1
        };
        let margin = 64;
        let inside = (margin..side - margin).contains(&x) && (margin..side - margin).contains(&y);
        let dark = inside
            && if y < margin + 88 {
                ink(x - margin, y - margin, 8, 4) && y < margin + 56
            } else {
                ink(x - margin, y - margin - 88, 2, 0)
            };
        if dark {
            [0.12, 0.11, 0.13]
        } else {
            [0.93, 0.91, 0.86]
        }
    });
    let paper = s.add_material(paint([1.0; 3], 0.8).with_albedo_tex(print));
    let desk = s.add_material(paint([0.20, 0.12, 0.08], 0.3));
    let shade = lamp(&mut s, [30.0, 26.0, 20.0]);
    s.add_quad(
        [-2.0, 0.0, 2.0],
        [2.0, 0.0, 2.0],
        [2.0, 0.0, -2.0],
        [-2.0, 0.0, -2.0],
        desk,
    );
    let square = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
    for (i, (x, z, turn)) in [
        (-0.02, 0.05, 0.12_f32),
        (0.36, -0.22, -0.35),
        (-0.40, -0.30, 0.5),
    ]
    .into_iter()
    .enumerate()
    {
        let (sin, cos) = turn.sin_cos();
        let y = 0.001 + 0.0006 * i as f32;
        let at = |a: f32, b: f32| {
            [
                x + 0.15 * (a * cos + b * sin),
                y,
                z + 0.15 * (b * cos - a * sin),
            ]
        };
        let [a, b, c, d] = square;
        s.add_quad_with_uvs(
            at(-1.0, 1.0),
            at(1.0, 1.0),
            at(1.0, -1.0),
            at(-1.0, -1.0),
            a,
            b,
            c,
            d,
            paper,
        );
    }
    s.add_quad(
        [-0.5, 0.9, -0.5],
        [-0.2, 0.9, -0.5],
        [-0.2, 0.9, -0.2],
        [-0.5, 0.9, -0.2],
        shade,
    );
    Shot {
        name: "page",
        scene: s,
        camera: RtCamera::look_at([0.06, 0.42, 0.42], [0.02, 0.0, 0.0], UP, 0.62, 0.006, 0.56),
        env: RtEnvironment {
            enabled: true,
            zenith: [0.05; 3],
            horizon: [0.04, 0.05, 0.07],
            ..RtEnvironment::default()
        },
        lamp: None,
    }
}

/// A dark room that gets its light through a door that stands half open.
fn dark() -> Shot {
    let mut s = RtScene::new();
    let wall = s.add_material(paint([0.72, 0.70, 0.66], 0.9));
    let floor = s.add_material(paint([0.38, 0.24, 0.15], 0.3));
    let red = s.add_material(paint([0.55, 0.12, 0.10], 0.7));
    let steel = s.add_material(GpuRtMaterial::metallic_roughness(
        [0.7, 0.7, 0.72],
        1.0,
        0.25,
    ));
    let bright = lamp(&mut s, [15.0, 13.8, 11.5]);
    let (w, h) = (2.2, 2.6);
    s.add_quad(
        [-w, 0.0, 3.0],
        [w, 0.0, 3.0],
        [w, 0.0, -5.0],
        [-w, 0.0, -5.0],
        floor,
    );
    s.add_quad([-w, h, -5.0], [w, h, -5.0], [w, h, 3.0], [-w, h, 3.0], wall);
    s.add_quad(
        [-w, 0.0, 3.0],
        [-w, 0.0, -5.0],
        [-w, h, -5.0],
        [-w, h, 3.0],
        wall,
    );
    s.add_quad(
        [w, 0.0, -5.0],
        [w, 0.0, 3.0],
        [w, h, 3.0],
        [w, h, -5.0],
        wall,
    );
    s.add_quad(
        [w, 0.0, 3.0],
        [-w, 0.0, 3.0],
        [-w, h, 3.0],
        [w, h, 3.0],
        wall,
    );
    s.add_quad(
        [-w, 0.0, -5.0],
        [w, 0.0, -5.0],
        [w, h, -5.0],
        [-w, h, -5.0],
        wall,
    );
    // The wall between with its opening, and the door in it.
    s.add_box([-w, 0.0, -2.1], [0.2, h, -2.0], wall);
    s.add_box([1.1, 0.0, -2.1], [w, h, -2.0], wall);
    s.add_box([0.2, 2.05, -2.1], [1.1, h, -2.0], wall);
    let (sin, cos) = 1.0_f32.sin_cos();
    let door = |along: f32, y: f32, thick: f32| {
        [
            1.1 - along * cos + thick * sin,
            y,
            -2.0 + along * sin + thick * cos,
        ]
    };
    let corners = [(0.0, 0.0), (0.9, 0.0), (0.9, 0.04), (0.0, 0.04)];
    for i in 0..4 {
        let ((a, s0), (b, s1)) = (corners[i], corners[(i + 1) % 4]);
        s.add_quad(
            door(a, 0.01, s0),
            door(b, 0.01, s1),
            door(b, 2.04, s1),
            door(a, 2.04, s0),
            red,
        );
    }
    s.add_quad(
        [-0.8, h - 0.02, -4.2],
        [0.8, h - 0.02, -4.2],
        [0.8, h - 0.02, -3.0],
        [-0.8, h - 0.02, -3.0],
        bright,
    );
    s.add_box([-1.9, 0.0, -1.7], [-1.0, 0.75, -0.9], red);
    s.add_uv_sphere([-1.45, 0.95, -1.3], 0.2, 64, 96, steel);
    for i in 0..7 {
        s.add_box(
            [-2.15, 0.0, -0.4 + 0.3 * i as f32],
            [-1.95, 1.0 + 0.12 * i as f32, -0.18 + 0.3 * i as f32],
            floor,
        );
    }
    s.add_uv_sphere([0.3, 0.3, -0.5], 0.3, 64, 96, wall);
    Shot {
        name: "dark",
        scene: s,
        camera: RtCamera::look_at([0.9, 1.5, 2.7], [-0.35, 0.85, -1.2], UP, 0.9, 0.0, 3.0),
        env: RtEnvironment::default(),
        lamp: None,
    }
}
