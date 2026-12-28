//! Height fields: their shape, their layers and changing them while they are shown.
use super::*;
use gpu::scene::{
    Backdrop, Ground, GroundId, GroundLayer, GroundLaying, GroundMix, Picture, PictureFile, Region,
    SceneCapture, WIDE_TILE, WIDE_TILE_POINTS, WideGround, WideTile, WideTileData,
};
use std::sync::Arc;

pub(super) fn hills(columns: u32, rows: u32, spacing: f32) -> Vec<f32> {
    let height = |i: u32| {
        let x = (i % columns) as f32 * spacing;
        let z = (i / columns) as f32 * spacing;
        2.5 * (x * 0.21).sin() * (z * 0.17).cos() + 0.4 * (x * 0.9 + z * 0.6).sin()
    };
    (0..columns * rows).map(height).collect()
}

pub(super) fn ground<'a>(columns: u32, rows: u32, spacing: f32, heights: &'a [f32]) -> Ground<'a> {
    Ground {
        center: [0.0; 3],
        size: [(columns - 1) as f32 * spacing, (rows - 1) as f32 * spacing],
        columns,
        rows,
        heights,
        layers: &[],
        mix: None,
    }
}

fn flat(tint: Vec3) -> GroundLayer<'static> {
    GroundLayer {
        tint,
        roughness: 1.0,
        ..GroundLayer::default()
    }
}

/// Mean and largest difference between two images, in steps of 255.
pub(super) fn gap(a: &CapturedImage, b: &CapturedImage) -> (f64, u8) {
    let each = a.rgba.iter().zip(&b.rgba).map(|(a, b)| a.abs_diff(*b));
    let sum: f64 = each.clone().map(f64::from).sum();
    (sum / a.rgba.len() as f64, each.max().unwrap_or(0))
}

