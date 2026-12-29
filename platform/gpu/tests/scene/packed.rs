//! Compressed pictures: they look like the ones they are made from, and are kept on the disk.
use super::decals::{floor, on_ground, view};
use super::graphs::{all, def, word};
use super::ground::{gap, ground, hills};
use super::models::{File, HERE, ball, front, shot, surrounded};
use super::*;
use foundation::file_bytes::FileBytes;
use gpu::scene::{
    Decal, DecalPicture, GroundLayer, Model, ModelId, Panorama, Particle, ParticleBatch,
    ParticleLook, Picture, PictureFile, Placed, Smoothing,
};
use gpu::{GpuContext, GpuContextOptions};
use materials::{As, Parameter, ParameterKind, PictureOf, Wrap, compile};
use picture_blocks::{Care, File as Ktx2, Kind, Store, Sum, pack};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

pub(super) struct Folder(pub(super) PathBuf);

impl Folder {
    pub(super) fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("packed-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        Self(path)
    }

    /// Has the scene keep its pictures here. Nothing is compressed before `finish`, however long the first
    /// image takes.
    pub(super) fn hold(&self, scene: &mut SceneCapture) -> Arc<Store> {
        let store = Arc::new(Store::new([self.0.clone()]));
        store.hold(true);
        let renderer = scene.renderer_mut();
        renderer.compress_pictures(Some(store.clone()));
        store
    }

    /// The pictures with their sizes and when they were written, in the order of their names.
    fn files(&self) -> Vec<(PathBuf, u64, SystemTime)> {
        let entries = std::fs::read_dir(&self.0).into_iter().flatten().flatten();
        let mut all: Vec<_> = entries
            .filter(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|kind| kind == "blocks")
            })
            .map(|entry| {
                let about = entry.metadata().unwrap();
                (entry.path(), about.len(), about.modified().unwrap())
            })
            .collect();
        all.sort();
        all
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Four numbers for every pixel from where it is, in parts of the whole.
fn painted(side: usize, color: impl Fn(f32, f32) -> [f32; 4]) -> Vec<[u8; 4]> {
    let part = |v: usize| (v as f32 + 0.5) / side as f32;
    (0..side * side)
        .map(|at| color(part(at % side), part(at / side)).map(|v| (v * 255.0 + 0.5) as u8))
        .collect()
}

/// Soft shapes with some grain.
fn stone(x: f32, y: f32) -> [f32; 4] {
    let wave = |a: f32, b: f32| ((x * a + y * b) * PI).sin() * 0.5 + 0.5;
    let grain = ((x * 7919.0).sin() * (y * 6151.0).cos() * 43.7).fract() * 0.03;
    [wave(3.0, 1.0), wave(2.0, 5.0), wave(1.0, 2.0)]
        .map(|v| 0.15 + v * 0.6 + grain)
        .into_iter()
        .chain([1.0])
        .collect::<Vec<_>>()
        .try_into()
        .unwrap()
}

/// Round bumps as a normal map.
fn bumps(x: f32, y: f32) -> [f32; 4] {
    let n = unit([(x * 40.0).sin() * 0.6, (y * 40.0).cos() * 0.6, 1.0]);
    let [x, y, z] = n.map(|v| (v * 127.0 + 128.0) / 255.0);
    [x, y, z, 1.0]
}

/// A ball with this material, whose texture 0 is `side` pixels wide.
fn wearing(material: &str, side: usize, texels: &[[u8; 4]], filter: u32) -> Model {
    let mut file = bare(material);
    file.image(side, texels, filter);
    file.read()
}

/// The same with a KTX2 file.
fn wearing_ktx2(material: &str, bytes: &[u8]) -> Result<Model, String> {
    let mut file = bare(material);
    let source = r#""extensions":{"KHR_texture_basisu":{"source":0}}"#;
    file.image_file(bytes, source, 9729);
    file.try_read()
}

fn bare(material: &str) -> File {
    let mut mesh = ball(48);
    for (at, corner) in mesh.vertices.iter_mut().enumerate() {
        let [ring, side] = [at / 97, at % 97].map(|v| v as f32);
        corner.uv = [side / 48.0, ring / 48.0];
    }
    File::new(&mesh, material)
}

fn lit() -> Environment {
    let mut env = uniform(0.4);
    env.sun = sunny(unit([0.5, 0.6, 0.7]), 2.0).sun;
    env
}

fn look(scene: &mut SceneCapture, id: ModelId) -> CapturedImage {
    shot(scene, front(3.0), &lit(), &[Placed::new(id, HERE)])
}

const PAINT: &str =
    r#"{"pbrMetallicRoughness":{"baseColorTexture":{"index":0},"metallicFactor":0}}"#;
const BENT: &str = r#"{"pbrMetallicRoughness":{"metallicFactor":0},"normalTexture":{"index":0}}"#;

