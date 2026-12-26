use foundation::intersect::DRay;
use foundation::rng::SplitMix64;
use foundation::vec::DVec3;
use game_editor::level_edit::{Brush, Falloff, LevelEditor, Tool};
use live_link::land::Land;
use live_link::level::{SculptStamp, TerrainHeightfield};
use live_link::level_document::{
    Asset, AssetKind, GroundLayer, LevelDocument, MAX_HEIGHTFIELD_SIDE, Terrain,
};

const SIZE: f64 = 60.0;

/// Ground of 60 metres with a height for each `x` and `z`.
fn ground(columns: usize, rows: usize, height: impl Fn(f64, f64) -> f64) -> LevelEditor {
    let along = |i: usize, n: usize| (i as f64 / (n - 1) as f64 - 0.5) * SIZE;
    let heights = (0..columns * rows)
        .map(|i| height(along(i % columns, columns), along(i / columns, rows)) as f32)
        .collect();
    let mut level = LevelDocument::new("hills");
    level.terrain = Some(Terrain {
        size: SIZE as f32,
        height_scale: 1.0,
        surface: "grass".into(),
        heightfield: Some(TerrainHeightfield {
            ncols: columns,
            nrows: rows,
            heights,
        }),
        stamps: Vec::new(),
        layers: Vec::new(),
        plants: Vec::new(),
        clearings: Vec::new(),
        mix: None,
        file: None,
        land: None,
    });
    LevelEditor::new(level).unwrap()
}

fn heights(editor: &LevelEditor) -> &[f32] {
    let terrain = editor.level().terrain.as_ref().unwrap();
    &terrain.heightfield.as_ref().unwrap().heights
}

fn at(editor: &LevelEditor, x: f64, z: f64) -> f64 {
    editor.ground_at([[x, z]])[0].y
}

fn total(editor: &LevelEditor) -> f64 {
    heights(editor).iter().map(|&h| f64::from(h)).sum()
}

fn brush(radius: f64) -> Brush {
    Brush {
        radius,
        ..Brush::default()
    }
}

/// Hold the brush in one place.
fn hold(editor: &mut LevelEditor, brush: Brush, tool: Tool, place: [f64; 2], steps: u32) {
    editor.begin_stroke(brush, tool).unwrap();
    for _ in 0..steps {
        editor.stroke_to(place, 1.0 / 60.0).unwrap();
    }
    editor.finish_stroke().unwrap();
}

/// Rolling hills with a steep rise in the middle.
fn hills(x: f64, z: f64) -> f64 {
    3.0 * (x * 0.21).sin() * (z * 0.17).cos() + 6.0 / (1.0 + (-x).exp())
}

#[test]
fn raising_follows_the_brush_and_is_one_step() {
    let mut editor = ground(121, 121, |_, _| 1.0);
    let first = editor.level().clone();
    for falloff in [
        Falloff::Smooth,
        Falloff::Linear,
        Falloff::Dome,
        Falloff::Peak,
    ] {
        let brush = Brush {
            radius: 8.0,
            hardness: 0.25,
            falloff,
        };
        hold(
            &mut editor,
            brush,
            Tool::Raise { rate: 3.0 },
            [4.0, -6.0],
            60,
        );
        for away in [0.0, 1.5, 3.0, 5.0, 7.5, 8.0, 9.0] {
            let want = 1.0 + 3.0 * brush.weight(away);
            let got = at(&editor, 4.0 + away, -6.0);
            assert!((got - want).abs() < 1e-4, "{falloff:?} {away} {got} {want}");
        }
        assert_eq!(brush.weight(1.9), 1.0);
        assert_eq!(editor.undo_label(), Some("Raise Ground"));
        assert!(editor.undo());
        assert_eq!(editor.level(), &first);
        assert!(!editor.undo());
        assert!(editor.redo() && editor.undo());
    }
}

