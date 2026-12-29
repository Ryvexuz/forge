//! Shadows of the sun that stay from frame to frame, against the same drawn from nothing.
use super::models::{File, ball, factors};
use super::*;
use gpu::scene::{Air, ModelId, Placed, Quality};

const FAR: f32 = 80.0;

/// Pillars all over a floor, of the world itself.
fn yard() -> World {
    let mut instances = vec![Instance::at(0, 0, [0.0; 3])];
    for i in 0..400 {
        let [x, z] = [i % 20, i / 20].map(|v| (v as f32 - 9.5) * 9.0);
        let shift = (i as f32 * 1.7).sin() * 3.0;
        instances.push(Instance::at(1, 1, [x + shift, 1.5, z - shift]));
    }
    World {
        meshes: vec![plane(200.0), Mesh::cuboid([0.5, 1.5, 0.5])],
        materials: vec![grey(0.6, 1.0), grey(0.4, 1.0)],
        instances,
        ..World::default()
    }
}

struct Walk {
    scene: SceneCapture,
    model: ModelId,
    /// So fine that the nearest map keeps its shadow.
    fine: ModelId,
}

impl Walk {
    fn new() -> Self {
        Self::with(Quality::HIGH.models)
    }

    /// `models` as in [`Quality`]: how fine they are.
    fn with(models: u32) -> Self {
        let mut scene = capture(&yard());
        scene.renderer_mut().set_quality(Quality {
            models,
            ..Quality::HIGH
        });
        let [model, fine] = [24, 200].map(|steps| {
            let model = File::new(&ball(steps), &factors([0.5; 3], 0.0, 1.0)).read();
            scene.renderer_mut().add_model(&model).unwrap()
        });
        Self { scene, model, fine }
    }

    /// The yard from above after `t` seconds: models that stand, some of which come and go, and two
    /// things that move.
    fn look(&mut self, t: f32) -> CapturedImage {
        self.under(sunny(unit([-0.8, 1.0, 0.4]), 4.0), t)
    }

    fn under(&mut self, mut env: Environment, t: f32) -> CapturedImage {
        env.sun.shadow_distance = FAR;
        let placed = |x: f32, z: f32, still| Placed {
            still,
            ..Placed::new(
                self.model,
                [[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, 2.0], [0.0, 0.0, 1.0, z]],
            )
        };
        let mut models = vec![placed(3.0, 24.0, true), placed(-6.0, 45.0, true)];
        if t > 1.0 {
            models.push(placed(8.0, 20.0, true));
        }
        if t > 2.0 {
            models.remove(0);
        }
        models.push(placed(4.0 * (t * 2.0).sin(), 16.0 + 3.0 * t, false));
        for i in 0..6 {
            let at = i as f32;
            models.push(Placed {
                model: self.fine,
                ..placed(6.0 * at * 0.6 + 1.0, 9.0 * at * 0.6 + 1.0, true)
            });
        }
        let crate_at = [-3.0 + 5.0 * t, 0.5 + t, 22.0];
        let moving = [Instance::at(1, 1, crate_at)];
        let eye = [6.0 * t, 5.0, 9.0 * t - 4.0];
        let camera = Camera::look_at(eye, [eye[0] + t.sin() * 8.0, 0.0, eye[2] + 20.0], 1.0);
        let frame = Frame {
            models: &models,
            instances: &moving,
            time: t,
            ..Frame::new(camera, env)
        };
        self.scene.capture(&frame, 480, 270).expect("render")
    }
}

/// How many pixels of a hundred differ by more than so much, and by how much the worst does.
fn differs(a: &CapturedImage, b: &CapturedImage) -> (f32, u8) {
    let off = |(a, b): (&[u8], &[u8])| (0..3).map(|k| a[k].abs_diff(b[k])).max().unwrap_or(0);
    let (a, b) = (a.rgba.chunks(4), b.rgba.chunks(4));
    let all: Vec<u8> = a.zip(b).map(off).collect();
    let many = all.iter().filter(|off| **off > 8).count();
    let most = all.iter().max().copied().unwrap_or(0);
    (100.0 * many as f32 / all.len() as f32, most)
}

#[test]
fn shadows_that_are_kept_look_like_new_ones() {
    let _gpu = serial();
    // The nearest map keeps something only where the models are fine.
    for models in [Quality::HIGH.models, 1] {
        let mut kept = Walk::with(models);
        for i in 0..=90 {
            let t = i as f32 / 30.0;
            let image = kept.look(t);
            if i % 15 == 0 {
                let (many, most) = differs(&image, &Walk::with(models).look(t));
                println!("{models}, {t}: {many:.3} % differ, by {most} at most");
                // A few at edges: a shadow keeps the level of detail that its model had when it was
                // drawn.
                assert!(many < 0.05, "{many} % at {t}");
            }
        }
    }
}