/// How much light one channel of a pixel has gained or lost, and how much lies between the darkest and
/// the brightest pixel around it.
fn change_among(
    got: &CapturedImage,
    want: &CapturedImage,
    at: usize,
    channel: usize,
) -> (f64, f64) {
    let light = |image: &CapturedImage, at: usize| {
        let value = f64::from(image.rgba[4 * at + channel]) / 255.0;
        value.powf(2.2)
    };
    let wide = want.width as usize;
    let around =
        [at - wide, at, at + wide].map(|row| [row - 1, row, row + 1].map(|at| light(want, at)));
    let (low, high) = around
        .as_flattened()
        .iter()
        .fold((1.0f64, 0.0f64), |(low, high), v| {
            (low.min(*v), high.max(*v))
        });
    ((light(got, at) - light(want, at)).abs(), high - low)
}

#[test]
fn compressed_pictures_look_the_same_and_the_next_start_has_them() {
    let _gpu = serial();
    let linear = 9729;
    let holes = |x: f32, y: f32| {
        let [r, g, b, _] = stone(x, y);
        let there = (x * 20.0).sin() * (y * 20.0).sin() > -0.2;
        [r, g, b, f32::from(u8::from(there))]
    };
    // Its material, its picture, and the bytes for each pixel with a third for smaller sizes.
    let cases = [
        ("colours", PAINT.to_owned(), painted(256, stone), 1),
        (
            "holes",
            PAINT.replacen('{', r#"{"alphaMode":"MASK","#, 1),
            painted(256, holes),
            1,
        ),
        ("a relief", BENT.to_owned(), painted(256, bumps), 1),
        (
            "roughness and metal",
            r#"{"pbrMetallicRoughness":{"metallicRoughnessTexture":{"index":0}}}"#.to_owned(),
            painted(256, stone),
            1,
        ),
        (
            "occlusion, for which one channel is enough",
            r#"{"pbrMetallicRoughness":{"metallicFactor":0},"occlusionTexture":{"index":0}}"#
                .to_owned(),
            painted(256, stone),
            2,
        ),
    ];
    let plain_ball = {
        let mut scene = capture(&World::default());
        let model = wearing(
            r#"{"pbrMetallicRoughness":{"metallicFactor":0}}"#,
            256,
            &painted(256, stone),
            linear,
        );
        let id = scene.renderer_mut().add_model(&model).unwrap();
        look(&mut scene, id)
    };
    for (number, (name, material, texels, less)) in cases.into_iter().enumerate() {
        let folder = Folder::new(&format!("same-{number}"));
        let model = wearing(&material, 256, &texels, linear);
        let mut plain = capture(&World::default());
        let id = plain.renderer_mut().add_model(&model).unwrap();
        let want = look(&mut plain, id);
        let (without, _) = gap(&want, &plain_ball);
        assert!(
            without > 2.0,
            "{name}: the picture does not show, {without}"
        );

        // At first it is shown as it is.
        let mut first = capture(&World::default());
        let store = folder.hold(&mut first);
        let id = first.renderer_mut().add_model(&model).unwrap();
        assert_eq!(look(&mut first, id).rgba, want.rgba, "{name}");
        let mut on_its_way = first.renderer().loader().load(&model).unwrap();
        // Once it is compressed, that takes its place.
        store.finish();
        let got = look(&mut first, id);
        assert_ne!(got.rgba, want.rgba, "{name}: nothing has changed");
        let (mean, most) = gap(&got, &want);
        assert!(mean < 0.8 && mean < without / 10.0, "{name}: {mean} {most}");
        let all = got.rgba.len() / 4;
        // The edge of a hole covers one more or one less of the four samples of a pixel where the
        // two are close, and which one that is differs between cards. That is a quarter of all
        // there is between dark and bright around there, and few pixels are that close.
        let pixels = got.rgba.chunks(4).zip(want.rgba.chunks(4));
        let far = pixels.enumerate().filter(|(_, (a, b))| {
            let mut both = a.iter().zip(*b);
            both.any(|(a, b)| a.abs_diff(*b) >= 40)
        });
        let far: Vec<_> = far.map(|(at, _)| at).collect();
        let few = if name == "holes" { all / 2000 } else { 0 };
        assert!(far.len() <= few, "{name}: {most}, {} of {all}", far.len());
        for at in far {
            for channel in 0..3 {
                let (change, range) = change_among(&got, &want, at, channel);
                assert!(
                    change < range * 0.3 + 0.02,
                    "{name}: {change} of {range} at {at}"
                );
            }
        }
        let renderer = first.renderer_mut();
        assert_eq!(renderer.model_textures(), 1);
        let taken = renderer.take_model(&mut on_its_way, &mut u64::MAX.clone());
        let taken = taken.unwrap().unwrap();
        assert_eq!(look(&mut first, taken).rgba, got.rgba, "{name}");

        let files = folder.files();
        let [(_, bytes, _)] = &files[..] else {
            panic!("{name}: {files:?}");
        };
        let pixels = 256 * 256 * 4 / 3 / less;
        assert!((pixels..pixels + 200).contains(bytes), "{name}: {bytes}");

        // The next start has it from the beginning.
        let mut second = capture(&World::default());
        let store = folder.hold(&mut second);
        let id = second.renderer_mut().add_model(&model).unwrap();
        assert_eq!(look(&mut second, id).rgba, got.rgba, "{name}");
        store.finish();
        assert_eq!(folder.files(), files, "{name}: nothing is written again");
    }
}

#[test]
fn a_relief_of_two_numbers_looks_like_one_of_three() {
    let _gpu = serial();
    let whole = painted(256, bumps);
    let mut scene = capture(&World::default());
    let want = shown(&mut scene, &wearing(BENT, 256, &whole, 9729));
    for blue in [0, 3] {
        let two: Vec<[u8; 4]> = whole.iter().map(|&[x, y, _, a]| [x, y, blue, a]).collect();
        let folder = Folder::new(&format!("two-{blue}"));
        for hold in [false, true] {
            let mut scene = capture(&World::default());
            let store = hold.then(|| folder.hold(&mut scene));
            let id = (scene.renderer_mut())
                .add_model(&wearing(BENT, 256, &two, 9729))
                .unwrap();
            if let Some(store) = store {
                store.finish();
            }
            let (mean, most) = gap(&look(&mut scene, id), &want);
            assert!(mean < 0.8 && most < 40, "{blue} {hold}: {mean} {most}");
        }
    }
}

#[test]
fn large_pictures_change_over_several_frames() {
    let _gpu = serial();
    let folder = Folder::new("large");
    let model = wearing(PAINT, 2048, &painted(2048, stone), 9729);
    let mut scene = capture(&World::default());
    let store = folder.hold(&mut scene);
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let plain = look(&mut scene, id);
    let before = scene.renderer().context().memory();
    store.finish();
    // Two of the 5.6 megabytes at a time.
    assert_eq!(look(&mut scene, id).rgba, plain.rgba);
    assert_eq!(look(&mut scene, id).rgba, plain.rgba);
    let changed = (0..3).map(|_| look(&mut scene, id)).last().unwrap();
    assert_ne!(changed.rgba, plain.rgba);
    let (mean, most) = gap(&plain, &changed);
    assert!(mean < 0.8 && most < 40, "{mean} {most}");
    // The old one is gone: 22.4 megabytes less, and 5.6 more.
    if let Some((before, after)) = before.zip(scene.renderer().context().memory()) {
        assert!(after + 15_000_000 < before, "{before} {after}");
    }
    // Nothing is left over from a model that went in the meantime.
    scene.renderer_mut().remove_model(id);
    let other = wearing(PAINT, 256, &painted(256, stone), 9729);
    let id = scene.renderer_mut().add_model(&other).unwrap();
    scene.renderer_mut().remove_model(id);
    store.finish();
    let id = scene.renderer_mut().add_model(&other).unwrap();
    look(&mut scene, id);
    assert_eq!(folder.files().len(), 2);
}

#[test]
fn one_picture_for_several_things_serves_them_all() {
    let _gpu = serial();
    let folder = Folder::new("several");
    // Occlusion is red, roughness green and metal blue, which is how most files have it.
    let all = r#"{"pbrMetallicRoughness":{"metallicRoughnessTexture":{"index":0}},
        "occlusionTexture":{"index":0}}"#;
    let model = wearing(all, 128, &painted(128, stone), 9729);
    let [plain, packed] = [false, true].map(|packed| {
        let mut scene = capture(&World::default());
        let store = packed.then(|| folder.hold(&mut scene));
        let id = scene.renderer_mut().add_model(&model).unwrap();
        assert_eq!(scene.renderer().model_textures(), 1);
        if let Some(store) = store {
            store.finish();
        }
        look(&mut scene, id)
    });
    let (mean, most) = gap(&plain, &packed);
    assert!(mean < 0.8 && most < 40, "{mean} {most}");
    assert_eq!(folder.files().len(), 1);
}

