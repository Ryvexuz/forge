//! Previews of real files. With `PROJECT_SCREEN_PICTURES` set to a folder, what the screen looks
//! like is kept there.

use std::path::{Path, PathBuf};

use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use live_link::land::{Land, TILE};
use live_link::level_document::{Asset, AssetKind, Content, LevelDocument};
use studio_ui::Color32;
use studio_ui::accesskit::Role;
use studio_ui::software::Image;

mod common;

use common::*;

fn keep(h: &Screen, name: &str) {
    if let Some(folder) = std::env::var_os("PROJECT_SCREEN_PICTURES") {
        let path = PathBuf::from(folder).join(format!("{name}.png"));
        std::fs::write(path, h.image().encode_png().unwrap()).unwrap();
    }
}

fn drawn(h: &mut Screen) {
    ready(h);
    until(h, "the pictures", |h| !h.state.files.drawing());
}

/// The part of a tile that shows the picture.
fn preview(h: &Screen, name: &str) -> Image {
    let rect = file(h, name).rect;
    let scale = h.scale();
    let side = (rect.width() * 0.6 * scale) as usize;
    let left = ((rect.center().x * scale) as usize) - side / 2;
    let top = ((rect.top() + rect.width() * 0.2) * scale) as usize;
    h.image().crop(left, top, side, side)
}

fn same(a: &Image, b: &Image) -> bool {
    let (width, height) = (a.width.min(b.width), a.height.min(b.height));
    (0..height).all(|y| (0..width).all(|x| a.pixel(x, y) == b.pixel(x, y)))
}

fn near(a: Color32, b: [u8; 3]) -> bool {
    [a.r(), a.g(), a.b()]
        .iter()
        .zip(b)
        .all(|(a, b)| a.abs_diff(b) < 12)
}

/// Left red, right blue.
fn two_colors() -> DynamicImage {
    let color = |x| {
        if x < 100 {
            Rgb([200, 30, 30])
        } else {
            Rgb([20, 60, 220])
        }
    };
    DynamicImage::ImageRgb8(RgbImage::from_fn(200, 200, |x, _| color(x)))
}

fn shows_two_colors(h: &Screen, name: &str) {
    let image = preview(h, name);
    let row = image.height / 2;
    let (left, right) = (image.pixel(3, row), image.pixel(image.width - 4, row));
    assert!(
        near(left, [200, 30, 30]) && near(right, [20, 60, 220]),
        "{name}: {left:?} {right:?}"
    );
}

#[test]
fn pictures_show_what_is_in_the_file() {
    let folder = Folder::empty("formats");
    for format in [ImageFormat::Png, ImageFormat::Bmp, ImageFormat::Tga] {
        let name = format!("two.{}", format.extensions_str()[0]);
        two_colors()
            .save_with_format(folder.0.join(name), format)
            .unwrap();
    }
    let media = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../core/asset-db/tests/media");
    for name in [
        "a.jpg",
        "a.hdr",
        "a.exr",
        "a.dds",
        "gray.png",
        "palette.png",
        "deep.png",
        "a.webp",
    ] {
        std::fs::copy(media.join(name), folder.0.join(name)).unwrap();
    }
    folder.write(
        "broken.png",
        b"\x89PNG\r\n\x1a\n and nothing that belongs there",
    );
    folder.write("empty.png", b"");
    let mut h = open(&folder);
    drawn(&mut h);
    keep(&h, "formats");
    for name in ["two.png", "two.bmp", "two.tga"] {
        shows_two_colors(&h, name);
    }
    for name in ["a.jpg", "a.dds", "deep.png"] {
        let image = preview(&h, name);
        let middle = image.pixel(image.width / 2, image.height / 2);
        assert!(near(middle, [255, 165, 0]), "{name}: {middle:?}");
    }
    // The icon of a picture, for those that have no preview.
    let icon = preview(&h, "broken.png");
    assert!(same(&icon, &preview(&h, "empty.png")));
    assert!(
        same(&icon, &preview(&h, "a.webp")),
        "WebP has no preview yet"
    );
    for name in [
        "a.jpg",
        "a.hdr",
        "a.exr",
        "a.dds",
        "gray.png",
        "palette.png",
        "deep.png",
    ] {
        assert!(!same(&icon, &preview(&h, name)), "{name} has no preview");
    }
}

