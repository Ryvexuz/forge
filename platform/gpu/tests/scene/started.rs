//! What a start keeps of skies and decal pictures: the next one shows the same without unpacking
//! their files, and what was damaged is made again.
use super::decals::{floor, on_ground, view};
use super::ground::gap;
use super::models::{ball, front, surrounded};
use super::packed::Folder;
use super::*;
use foundation::file_bytes::FileBytes;
use foundation::hash::sum128;
use gpu::scene::{Decal, DecalPicture, PictureFile};
use gpu::{GpuContext, GpuContextOptions};
use mediaio::png::export_rgba_png_bytes;
use std::path::PathBuf;
use std::sync::Arc;

/// A picture of this size as the file of a PNG.
fn png(width: u32, height: u32, texel: impl Fn(f32, f32) -> [f32; 3]) -> FileBytes {
    let part = |v: u32, of: u32| (v as f32 + 0.5) / of as f32;
    let texels = (0..width * height).flat_map(|i| {
        let [r, g, b] = texel(part(i % width, width), part(i / width, height));
        [r, g, b, 1.0].map(|v| (v * 255.0 + 0.5) as u8)
    });
    let rgba: Vec<u8> = texels.collect();
    export_rgba_png_bytes(width, height, &rgba).unwrap().into()
}

/// A card as usual, or the same as if it had said that it cannot read compressed pictures.
fn scene_on(compresses: bool, world: &World) -> SceneCapture {
    let mut card = GpuContext::new(GpuContextOptions::default()).unwrap();
    if !compresses {
        card.features.remove(wgpu::Features::TEXTURE_COMPRESSION_BC);
    }
    let mut scene = SceneCapture::with_context(Arc::new(card), Detail::Full).unwrap();
    scene.load(world).unwrap();
    scene
}

/// The files with this ending in the folder, with what is in them.
fn files(folder: &Folder, ending: &str) -> Vec<(PathBuf, Vec<u8>)> {
    let entries = std::fs::read_dir(&folder.0).into_iter().flatten().flatten();
    let mut all: Vec<_> = entries
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|it| it == ending))
        .map(|path| (path.clone(), std::fs::read(&path).unwrap()))
        .collect();
    all.sort();
    all
}

/// Writes a file of the store over with other bytes after the first `head`, as if it had made them
/// itself: it checks what it reads against a sum at the end.
fn forge(path: &PathBuf, head: usize) {
    let mut file = std::fs::read(path).unwrap();
    let end = file.len() - 8;
    file[head..end].fill(0);
    let sum = sum128(&file[..end], [0; 2])[0].to_le_bytes();
    file[end..].copy_from_slice(&sum);
    std::fs::write(path, file).unwrap();
}

/// Changes one byte in the middle, as a disk might.
fn damage(path: &PathBuf) {
    let mut file = std::fs::read(path).unwrap();
    let middle = file.len() / 2;
    file[middle] ^= 0x55;
    std::fs::write(path, file).unwrap();
}

/// A mirror and a dull ball under a sky with a bright spot.
fn sky_shot(compresses: bool, sky: &FileBytes, folder: Option<&Folder>) -> CapturedImage {
    let mirror: Material = Surface {
        base_color: [0.9; 3],
        metallic: 1.0,
        roughness: 0.1,
        ..Surface::default()
    }
    .into();
    let world = World {
        meshes: vec![ball(24)],
        materials: vec![mirror, grey(0.8, 1.0)],
        instances: vec![
            Instance::at(0, 0, [-1.1, 0.0, 0.0]),
            Instance::at(0, 1, [1.1, 0.0, 0.0]),
        ],
        ..World::default()
    };
    let mut scene = scene_on(compresses, &world);
    let store = folder.map(|folder| folder.hold(&mut scene));
    scene.renderer_mut().set_panorama_file(Some(sky)).unwrap();
    let frame = Frame::new(front(5.0), surrounded(0.0));
    let image = scene.capture(&frame, 192, 128).unwrap();
    if let Some(store) = store {
        store.finish();
    }
    image
}