#[test]
fn small_odd_and_pixelated_pictures_stay_as_they_are() {
    let _gpu = serial();
    let folder = Folder::new("exact");
    for (side, filter) in [(16, 9729), (131, 9729), (128, 9728)] {
        let model = wearing(PAINT, side, &painted(side, stone), filter);
        let [plain, packed] = [false, true].map(|packed| {
            let mut scene = capture(&World::default());
            let store = packed.then(|| folder.hold(&mut scene));
            let id = scene.renderer_mut().add_model(&model).unwrap();
            if let Some(store) = store {
                store.finish();
            }
            look(&mut scene, id).rgba
        });
        assert_eq!(plain, packed, "{side}");
    }
    assert!(folder.files().is_empty());
}

#[test]
fn cards_without_compressed_pictures_get_them_as_they_are() {
    let _gpu = serial();
    let folder = Folder::new("unable");
    let model = wearing(PAINT, 256, &painted(256, stone), 9729);
    let mut plain = capture(&World::default());
    let id = plain.renderer_mut().add_model(&model).unwrap();
    let want = look(&mut plain, id);
    // The same card, as if it had said that it cannot.
    let mut card = GpuContext::new(GpuContextOptions::default()).unwrap();
    card.features.remove(wgpu::Features::TEXTURE_COMPRESSION_BC);
    let mut scene = SceneCapture::with_context(Arc::new(card), Detail::Full).unwrap();
    let store = folder.hold(&mut scene);
    let id = scene.renderer_mut().add_model(&model).unwrap();
    store.finish();
    assert_eq!(look(&mut scene, id).rgba, want.rgba);
    assert!(folder.files().is_empty());
}