#[test]
fn a_picture_belongs_to_the_content() {
    let folder = Folder::empty("content");
    two_colors().save(folder.0.join("one.png")).unwrap();
    let mut h = open(&folder);
    drawn(&mut h);
    let bytes = h.state.files.picture_bytes();
    assert!(bytes > 0);

    // A copy and a new name need no memory.
    std::fs::copy(folder.0.join("one.png"), folder.0.join("two.png")).unwrap();
    drawn(&mut h);
    shows_two_colors(&h, "two.png");
    std::fs::rename(folder.0.join("one.png"), folder.0.join("three.png")).unwrap();
    drawn(&mut h);
    shows_two_colors(&h, "three.png");
    assert_eq!(h.state.files.picture_bytes(), bytes);

    // Other content is another picture, without being asked for.
    let green = RgbImage::from_pixel(64, 64, Rgb([30, 180, 40]));
    green.save(folder.0.join("two.png")).unwrap();
    let is_green = |h: &Screen| {
        let image = preview(h, "two.png");
        near(
            image.pixel(image.width / 2, image.height / 2),
            [30, 180, 40],
        )
    };
    until(&mut h, "the new picture", is_green);
    shows_two_colors(&h, "three.png");
}

#[test]
fn a_real_picture_and_real_models() {
    let card = gpu::shared_context().expect("a Vulkan or DX12 adapter");
    println!("drawn with {}", card.adapter_info.name);
    let folder = Folder::game("models");
    let from = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../render/render/tests/fixtures/khronos/MetalRoughSpheres");
    for name in ["screenshot.png", "MetalRoughSpheres.glb"] {
        std::fs::copy(from.join(name), folder.0.join("models").join(name)).unwrap();
    }
    folder.write("models/broken.glb", b"glTF and nothing that belongs there");
    let mut h = open(&folder);
    go(&mut h, "models");
    drawn(&mut h);
    let icon = preview(&h, "broken.glb");
    // Without a graphics card, models have the icon of their kind.
    assert!(same(&icon, &preview(&h, "key.glb")));
    h.state.files.set_card(&card);
    drawn(&mut h);
    let models = [
        "MetalRoughSpheres.glb",
        "door.glb",
        "guard.glb",
        "key.glb",
        "player.glb",
    ];
    for name in models {
        let image = preview(&h, name);
        assert!(!same(&icon, &image), "{name} has no preview");
        // It has a shape and light on it, and is not one plain area.
        let mut colors = std::collections::HashSet::new();
        for y in 0..image.height {
            colors.extend((0..image.width).map(|x| image.pixel(x, y).to_array()));
        }
        assert!(colors.len() > 20, "{name} has {} colours", colors.len());
    }
    assert!(same(&icon, &preview(&h, "broken.glb")));

    // The same picture as a careful reduction of the original.
    let original = image::open(from.join("screenshot.png")).unwrap().to_rgb8();
    let shown = preview(&h, "screenshot.png");
    let mean = |pixels: &mut dyn Iterator<Item = [u8; 3]>| {
        let (mut sum, mut count) = ([0.0; 3], 0.0);
        for pixel in pixels {
            for k in 0..3 {
                sum[k] += f64::from(pixel[k]);
            }
            count += 1.0;
        }
        sum.map(|it| it / count)
    };
    // The middle of it, as large as the tile shows.
    let (width, height) = original.dimensions();
    let long = width.max(height);
    let (dx, dy) = (long / 10, long / 10);
    let area = original
        .enumerate_pixels()
        .filter(|(x, y, _)| x.abs_diff(width / 2) < dx && y.abs_diff(height / 2) < dy);
    let wanted = mean(&mut area.map(|(_, _, pixel)| pixel.0));
    let tile = file(&h, "screenshot.png").rect.width() * h.scale();
    let part = (tile / 10.0) as usize;
    let middle = shown.width / 2;
    let got = mean(&mut (middle - part..middle + part).flat_map(|y| {
        let shown = &shown;
        (middle - part..middle + part).map(move |x| {
            let color = shown.pixel(x, y);
            [color.r(), color.g(), color.b()]
        })
    }));
    for k in 0..3 {
        assert!(
            (wanted[k] - got[k]).abs() < 25.0,
            "{wanted:?} shows as {got:?}"
        );
    }

    h.click(Role::ListBoxOption, "MetalRoughSpheres.glb");
    drawn(&mut h);
    keep(&h, "models");
}

