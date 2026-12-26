use foundation::rng::SplitMix64;
use game_editor::level_edit::{Brush, LevelEditor, ShapeRule, Tool};
use live_link::level::TerrainHeightfield;
use live_link::level_document::{
    GroundLayer, LayerMix, LevelDocument, MAX_GROUND_LAYERS, Plant, Terrain,
};

/// 60 metres of ground that is flat for `x < 0` and rises at 45 degrees after.
fn slope(layers: &[&str]) -> LevelEditor {
    let mut level = LevelDocument::new("slope");
    let heights = (0..61 * 61)
        .map(|i| (i % 61) as f32 - 30.0)
        .map(|x| x.max(0.0));
    level.terrain = Some(Terrain {
        heightfield: Some(TerrainHeightfield {
            ncols: 61,
            nrows: 61,
            heights: heights.collect(),
        }),
        layers: layers.iter().map(|&name| GroundLayer::new(name)).collect(),
        ..Terrain::flat(60.0)
    });
    LevelEditor::new(level).unwrap()
}

fn mix(editor: &LevelEditor) -> &LayerMix {
    editor
        .level()
        .terrain
        .as_ref()
        .unwrap()
        .mix
        .as_ref()
        .unwrap()
}

fn brush(radius: f64) -> Brush {
    Brush {
        radius,
        hardness: 0.5,
        ..Brush::default()
    }
}

fn paint(layer: usize, amount: f64) -> Tool {
    Tool::Paint {
        layer,
        rate: 8.0,
        amount,
    }
}

fn stroke(editor: &mut LevelEditor, brush: Brush, tool: Tool, path: &[[f64; 2]]) {
    editor.begin_stroke(brush, tool).unwrap();
    for &place in path {
        editor.stroke_to(place, 1.0 / 60.0).unwrap();
    }
    editor.finish_stroke().unwrap();
}

fn near(shares: &[f32], expected: &[f32]) {
    let far = shares
        .iter()
        .zip(expected)
        .any(|(a, b)| (a - b).abs() > 0.01);
    assert!(
        !far && shares.len() == expected.len(),
        "{shares:?} is not {expected:?}"
    );
}

#[test]
fn painting_covers_the_ground_and_is_one_step() {
    let mut editor = slope(&["grass", "rock", "sand"]);
    let before = editor.level().clone();
    near(&editor.ground_shares([0.0, 0.0]), &[1.0, 0.0, 0.0]);
    stroke(&mut editor, brush(5.0), paint(1, 1.0), &[[10.0, 0.0]; 90]);
    near(&editor.ground_shares([10.0, 0.0]), &[0.0, 1.0, 0.0]);
    near(&editor.ground_shares([10.0, 5.1]), &[1.0, 0.0, 0.0]);
    let edge = editor.ground_shares([10.0, 4.7])[1];
    assert!(edge > 0.05 && edge < 0.95, "{edge}");
    assert_eq!(
        editor.level().terrain.as_ref().unwrap().heightfield,
        before.terrain.as_ref().unwrap().heightfield,
        "painting does not shape the ground"
    );
    // A third layer over half of it takes from both in proportion.
    stroke(&mut editor, brush(9.0), paint(2, 0.5), &[[10.0, 0.0]; 200]);
    near(&editor.ground_shares([10.0, 0.0]), &[0.0, 0.5, 0.5]);
    // Taking the only layer away leaves the first one.
    stroke(&mut editor, brush(9.0), paint(1, 0.0), &[[10.0, 0.0]; 200]);
    stroke(&mut editor, brush(9.0), paint(2, 0.0), &[[10.0, 0.0]; 200]);
    near(&editor.ground_shares([10.0, 0.0]), &[1.0, 0.0, 0.0]);
    assert!(editor.undo() && editor.undo() && editor.undo() && editor.undo());
    assert_eq!(*editor.level(), before);
}