#[test]
fn ground_and_skies_are_compressed_too() {
    let _gpu = serial();
    let folder = Folder::new("ground");
    let picture = |color: fn(f32, f32) -> [f32; 4]| {
        let picture = Picture {
            width: 256,
            height: 256,
            rgba: painted(256, color).concat(),
        };
        Arc::new(PictureFile::from(picture))
    };
    let (color, normal) = (picture(stone), picture(bumps));
    let layers = [GroundLayer {
        color: Some(&color),
        normal: Some(&normal),
        tile: 4.0,
        ..GroundLayer::default()
    }];
    let heights = hills(33, 33, 0.5);
    // A sky with a sun that is far brighter than any screen.
    let (width, height) = (256, 128);
    let light = |at: usize| {
        let [x, y] = [at % width, at / width].map(|v| v as f32);
        let near = (x - 60.0).hypot(y - 40.0);
        let sun = 800.0 * (-near * near / 8.0).exp();
        let down = y / height as f32;
        [
            0.2 + down * 0.5 + sun,
            0.3 + down * 0.4 + sun,
            0.7 + sun * 0.8,
        ]
    };
    let sky = Panorama {
        width: width as u32,
        height: height as u32,
        pixels: (0..width * height).map(light).collect(),
    };
    let shot = |folder: Option<&Folder>| {
        let mut scene = capture(&World::default());
        let store = folder.map(|folder| folder.hold(&mut scene));
        scene.renderer_mut().set_panorama(Some(&sky)).unwrap();
        let ground = scene.renderer_mut().add_ground(&gpu::scene::Ground {
            layers: &layers,
            ..ground(33, 33, 0.5, &heights)
        });
        let ids = [ground.unwrap()];
        let camera = Camera::look_at([0.0, 5.0, 12.0], [0.0, 2.5, 0.0], 1.0);
        let mut env = surrounded(0.0);
        env.sun = sunny(unit([0.5, 0.6, 0.7]), 2.0).sun;
        let mut frame = Frame::new(camera, env);
        frame.grounds = &ids;
        let image = scene.capture(&frame, 256, 256).unwrap();
        if let Some(store) = store {
            store.finish();
        }
        image
    };
    let plain = shot(None);
    let first = shot(Some(&folder));
    let files = folder.files();
    assert_eq!(files.len(), 3);
    let next = shot(Some(&folder));
    assert_eq!(folder.files(), files, "nothing is written again");
    // Both the sky and the ground are in the picture.
    let [above, below] = [10, 245].map(|y| mean(&plain, 100..156, y - 5..y + 5));
    assert!(
        above[2] > above[0] && below[0] > 10.0,
        "{above:?} {below:?}"
    );
    // They are compressed in the background, for the next start.
    assert_eq!(first.rgba, plain.rgba);
    let (mean, most) = gap(&plain, &next);
    assert!(mean > 0.0 && mean < 0.7 && most < 20, "{mean} {most}");
}

/// Not only from the next start on, so that both look the same and take as little memory.
#[test]
fn ground_materials_and_particles_show_their_compressed_pictures_when_those_are_there() {
    let _gpu = serial();
    let picture = Picture {
        width: 256,
        height: 256,
        rgba: painted(256, stone).concat(),
    };
    let heights = [0.0; 33 * 33];
    let laid = Arc::new(PictureFile::from(picture.clone()));
    let layers = [GroundLayer {
        color: Some(&laid),
        tile: 4.0,
        ..GroundLayer::default()
    }];
    let mut show = def(&[
        ("picture", &[], &[("picture", word("stone"))]),
        ("output", &[("color", "1")], &[]),
    ]);
    show.parameters = vec![Parameter {
        name: "stone".to_owned(),
        about: String::new(),
        kind: ParameterKind::Picture(PictureOf {
            file: None,
            shows: As::Color,
            wrap: Wrap::Repeat,
        }),
    }];
    let compiled = Arc::new(compile(&show, false).unwrap());
    let particle = [Particle {
        position: [0.0; 3],
        size: 2.0,
        ..Particle::default()
    }];
    let shape = wearing("{}", 4, &painted(4, stone), 9729);
    for kind in ["ground", "a material", "particles"] {
        let folder = Folder::new(kind);
        let shown = |again: bool| {
            let mut scene = capture(&World::default());
            let store = folder.hold(&mut scene);
            let renderer = scene.renderer_mut();
            let (mut grounds, mut models, mut particles) = (Vec::new(), Vec::new(), Vec::new());
            let mut dress = Vec::new();
            match kind {
                "ground" => {
                    let ground = gpu::scene::Ground {
                        layers: &layers,
                        ..ground(33, 33, 0.5, &heights)
                    };
                    grounds.push(renderer.add_ground(&ground).unwrap());
                }
                "particles" => {
                    let picture = renderer.add_picture(&picture.clone().into()).unwrap();
                    particles.push(ParticleBatch {
                        look: ParticleLook {
                            picture: Some(picture),
                            ..ParticleLook::default()
                        },
                        particles: &particle,
                        bounds: ([0.0; 3], 3.0),
                    });
                }
                _ => {
                    let loader = renderer.loader();
                    let picture = loader.graph_picture(&picture.clone().into(), As::Color);
                    let graph = renderer.add_graph(compiled.clone(), &[Some(picture.unwrap())]);
                    dress.push(all(graph, &[]));
                    models.push(Placed::new(renderer.add_model(&shape).unwrap(), HERE));
                }
            }
            if let Some(model) = models.first_mut() {
                model.dresses = &dress;
            }
            let camera = Camera::look_at([0.0, 2.0, 2.5], [0.0; 3], 1.0);
            let mut frame = Frame::new(camera, lit());
            (frame.grounds, frame.models) = (&grounds, &models);
            frame.particles = &particles;
            let look = |scene: &mut SceneCapture| scene.capture(&frame, 200, 200).unwrap();
            let first = look(&mut scene);
            if !again {
                return (first.clone(), first);
            }
            store.finish();
            while scene.renderer().has_better_pictures() {
                look(&mut scene);
            }
            (first, look(&mut scene))
        };
        let (first, then) = shown(true);
        assert_ne!(first.rgba, then.rgba, "{kind}: nothing has changed");
        let (mean, most) = gap(&first, &then);
        assert!(mean < 0.8 && most < 40, "{kind}: {mean} {most}");
        let (next, _) = shown(false);
        assert_eq!(next.rgba, then.rgba, "{kind}: the next start differs");
    }
}