const MENU: &str = r##"{
  "format": "game-screen", "version": 1,
  "root": { "kind": "column", "background": "#2060dc", "width": "100%", "height": "100%",
    "align": "center", "justify": "center", "children": [
    { "kind": "label", "name": "title", "text": "Key and Door", "text_size": 200 },
    { "kind": "image", "picture": "gone.png", "width": 64, "height": 64 }
  ] }
}"##;

fn colors(image: &Image) -> std::collections::HashSet<[u8; 4]> {
    let all = (0..image.height).flat_map(|y| (0..image.width).map(move |x| (x, y)));
    all.map(|(x, y)| image.pixel(x, y).to_array()).collect()
}

/// The part of the pixels that `test` is true for.
fn share(image: &Image, test: impl Fn(Color32) -> bool) -> f64 {
    let all = (0..image.height).flat_map(|y| (0..image.width).map(move |x| (x, y)));
    let hits = all.filter(|&(x, y)| test(image.pixel(x, y))).count();
    hits as f64 / (image.width * image.height) as f64
}

/// A game with one file of every kind that has a preview, and a broken one of each.
fn everything(name: &str) -> Folder {
    let folder = Folder::game(name);
    let effects =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../platform/vfx/examples/effects");
    for file in ["campfire.bsfx", "flame.png", "smoke.png"] {
        std::fs::copy(effects.join(file), folder.0.join(file)).unwrap();
    }
    folder.write("start.bsui", MENU);
    for ending in ["bsfx", "bsui", "bslevel", "wav"] {
        folder.write(&format!("broken.{ending}"), "nothing that belongs there");
    }
    for path in ["levels/gate.bslevel", "sounds/alarm.wav"] {
        let name = path.split_once('/').unwrap().1;
        std::fs::copy(folder.0.join(path), folder.0.join(name)).unwrap();
    }
    folder
}

#[test]
fn effects_levels_menus_and_sounds_show_what_they_are() {
    let card = gpu::shared_context().expect("a Vulkan or DX12 adapter");
    let folder = everything("kinds");
    let mut h = open(&folder);
    h.state.files.set_card(&card);
    drawn(&mut h);
    go(&mut h, "levels");
    drawn(&mut h);
    keep(&h, "levels");
    let icon = |h: &Screen, ending: &str| preview(h, &format!("broken.{ending}"));
    let vault = preview(&h, "vault.bslevel");
    let gate = preview(&h, "gate.bslevel");
    assert!(colors(&gate).len() > 200 && !same(&gate, &vault));

    let crumbs = h.state.files.root().file_name().unwrap().to_owned();
    h.click(Role::Button, crumbs.to_str().unwrap());
    drawn(&mut h);
    keep(&h, "kinds");
    // The fire is bright and orange, in front of dusk.
    let fire = preview(&h, "campfire.bsfx");
    let warm = |c: Color32| c.r() > 180 && u32::from(c.r()) > u32::from(c.b()) + 80;
    assert!(share(&fire, warm) > 0.02, "{}", share(&fire, warm));
    assert!(!same(&fire, &icon(&h, "bsfx")));
    // A blue area with white letters, without the picture that is not there.
    let menu = preview(&h, "start.bsui");
    let blue = share(&menu, |c| near(c, [0x20, 0x60, 0xdc]));
    let white = share(&menu, |c| c.r() > 200 && c.g() > 200);
    assert!(blue > 0.2 && white > 0.01, "blue {blue}, white {white}");
    // As the sound begins loud and ends quiet, so does its picture.
    let sound = preview(&h, "alarm.wav");
    let wave = share(&sound, |c| c.b() > 150 && c.r() < 130);
    assert!(wave > 0.05, "{wave}");
    assert!(!same(&sound, &icon(&h, "wav")));
    for ending in ["bsui", "bslevel"] {
        assert!(share(&icon(&h, ending), warm) < 0.01, "{ending}");
    }
}

/// Without light on it, so that its colour is the one in the file.
const GREEN: &str = r#"{ "format": "material", "version": 1, "unlit": true,
    "parameters": [{ "name": "paint", "type": "color", "value": [0, 0.8, 0.02] }],
    "nodes": [{ "id": 1, "kind": "parameter", "at": [-240, 0], "set": { "name": "paint" } }],
    "output": { "at": [0, 0], "in": { "color": "1" } } }"#;

