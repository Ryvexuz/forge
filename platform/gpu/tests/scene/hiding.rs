//! What stands wholly behind other things is not drawn, and nobody can tell.
use super::models::{File, at, factors};
use super::pieces::boulder;
use super::*;
use gpu::scene::{ModelId, Placed, Quality, Smoothing};

const SIZE: (u32, u32) = (640, 360);

/// A wall that stands on the ground, from one corner to the other and back again.
fn wall([ax, az]: [f32; 2], [bx, bz]: [f32; 2], height: f32) -> Mesh {
    let mut mesh = Mesh::default();
    for (from, to) in [([ax, az], [bx, bz]), ([bx, bz], [ax, az])] {
        let normal = unit([from[1] - to[1], 0.0, to[0] - from[0]]);
        let first = mesh.vertices.len() as u32;
        for ([x, z], y) in [(from, 0.0), (to, 0.0), (to, height), (from, height)] {
            mesh.vertices.push(Vertex::new([x, y, z], normal));
        }
        mesh.indices
            .extend([0, 1, 2, 0, 2, 3].map(|corner| first + corner));
    }
    mesh
}

struct Street {
    scene: SceneCapture,
    small: ModelId,
    large: ModelId,
    walls: Vec<ModelId>,
}

impl Street {
    fn new(hiding: bool, smoothing: Smoothing) -> Self {
        let mut scene = capture(&World {
            meshes: vec![plane(40.0)],
            materials: vec![grey(0.5, 0.9)],
            instances: vec![Instance::at(0, 0, [0.0; 3])],
            ..World::default()
        });
        let renderer = scene.renderer_mut();
        renderer.set_stills(false);
        renderer.set_quality(Quality {
            hiding,
            smoothing,
            // Finer than anybody needs, so there is something to leave out.
            models: 10,
            ..Quality::HIGH
        });
        let mut add = |mesh: &Mesh, color| {
            let model = File::new(mesh, &factors(color, 0.0, 0.8)).read();
            renderer.add_model(&model).unwrap()
        };
        let small = add(&boulder(120), [0.7, 0.4, 0.3]);
        let large = add(&boulder(200), [0.4, 0.5, 0.7]);
        // Two rows of houses with a gap between those on the left, and one at the end.
        let walls = [
            ([-2.0, 4.0], [-2.0, -7.0]),
            ([-2.0, -8.0], [-2.0, -20.0]),
            ([2.0, 4.0], [2.0, -20.0]),
            ([-2.0, -20.0], [2.0, -20.0]),
        ];
        let walls = walls.map(|(from, to)| add(&wall(from, to, 4.0), [0.6; 3]));
        Self {
            scene,
            small,
            large,
            walls: walls.to_vec(),
        }
    }

    /// One picture of a walk along the street, and how many triangles the last one had.
    fn walk(&mut self, step: u32, walled: bool) -> (CapturedImage, u64) {
        self.shoot(step, walled, SIZE)
    }

