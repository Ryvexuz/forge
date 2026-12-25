//! What editors draw over a scene: lines, a grid, outlines, and views without light.
use super::models::{File, at, ball, factors};
use super::*;
use gpu::scene::{Display, Grid, Ground, Line, Outline, Placed};

/// Looks along -Z at a wall five metres away that fills the right half of the picture.
fn wall() -> (World, Camera) {
    let world = World {
        meshes: vec![Mesh::cuboid([10.0, 10.0, 0.5]), Mesh::sphere(1.0, 32)],
        materials: vec![grey(0.2, 1.0)],
        instances: vec![Instance::at(0, 0, [10.0, 0.0, -5.5])],
        ..World::default()
    };
    (world, Camera::look_at([0.0; 3], [0.0, 0.0, -1.0], 1.0))
}

fn black() -> Environment {
    uniform(0.0)
}

/// Pixels of a column that are redder than half.
fn red(image: &CapturedImage, x: u32) -> Vec<u32> {
    let is = |y: &u32| image.pixel(x, *y)[0] > 128;
    (0..image.height).filter(is).collect()
}

#[test]
fn lines_have_their_colour_and_width_and_are_fainter_behind_things() {
    let _gpu = serial();
    let (world, camera) = wall();
    let mut scene = capture(&world);
    let line = Line {
        width: 4.0,
        behind: 0.25,
        ..Line::new([-20.0, 1.0, -10.0], [20.0, 1.0, -10.0], [1.0, 0.0, 0.0])
    };
    let lines = [line];
    let frame = Frame {
        lines: &lines,
        ..Frame::new(camera, black())
    };
    let bare = scene
        .capture(&Frame::new(camera, black()), 400, 300)
        .unwrap();
    let image = scene.capture(&frame, 400, 300).unwrap();
    // One metre up at ten metres, with 300 pixels over 2 tan(0.5).
    let y = 150.0 - 300.0 / (2.0 * 0.5_f32.tan()) * 0.1;
    let open = red(&image, 60);
    let middle = open.iter().sum::<u32>() as f32 / open.len() as f32 + 0.5;
    assert!((middle - y).abs() < 0.6, "{middle} {y}");
    assert!((3..=5).contains(&open.len()), "{open:?}");
    let row = middle as u32;
    assert_eq!(image.pixel(60, row), [255, 0, 0]);
    // The wall is grey from no light at all.
    let hidden = image.pixel(340, row);
    assert!((60..70).contains(&hidden[0]), "{hidden:?}");
    assert_eq!(image.pixel(60, row - 20), bare.pixel(60, row - 20));

    // The same on the surface of the wall counts as seen, and past the eye it still ends right.
    let lines = [
        Line {
            // Wide enough to cover one column of pixels wherever it falls.
            width: 2.0,
            behind: 0.0,
            ..Line::new([1.0, -2.0, -5.0], [1.0, 2.0, -5.0], [1.0, 1.0, 1.0])
        },
        Line {
            width: 3.0,
            ..Line::new([-1.0, -1.0, 30.0], [-1.0, -1.0, -30.0], [0.0, 1.0, 0.0])
        },
    ];
    let frame = Frame {
        lines: &lines,
        ..Frame::new(camera, black())
    };
    let image = scene.capture(&frame, 400, 300).unwrap();
    let scale = 300.0 / (2.0 * 0.5_f32.tan());
    let x = (200.0 + scale / 5.0) as u32;
    let brightest = (x - 2..=x + 2).map(|x| image.pixel(x, 150)[0]).max();
    assert!(brightest > Some(240), "{brightest:?}");
    // Down the left it runs to the corner, on the way to the middle.
    for deep in [8.0, 4.0, 2.0] {
        let away = (scale / deep) as u32;
        let near = (0..5).any(|k| image.pixel(198 - away + k, 150 + away)[1] > 200);
        assert!(near, "{deep}");
    }
}

#[test]
fn thousands_of_lines_are_drawn() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let lines: Vec<Line> = (0..50_000)
        .map(|i| {
            let (x, y) = ((i % 250) as f32 * 0.04 - 5.0, (i / 250) as f32 * 0.04 - 4.0);
            Line::new([x, y, 0.0], [x + 0.03, y, 0.0], [0.0, 1.0, 0.0])
        })
        .collect();
    let frame = Frame {
        lines: &lines,
        ..Frame::new(
            Camera::orthographic([0.0, 0.0, 5.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0], 8.0),
            black(),
        )
    };
    let image = scene.capture(&frame, 400, 400).unwrap();
    let green = image
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[1] > 60)
        .count();
    assert!(green > 60_000, "{green}");
}