#[test]
fn the_frame_rate_does_not_change_the_result() {
    let stroke = |tool, frames: u32| {
        let mut editor = ground(121, 121, hills);
        editor.begin_stroke(brush(7.0), tool).unwrap();
        for frame in 1..=frames {
            let part = f64::from(frame) / f64::from(frames);
            editor
                .stroke_to([-8.0 + 16.0 * part, 3.0], 1.0 / f64::from(frames))
                .unwrap();
        }
        editor.finish_stroke().unwrap();
        heights(&editor).to_vec()
    };
    let before = ground(121, 121, hills);
    for tool in [
        Tool::Raise { rate: 4.0 },
        Tool::Flatten {
            rate: 5.0,
            height: Some(2.0),
        },
        Tool::Noise {
            rate: 4.0,
            size: 3.0,
        },
    ] {
        let (slow, fast) = (stroke(tool, 24), stroke(tool, 144));
        let differ = |a: &[f32], b: &[f32]| {
            let all = a.iter().zip(b).map(|(a, b)| (a - b).abs());
            all.fold(0.0, f32::max)
        };
        let effect = differ(&slow, heights(&before));
        let error = differ(&slow, &fast);
        assert!(
            effect > 0.5 && error < effect * 0.08,
            "{tool:?} {error} of {effect}"
        );
    }
}

#[test]
fn flattening_takes_the_height_where_the_stroke_began() {
    let mut editor = ground(121, 121, hills);
    let start = at(&editor, -5.0, 2.0);
    let tool = Tool::Flatten {
        rate: 20.0,
        height: None,
    };
    editor.begin_stroke(brush(6.0), tool).unwrap();
    for step in 0..=60 {
        editor
            .stroke_to([-5.0 + f64::from(step) * 0.2, 2.0], 0.05)
            .unwrap();
    }
    editor.finish_stroke().unwrap();
    for x in [-5.0, 0.0, 7.0] {
        assert!((at(&editor, x, 2.0) - start).abs() < 0.05, "{x}");
    }
    assert_eq!(
        at(&editor, 0.0, 20.0),
        at(&ground(121, 121, hills), 0.0, 20.0)
    );
}

#[test]
fn smoothing_calms_bumps_but_keeps_a_slope() {
    let bumpy = |x: f64, z: f64| {
        0.3 * x
            + if (x * 2.0 + z * 2.0).floor() as i64 % 2 == 0 {
                0.5
            } else {
                -0.5
            }
    };
    let mut editor = ground(121, 121, bumpy);
    let rough = |editor: &LevelEditor| {
        (-8..8)
            .map(|i| {
                let x = f64::from(i) * 0.5;
                (at(editor, x, 0.0) - 0.3 * x).abs()
            })
            .fold(0.0, f64::max)
    };
    assert!(rough(&editor) > 0.45);
    hold(
        &mut editor,
        brush(12.0),
        Tool::Smooth { rate: 10.0 },
        [0.0, 0.0],
        60,
    );
    assert!(rough(&editor) < 0.1, "{}", rough(&editor));
    // A plane is already smooth, up to the edge of the map.
    let mut plane = ground(61, 61, |x, z| 0.2 * x - 0.1 * z);
    let before = heights(&plane).to_vec();
    hold(
        &mut plane,
        brush(12.0),
        Tool::Smooth { rate: 10.0 },
        [0.0, 0.0],
        60,
    );
    let moved = before
        .iter()
        .zip(heights(&plane))
        .map(|(a, b)| (a - b).abs());
    assert!(moved.fold(0.0, f32::max) < 1e-3);
}