fn sky() -> FileBytes {
    png(256, 128, |x, y| {
        let near = (x - 0.6).hypot((y - 0.3) * 0.5);
        let sun = (1.0 - near * 8.0).max(0.0);
        [0.1 + sun + y * 0.3, 0.3 + sun, 0.8 - y * 0.6 + sun]
    })
}

#[test]
fn a_kept_sky_lights_the_scene_as_one_that_is_made_again() {
    let _gpu = serial();
    let sky = sky();
    // The picture itself is the same every time without compression, so all of the image is.
    let plain = sky_shot(false, &sky, None);
    let folder = Folder::new("kept-sky");
    assert_eq!(sky_shot(false, &sky, Some(&folder)).rgba, plain.rgba);
    let kept = files(&folder, "made");
    assert_eq!(kept.len(), 1);
    assert_eq!(sky_shot(false, &sky, Some(&folder)).rgba, plain.rgba);
    assert_eq!(files(&folder, "made"), kept, "nothing is written again");

    // What is kept is what is shown: with other light in it, the balls go dark.
    forge(&kept[0].0, 8);
    let dark = sky_shot(false, &sky, Some(&folder));
    let (mean, _) = gap(&plain, &dark);
    assert!(mean > 5.0, "{mean}");

    // A damaged file is not believed, and made again.
    damage(&kept[0].0);
    assert_eq!(sky_shot(false, &sky, Some(&folder)).rgba, plain.rgba);
    assert_eq!(files(&folder, "made"), kept);
    // Neither is one that is cut short.
    std::fs::write(&kept[0].0, &kept[0].1[..100]).unwrap();
    assert_eq!(sky_shot(false, &sky, Some(&folder)).rgba, plain.rgba);
    assert_eq!(files(&folder, "made"), kept);
}

#[test]
fn a_kept_sky_comes_with_its_compressed_picture() {
    let _gpu = serial();
    let sky = sky();
    let plain = sky_shot(true, &sky, None);
    let folder = Folder::new("kept-sky-compressed");
    // The picture is compressed in the background, for the next start.
    assert_eq!(sky_shot(true, &sky, Some(&folder)).rgba, plain.rgba);
    let (pictures, light) = (files(&folder, "blocks"), files(&folder, "made"));
    assert_eq!((pictures.len(), light.len()), (1, 1));
    let next = sky_shot(true, &sky, Some(&folder));
    let (mean, most) = gap(&plain, &next);
    assert!(mean < 0.7 && most < 20, "{mean} {most}");
    assert_eq!(sky_shot(true, &sky, Some(&folder)).rgba, next.rgba);
    assert_eq!(files(&folder, "blocks"), pictures);
    assert_eq!(files(&folder, "made"), light);

    // Without the picture it is unpacked again, and the light is still taken from the disk.
    damage(&pictures[0].0);
    assert_eq!(sky_shot(true, &sky, Some(&folder)).rgba, plain.rgba);
    assert_eq!(files(&folder, "blocks"), pictures);
    assert_eq!(files(&folder, "made"), light);
}