#[test]
fn the_grid_has_its_cells_and_does_not_flicker() {
    let _gpu = serial();
    let (world, _) = wall();
    let mut scene = capture(&world);
    let grid = Grid {
        color: [1.0; 4],
        ..Grid::default()
    };
    let shot = |scene: &mut SceneCapture, camera: Camera| {
        let frame = Frame {
            grid: Some(grid),
            ..Frame::new(camera, black())
        };
        scene.capture(&frame, 400, 400).unwrap()
    };
    // From above, eight metres on 400 pixels, away from the wall. The lines fall between two pixels
    // and give half of their light to each.
    let top = Camera::orthographic([-20.0, 30.0, 30.0], [0.0, -1.0, 0.0], [0.0, 0.0, -1.0], 8.0);
    let image = shot(&mut scene, top);
    let lit: Vec<u32> = (0..400).filter(|x| image.pixel(*x, 25)[0] > 40).collect();
    assert!(lit.len() >= 14, "{lit:?}");
    assert!(
        lit.iter().all(|x| x % 50 <= 1 || x % 50 == 49),
        "every 50 pixels: {lit:?}"
    );
    // Every tenth line is stronger, and one of them goes through -20.
    assert!(image.pixel(200, 25)[0].max(image.pixel(199, 25)[0]) > image.pixel(250, 25)[0] + 20);

    // Low over it: nothing above the horizon, and a slow flight changes the picture little by
    // little and never as a whole.
    let look = |step: f32| {
        let eye = [-30.0 + step * 0.013, 1.7, 40.0 - step * 0.021];
        Camera::look_at(eye, [eye[0] - 3.0, 1.2, eye[2] - 10.0], 1.0)
    };
    let images: Vec<_> = (0..6).map(|i| shot(&mut scene, look(i as f32))).collect();
    let above = mean(&images[0], 0..400, 0..150)[0];
    assert!(above < 0.5, "{above}");
    let band = |image: &CapturedImage, y: u32| mean(image, 0..400, y..y + 20)[0];
    assert!(band(&images[0], 300) > 5.0);
    for y in (180..380).step_by(20) {
        let level: Vec<f32> = images.iter().map(|image| band(image, y)).collect();
        let [lo, hi] = level
            .iter()
            .fold([f32::MAX, 0.0_f32], |[lo, hi], v| [lo.min(*v), hi.max(*v)]);
        assert!(hi - lo < 0.12 * hi + 1.0, "{y}: {level:?}");
    }
}