#[test]
fn slow_brushes_and_frame_rates_reach_the_same_ground() {
    let run = |steps: u32, seconds: f64| {
        let mut editor = slope(&["grass", "rock"]);
        let slow = Tool::Paint {
            layer: 1,
            rate: 0.2,
            amount: 1.0,
        };
        editor.begin_stroke(brush(5.0), slow).unwrap();
        for _ in 0..steps {
            editor.stroke_to([0.0, 0.0], seconds).unwrap();
        }
        editor.finish_stroke().unwrap();
        editor.ground_shares([0.0, 0.0])[1]
    };
    let expected = 1.0 - (-0.4_f32).exp();
    // At 1000 frames a second each step is far less than one part in 255.
    for (steps, seconds) in [(60, 1.0 / 30.0), (2000, 0.001)] {
        let share = run(steps, seconds);
        assert!(
            (share - expected).abs() < 0.005,
            "{share} is not {expected}"
        );
    }
}

#[test]
fn blending_softens_a_border_and_keeps_the_amounts() {
    let mut editor = slope(&["grass", "rock"]);
    let hard = Brush {
        hardness: 1.0,
        ..brush(6.0)
    };
    stroke(&mut editor, hard, paint(1, 1.0), &[[0.0, 0.0]; 120]);
    let steepest = |editor: &LevelEditor| {
        let shares: Vec<f32> = (0..40)
            .map(|i| editor.ground_shares([f64::from(i) * 0.25, 0.0])[1])
            .collect();
        shares
            .windows(2)
            .map(|w| (w[0] - w[1]).abs())
            .fold(0.0, f32::max)
    };
    let total = |editor: &LevelEditor| -> u64 {
        mix(editor)
            .shares
            .iter()
            .skip(1)
            .step_by(2)
            .map(|&s| u64::from(s))
            .sum()
    };
    let (border, rock) = (steepest(&editor), total(&editor));
    stroke(
        &mut editor,
        brush(14.0),
        Tool::Blend { rate: 30.0 },
        &[[0.0, 0.0]; 90],
    );
    assert!(
        steepest(&editor) < border * 0.4,
        "{border} to {}",
        steepest(&editor)
    );
    let change = total(&editor) as f64 / rock as f64;
    assert!((change - 1.0).abs() < 0.03, "{change}");
}

#[test]
fn rules_put_rock_on_slopes_and_snow_on_heights() {
    let mut editor = slope(&["grass", "rock", "snow"]);
    let degrees = f64::to_radians;
    let steep = ShapeRule {
        slope: [degrees(35.0), f64::INFINITY],
        slope_fade: degrees(5.0),
        ..ShapeRule::default()
    };
    editor.paint_by_shape(1, &steep).unwrap();
    let high = ShapeRule {
        height: [20.0, f64::INFINITY],
        height_fade: 4.0,
        amount: 0.5,
        ..ShapeRule::default()
    };
    editor.paint_by_shape(2, &high).unwrap();
    near(&editor.ground_shares([-20.0, 3.0]), &[1.0, 0.0, 0.0]);
    near(&editor.ground_shares([10.0, 3.0]), &[0.0, 1.0, 0.0]);
    near(&editor.ground_shares([25.0, 3.0]), &[0.0, 0.5, 0.5]);
    // Halfway through the fade.
    near(&editor.ground_shares([18.0, 3.0]), &[0.0, 0.75, 0.25]);
    editor.undo();
    near(&editor.ground_shares([25.0, 3.0]), &[0.0, 1.0, 0.0]);

    // The wobble moves the line, and differently from place to place.
    let wobbly = ShapeRule {
        wobble: 3.0,
        height_fade: 0.0,
        ..high
    };
    editor.paint_by_shape(2, &wobbly).unwrap();
    let line: Vec<i32> = (-25..25)
        .map(|z| {
            (0..120)
                .find(|x| editor.ground_shares([f64::from(*x) * 0.25, f64::from(z)])[2] > 0.25)
                .unwrap()
        })
        .collect();
    let (least, most) = (line.iter().min().unwrap(), line.iter().max().unwrap());
    assert!(
        most - least > 4 && *least >= 67 && *most <= 93,
        "{least} to {most}"
    );
}