#[test]
fn decals_are_compressed_too() {
    let _gpu = serial();
    let folder = Folder::new("decals");
    // More than there is room for at first, so that all of them move once.
    let pictures: Vec<Picture> = (0..6)
        .map(|number| Picture {
            width: 512,
            height: 512,
            rgba: painted(512, |x, y| {
                let [r, g, b, _] = stone(x + number as f32 * 0.4, y);
                let there = (x - 0.5).hypot(y - 0.5) < 0.45;
                [r, g, b, f32::from(u8::from(there))]
            })
            .concat(),
        })
        .collect();
    let [bare, plain, packed] = [(0, false), (6, false), (6, true)].map(|(count, packed)| {
        let mut scene = floor();
        let store = packed.then(|| folder.hold(&mut scene));
        let decals: Vec<Decal> = (0..count)
            .map(|at| {
                let picture = DecalPicture {
                    color: Some(&pictures[at]),
                    ..DecalPicture::default()
                };
                let id = scene.renderer_mut().add_decal_picture(&picture).unwrap();
                let place = [(at % 3) as f32 - 1.0, 0.0, (at / 3) as f32 - 0.5];
                Decal::new(id, on_ground(place, [0.9, 0.5, 0.9]))
            })
            .collect();
        let (env, lights) = super::decals::lit();
        let frame = Frame {
            environment: env,
            lights: &lights,
            decals: &decals,
            ..view()
        };
        let image = scene.capture(&frame, 256, 256).unwrap();
        if let Some(store) = store {
            store.finish();
        }
        image
    });
    let (without, _) = gap(&plain, &bare);
    let (mean, most) = gap(&plain, &packed);
    assert!(
        without > 2.0 && mean < without / 10.0 && most < 40,
        "{without} {mean} {most}"
    );
    assert_eq!(folder.files().len(), 6);
}

// Of the Khronos sample model CarConcept, CC BY 4.0: colours as ETC1S, and a relief as UASTC.
const DOTS: &[u8] = include_bytes!("../../../picture-blocks/tests/media/Dot_C.ktx2");
const RIBS: &[u8] = include_bytes!("../../../picture-blocks/tests/media/Rib_N.ktx2");

/// A KTX2 file with these pixels as they are, and no smaller sizes.
fn plain_ktx2(side: u32, texels: &[[u8; 4]]) -> Vec<u8> {
    let mut out = b"\xabKTX 20\xbb\r\n\x1a\n".to_vec();
    out.extend(
        [43, 1, side, side, 0, 0, 1, 1, 0]
            .map(u32::to_le_bytes)
            .concat(),
    );
    out.resize(80, 0);
    let bytes = u64::from(side) * u64::from(side) * 4;
    out.extend([104, bytes, bytes].map(u64::to_le_bytes).concat());
    out.extend(texels.as_flattened());
    out
}

/// What a file says, as pixels.
fn pixels_of(bytes: &[u8], most: u32, kind: Kind) -> (usize, Vec<[u8; 4]>) {
    let file = Ktx2::open(bytes.to_vec()).unwrap();
    let (width, _, rgba) = file.pixels(most, kind).unwrap();
    (width as usize, rgba.as_chunks::<4>().0.to_vec())
}

fn shown(scene: &mut SceneCapture, model: &Model) -> CapturedImage {
    let id = scene.renderer_mut().add_model(model).unwrap();
    look(scene, id)
}