#[test]
fn a_material_shows_on_a_ball_and_in_the_level_that_wears_it() {
    let card = gpu::shared_context().expect("a Vulkan or DX12 adapter");
    let folder = Folder::game("materials");
    folder.write("green.bsmat", GREEN);
    let red = r#"{ "format": "material", "version": 1, "of": "green.bsmat",
        "values": { "paint": [0.8, 0, 0.02] } }"#;
    folder.write("red.bsmat", red);
    folder.write("broken.bsmat", "nothing that belongs there");
    let path = folder.0.join("levels/gate.bslevel");
    let mut level = LevelDocument::load_from_path(&path).unwrap();
    let asset = Asset::from_file(&folder.0, AssetKind::Material, "red.bsmat").unwrap();
    level.assets.insert("red".to_owned(), asset);
    let asset = Asset::from_file(&folder.0, AssetKind::Material, "green.bsmat").unwrap();
    level.assets.insert("green".to_owned(), asset);
    for entity in level.entities.values_mut() {
        if let Content::Own(parts) = &mut entity.content
            && let Some(model) = &mut std::sync::Arc::make_mut(parts).model
        {
            // It is for all parts that have none of their own.
            model.materials.clear();
            model.materials.insert(String::new(), "red".to_owned());
        }
    }
    level
        .save_to_path(&folder.0.join("levels/worn.bslevel"))
        .unwrap();

    let mut h = open(&folder);
    h.state.files.set_card(&card);
    drawn(&mut h);
    keep(&h, "materials");
    let green = |c: Color32| c.g() > 100 && c.r() < c.g() / 2 && c.b() < c.g() / 2;
    let red = |c: Color32| c.r() > 100 && c.g() < c.r() / 2 && c.b() < c.r() / 2;
    let ball = preview(&h, "green.bsmat");
    assert!(share(&ball, green) > 0.4, "{}", share(&ball, green));
    let ball = preview(&h, "red.bsmat");
    assert!(share(&ball, red) > 0.4, "{}", share(&ball, red));
    assert!(share(&preview(&h, "broken.bsmat"), red) < 0.01);
    go(&mut h, "levels");
    drawn(&mut h);
    keep(&h, "a worn level");
    let (plain, worn) = (preview(&h, "gate.bslevel"), preview(&h, "worn.bslevel"));
    let (plain, worn) = (share(&plain, red), share(&worn, red));
    assert!(worn > plain + 0.1, "{plain} and {worn}");
}

#[test]
fn a_level_shows_its_water() {
    let card = gpu::shared_context().expect("a Vulkan or DX12 adapter");
    let folder = Folder::game("water");
    let level = |water: &str| {
        format!(
            "BSLEVEL 2\nlevel \"pond\"\nterrain\n  size 200\n  layer Red color 1 0 0\n\
             entity 1 \"Eye\"\n  position 0 60 0\n  rotation-degrees -89 0 0\n  \
             camera fov 60 near 0.1 far 500 active\n\
             entity 2 \"Pond\"\n  position 0 10 0\n{water}"
        )
    };
    folder.write("levels/dry.bslevel", level(""));
    let lake = "  water lake 30 30 color 0 0.4 0 clear 0.5\n";
    folder.write("levels/pond.bslevel", level(lake));
    let mut h = open(&folder);
    h.state.files.set_card(&card);
    go(&mut h, "levels");
    drawn(&mut h);
    keep(&h, "water");
    let [dry, pond] = ["dry.bslevel", "pond.bslevel"].map(|name| {
        let picture = preview(&h, name);
        share(&picture, |c| c.g() > c.r() && c.g() > c.b())
    });
    assert!(dry < 0.01 && pond > 0.1, "{dry} and {pond}");
}