#[test]
fn layers_can_be_added_changed_and_removed() {
    let mut editor = slope(&[]);
    assert!(editor.ground_shares([0.0, 0.0]).is_empty());
    assert!(editor.begin_stroke(brush(5.0), paint(0, 1.0)).is_err());
    for (i, name) in ["grass", "rock", "sand"].into_iter().enumerate() {
        assert_eq!(editor.add_ground_layer(GroundLayer::new(name)).unwrap(), i);
    }
    assert!(editor.add_ground_layer(GroundLayer::new("rock")).is_err());
    assert!(editor.begin_stroke(brush(5.0), paint(3, 1.0)).is_err());
    assert!(editor.begin_stroke(brush(5.0), paint(0, 1.5)).is_err());
    stroke(&mut editor, brush(5.0), paint(1, 0.6), &[[0.0, 0.0]; 200]);
    stroke(&mut editor, brush(5.0), paint(2, 0.5), &[[0.0, 0.0]; 200]);
    near(&editor.ground_shares([0.0, 0.0]), &[0.2, 0.3, 0.5]);
    editor.add_ground_layer(GroundLayer::new("snow")).unwrap();
    near(&editor.ground_shares([0.0, 0.0]), &[0.2, 0.3, 0.5, 0.0]);
    let wet = GroundLayer {
        roughness: 0.2,
        ..GroundLayer::new("wet_sand")
    };
    editor.set_ground_layer(2, wet.clone()).unwrap();
    assert_eq!(editor.level().terrain.as_ref().unwrap().layers[2], wet);
    editor.remove_ground_layer(2).unwrap();
    near(&editor.ground_shares([0.0, 0.0]), &[0.4, 0.6, 0.0]);
    assert!(editor.remove_ground_layer(3).is_err());
    for _ in 0..3 {
        editor.remove_ground_layer(0).unwrap();
    }
    assert!(editor.level().terrain.as_ref().unwrap().mix.is_none());
    for i in 0..MAX_GROUND_LAYERS {
        editor
            .add_ground_layer(GroundLayer::new(format!("l{i}")))
            .unwrap();
    }
    assert!(editor.add_ground_layer(GroundLayer::new("more")).is_err());
    let bad = GroundLayer {
        texture: Some("nothing".into()),
        ..GroundLayer::new("l0")
    };
    assert!(editor.set_ground_layer(0, bad).is_err());
}

#[test]
fn a_finer_mix_keeps_the_picture() {
    let mut editor = slope(&["grass", "rock"]);
    stroke(&mut editor, brush(8.0), paint(1, 1.0), &[[5.0, 5.0]; 60]);
    let places: Vec<[f64; 2]> = (0..400)
        .map(|i| {
            [
                f64::from(i % 20) * 1.3 - 12.0,
                f64::from(i / 20) * 1.3 - 12.0,
            ]
        })
        .collect();
    let old: Vec<_> = places.iter().map(|&at| editor.ground_shares(at)).collect();
    editor.resample_mix(301).unwrap();
    assert_eq!(mix(&editor).ncols, 301);
    for (at, old) in places.iter().zip(old) {
        let new = editor.ground_shares(*at);
        assert!((new[1] - old[1]).abs() < 0.04, "{at:?}: {old:?} to {new:?}");
    }
    assert!(editor.resample_mix(1).is_err());
    assert!(editor.resample_mix(5000).is_err());
}