    fn shoot(&mut self, step: u32, walled: bool, size: (u32, u32)) -> (CapturedImage, u64) {
        let time = step as f32 / 20.0;
        let here = |id| Placed::new(id, at([0.0; 3]));
        let mut all: Vec<Placed> = Vec::new();
        if walled {
            all.extend(self.walls.iter().map(|id| here(*id)));
        }
        for i in 0..40_u32 {
            let side = if i % 2 == 0 { -1.0 } else { 1.0 };
            let (row, along) = ((i / 2 % 3) as f32, (i / 6) as f32);
            let place = at([side * (3.5 + 2.4 * row), 0.6, 2.0 - 3.3 * along]);
            all.push(Placed {
                key: u64::from(i) + 1,
                ..Placed::new(self.small, place)
            });
        }
        // This one rolls out of the gap and across the street.
        all.push(Placed {
            key: 100,
            ..Placed::new(self.small, at([1.5 * time - 5.0, 0.8, -7.5]))
        });
        let mut huge = at([-9.0, 1.0, -8.0]).map(|row| row.map(|v| v * 3.0));
        (huge[0][3], huge[1][3], huge[2][3]) = (-7.0, 1.0, -8.5);
        all.push(Placed::new(self.large, huge));
        // Looks around, and jumps to another place in the middle of it.
        let (eye, turn) = if step < 30 {
            ([0.5, 1.6, 3.0 - 2.2 * time], (1.7 * time).sin() * 1.2)
        } else {
            ([-1.0, 1.7, -6.4 - time], 2.0 * time)
        };
        let ahead = [turn.sin(), -0.05, -turn.cos()];
        let camera = Camera::look_at(eye, std::array::from_fn(|k| eye[k] + ahead[k]), 1.1);
        let frame = Frame {
            time,
            cut: step == 0,
            models: &all,
            ..Frame::new(camera, sunny(unit([0.4, 0.8, 0.3]), 3.0))
        };
        let image = (self.scene.capture(&frame, size.0, size.1)).expect("capture");
        (image, self.scene.renderer().stats().triangles)
    }
}

#[test]
fn pictures_are_the_same_without_what_is_hidden() {
    let _gpu = serial();
    for smoothing in [Smoothing::Samples, Smoothing::Temporal] {
        let [mut whole, mut less] = [false, true].map(|hiding| Street::new(hiding, smoothing));
        let (mut many, mut few) = (0, 0);
        for step in 0..60 {
            let (right, all) = whole.walk(step, true);
            let (image, drawn) = less.walk(step, true);
            let other = right.rgba.iter().zip(&image.rgba);
            let other = other.filter(|(a, b)| a != b).count();
            assert_eq!(other, 0, "{smoothing:?} {step}");
            assert!(drawn <= all, "{drawn} of {all} at {step}");
            (many, few) = (many + all, few + drawn);
        }
        println!("{smoothing:?}: {few} of {many} triangles");
        assert!(few * 3 < many * 2, "{few} of {many}");
    }
}

#[test]
fn what_nothing_hides_is_all_there() {
    let _gpu = serial();
    let [mut whole, mut less] = [false, true].map(|hiding| Street::new(hiding, Smoothing::Samples));
    let mut count = |walled| {
        [&mut whole, &mut less].map(|street| {
            // How many there are is known when the first is done.
            street.walk(0, walled);
            street.walk(0, walled).1
        })
    };
    let [all, walled] = count(true);
    let [open, again] = count(false);
    println!("{all} with walls, {walled} without what they hide, {open} without walls");
    // Only what is right beside the eye or seen through the gap is left. Without walls some stones hide others.
    assert!(
        walled * 2 < all && again * 20 > open * 19,
        "{walled} {all} {again} {open}"
    );
}

#[test]
#[ignore = "measures"]
fn time_of_hiding() {
    let _gpu = serial();
    for hiding in [false, true] {
        let mut street = Street::new(hiding, Smoothing::Samples);
        let mut times = Vec::new();
        for _ in 0..24 {
            street.shoot(12, true, (1920, 1080));
            times.extend(street.scene.renderer_mut().take_gpu_times());
        }
        let parts = gpu::scene::GpuTimes::PARTS.iter().enumerate();
        for (i, name) in parts {
            let mut all: Vec<f64> = times.iter().map(|t| t.part_ms[i]).collect();
            all.sort_by(f64::total_cmp);
            let ms = all[all.len() / 2];
            if ms > 0.01 {
                println!("  {ms:.3} {name}");
            }
        }
        let mut all: Vec<f64> = times.iter().map(|t| t.total_ms).collect();
        all.sort_by(f64::total_cmp);
        println!(
            "hiding {hiding}: {:.2} ms, {} triangles",
            all[all.len() / 2],
            street.scene.renderer().stats().triangles
        );
    }
}