#[test]
fn rain_digs_channels_and_loses_no_ground() {
    let mut editor = ground(129, 129, |x, z| {
        12.0 - 0.35 * x.hypot(z) + hills(x, z) * 0.2
    });
    let before = heights(&editor).to_vec();
    let sum = total(&editor);
    hold(
        &mut editor,
        brush(18.0),
        Tool::Rain { rate: 40.0 },
        [0.0, 0.0],
        60,
    );
    let after = heights(&editor);
    let changes: Vec<f64> = (before.iter().zip(after))
        .map(|(a, b)| f64::from(b - a))
        .collect();
    let dug: f64 = changes.iter().filter(|c| **c < 0.0).sum();
    assert!(dug < -20.0, "{dug}");
    // Single precision heights round a little with each drop.
    assert!((total(&editor) - sum).abs() < -dug * 1e-3);
    let deepest = changes.iter().copied().fold(0.0, f64::min);
    let highest = changes.iter().copied().fold(0.0, f64::max);
    assert!((-4.0..-0.05).contains(&deepest), "{deepest}");
    assert!((0.05..4.0).contains(&highest), "{highest}");
    // The rain is a texture, not one hole: no point stands far from all its
    // neighbours.
    for row in 1..128 {
        for column in 1..128 {
            let i = row * 129 + column;
            let near = [i - 1, i + 1, i - 129, i + 129].map(|j| after[j]);
            let low = near.iter().copied().fold(f32::MAX, f32::min);
            let high = near.iter().copied().fold(f32::MIN, f32::max);
            assert!(after[i] > low - 1.0 && after[i] < high + 1.0);
        }
    }
    // Outside the brush nothing moves.
    assert_eq!(before[0], after[0]);
    // The same work gives the same ground.
    let mut again = ground(129, 129, |x, z| {
        12.0 - 0.35 * x.hypot(z) + hills(x, z) * 0.2
    });
    hold(
        &mut again,
        brush(18.0),
        Tool::Rain { rate: 40.0 },
        [0.0, 0.0],
        60,
    );
    assert_eq!(heights(&again), after);
}

#[test]
fn sliding_ends_at_the_angle_and_loses_no_ground() {
    let mut editor = ground(121, 121, |x, z| if x.hypot(z) < 5.0 { 8.0 } else { 0.0 });
    let sum = total(&editor);
    let angle = 35f64.to_radians();
    let tool = Tool::Slide { rate: 60.0, angle };
    let wide = Brush {
        hardness: 1.0,
        ..brush(28.0)
    };
    hold(&mut editor, wide, tool, [0.0, 0.0], 1500);
    assert!((total(&editor) - sum).abs() < sum * 1e-4);
    let steepest = (0..60)
        .map(|i| f64::from(i) * 0.5)
        .map(|x| (at(&editor, x, 0.0) - at(&editor, x + 0.5, 0.0)).abs() / 0.5)
        .fold(0.0, f64::max);
    assert!(steepest < angle.tan() * 1.05, "{steepest}");
    assert!(steepest > angle.tan() * 0.8, "{steepest}");
}

#[test]
fn a_ramp_joins_two_places() {
    let mut editor = ground(121, 121, |_, _| 0.0);
    let (from, to) = (DVec3::new(-10.0, 1.0, 0.0), DVec3::new(10.0, 5.0, 0.0));
    editor.ramp(from, to, 4.0, 3.0).unwrap();
    assert_eq!(editor.undo_label(), Some("Ramp"));
    for (x, z, want) in [
        (-10.0, 0.0, 1.0),
        (0.0, 1.5, 3.0),
        (10.0, -1.5, 5.0),
        (0.0, 3.5, 1.5),
        (0.0, 6.0, 0.0),
        (-20.0, 0.0, 0.0),
    ] {
        assert!(
            (at(&editor, x, z) - want).abs() < 1e-5,
            "{x} {z} {}",
            at(&editor, x, z)
        );
    }
    assert!(editor.ramp(from, from, 4.0, 3.0).is_err());
    assert!(editor.ramp(from, to, 0.0, 3.0).is_err());
}

