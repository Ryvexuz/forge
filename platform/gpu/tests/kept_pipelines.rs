//! Compiled pipelines stay on the disk for the next start. In a program of its own, because the folder
//! for them counts for everything that a process opens.
use gpu::scene::{
    Camera, Detail, Environment, Frame, Instance, Material, Mesh, SceneCapture, Surface, Vertex,
    World,
};
use gpu::{GpuContext, GpuContextOptions, keep_pipelines_in, pipelines_made};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// So many pipelines at most for the first picture of a mesh. Each takes a driver up to two seconds when
/// nothing is kept, so what this picture does not show should not be among them.
const FIRST: u64 = 60;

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
