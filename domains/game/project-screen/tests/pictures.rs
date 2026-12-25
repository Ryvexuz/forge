//! Previews of real files. With `PROJECT_SCREEN_PICTURES` set to a folder, what the screen looks
//! like is kept there.

use std::path::{Path, PathBuf};

use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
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