#[test]
fn old_round_strokes_become_heights_without_moving_the_ground() {
    let mut level = ground(61, 61, hills).level().clone();
    let terrain = level.terrain.as_mut().unwrap();
    terrain.stamps = vec![
        SculptStamp {
            center: [3.0, 0.0, 4.0],
            radius: 9.0,
            delta_y: 2.5,
        },
        SculptStamp {
            center: [6.0, 0.0, 4.0],
            radius: 5.0,
            delta_y: -1.5,
        },
    ];
    let mut editor = LevelEditor::new(level.clone()).unwrap();
    let probe = [[3.0, 4.0], [6.0, 4.0], [0.0, 0.0], [-20.0, 9.0]];
    let before = editor.ground_at(probe);
    let near = |from: f64, radius: f64| (1.0 - (from / radius).powi(2)).powi(2);
    let want = at(&ground(61, 61, hills), 3.0, 4.0) + 2.5 - 1.5 * near(3.0, 5.0);
    assert!((before[0].y - want).abs() < 1e-5);
    // A brush far away keeps them where they were.
    hold(
        &mut editor,
        brush(2.0),
        Tool::Raise { rate: 1.0 },
        [25.0, -25.0],
        6,
    );
    assert_eq!(editor.ground_at(probe), before);
    assert!(editor.level().terrain.as_ref().unwrap().stamps.is_empty());
    assert!(editor.undo());
    assert_eq!(editor.level(), &level);
}

#[test]
fn a_ray_finds_the_nearest_ground() {
    // Different counts along the two sides.
    let editor = ground(97, 61, hills);
    let mut rng = SplitMix64::new(11);
    let mut hits = 0;
    for _ in 0..3000 {
        let mut roll = |low: f64, high: f64| rng.range_f64(low, high);
        let origin = DVec3::new(roll(-50.0, 50.0), roll(12.0, 40.0), roll(-50.0, 50.0));
        let aim = DVec3::new(roll(-29.0, 29.0), 0.0, roll(-29.0, 29.0));
        let dir = (aim - origin).normalize();
        let ray = DRay::new(origin, dir);
        // Walk the ray in small steps until it goes from above the ground to
        // below it. A ray that comes in under the rim never does.
        let mut walked = None;
        let mut above = false;
        for step in 0..12_000 {
            let point = ray.at(f64::from(step) * 0.01);
            if point.x.abs() > 30.0 || point.z.abs() > 30.0 {
                continue;
            }
            // The two triangles of a cell and its smooth middle differ a bit.
            let over = point.y - at_fast(&editor, point.x, point.z);
            above |= over > 0.03;
            if above && over < -0.03 {
                walked = Some(point);
                break;
            }
        }
        match (editor.ground_under(ray), walked) {
            (Some(hit), Some(walked)) => {
                hits += 1;
                assert!((hit - origin).length() <= (walked - origin).length() + 1e-9);
                assert!((hit.y - at_fast(&editor, hit.x, hit.z)).abs() < 0.03);
            }
            (Some(hit), None) => {
                // It grazed the ground or a rim.
                assert!((hit.y - at_fast(&editor, hit.x, hit.z)).abs() < 0.03);
            }
            (None, Some(point)) => panic!("missed the ground at {point:?}, from {ray:?}"),
            (None, None) => {}
        }
    }
    assert!(hits > 2000, "{hits}");
    // Straight down, also exactly on points and edges of the grid.
    for i in 0..97 {
        for part in [0.0, 0.5] {
            let x = (f64::from(i) + part) / 96.0 * 60.0 - 30.0;
            if x > 30.0 {
                continue;
            }
            let ray = DRay::new(DVec3::new(x, 100.0, 4.0), -DVec3::Y);
            let hit = editor.ground_under(ray).expect("ground below");
            assert!((hit.y - at_fast(&editor, x, 4.0)).abs() < 0.03);
        }
    }
    let up = DRay::new(DVec3::new(0.0, 100.0, 0.0), DVec3::Y);
    assert!(editor.ground_under(up).is_none());
    let beside = DRay::new(DVec3::new(31.0, 100.0, 0.0), -DVec3::Y);
    assert!(editor.ground_under(beside).is_none());
}

/// The height between the four points around a place.
fn at_fast(editor: &LevelEditor, x: f64, z: f64) -> f64 {
    let terrain = editor.level().terrain.as_ref().unwrap();
    let field = terrain.heightfield.as_ref().unwrap();
    let part = |v: f64| (v / SIZE + 0.5) as f32;
    field.sample_bilinear(part(x), part(z)).into()
}