#[test]
fn random_painting_always_leaves_a_level_that_saves() {
    let mut rng = SplitMix64::new(3);
    let mut editor = slope(&["a", "b", "c", "d", "e"]);
    for _ in 0..60 {
        let tool = if rng.next_f64_unit() < 0.3 {
            Tool::Blend {
                rate: rng.range_f64(0.0, 50.0),
            }
        } else {
            Tool::Paint {
                layer: (rng.next_f64_unit() * 5.0) as usize,
                rate: rng.range_f64(0.0, 200.0),
                amount: rng.next_f64_unit().powi(3),
            }
        };
        let path: Vec<_> = (0..5)
            .map(|_| [rng.range_f64(-40.0, 40.0), rng.range_f64(-40.0, 40.0)])
            .collect();
        stroke(&mut editor, brush(rng.range_f64(0.1, 25.0)), tool, &path);
    }
    let text = editor.level().to_text().unwrap();
    assert_eq!(LevelDocument::from_text(&text).unwrap(), *editor.level());
}

#[test]
fn a_brush_clears_plants_and_lets_them_grow_again() {
    let mut editor = slope(&["grass", "rock"]);
    let clear = |plant, grow| Tool::Clear { plant, grow };
    assert!(editor.begin_stroke(brush(5.0), clear(None, false)).is_err());
    for (name, layer) in [("Fern", "grass"), ("Pine", "rock")] {
        let plant = Plant {
            on: Some(layer.into()),
            ..Plant::blades(name)
        };
        editor.add_plant(plant).unwrap();
    }
    let before = editor.level().clone();
    let of = |editor: &LevelEditor| {
        let terrain = editor.level().terrain.as_ref().unwrap();
        let clearings = terrain.clearings.iter();
        clearings.map(|c| c.of.clone()).collect::<Vec<_>>()
    };
    let covered = |editor: &LevelEditor, x: f32| {
        let terrain = editor.level().terrain.as_ref().unwrap();
        let mut clearings = terrain.clearings.iter();
        clearings.any(|c| (c.at[0] - x).hypot(c.at[1]) < c.radius)
    };
    // Resting there adds nothing, and a way is covered with few of them.
    let rest = [[-20.0, 0.0]; 60];
    stroke(&mut editor, brush(5.0), clear(None, false), &rest);
    assert_eq!(of(&editor), [None]);
    stroke(
        &mut editor,
        brush(5.0),
        clear(None, false),
        &[[-20.0, 0.0], [20.0, 0.0]],
    );
    let count = of(&editor).len();
    assert!((8..=20).contains(&count), "{count}");
    assert!((-24..=24).all(|x| covered(&editor, x as f32)));
    assert!(!covered(&editor, 25.5));
    assert_eq!(
        editor.level().terrain.as_ref().unwrap().heightfield,
        before.terrain.as_ref().unwrap().heightfield
    );

    // One kind keeps to its own.
    stroke(
        &mut editor,
        brush(3.0),
        clear(Some(1), false),
        &[[0.0, 20.0]],
    );
    assert_eq!(of(&editor)[count], Some("Pine".into()));
    stroke(
        &mut editor,
        brush(60.0),
        clear(Some(0), true),
        &[[0.0, 0.0]],
    );
    assert_eq!(of(&editor).len(), count + 1);
    stroke(
        &mut editor,
        brush(60.0),
        clear(Some(1), true),
        &[[0.0, 0.0]],
    );
    assert_eq!(of(&editor).len(), count);
    // In the middle they grow again.
    stroke(&mut editor, brush(4.0), clear(None, true), &[[0.0, 0.0]]);
    assert!(!covered(&editor, 0.0) && covered(&editor, 20.0) && covered(&editor, -20.0));

    stroke(
        &mut editor,
        brush(3.0),
        clear(Some(1), false),
        &[[0.0, 20.0]],
    );
    editor.remove_plant(1).unwrap();
    assert!(
        of(&editor).iter().all(Option::is_none),
        "nothing is left of its kind"
    );
    while editor.level() != &before {
        assert!(editor.undo());
    }
}