#[test]
fn no_map_is_drawn_while_nothing_moves() {
    let _gpu = serial();
    let mut walk = Walk::with(1);
    let mut env = sunny(unit([-0.8, 1.0, 0.4]), 4.0);
    env.sun.shadow_distance = FAR;
    let models = [-3.0, 3.0].map(|x| Placed {
        still: true,
        ..Placed::new(
            walk.fine,
            [
                [1.0, 0.0, 0.0, x],
                [0.0, 1.0, 0.0, 1.0],
                [0.0, 0.0, 1.0, 6.0],
            ],
        )
    });
    let mut maps = |eye: f32, time: f32| {
        let camera = Camera::look_at([eye, 2.0, 0.0], [0.0, 1.0, 6.0], 1.0);
        let frame = Frame {
            models: &models,
            time,
            ..Frame::new(camera, env)
        };
        walk.scene.capture(&frame, 480, 270).expect("render");
        walk.scene.renderer().stats().sun_maps
    };
    assert_eq!(maps(0.0, 0.0), 3);
    assert_eq!(maps(0.0, 0.1), 0);
    // After the eye has moved a little, what is near is drawn from there, a part at a time.
    let after: Vec<u32> = (0..20).map(|i| maps(0.01, 0.2 + 0.1 * i as f32)).collect();
    assert_eq!(after[0], 1);
    assert_eq!(after[19], 0);
}

#[test]
fn a_sun_without_light_gets_no_shadow_maps() {
    let _gpu = serial();
    let mut walk = Walk::new();
    let maps = |walk: &Walk| walk.scene.renderer().stats().sun_maps;
    walk.look(0.0);
    assert_eq!(maps(&walk), 3);
    // One that is switched off, and one below the horizon of a sky with air.
    let off = sunny(unit([-0.8, 1.0, 0.4]), 0.0);
    let mut sunk = sunny(unit([-0.1, -1.0, -0.2]), 4.0);
    sunk.sky.air = Some(Air::default());
    for (i, env) in [off, sunk].into_iter().enumerate() {
        for step in 0..3 {
            walk.under(env, 0.3 + 0.5 * i as f32 + 0.1 * step as f32);
            assert_eq!(maps(&walk), 0, "night {i}, step {step}");
        }
    }
    // What was kept through the night is still right where it is of use.
    for t in [1.5, 2.5] {
        let image = walk.look(t);
        assert!(maps(&walk) > 0);
        let (many, most) = differs(&image, &Walk::new().look(t));
        println!("{t}: {many:.3} % differ, by {most} at most");
        assert!(many < 0.05, "{many} % at {t}");
    }
}

#[test]
fn a_slow_sun_has_a_map_drawn_now_and_then() {
    let _gpu = serial();
    let look = |walk: &mut Walk, turn: f32| {
        let mut env = sunny(unit([-turn.cos(), turn.sin(), 0.4]), 4.0);
        env.sun.shadow_distance = FAR;
        let models = [-3.0, 3.0].map(|x| Placed {
            still: true,
            ..Placed::new(
                walk.fine,
                [
                    [1.0, 0.0, 0.0, x],
                    [0.0, 1.0, 0.0, 1.0],
                    [0.0, 0.0, 1.0, 6.0],
                ],
            )
        });
        let camera = Camera::look_at([0.0, 5.0, -4.0], [0.0, 1.0, 16.0], 1.0);
        let frame = Frame {
            models: &models,
            ..Frame::new(camera, env)
        };
        let image = walk.scene.capture(&frame, 480, 270).expect("render");
        (image, walk.scene.renderer().stats().sun_maps)
    };
    let mut walk = Walk::with(1);
    assert_eq!(look(&mut walk, 0.6).1, 3);
    let mut drawn = 0;
    for i in 1..=60 {
        // As in a day of two hours, at 60 pictures a second.
        let turn = 0.6 + i as f32 * std::f32::consts::TAU / (7200.0 * 60.0);
        let (image, maps) = look(&mut walk, turn);
        assert!(maps <= 1, "{maps} at once");
        drawn += maps;
        if i % 20 == 0 {
            let (many, most) = differs(&image, &look(&mut Walk::with(1), turn).0);
            println!("{i}: {many:.3} % differ, by {most} at most, {drawn} maps");
            assert!(many < 0.05, "{many} % at {i}");
        }
    }
    // Instead of 180.
    assert!((3..=30).contains(&drawn), "{drawn}");
}