#[test]
fn more_points_keep_the_shape() {
    let mut editor = ground(61, 41, hills);
    let probe: Vec<[f64; 2]> = (0..40)
        .map(|i| [f64::from(i) * 1.4 - 28.0, f64::from(i * 7 % 40) - 20.0])
        .collect();
    let before = editor.ground_at(probe.clone());
    editor.resample_terrain(241).unwrap();
    assert_eq!(heights(&editor).len(), 241 * 241);
    for (a, b) in before.iter().zip(editor.ground_at(probe)) {
        assert!((a.y - b.y).abs() < 0.03, "{a:?} {b:?}");
    }
    assert!(editor.resample_terrain(1).is_err());
    assert!(editor.resample_terrain(MAX_HEIGHTFIELD_SIDE + 1).is_err());
}

#[test]
fn bad_brushes_are_refused_and_other_work_ends_a_stroke() {
    let mut editor = ground(33, 33, hills);
    let first = editor.level().clone();
    let raise = Tool::Raise { rate: 1.0 };
    for (radius, tool) in [
        (0.0, raise),
        (f64::NAN, raise),
        (3.0, Tool::Raise { rate: f64::NAN }),
        (3.0, Tool::Smooth { rate: -1.0 }),
        (
            3.0,
            Tool::Noise {
                rate: 1.0,
                size: 0.0,
            },
        ),
        (
            3.0,
            Tool::Slide {
                rate: 1.0,
                angle: 1.6,
            },
        ),
    ] {
        assert!(
            editor.begin_stroke(brush(radius), tool).is_err(),
            "{tool:?}"
        );
        assert!(!editor.stroking());
    }
    editor.begin_stroke(brush(3.0), raise).unwrap();
    assert!(editor.stroke_to([f64::NAN, 0.0], 0.1).is_none());
    editor.stroke_to([0.0, 0.0], 0.1).unwrap();
    assert_ne!(editor.level(), &first);
    // Undo takes back the stroke itself, not a step before it.
    assert!(editor.undo());
    assert_eq!(editor.level(), &first);
    editor.begin_stroke(brush(3.0), raise).unwrap();
    editor.stroke_to([0.0, 0.0], 0.1).unwrap();
    editor
        .edit("Rename", |tx| {
            *tx.name() = "plains".into();
            Ok(())
        })
        .unwrap();
    assert_eq!(editor.level().terrain, first.terrain);
    // A click without a step of time changes nothing.
    editor.begin_stroke(brush(3.0), raise).unwrap();
    editor.finish_stroke().unwrap();
    assert_eq!(editor.undo_label(), Some("Rename"));
}

// ---------------------------------------------------------------- large ground

/// 512 metres with a point for each. The brushes work on a window of it.
const LAND: usize = 512;

fn land(editor: &LevelEditor) -> &Land {
    let terrain = editor.level().terrain.as_ref().unwrap();
    terrain.land.as_ref().unwrap()
}

/// The same hills as large ground and as small, with two layers.
fn both(height: impl Fn(f64, f64) -> f64) -> [LevelEditor; 2] {
    let side = LAND + 1;
    let half = LAND as f64 / 2.0;
    let heights: Vec<f32> = (0..side * side)
        .map(|i| height((i % side) as f64 - half, (i / side) as f64 - half) as f32)
        // As the land keeps them.
        .map(|h| (h * 512.0).round() / 512.0)
        .collect();
    let layers = ["Grass", "Rock"].map(|name| GroundLayer::new(name.to_owned()));
    let mut small = LevelDocument::new("small");
    small.terrain = Some(Terrain {
        heightfield: Some(TerrainHeightfield {
            ncols: side,
            nrows: side,
            heights: heights.clone(),
        }),
        layers: layers.to_vec(),
        ..Terrain::flat(LAND as f32)
    });
    let mut land = Land::flat(LAND / live_link::land::TILE, 2).unwrap();
    let whole = live_link::land::Rect {
        columns: 0..=LAND,
        rows: 0..=LAND,
    };
    let mut patch = land.patch(whole).unwrap();
    patch.heights = heights;
    land.put(&patch).unwrap();
    let mut large = LevelDocument::new("large");
    let asset = Asset {
        kind: AssetKind::Ground,
        path: "large.land".to_owned(),
        sha256: "0".repeat(64),
        bytes: 1,
    };
    large.assets.insert("large".to_owned(), asset);
    large.terrain = Some(Terrain {
        file: Some("large".to_owned()),
        land: Some(land),
        layers: layers.to_vec(),
        ..Terrain::flat(LAND as f32)
    });
    [large, small].map(|level| LevelEditor::new(level).unwrap())
}