/// A decal with colours and relief from files, and whether they had to be unpacked.
fn decal_shot(
    compresses: bool,
    [color, normal]: &[FileBytes; 2],
    folder: Option<&Folder>,
) -> (CapturedImage, [bool; 2]) {
    let mut scene = scene_on(compresses, &World::default());
    let world = World {
        meshes: vec![plane(4.0)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    };
    scene.load(&world).unwrap();
    let store = folder.map(|folder| folder.hold(&mut scene));
    let files = [color, normal].map(|file| PictureFile::open(file).unwrap());
    let picture = DecalPicture {
        color: Some(&files[0]),
        normal: Some(&files[1]),
        ..DecalPicture::default()
    };
    let id = scene.renderer_mut().add_decal_picture(&picture).unwrap();
    let decal = [Decal::new(id, on_ground([0.0; 3], [3.0, 0.5, 3.0]))];
    let mut frame = view();
    frame.decals = &decal;
    frame.environment = sunny(unit([0.5, 0.6, 0.3]), 2.0);
    let image = scene.capture(&frame, 192, 192).unwrap();
    if let Some(store) = store {
        store.finish();
    }
    (image, files.map(|file| file.is_unpacked()))
}

fn decal_files() -> [FileBytes; 2] {
    let color = png(96, 64, |x, y| {
        let square = f32::from(u8::from((x * 4.0) as u32 % 2 == (y * 4.0) as u32 % 2));
        [0.2 + 0.7 * square, x, y]
    });
    let normal = png(64, 64, |x, y| {
        let [a, b] = [x, y].map(|v| 0.5 + 0.3 * (v * 20.0).sin());
        [a, b, 0.9]
    });
    [color, normal]
}

#[test]
fn kept_decal_pictures_show_the_same_without_being_unpacked() {
    let _gpu = serial();
    let pictures = decal_files();
    let (plain, _) = decal_shot(false, &pictures, None);
    // The floor alone looks different.
    let mut bare = floor();
    let mut frame = view();
    frame.environment = sunny(unit([0.5, 0.6, 0.3]), 2.0);
    let (mean, _) = gap(&plain, &bare.capture(&frame, 192, 192).unwrap());
    assert!(mean > 3.0, "{mean}");

    let folder = Folder::new("kept-decals");
    let (first, unpacked) = decal_shot(false, &pictures, Some(&folder));
    assert_eq!((first.rgba, unpacked), (plain.rgba.clone(), [true, true]));
    let kept = files(&folder, "made");
    assert_eq!(kept.len(), 2, "colours and relief");
    let (next, unpacked) = decal_shot(false, &pictures, Some(&folder));
    assert_eq!((next.rgba, unpacked), (plain.rgba.clone(), [false, false]));
    assert_eq!(files(&folder, "made"), kept, "nothing is written again");

    // What is kept is what is shown, and what was damaged is made again.
    for (path, whole) in &kept {
        forge(path, 0);
        let (forged, _) = decal_shot(false, &pictures, Some(&folder));
        assert_ne!(forged.rgba, plain.rgba);
        damage(path);
        let (again, _) = decal_shot(false, &pictures, Some(&folder));
        assert_eq!(again.rgba, plain.rgba);
        assert_eq!(&std::fs::read(path).unwrap(), whole);
    }
}

#[test]
fn kept_compressed_decal_pictures_need_no_unpacking() {
    let _gpu = serial();
    let pictures = decal_files();
    let (plain, _) = decal_shot(true, &pictures, None);
    let folder = Folder::new("kept-decal-blocks");
    // Compressed quickly while loading, and with care in the background, as without this.
    let (first, _) = decal_shot(true, &pictures, Some(&folder));
    let (blocks, details) = (files(&folder, "blocks"), files(&folder, "made"));
    assert_eq!((blocks.len(), details.len()), (1, 1));
    let (next, unpacked) = decal_shot(true, &pictures, Some(&folder));
    assert_eq!(unpacked, [false, false]);
    for image in [&first, &next] {
        let (mean, most) = gap(&plain, image);
        assert!(mean < 1.0 && most < 40, "{mean} {most}");
    }
    assert_eq!(decal_shot(true, &pictures, Some(&folder)).0.rgba, next.rgba);
    assert_eq!(files(&folder, "blocks"), blocks);

    damage(&blocks[0].0);
    let (again, unpacked) = decal_shot(true, &pictures, Some(&folder));
    assert_eq!(unpacked, [true, false]);
    assert_eq!(again.rgba, first.rgba);
    // The one that was made with care in the background takes its place.
    assert_eq!(files(&folder, "blocks"), blocks);
}