#[test]
fn an_outline_goes_around_a_shape_and_shows_through_walls() {
    let _gpu = serial();
    let (world, camera) = wall();
    let mut scene = capture(&world);
    let model = File::new(&ball(32), &factors([0.1; 3], 0.0, 1.0)).read();
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let scale = 400.0 / (2.0 * 0.5_f32.tan());
    // A ball in the open, one behind the wall, and one half behind it.
    let mut check = |place: Vec3, as_model: bool| {
        let models = [
            Placed::new(id, at([0.0, 0.0, 50.0])),
            Placed::new(id, at(place)),
        ];
        let instances = [Instance::at(1, 0, place)];
        let outlines = [Outline {
            models: if as_model { &[1] } else { &[] },
            instances: if as_model { &[] } else { &[0] },
            color: [1.0, 0.0, 0.0, 1.0],
            width: 4.0,
            behind: 0.3,
        }];
        let mut frame = Frame::new(camera, black());
        if as_model {
            frame.models = &models;
        } else {
            frame.instances = &instances;
        }
        let bare = scene.capture(&frame, 600, 400).unwrap();
        frame.outlines = &outlines;
        let image = scene.capture(&frame, 600, 400).unwrap();
        // A sphere looks a little larger than its radius over its distance.
        let away = -place[2];
        let radius = scale / (away * away - 1.0).sqrt();
        let x = 300.0 + scale * place[0] / away;
        let red = |x: f32, y: f32| image.pixel(x as u32, y as u32)[0];
        let ring = [red(x, 200.0 - radius - 2.0), red(x, 200.0 + radius + 2.0)];
        for (x, y) in [
            (x, 200.0),
            (x, 200.0 - radius - 9.0),
            (x, 200.0 - radius + 4.0),
        ] {
            let (x, y) = (x as u32, y as u32);
            assert_eq!(image.pixel(x, y), bare.pixel(x, y), "{place:?}");
        }
        (
            ring,
            [red(x - radius - 2.0, 200.0), red(x + radius + 2.0, 200.0)],
        )
    };
    for as_model in [true, false] {
        let (open, _) = check([-3.0, 0.0, -9.0], as_model);
        assert!(open.iter().all(|v| *v > 240), "{open:?}");
        let (hidden, _) = check([4.0, 0.0, -12.0], as_model);
        assert!(hidden.iter().all(|v| (60..95).contains(v)), "{hidden:?}");
        let (_, [left, right]) = check([0.0, 0.0, -9.0], as_model);
        assert!(left > 240 && (60..95).contains(&right), "{left} {right}");
    }
    let outlines = [Outline {
        models: &[0],
        ..Outline::default()
    }];
    let frame = Frame {
        outlines: &outlines,
        ..Frame::new(camera, black())
    };
    assert!(matches!(
        scene.capture(&frame, 64, 64),
        Err(GpuError::InvalidInput(_))
    ));
}

#[test]
fn flat_shows_plain_colours_and_wire_the_edges() {
    let _gpu = serial();
    let color = [0.7, 0.25, 0.1];
    let world = World {
        meshes: vec![plane(1.0)],
        materials: vec![
            Surface {
                base_color: color,
                ..Surface::default()
            }
            .into(),
        ],
        instances: vec![Instance::at(0, 0, [-1.5, 0.0, 0.0])],
        ..World::default()
    };
    let mut scene = capture(&world);
    let model = File::new(&plane(1.0), &factors(color, 1.0, 0.2)).read();
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let ground = scene
        .renderer_mut()
        .add_ground(&Ground {
            center: [0.0, 0.0, 2.5],
            size: [6.0, 1.0],
            columns: 3,
            rows: 2,
            heights: &[0.0; 6],
            layers: &[],
            mix: None,
        })
        .unwrap();
    let mut env = Environment::default();
    env.sky.disc = 0.0;
    env.post.exposure = 3.0;
    let models = [Placed::new(id, at([1.5, 0.0, 0.0]))];
    let grounds = [ground];
    let camera = Camera::orthographic([0.0, 5.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, -1.0], 8.0);
    let mut shot = |display| {
        let frame = Frame {
            display,
            models: &models,
            grounds: &grounds,
            ..Frame::new(camera, env)
        };
        scene.capture(&frame, 320, 320).unwrap()
    };
    // Forty pixels to the metre.
    let exact = color.map(|v: f32| 255.0 * (1.055 * v.powf(1.0 / 2.4) - 0.055));
    let flat = shot(Display::Flat);
    for x in [100, 220] {
        let got = mean(&flat, x - 10..x + 10, 150..170);
        assert!(
            (0..3).all(|k| (got[k] - exact[k]).abs() < 1.0),
            "{got:?} {exact:?}"
        );
    }
    let half = 255.0 * (1.055 * 0.5_f32.powf(1.0 / 2.4) - 0.055);
    assert!((mean(&flat, 150..170, 255..265)[1] - half).abs() < 1.0);

    let wire = shot(Display::Wire);
    // Each square has its four sides and one diagonal. A line across meets three of them.
    let near = |p: [u8; 3]| (0..3).all(|k| (f32::from(p[k]) - exact[k]).abs() < 60.0);
    for from in [40, 160] {
        let hits: Vec<u32> = (from + 5..from + 115)
            .filter(|x| near(wire.pixel(*x, 150)))
            .collect();
        let runs = 1 + hits.windows(2).filter(|w| w[1] - w[0] > 2).count();
        assert!(hits.len() < 15 && runs == 3, "{hits:?}");
    }
    let lit = shot(Display::Lit);
    assert!(mean(&lit, 90..110, 150..170)[0] > exact[0] + 10.0);
}
