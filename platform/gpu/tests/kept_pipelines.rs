//! Compiled pipelines stay on the disk for the next start. In a program of its own, because the folder
//! for them counts for everything that a process opens.
use gpu::scene::{
    Camera, Detail, Environment, Frame, Instance, Material, Mesh, Quality, SceneCapture, Smoothing,
    Surface, Vertex, World,
};
use gpu::{GpuContext, GpuContextOptions, keep_pipelines_in, pipelines_made};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// So many pipelines at most for the first picture of a mesh. Each takes a driver up to two seconds when
/// nothing is kept, so what this picture does not show should not be among them.
const FIRST: u64 = 60;

/// Counts and the folder are those of the whole process.
static ALONE: Mutex<()> = Mutex::new(());

fn world() -> World {
    let corner = |x: f32, z: f32| Vertex::new([x * 4.0, 0.0, z * 4.0], [0.0, 1.0, 0.0]);
    let square = Mesh {
        vertices: vec![
            corner(-1.0, -1.0),
            corner(1.0, -1.0),
            corner(1.0, 1.0),
            corner(-1.0, 1.0),
        ],
        indices: vec![0, 2, 1, 0, 3, 2],
    };
    let red: Material = Surface {
        base_color: [0.8, 0.2, 0.1],
        ..Surface::default()
    }
    .into();
    World {
        meshes: vec![square],
        materials: vec![red],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    }
}

/// A picture on a card that is opened anew, and how many pipelines were made for it. A second one of the
/// same needs none.
fn start() -> (Vec<u8>, u64) {
    let card = Arc::new(GpuContext::new(GpuContextOptions::default()).unwrap());
    let before = pipelines_made();
    let mut scene = SceneCapture::with_context(card, Detail::Full).unwrap();
    scene.load(&world()).unwrap();
    let camera = Camera::look_at([0.0, 3.0, 6.0], [0.0; 3], 0.9);
    let frame = Frame::new(camera, Environment::default());
    let image = scene.capture(&frame, 160, 96).unwrap();
    let made = pipelines_made() - before;
    scene.capture(&frame, 160, 96).unwrap();
    assert_eq!(pipelines_made() - before, made, "the second picture waits");
    (image.rgba, made)
}

fn files(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let all = std::fs::read_dir(folder).into_iter().flatten().flatten();
    all.map(|entry| (entry.path(), std::fs::read(entry.path()).unwrap()))
        .collect()
}

#[test]
fn compiled_pipelines_are_kept_and_draw_the_same() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let (plain, made) = start();
    assert!(made <= FIRST, "{made} pipelines for a square");

    let folder = std::env::temp_dir().join(format!("kept-pipelines-{}", std::process::id()));
    keep_pipelines_in(&folder);
    let (first, _) = start();
    assert_eq!(first, plain);
    let kept = files(&folder);
    // It stays open, and what others draw meanwhile is none of its business.
    let other = GpuContext::new(GpuContextOptions::default()).unwrap();
    let can = other.features.contains(wgpu::Features::PIPELINE_CACHE);
    assert_eq!(kept.len(), usize::from(can), "one file for the card");

    let (second, again) = start();
    assert_eq!((second, again), (first, made));
    assert!(files(&folder) == kept, "nothing is written again");

    // A damaged file is not believed, and made again.
    for (path, bytes) in &kept {
        let mut damaged = bytes.clone();
        let middle = damaged.len() / 2;
        damaged[middle] ^= 0x55;
        std::fs::write(path, &damaged).unwrap();
        assert_eq!(start().0, plain);
        assert!(std::fs::read(path).unwrap() != damaged, "it stays damaged");
    }
    drop(other);
    std::fs::remove_dir_all(&folder).unwrap_or_default();
}

/// Somebody who plays changes the smoothing. Pictures go on with the old one until all is compiled that
/// the new one needs, so none of them waits.
#[test]
fn pictures_go_on_while_another_smoothing_is_compiled() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let card = Arc::new(GpuContext::new(GpuContextOptions::default()).unwrap());
    let mut scene = SceneCapture::with_context(card, Detail::Full).unwrap();
    scene.load(&world()).unwrap();
    let camera = Camera::look_at([0.0, 3.0, 6.0], [0.0; 3], 0.9);
    let plain = Environment {
        bounce: 0.0,
        mirrors: 0.0,
        ..Environment::default()
    };
    let frame = Frame::new(camera, plain);
    let with = |smoothing| Quality {
        smoothing,
        ..Quality::default()
    };
    let renderer = scene.renderer_mut();
    renderer.set_stills(false);
    renderer.set_quality(with(Smoothing::Samples));
    let draw = |scene: &mut SceneCapture| scene.capture(&frame, 160, 96).unwrap().rgba;
    let old = draw(&mut scene);
    assert!(draw(&mut scene) == old, "nothing moves");

    let renderer = scene.renderer_mut();
    renderer.set_wait_for_shaders(false);
    renderer.set_quality(with(Smoothing::Temporal));
    assert!(draw(&mut scene) == old, "it begins with the old one");
    let begun = Instant::now();
    loop {
        // All that is made on the side is made by now if the next picture is a new one.
        let made = pipelines_made();
        let changed = draw(&mut scene) != old;
        if changed {
            assert_eq!(pipelines_made(), made, "the first new picture waits");
            break;
        }
        assert!(begun.elapsed() < Duration::from_secs(120), "it never comes");
        std::thread::sleep(Duration::from_millis(5));
    }
    // And back, where all is there already.
    let made = pipelines_made();
    scene.renderer_mut().set_quality(with(Smoothing::Samples));
    assert!(draw(&mut scene) == old, "the old one is there at once");
    assert_eq!(pipelines_made(), made);
}