/// The largest difference between the two at places all over the ground.
fn apart(editors: &[LevelEditor; 2]) -> f64 {
    // At the points, because the heights between them follow other rules.
    let half = LAND as i32 / 2;
    let places = || (-half..=half).flat_map(|z| (-half..=half).map(move |x| [x, z].map(f64::from)));
    let [large, small] = editors.each_ref().map(|editor| editor.ground_at(places()));
    let off = large.iter().zip(&small).map(|(a, b)| (a.y - b.y).abs());
    off.fold(0.0, f64::max)
}

#[test]
fn brushes_do_the_same_to_large_ground() {
    let hills = |x: f64, z: f64| 4.0 * hills(x * 0.3, z * 0.3);
    let tools = [
        Tool::Raise { rate: 0.2 },
        Tool::Raise { rate: -6.0 },
        Tool::Smooth { rate: 5.0 },
        Tool::Flatten {
            rate: 3.0,
            height: None,
        },
        Tool::Noise {
            rate: 4.0,
            size: 7.0,
        },
        Tool::Slide {
            rate: 8.0,
            angle: 0.3,
        },
    ];
    let mut editors = both(hills);
    assert!(apart(&editors) < 1e-6);
    for tool in tools {
        for editor in &mut editors {
            editor.begin_stroke(brush(14.0), tool).unwrap();
            // Across tiles and over the edge of the ground.
            for step in 0..40 {
                let along = f64::from(step) * 9.0;
                editor.stroke_to([along - 90.0, 0.4 * along - 20.0], 1.0 / 60.0);
            }
            editor.finish_stroke().unwrap();
        }
        // Each point is rounded to 1/512 m, and once more each time a brush looks at it.
        let off = apart(&editors);
        assert!(off < 0.02, "{tool:?}: {off} m");
    }
}

/// Rain is chaotic, so only what it is for can be compared.
#[test]
fn rain_keeps_the_amount_of_large_ground() {
    let [mut editor, _] = both(|x, z| 3.0 * hills(x * 0.3, z * 0.3));
    let places = || (-80..=80).flat_map(|z| (-80..=80).map(move |x| [x, z].map(f64::from)));
    let sum = |editor: &LevelEditor| editor.ground_at(places()).iter().map(|p| p.y).sum::<f64>();
    let before = sum(&editor);
    let old = land(&editor).clone();
    hold(
        &mut editor,
        brush(40.0),
        Tool::Rain { rate: 4.0 },
        [3.0, 5.0],
        60,
    );
    assert!(!land(&editor).differences(&old).is_empty());
    let off = (sum(&editor) - before).abs() / 26_000.0;
    assert!(off < 0.002, "{off} m on average");
}

#[test]
fn a_slow_brush_gets_on_with_large_ground() {
    let [mut editor, _] = both(|_, _| 0.0);
    // Each step is far less than the smallest one in the file.
    hold(
        &mut editor,
        brush(5.0),
        Tool::Raise { rate: 0.01 },
        [100.0, 3.0],
        600,
    );
    let height = editor.ground_at([[100.0, 3.0]])[0].y;
    assert!((height - 0.1).abs() < 0.002, "{height}");
}