#[test]
fn ktx2_files_go_to_the_card_as_they_are() {
    let _gpu = serial();
    for (name, material, bytes, kind) in [
        ("ETC1S", PAINT, DOTS, Kind::Color),
        ("UASTC", BENT, RIBS, Kind::Relief),
    ] {
        let model = wearing_ktx2(material, bytes).unwrap();
        let (side, texels) = pixels_of(bytes, u32::MAX, kind);
        let same = wearing(material, side, &texels, 9729);
        let mut scene = capture(&World::default());
        let want = shown(&mut scene, &same);
        let folder = Folder::new(name);
        // No store is needed for that, and one that is there stays empty.
        for hold in [false, true] {
            let mut scene = capture(&World::default());
            let store = hold.then(|| folder.hold(&mut scene));
            let got = shown(&mut scene, &model);
            if let Some(store) = store {
                store.finish();
            }
            let (mean, most) = gap(&got, &want);
            assert!(
                mean > 0.0 && mean < 1.0 && most < 60,
                "{name}: {mean} {most}"
            );
            assert_eq!(scene.renderer().model_textures(), 1);
        }
        assert!(folder.files().is_empty(), "{name}");
        // A card that cannot read blocks gets the same pixels as from any other file.
        let mut card = GpuContext::new(GpuContextOptions::default()).unwrap();
        card.features.remove(wgpu::Features::TEXTURE_COMPRESSION_BC);
        let mut scene = SceneCapture::with_context(Arc::new(card), Detail::Full).unwrap();
        assert_eq!(shown(&mut scene, &model).rgba, want.rgba, "{name}");
    }
}

#[test]
fn ktx2_files_without_smaller_sizes_are_compressed_and_kept() {
    let _gpu = serial();
    let folder = Folder::new("bare-ktx2");
    let texels = painted(256, stone);
    let model = wearing_ktx2(PAINT, &plain_ktx2(256, &texels)).unwrap();
    let mut scene = capture(&World::default());
    let want = shown(&mut scene, &wearing(PAINT, 256, &texels, 9729));
    // Nowhere to keep it, so it is not compressed.
    let mut scene = capture(&World::default());
    assert_eq!(shown(&mut scene, &model).rgba, want.rgba);

    // Compressed from the start, and better a little later.
    let mut scene = capture(&World::default());
    let store = folder.hold(&mut scene);
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let quick = look(&mut scene, id);
    store.finish();
    let good = look(&mut scene, id);
    let [(first, _), (second, most)] = [&quick, &good].map(|it| gap(it, &want));
    assert!(
        first > second && first < 1.6 && second < 0.8 && most < 40,
        "{first} {second} {most}"
    );
    let files = folder.files();
    assert_eq!(files.len(), 1);
    let mut scene = capture(&World::default());
    let store = folder.hold(&mut scene);
    assert_eq!(shown(&mut scene, &model).rgba, good.rgba);
    store.finish();
    assert_eq!(folder.files(), files, "nothing is written again");
}

#[test]
fn a_limit_makes_pictures_smaller_when_they_are_loaded() {
    let _gpu = serial();
    let texels = painted(256, stone);
    let limited = |scene: &mut SceneCapture| {
        scene.renderer_mut().set_quality(Quality {
            pictures: 64,
            ..Quality::HIGH
        });
    };
    let bytes = plain_ktx2(256, &texels);
    let (side, small) = pixels_of(&bytes, 64, Kind::Color);
    assert_eq!(side, 64);
    let mut scene = capture(&World::default());
    let whole = shown(&mut scene, &wearing(PAINT, 256, &texels, 9729));
    let want = shown(&mut scene, &wearing(PAINT, 64, &small, 9729));
    assert!(gap(&whole, &want).0 > 0.1);
    for model in [
        wearing(PAINT, 256, &texels, 9729),
        wearing_ktx2(PAINT, &bytes).unwrap(),
    ] {
        let mut scene = capture(&World::default());
        limited(&mut scene);
        assert_eq!(shown(&mut scene, &model).rgba, want.rgba);
        // It counts for what comes after it.
        scene.renderer_mut().set_quality(Quality::HIGH);
        assert_eq!(shown(&mut scene, &model).rgba, whole.rgba);
        assert_eq!(scene.renderer().model_textures(), 2);
    }
    // Of a file with all sizes, the largest is left out.
    let model = wearing_ktx2(PAINT, DOTS).unwrap();
    let (side, small) = pixels_of(DOTS, 64, Kind::Color);
    let mut scene = capture(&World::default());
    let want = shown(&mut scene, &wearing(PAINT, side, &small, 9729));
    let whole = shown(&mut scene, &model);
    limited(&mut scene);
    let got = shown(&mut scene, &model);
    let [(near, _), (far, _)] = [&want, &whole].map(|it| gap(&got, it));
    assert!(near < 1.0 && far > near, "{near} {far}");
}

#[test]
fn broken_ktx2_files_are_named() {
    let _gpu = serial();
    // What the file says about itself is wrong.
    let error = wearing_ktx2(PAINT, &DOTS[..200]).unwrap_err();
    assert!(error.starts_with("image 0"), "{error}");
    // Only its pixels are, which shows when they are needed.
    let mut bytes = RIBS.to_vec();
    let end = bytes.len();
    bytes[end - 120..].fill(0xff);
    let model = wearing_ktx2(BENT, &bytes).unwrap();
    let mut scene = capture(&World::default());
    let error = scene.renderer_mut().add_model(&model).unwrap_err();
    assert!(error.to_string().contains("image 0"), "{error}");
}