#[test]
fn ground_looks_like_the_same_shape_as_a_mesh() {
    let _gpu = serial();
    let (side, spacing) = (65, 0.5);
    let heights = hills(side, side, spacing);
    let at = |x: u32, z: u32| heights[(z.min(side - 1) * side + x.min(side - 1)) as usize];
    let vertices = (0..side * side).map(|i| {
        let (x, z) = (i % side, i / side);
        let (left, up) = (x.saturating_sub(1), z.saturating_sub(1));
        let (right, down) = ((x + 1).min(side - 1), (z + 1).min(side - 1));
        let dx = (at(right, z) - at(left, z)) / ((right - left) as f32 * spacing);
        let dz = (at(x, down) - at(x, up)) / ((down - up) as f32 * spacing);
        let half = (side - 1) as f32 * spacing * 0.5;
        Vertex::new(
            [
                x as f32 * spacing - half,
                at(x, z),
                z as f32 * spacing - half,
            ],
            unit([-dx, 1.0, -dz]),
        )
    });
    let cells = (0..side - 1).flat_map(|z| (0..side - 1).map(move |x| z * side + x));
    let mesh = Mesh {
        vertices: vertices.collect(),
        indices: cells
            .flat_map(|a| {
                let (b, c, d) = (a + 1, a + side, a + side + 1);
                [a, c, b, b, c, d]
            })
            .collect(),
    };
    let mut env = sunny(unit([0.7, 0.5, 0.2]), 3.0);
    env.sky.ambient = 1.0;
    let camera = Camera::look_at([9.0, 5.0, 11.0], [0.0, 0.0, 0.0], 0.9);
    let mut scene = capture(&World {
        meshes: vec![mesh],
        materials: vec![grey(0.5, 0.9)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    let expected = scene.capture(&Frame::new(camera, env), 320, 240).unwrap();

    let mut scene = capture(&World::default());
    let id = scene
        .renderer_mut()
        .add_ground(&ground(side, side, spacing, &heights))
        .unwrap();
    let mut frame = Frame::new(camera, env);
    let ids = [id];
    frame.grounds = &ids;
    let seen = scene.capture(&frame, 320, 240).unwrap();
    let (mean, _) = gap(&seen, &expected);
    // A mesh takes its normals from its corners and ground takes them from between its points.
    assert!(mean < 0.6, "{mean}");
    scene.renderer_mut().remove_ground(id);
    assert!(matches!(
        scene.capture(&frame, 32, 32),
        Err(GpuError::InvalidInput(_))
    ));
    let mut empty = Frame::new(camera, env);
    empty.grounds = &[];
    let empty = scene.capture(&empty, 320, 240).unwrap();
    assert!(gap(&empty, &expected).0 > 10.0);
}

#[test]
fn large_ground_has_no_holes_and_stays_cheap() {
    let _gpu = serial();
    let (side, spacing) = (2049, 0.5);
    let heights = hills(side, side, spacing);
    let mut scene = capture(&World::default());
    let id = scene
        .renderer_mut()
        .add_ground(&ground(side, side, spacing, &heights))
        .unwrap();
    let ids = [id];
    let mut most = 0;
    for step in 0..6 {
        let t = step as f32;
        // Low over the hills, looking down enough to keep the horizon out of the picture.
        let eye = [t * 31.7 - 90.0, 8.0 + 9.0 * t, 60.0 - t * 17.3];
        let to = [eye[0] + 20.0 * t.cos(), 0.0, eye[2] + 20.0 * t.sin()];
        let mut frame = Frame::new(Camera::look_at(eye, to, 0.5), sunny([0.3, 0.8, 0.2], 3.0));
        frame.environment.sky.ambient = 1.0;
        frame.backdrop = Backdrop::Clear;
        frame.grounds = &ids;
        let image = scene.capture(&frame, 480, 360).unwrap();
        let holes = image.rgba.iter().skip(3).step_by(4).filter(|a| **a < 255);
        assert_eq!(holes.count(), 0, "{step}");
        most = most.max(scene.renderer().stats().triangles);
    }
    // All of it would be 8.4 million.
    assert!((20_000..500_000).contains(&most), "{most}");
}

#[test]
fn a_brush_leaves_the_same_picture_as_new_ground() {
    let _gpu = serial();
    let (side, spacing) = (257, 0.5);
    let before = hills(side, side, spacing);
    let layers = [flat([0.7, 0.2, 0.1]), flat([0.1, 0.6, 0.2])];
    let half: Vec<u8> = (0..33 * 33)
        .flat_map(|i| if i % 33 < 16 { [255, 0] } else { [0, 255] })
        .collect();
    let mix = |shares| {
        Some(GroundMix {
            columns: 33,
            rows: 33,
            shares,
        })
    };
    let region = Region {
        column: 100,
        row: 90,
        columns: 50,
        rows: 60,
    };
    let raised: Vec<f32> = (0..50 * 60)
        .map(|i| {
            let (x, z) = ((i % 50) as f32 - 24.5, (i / 50) as f32 - 29.5);
            6.0 * (-(x * x + z * z) / 150.0).exp()
        })
        .collect();
    let mut after = before.clone();
    for (i, h) in raised.iter().enumerate() {
        after[(90 + i / 50) * 257 + 100 + i % 50] = *h;
    }
    let mut painted = half.clone();
    for row in 10..20 {
        for column in 4..12 {
            let at = (row * 33 + column) * 2;
            painted[at..at + 2].copy_from_slice(&[55, 200]);
        }
    }
    let brush: Vec<u8> = [55, 200].repeat(80);

    let mut env = sunny(unit([0.8, 0.5, 0.2]), 3.0);
    env.sky.ambient = 1.0;
    // The hill stands beyond the second shadow map, so its shadow has to come from the kept one.
    env.sun.shadow_distance = 120.0;
    let camera = Camera::look_at([40.0, 30.0, 45.0], [-4.0, 0.0, -4.0], 0.9);
    let mut scene = capture(&World::default());
    let id = scene
        .renderer_mut()
        .add_ground(&Ground {
            layers: &layers,
            mix: mix(&half),
            ..ground(side, side, spacing, &before)
        })
        .unwrap();
    let ids = [id];
    let mut frame = Frame::new(camera, env);
    frame.grounds = &ids;
    let old = scene.capture(&frame, 320, 240).unwrap();
    let renderer = scene.renderer_mut();
    renderer.set_heights(id, region, &raised).unwrap();
    let tiles = Region {
        column: 4,
        row: 10,
        columns: 8,
        rows: 10,
    };
    renderer.set_ground_mix(id, tiles, &brush).unwrap();
    let changed = scene.capture(&frame, 320, 240).unwrap();
    assert!(gap(&old, &changed).0 > 1.0);

    let renderer = scene.renderer_mut();
    let outside = Region {
        column: 210,
        ..region
    };
    for bad in [
        renderer.set_heights(id, outside, &raised),
        renderer.set_heights(id, region, &raised[1..]),
        renderer.set_heights(id, region, &[f32::NAN; 3000]),
        renderer.set_ground_mix(id, tiles, &brush[2..]),
    ] {
        assert!(matches!(bad, Err(GpuError::InvalidInput(_))));
    }
    renderer
        .replace_ground(
            id,
            &Ground {
                layers: &layers,
                mix: mix(&painted),
                ..ground(side, side, spacing, &after)
            },
        )
        .unwrap();
    let fresh = scene.capture(&frame, 320, 240).unwrap();
    assert_eq!(gap(&changed, &fresh), (0.0, 0));
}

#[test]
fn layers_lie_where_the_mix_puts_them() {
    let _gpu = serial();
    // Five layers, so that both textures of shares count. From -X to +X: only the fifth, halfway
    // from the fifth to the first, only the first.
    let layers = [
        flat([0.8, 0.0, 0.0]),
        flat([0.0; 3]),
        flat([0.0; 3]),
        flat([0.0; 3]),
        flat([0.0, 0.0, 0.8]),
    ];
    let row = [
        [0, 0, 0, 0, 255],
        [0, 0, 0, 0, 255],
        [255, 0, 0, 0, 0],
        [255, 0, 0, 0, 0],
    ];
    let shares = row.concat().repeat(4);
    let heights = [0.0; 25];
    let mut scene = capture(&World::default());
    let id = scene
        .renderer_mut()
        .add_ground(&Ground {
            layers: &layers,
            mix: Some(GroundMix {
                columns: 4,
                rows: 4,
                shares: &shares,
            }),
            ..ground(5, 5, 3.0, &heights)
        })
        .unwrap();
    let ids = [id];
    let mut frame = Frame::new(overhead(0.0, 0.0, 12.0), uniform(1.0));
    frame.grounds = &ids;
    let image = scene.capture(&frame, 240, 240).unwrap();
    let column = |x: u32| mean(&image, x..x + 4, 100..140);
    let near = |a: [f32; 3], b: Vec3| {
        // Besides its colour a surface this rough reflects a little less than two percent.
        let b = shown(b.map(|v| v * 0.982 + 0.018));
        assert!((0..3).all(|k| (a[k] - b[k]).abs() < 5.0), "{a:?} {b:?}");
    };
    near(column(10), [0.0, 0.0, 0.8]);
    near(column(118), [0.4, 0.0, 0.4]);
    near(column(226), [0.8, 0.0, 0.0]);
}

#[test]
fn pictures_do_not_stretch_on_cliffs() {
    let _gpu = serial();
    // Checks half a metre wide on a slope of 80 degrees.
    let checks: Vec<u8> = (0..64 * 64)
        .flat_map(|i| {
            let v = if (i % 64 / 32) ^ (i / 64 / 32) == 0 {
                40
            } else {
                220
            };
            [v, v, v, 255]
        })
        .collect();
    let picture = Picture {
        width: 64,
        height: 64,
        rgba: checks,
    };
    let picture = Arc::new(picture.into());
    let layers = [GroundLayer {
        color: Some(&picture),
        tile: 1.0,
        ..GroundLayer::default()
    }];
    let heights: Vec<f32> = (0..33 * 33)
        .map(|i| (i / 33) as f32 * -0.5 * 5.67)
        .collect();
    let mut scene = capture(&World::default());
    let id = scene
        .renderer_mut()
        .add_ground(&Ground {
            center: [0.0, 45.36, 0.0],
            layers: &layers,
            ..ground(33, 33, 0.5, &heights)
        })
        .unwrap();
    let ids = [id];
    let mut frame = Frame::new(
        Camera::look_at([0.0, 0.0, 6.0], [0.0; 3], 0.6),
        uniform(1.0),
    );
    frame.grounds = &ids;
    let image = scene.capture(&frame, 256, 256).unwrap();
    let bright = |x: u32, y: u32| image.pixel(x, y)[1] > 150;
    let across: usize = (0..256)
        .map(|y| {
            (1..256)
                .filter(|&x| bright(x, y) != bright(x - 1, y))
                .count()
        })
        .sum();
    let down: usize = (0..256)
        .map(|x| {
            (1..256)
                .filter(|&y| bright(x, y) != bright(x, y - 1))
                .count()
        })
        .sum();
    let ratio = across as f32 / down as f32;
    assert!(
        across > 1000 && (0.7..1.5).contains(&ratio),
        "{across} {down}"
    );
}

/// Ground of `tiles` by `tiles` tiles with one metre between its points, from formulas.
struct Wide<'a> {
    tiles: u32,
    height: &'a dyn Fn(f32, f32) -> f32,
    shares: Option<&'a dyn Fn(f32, f32) -> [u8; 2]>,
    /// Whether the cell that begins at a point is missing.
    hole: &'a dyn Fn(u32, u32) -> bool,
}

impl Wide<'_> {
    fn add(&self, scene: &mut SceneCapture, layers: &[GroundLayer]) -> GroundId {
        let ground = WideGround {
            center: [0.0; 3],
            size: [(self.tiles * WIDE_TILE) as f32; 2],
            tiles: self.tiles,
            layers,
            spans: &vec![[-20.0, 20.0]; (self.tiles * self.tiles) as usize],
        };
        scene.renderer_mut().add_wide_ground(&ground).unwrap()
    }

    /// Takes the first `most` tiles that are missing around `eye`.
    fn bring(&self, scene: &mut SceneCapture, id: GroundId, eye: [f32; 2], most: usize) -> usize {
        let renderer = scene.renderer_mut();
        let loader = renderer.tile_loader(id).unwrap();
        let wanted = renderer.wanted_tiles(id, eye).unwrap();
        for tile in wanted.iter().take(most) {
            let WideTile { level, column, row } = *tile;
            let ends = (self.tiles * WIDE_TILE) >> level;
            let (mut heights, mut shares, mut holes) = (Vec::new(), Vec::new(), Vec::new());
            for i in 0..WIDE_TILE_POINTS * WIDE_TILE_POINTS {
                let place =
                    |tile: u32, i: u32| (tile * WIDE_TILE + i).saturating_sub(1).min(ends) << level;
                let x = place(column, i % WIDE_TILE_POINTS);
                let z = place(row, i / WIDE_TILE_POINTS);
                let half = (self.tiles * WIDE_TILE / 2) as f32;
                let at = [x as f32 - half, z as f32 - half];
                heights.push((self.height)(at[0], at[1]));
                shares.extend(self.shares.map(|f| f(at[0], at[1])).into_iter().flatten());
                let side = 1 << level;
                let cells = (0..side * side).filter(|k| (self.hole)(x + k % side, z + k / side));
                holes.push((cells.count() as u32 * 255 / (side * side)) as u8);
            }
            let data = WideTileData {
                heights: &heights,
                shares: &shares,
                holes: if holes.iter().any(|h| *h > 0) {
                    &holes
                } else {
                    &[]
                },
            };
            // As a game does it.
            let loaded = std::thread::scope(|s| {
                let work = s.spawn(|| loader.load(*tile, &data).unwrap());
                work.join().unwrap()
            });
            let mut budget = u64::MAX;
            assert!(renderer.take_tile(loaded, &mut budget).unwrap());
            assert!(budget < u64::MAX);
        }
        wanted.len().saturating_sub(most)
    }
}

fn rolling(x: f32, z: f32) -> f32 {
    // In steps that the tiles can hold.
    ((8.0 * (x * 0.021).sin() * (z * 0.017).cos() + (x * 0.09 + z * 0.06).sin()) * 512.0).round()
        / 512.0
}

#[test]
fn ground_in_tiles_looks_like_the_same_ground_in_one() {
    let _gpu = serial();
    let layers = [flat([0.6, 0.2, 0.1]), flat([0.1, 0.4, 0.7])];
    let share = |x: f32, z: f32| {
        let first = (127.5 + 127.5 * (x * 0.05).sin() * (z * 0.04).sin()) as u8;
        [first, 255 - first]
    };
    let tiles = 4;
    let side = tiles * WIDE_TILE + 1;
    let place = |i: u32| {
        let half = (side / 2) as f32;
        ((i % side) as f32 - half, (i / side) as f32 - half)
    };
    let points = (0..side * side).map(place);
    let heights: Vec<f32> = points.clone().map(|(x, z)| rolling(x, z)).collect();
    let shares: Vec<u8> = points.flat_map(|(x, z)| share(x, z)).collect();
    let mut scene = capture(&World::default());
    let one = scene
        .renderer_mut()
        .add_ground(&Ground {
            layers: &layers,
            mix: Some(GroundMix {
                columns: side,
                rows: side,
                shares: &shares,
            }),
            ..ground(side, side, 1.0, &heights)
        })
        .unwrap();
    let wide = Wide {
        tiles,
        height: &rolling,
        shares: Some(&share),
        hole: &|_, _| false,
    };
    let other = wide.add(&mut scene, &layers);
    assert!(!scene.renderer().is_ground_ready(other));
    assert_eq!(wide.bring(&mut scene, other, [0.0; 2], usize::MAX), 0);
    assert!(scene.renderer().is_ground_ready(other));
    for (eye, to) in [
        ([3.0, 14.0, 20.0], [-10.0, 0.0, -12.0]),
        ([-60.0, 40.0, 90.0], [20.0, 0.0, -30.0]),
    ] {
        let mut env = sunny(unit([0.7, 0.5, 0.2]), 3.0);
        env.sky.ambient = 1.0;
        let mut frame = Frame::new(Camera::look_at(eye, to, 0.9), env);
        let ids = [one];
        frame.grounds = &ids;
        let expected = scene.capture(&frame, 320, 240).unwrap();
        let ids = [other];
        frame.grounds = &ids;
        let seen = scene.capture(&frame, 320, 240).unwrap();
        let (mean, most) = gap(&seen, &expected);
        assert!(mean < 0.35, "{mean} {most}");
        frame.grounds = &[];
        let empty = scene.capture(&frame, 320, 240).unwrap();
        assert!(gap(&empty, &expected).0 > 10.0);
    }
}

#[test]
fn ground_in_tiles_has_no_cracks_whatever_is_there() {
    let _gpu = serial();
    // Steep and rough, so that levels differ a lot between the points they share.
    let rough = |x: f32, z: f32| {
        let n = (x * 12.9898 + z * 78.233).sin() * 43_758.547;
        rolling(x, z) + ((n - n.floor()) * 1024.0).round() / 512.0
    };
    let wide = Wide {
        tiles: 40,
        height: &rough,
        shares: None,
        hole: &|_, _| false,
    };
    let mut scene = capture(&World::default());
    let id = wide.add(&mut scene, &[]);
    let ids = [id];
    // The coarsest level has 5 by 5 tiles and the others 8 by 8.
    let look = |scene: &mut SceneCapture, eye: [f32; 3], what: &str| {
        for turn in 0..4 {
            let t = turn as f32 * 1.57 + 0.4;
            let to = [eye[0] + 30.0 * t.cos(), 0.0, eye[2] + 30.0 * t.sin()];
            let mut frame = Frame::new(Camera::look_at(eye, to, 0.6), sunny([0.3, 0.8, 0.2], 3.0));
            frame.environment.sky.ambient = 1.0;
            frame.backdrop = Backdrop::Clear;
            frame.grounds = &ids;
            let image = scene.capture(&frame, 480, 360).unwrap();
            let gaps = image.rgba.iter().skip(3).step_by(4).filter(|a| **a < 255);
            assert_eq!(gaps.count(), 0, "{what}, {turn}");
        }
    };
    let at = [40.0, 60.0, -30.0];
    let mut left = usize::MAX;
    for step in [100, 1, 13, 20, 30, 17] {
        let now = wide.bring(&mut scene, id, [at[0], at[2]], step);
        assert!(now < left);
        left = now;
        look(&mut scene, at, &format!("{left} missing"));
    }
    // Far away from where the tiles are, and back with only some of them.
    look(&mut scene, [900.0, 60.0, 700.0], "elsewhere");
    wide.bring(&mut scene, id, [500.0, 300.0], 9);
    look(&mut scene, [500.0, 60.0, 300.0], "on the way");
    look(&mut scene, at, "looking back");
}

#[test]
fn holes_in_ground_show_what_is_below() {
    let _gpu = serial();
    // Twenty by twenty cells in the middle, with one of them filled again.
    let hole =
        |x: u32, z: u32| (502..522).contains(&x) && (502..522).contains(&z) && (x, z) != (505, 505);
    let wide = Wide {
        tiles: 8,
        height: &|_, _| 0.0,
        shares: None,
        hole: &hole,
    };
    let mut scene = capture(&World::default());
    let id = wide.add(&mut scene, &[]);
    wide.bring(&mut scene, id, [0.0; 2], usize::MAX);
    let ids = [id];
    let camera = Camera::look_at([0.0, 40.0, 0.01], [0.0; 3], 0.9);
    let mut frame = Frame::new(camera, sunny([0.0, 1.0, 0.0], 3.0));
    frame.backdrop = Backdrop::Clear;
    frame.grounds = &ids;
    let image = scene.capture(&frame, 400, 400).unwrap();
    let solid = |x: f32, z: f32| {
        let scale = 200.0 / (40.0 * 0.45_f32.tan());
        let [px, py] = [x, z].map(|v| (200.0 + v * scale) as usize);
        image.rgba[(py * 400 + px) * 4 + 3]
    };
    // The middle of the ground is the point 512.
    assert_eq!(solid(0.5, 0.5), 0);
    assert_eq!(solid(-9.5, 9.5), 0);
    assert_eq!(solid(-6.5, -6.5), 255);
    assert_eq!(solid(-11.0, 0.0), 255);
    assert_eq!(solid(0.0, 11.0), 255);
    assert_eq!(solid(10.5, 0.0), 255);
}

/// 64 by 64 texels.
fn drawn(texel: impl Fn(u32, u32) -> [u8; 4]) -> Arc<PictureFile> {
    let picture = Picture {
        width: 64,
        height: 64,
        rgba: (0..64 * 64).flat_map(|i| texel(i % 64, i / 64)).collect(),
    };
    Arc::new(picture.into())
}

#[test]
fn laid_pictures_do_not_repeat() {
    let _gpu = serial();
    // Of 16 pieces one is white, and that can be seen from afar.
    let tiles = drawn(|x, y| match (x / 16, y / 16) {
        (1, 2) => [255; 4],
        _ => [40, 40, 40, 255],
    });
    // How many pixels are the same as one picture further on. With 200 pixels for each, plain
    // ground does not take a larger one instead.
    let (side, step) = (1600, 200);
    let repeats = |laying: Option<GroundLaying>| {
        let layers = [GroundLayer {
            color: Some(&tiles),
            tile: 2.0,
            roughness: 1.0,
            laying,
            ..GroundLayer::default()
        }];
        let heights = [0.0; 25];
        let mut scene = capture(&World::default());
        let id = scene.renderer_mut().add_ground(&Ground {
            layers: &layers,
            ..ground(5, 5, 10.0, &heights)
        });
        let ids = [id.unwrap()];
        let mut frame = Frame::new(overhead(0.0, 0.0, 16.0), uniform(1.0));
        frame.grounds = &ids;
        let image = scene.capture(&frame, side, side).unwrap();
        let bright = |x: u32, y: u32| image.pixel(x, y)[1] > 120;
        let all = || (0..side).flat_map(|y| (0..side - step).map(move |x| (x, y)));
        let white = all().filter(|&(x, y)| bright(x, y)).count();
        let again = all().filter(|&(x, y)| bright(x, y) && bright(x + step, y));
        (
            white as f32 / all().count() as f32,
            again.count() as f32 / white as f32,
        )
    };
    let laid = |kind| GroundLaying {
        up: 2.0,
        cells: [4.0; 2],
        kind,
        turned: false,
        dirt: 0.0,
        dirt_color: [0.0; 3],
        depth: 0.0,
    };
    let (_, plain) = repeats(None);
    assert!(plain > 0.9, "{plain}");
    for kind in [1, 2, 3] {
        let (white, again) = repeats(Some(laid(kind)));
        println!("{kind}: {white} white, {again} of it again");
        assert!((0.03..0.10).contains(&white), "{kind}: {white}");
        assert!(again < 0.3, "{kind}: {again}");
    }
}

#[test]
fn the_higher_layer_stands_out_and_has_its_own_roughness() {
    let _gpu = serial();
    let (red, green) = (
        drawn(|_, _| [230, 0, 0, 255]),
        drawn(|_, _| [0, 230, 0, 255]),
    );
    // On its left half the red one is high, and low on the right.
    let high = drawn(|x, _| [255, 255, if x < 32 { 230 } else { 25 }, 255]);
    let even = drawn(|_, _| [255, 255, 128, 255]);
    let laying = Some(GroundLaying {
        up: 8.0,
        cells: [1.0; 2],
        kind: 2,
        turned: false,
        dirt: 0.0,
        dirt_color: [0.0; 3],
        depth: 0.0,
    });
    let layer = |color, data| GroundLayer {
        color: Some(color),
        data: Some(data),
        tile: 8.0,
        roughness: 0.0,
        laying,
        ..GroundLayer::default()
    };
    let layers = [layer(&red, &high), layer(&green, &even)];
    let shares = [127, 128].repeat(4);
    let heights = [0.0; 25];
    let mut scene = capture(&World::default());
    let id = scene.renderer_mut().add_ground(&Ground {
        layers: &layers,
        mix: Some(GroundMix {
            columns: 2,
            rows: 2,
            shares: &shares,
        }),
        ..ground(5, 5, 4.0, &heights)
    });
    let ids = [id.unwrap()];
    // From 0 to 8 m along x.
    let mut frame = Frame::new(overhead(4.0, 4.0, 8.0), uniform(1.0));
    frame.grounds = &ids;
    let image = scene.capture(&frame, 128, 128).unwrap();
    let (left, right) = (mean(&image, 20..40, 50..78), mean(&image, 88..108, 50..78));
    assert!(left[0] > left[1] * 1.5, "{left:?}");
    assert!(right[1] > right[0] * 1.5, "{right:?}");
}

#[test]
fn dirt_lies_in_the_hollows_of_a_layer() {
    let _gpu = serial();
    // White stones that are high on the left half and low on the right one.
    let white = drawn(|_, _| [230, 230, 230, 255]);
    let high = drawn(|x, _| [255, 255, if x < 32 { 250 } else { 5 }, 255]);
    let heights = [0.0; 25];
    let halves = |dirt: f32| {
        let layers = [GroundLayer {
            color: Some(&white),
            data: Some(&high),
            tile: 8.0,
            laying: Some(GroundLaying {
                up: 8.0,
                cells: [1.0; 2],
                kind: 2,
                turned: false,
                dirt,
                dirt_color: [0.05, 0.03, 0.02],
                depth: 0.0,
            }),
            ..GroundLayer::default()
        }];
        let mut scene = capture(&World::default());
        let id = scene.renderer_mut().add_ground(&Ground {
            layers: &layers,
            ..ground(5, 5, 4.0, &heights)
        });
        let ids = [id.unwrap()];
        let mut frame = Frame::new(overhead(4.0, 4.0, 8.0), uniform(1.0));
        frame.grounds = &ids;
        let image = scene.capture(&frame, 128, 128).unwrap();
        [mean(&image, 20..40, 50..78), mean(&image, 88..108, 50..78)].map(|c| c[1])
    };
    let ([left, right], [high, low]) = (halves(0.0), halves(1.0));
    assert!((left - right).abs() < 4.0, "{left} {right}");
    assert!(low < right * 0.6, "{low} of {right}");
    assert!(high > low * 1.3, "{high} {low}");
}