#[test]
fn large_ground_is_painted_and_undone() {
    let [mut editor, _] = both(hills);
    let before = editor.level().clone();
    let paint = Tool::Paint {
        layer: 1,
        rate: 50.0,
        amount: 1.0,
    };
    hold(&mut editor, brush(20.0), paint, [128.0, 0.0], 30);
    let shares = editor.ground_shares([128.0, 0.0]);
    assert!(shares[1] > 0.99, "{shares:?}");
    assert_eq!(editor.ground_shares([170.0, 0.0]), [1.0, 0.0]);

    let third = editor
        .add_ground_layer(GroundLayer::new("Sand".to_owned()))
        .unwrap();
    assert_eq!((third, land(&editor).layers()), (2, 3));
    assert!(editor.ground_shares([128.0, 0.0])[1] > 0.99);
    editor.remove_ground_layer(0).unwrap();
    assert_eq!(land(&editor).layers(), 2);
    assert!(editor.ground_shares([128.0, 0.0])[0] > 0.99);
    for _ in 0..3 {
        assert!(editor.undo());
    }
    assert_eq!(*editor.level(), before);
}

#[test]
fn holes_are_cut_and_filled_again() {
    let [mut editor, mut small] = both(|_, _| 2.0);
    let down = |x: f64, z: f64| DRay::new(DVec3::new(x, 50.0, z), DVec3::new(0.0, -1.0, 0.0));
    let cut = Tool::Hole { open: true };
    assert!(small.begin_stroke(brush(4.0), cut).is_err());
    hold(&mut editor, brush(4.0), cut, [130.0, 7.0], 1);
    assert_eq!(editor.ground_under(down(130.3, 7.2)), None);
    // The brush still finds it.
    assert!(editor.brush_under(down(130.3, 7.2)).is_some());
    assert!(editor.ground_under(down(135.3, 7.2)).is_some());
    hold(
        &mut editor,
        brush(6.0),
        Tool::Hole { open: false },
        [130.0, 7.0],
        1,
    );
    let filled = editor.ground_under(down(130.3, 7.2)).unwrap();
    assert!((filled.y - 2.0).abs() < 1e-6);
}

#[test]
fn rays_meet_large_ground_where_they_meet_small() {
    let editors = both(|x, z| 5.0 * hills(x * 0.2, z * 0.2));
    let mut random = SplitMix64::new(11);
    let mut met = 0;
    for _ in 0..400 {
        let mut number = |far: f64| random.range_f64(-far, far);
        let origin = DVec3::new(number(400.0), number(60.0) + 70.0, number(400.0));
        let to = DVec3::new(number(250.0), number(10.0), number(250.0));
        let ray = DRay::new(origin, (to - origin).normalize());
        let [large, small] = editors.each_ref().map(|editor| editor.ground_under(ray));
        match (large, small) {
            (Some(a), Some(b)) => {
                met += 1;
                assert!((a - b).length() < 1e-6, "{a:?} and {b:?}");
            }
            (a, b) => assert_eq!(a, b),
        }
    }
    assert!(met > 200, "{met}");
}

#[test]
fn a_ramp_and_a_rule_work_all_over_large_ground() {
    let mut editors = both(|x, z| 2.0 * hills(x * 0.2, z * 0.2));
    let rule = game_editor::level_edit::ShapeRule {
        slope: [0.2, f64::INFINITY],
        ..Default::default()
    };
    for editor in &mut editors {
        let from = DVec3::new(-200.0, 5.0, -180.0);
        let to = DVec3::new(150.0, 25.0, 190.0);
        editor.ramp(from, to, 12.0, 8.0).unwrap();
        editor.paint_by_shape(1, &rule).unwrap();
    }
    assert!(apart(&editors) < 0.003);
    // The small one keeps its layers in a grid that is just as fine.
    let mut painted = 0;
    for z in (-250..250).step_by(17) {
        for x in (-250..250).step_by(13) {
            let [a, b] =
                (editors.each_ref()).map(|editor| editor.ground_shares([x, z].map(f64::from))[1]);
            assert!((a - b).abs() < 0.05, "{a} and {b} at {x}, {z}");
            painted += usize::from(a > 0.9);
        }
    }
    assert!(painted > 50, "{painted}");
}