#[test]
fn a_file_is_not_unpacked_if_its_compressed_picture_is_there() {
    let _gpu = serial();
    let texels = painted(256, stone);
    let good = wearing(PAINT, 256, &texels, 9729);
    // It says how large it is, and the rest of it cannot be read.
    let whole = mediaio::png::export_rgba_png_bytes(256, 256, texels.as_flattened()).unwrap();
    let mut bytes = whole[..200].to_vec();
    bytes[40..].fill(7);
    let mut file = bare(PAINT);
    file.image_file(&bytes, r#""source":0"#, 9729);
    let model = file.try_read().unwrap();
    let mut scene = capture(&World::default());
    let error = scene.renderer_mut().add_model(&model).unwrap_err();
    assert!(error.to_string().contains("image 0"), "{error}");

    let want = {
        let mut scene = capture(&World::default());
        shown(&mut scene, &good)
    };
    let folder = Folder::new("not-unpacked");
    let mut scene = capture(&World::default());
    let store = folder.hold(&mut scene);
    let packed = pack(256, 256, texels.as_flattened(), Kind::Color, Care::Quick);
    let sum = FileBytes::from(bytes).sum().unwrap();
    store.keep(Sum::of(256, 256, Kind::Color, &sum), &packed);
    store.finish();
    let got = shown(&mut scene, &model);
    let (near, _) = gap(&want, &got);
    assert!(near < 1.0, "{near}");
}

/// Height and roughness go into the other pictures of a layer, which are kept as they are then.
#[test]
fn pictures_of_ground_are_not_unpacked_on_the_next_start() {
    let _gpu = serial();
    let folder = Folder::new("ground-files");
    let file = |color: fn(f32, f32) -> [f32; 4]| -> FileBytes {
        let texels = painted(256, color);
        let png = mediaio::png::export_rgba_png_bytes(256, 256, texels.as_flattened());
        png.unwrap().into()
    };
    let files = [file(stone), file(bumps), file(|x, y| [1.0, y, x, 1.0])];
    let heights = hills(33, 33, 0.5);
    let shot = || {
        let pictures = files.each_ref();
        let pictures = pictures.map(|file| Arc::new(PictureFile::open(file).unwrap()));
        let [color, normal, data] = pictures.each_ref();
        let layers = [(None, 4.0), (Some(data), 3.0)].map(|(data, tile)| GroundLayer {
            color: Some(color),
            normal: Some(normal),
            data,
            tile,
            ..GroundLayer::default()
        });
        let mut scene = capture(&World::default());
        let store = folder.hold(&mut scene);
        let renderer = scene.renderer_mut();
        let ids = [renderer
            .add_ground(&gpu::scene::Ground {
                layers: &layers,
                mix: Some(gpu::scene::GroundMix {
                    columns: 2,
                    rows: 2,
                    shares: &[255, 0, 0, 255].repeat(2),
                }),
                ..ground(33, 33, 0.5, &heights)
            })
            .unwrap()];
        store.finish();
        let camera = Camera::look_at([0.0, 5.0, 12.0], [0.0, 2.5, 0.0], 1.0);
        let mut frame = Frame::new(camera, lit());
        frame.grounds = &ids;
        let mut image = scene.capture(&frame, 200, 200).unwrap();
        while scene.renderer().has_better_pictures() {
            image = scene.capture(&frame, 200, 200).unwrap();
        }
        (image, pictures.map(|picture| picture.is_unpacked()))
    };
    let (first, unpacked) = shot();
    assert_eq!(unpacked, [true; 3]);
    let (next, unpacked) = shot();
    assert_eq!(unpacked, [false; 3]);
    // What bounces off the ground comes from fewer pixels then.
    let (_, most) = gap(&first, &next);
    assert!(most <= 1, "{most}");
}

#[test]
fn pictures_that_came_with_a_game_serve_every_limit() {
    let _gpu = serial();
    let texels = painted(256, stone);
    let models = [
        wearing(PAINT, 256, &texels, 9729),
        wearing_ktx2(PAINT, &plain_ktx2(256, &texels)).unwrap(),
    ];
    let given = Folder::new("came-with");
    let mut scene = capture(&World::default());
    let store = given.hold(&mut scene);
    for model in &models {
        scene.renderer_mut().add_model(model).unwrap();
    }
    store.finish();
    let files = given.files();
    assert_eq!(files.len(), 2);

    for most in [u32::MAX, 128, 64] {
        let limited = |scene: &mut SceneCapture| {
            scene.renderer_mut().set_quality(Quality {
                pictures: most,
                ..Quality::HIGH
            });
        };
        for (at, model) in models.iter().enumerate() {
            let own = Folder::new(&format!("own-{most}-{at}"));
            let made = Folder::new(&format!("made-{most}-{at}"));
            // As if it was compressed at that size.
            let mut scene = capture(&World::default());
            limited(&mut scene);
            let store = made.hold(&mut scene);
            scene.renderer_mut().add_model(model).unwrap();
            store.finish();
            let mut scene = capture(&World::default());
            limited(&mut scene);
            let _store = made.hold(&mut scene);
            let want = shown(&mut scene, model);

            let mut scene = capture(&World::default());
            limited(&mut scene);
            let store = Arc::new(Store::new([own.0.clone()]).with_given(given.0.clone()));
            let renderer = scene.renderer_mut();
            renderer.compress_pictures(Some(store.clone()));
            assert_eq!(shown(&mut scene, model).rgba, want.rgba, "{most} {at}");
            assert!(!store.is_busy());
            assert!(!own.0.exists(), "{most} {at}");
        }
    }
    assert_eq!(given.files(), files);
}

/// Draws from here until every size of a picture that this asks for is there, and once more.
fn settled(scene: &mut SceneCapture, id: ModelId, away: f32) -> CapturedImage {
    let from = |scene: &mut SceneCapture| {
        let env = lit();
        shot(scene, front(away), &env, &[Placed::new(id, HERE)])
    };
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    from(scene);
    while scene.renderer().has_better_pictures() {
        assert!(std::time::Instant::now() < until, "pictures never settle");
        from(scene);
    }
    from(scene)
}

/// The third picture after a cut, so that nothing drawn before has a part in it, with pictures that add up or not.
fn afresh(scene: &mut SceneCapture, id: ModelId, away: f32) -> CapturedImage {
    let (env, placed) = (lit(), [Placed::new(id, HERE)]);
    let mut frame = Frame::new(front(away), env);
    frame.models = &placed;
    frame.cut = true;
    scene.capture(&frame, 128, 128).expect("capture");
    frame.cut = false;
    scene.capture(&frame, 128, 128).expect("capture");
    scene.capture(&frame, 128, 128).expect("capture")
}

/// The bytes of a square picture of 16 bytes for each 4 by 4 pixels.
fn bytes_from(side: u64) -> u64 {
    let sides = std::iter::successors(Some(side), |side| (*side > 1).then_some(side / 2));
    sides.map(|side| side.div_ceil(4).pow(2) * 16).sum()
}

#[test]
fn pictures_have_the_sizes_that_can_be_seen_and_look_the_same() {
    let _gpu = serial();
    let paint = r#"{"pbrMetallicRoughness":{"baseColorTexture":{"index":0},"metallicFactor":0},
        "normalTexture":{"index":0}}"#;
    let folder = Folder::new("fit");
    let models = [
        wearing(paint, 2048, &painted(2048, stone), 9729),
        wearing_ktx2(PAINT, &plain_ktx2(1024, &painted(1024, stone))).unwrap(),
    ];
    for model in &models {
        let mut scene = capture(&World::default());
        let store = folder.hold(&mut scene);
        scene.renderer_mut().add_model(model).unwrap();
        store.finish();
    }
    let ways = [Smoothing::Samples, Smoothing::Temporal];
    let all = (models.iter().zip([2048, 1024])).flat_map(|one| ways.map(|way| (one, way)));
    for ((model, side), smoothing) in all {
        let start = |budget: Option<u64>| {
            let mut scene = capture(&World::default());
            folder.hold(&mut scene);
            let renderer = scene.renderer_mut();
            renderer.set_stills(false);
            renderer.fit_pictures(budget.is_some());
            renderer.set_quality(Quality {
                picture_room: budget.unwrap_or_default(),
                smoothing,
                ..Quality::HIGH
            });
            let id = scene.renderer_mut().add_model(model).unwrap();
            (scene, id)
        };
        let (mut whole, all) = start(None);
        assert_eq!(whole.renderer().fitted_bytes(), 0);
        let (mut fitted, id) = start(Some(1 << 30));
        let kinds = if side == 2048 { 2 } else { 1 };
        let least = bytes_from(256) * kinds;
        assert_eq!(fitted.renderer().fitted_bytes(), least);
        let mut last = 0;
        for away in [80.0, 12.0, 5.0, 3.0, 2.0, 1.1] {
            settled(&mut fitted, id, away);
            let got = afresh(&mut fitted, id, away);
            let want = afresh(&mut whole, all, away);
            assert_eq!(got.rgba, want.rgba, "{side} from {away} m, {smoothing:?}");
            let bytes = fitted.renderer().fitted_bytes();
            assert!(bytes >= last, "{bytes} from {away} m, and {last} before");
            last = bytes;
            if away > 50.0 {
                assert_eq!(bytes, least, "{side} from {away} m");
            }
        }
        assert_eq!(last, bytes_from(side) * kinds, "from close by");

        // What is not needed any more stays for a while, and then goes.
        settled(&mut fitted, id, 80.0);
        assert_eq!(fitted.renderer().fitted_bytes(), last);
        for _ in 0..800 {
            shot(&mut fitted, front(80.0), &lit(), &[Placed::new(id, HERE)]);
            if fitted.renderer().fitted_bytes() < last {
                break;
            }
        }
        settled(&mut fitted, id, 80.0);
        assert_eq!(fitted.renderer().fitted_bytes(), least);

        // One that stands alone has all of them.
        assert!(fitted.renderer().fitted_bytes() < last);
        fitted.renderer_mut().set_stills(true);
        whole.renderer_mut().set_stills(true);
        let got = shot(&mut fitted, front(1.1), &lit(), &[Placed::new(id, HERE)]);
        let want = shot(&mut whole, front(1.1), &lit(), &[Placed::new(all, HERE)]);
        assert_eq!(got.rgba, want.rgba, "{side} alone");
        assert_eq!(fitted.renderer().fitted_bytes(), bytes_from(side) * kinds);

        // They never take more than they may.
        let budget = bytes_from(512) * kinds;
        let (mut scene, id) = start(Some(budget));
        settled(&mut scene, id, 1.1);
        assert_eq!(scene.renderer().fitted_bytes(), budget);
    }
}