#[test]
fn a_level_shows_its_large_ground() {
    let card = gpu::shared_context().expect("a Vulkan or DX12 adapter");
    let folder = Folder::game("ground");
    // Red to the left of the middle, and blue to the right. The colours are in the level.
    let half = 8 * TILE / 2;
    let path = folder.0.join("wide.land");
    Land::build(&path, 8, 2, |column, _, to| {
        if column > half {
            to.shares.copy_from_slice(&[0, 255]);
        }
    })
    .unwrap();
    RgbImage::from_pixel(8, 8, Rgb([255, 0, 0]))
        .save(folder.0.join("red.png"))
        .unwrap();
    let mut text = "BSLEVEL 2\nlevel \"wide\"\n".to_owned();
    for (name, kind, path) in [
        ("red", AssetKind::Texture, "red.png"),
        ("wide", AssetKind::Ground, "wide.land"),
    ] {
        let Asset { sha256, bytes, .. } = Asset::from_file(&folder.0, kind, path).unwrap();
        let kind = kind.as_str();
        text += &format!("asset {name} {kind} \"{path}\"\nsha256 {sha256}\nbytes {bytes}\n");
    }
    text += "world\n  size 2000 200 2000\n\
        terrain\n  size 2000\n  file wide\n  layer Red texture red\n  layer Blue color 0 0 1\n\
        entity 1 \"Eye\"\n  position 0 60 0\n  rotation-degrees -89 0 0\n  \
        camera fov 60 near 0.1 far 500 active\n";
    folder.write("levels/wide.bslevel", text);

    let mut h = open(&folder);
    h.state.files.set_card(&card);
    go(&mut h, "levels");
    drawn(&mut h);
    keep(&h, "ground");
    let wide = preview(&h, "wide.bslevel");
    let red = share(&wide, |c| c.r() > 100 && c.b() < 90);
    let blue = share(&wide, |c| c.b() > 100 && c.r() < 90);
    assert!(red > 0.15 && blue > 0.15, "red {red}, blue {blue}");
}

#[test]
fn a_level_is_drawn_again_when_its_model_changes() {
    let card = gpu::shared_context().expect("a Vulkan or DX12 adapter");
    let folder = Folder::game("depends");
    let mut h = open(&folder);
    h.state.files.set_card(&card);
    go(&mut h, "levels");
    drawn(&mut h);
    let before = preview(&h, "gate.bslevel");
    // The floor becomes something else. The level file stays as it is.
    let models = folder.0.join("models");
    std::fs::copy(models.join("key.glb"), models.join("floor.glb")).unwrap();
    drawn(&mut h);
    until(&mut h, "the new picture", |h| {
        !h.state.files.drawing() && !same(&before, &preview(h, "gate.bslevel"))
    });
}

#[test]
fn the_next_start_has_the_pictures_at_once() {
    let card = gpu::shared_context().expect("a Vulkan or DX12 adapter");
    let folder = everything("again");
    let shelf = folder.0.join(".broadsword/previews");
    let kept = || {
        let files = std::fs::read_dir(&shelf)
            .unwrap()
            .map(|it| it.unwrap().path());
        let mut files: Vec<_> = files
            .filter(|path| path.extension().is_some_and(|it| it == "png"))
            .collect();
        files.sort();
        files
    };
    let start = || {
        let mut h = open(&folder);
        h.state.files.set_card(&card);
        drawn(&mut h);
        h
    };
    let names = [
        "campfire.bsfx",
        "gate.bslevel",
        "start.bsui",
        "alarm.wav",
        "smoke.png",
    ];
    let first = {
        let h = start();
        names.map(|name| preview(&h, name))
    };
    let files = kept();
    assert_eq!(files.len(), names.len() + 1, "{files:?}, with flame.png");
    assert_eq!(folder.text(".broadsword/previews/.gitignore"), "*\n");

    // The same pictures, and none of them is made again.
    let time = |path: &PathBuf| path.metadata().unwrap().modified().unwrap();
    let times: Vec<_> = files.iter().map(time).collect();
    let h = start();
    for (name, first) in names.iter().zip(&first) {
        assert!(same(first, &preview(&h, name)), "{name}");
    }
    drop(h);
    assert_eq!(kept(), files);
    assert_eq!(files.iter().map(time).collect::<Vec<_>>(), times);

    // Really from there: whatever is in these files shows.
    for path in &files {
        let green = image::RgbaImage::from_pixel(64, 64, image::Rgba([30, 180, 40, 255]));
        green.save(path).unwrap();
    }
    let mut h = start();
    let is_green = |h: &Screen, name: &str| {
        let image = preview(h, name);
        near(
            image.pixel(image.width / 2, image.height / 2),
            [30, 180, 40],
        )
    };
    for name in names {
        assert!(is_green(&h, name), "{name}");
    }
    // But not when the file is another one by then.
    std::fs::copy(
        folder.0.join("sounds/pickup.wav"),
        folder.0.join("alarm.wav"),
    )
    .unwrap();
    until(&mut h, "the new picture", |h| !is_green(h, "alarm.wav"));
    assert!(is_green(&h, "start.bsui"));
}
