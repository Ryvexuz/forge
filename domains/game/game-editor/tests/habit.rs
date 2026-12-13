use asset_db::{AssetKind, sha256_hex};
use game_editor::{HabitProject, SceneEditor, ScriptGraph, ScriptOp::*};
use game_runtime::{play::PlayableGame, win32_game::InputState};
use live_link::{
    LiveDocument,
    level::{LevelBiome, SculptStamp},
};
use std::{collections::BTreeMap, env, fs};

const HERO: &str = "textures://hero/painted_albedo.png";

fn project() -> (HabitProject, LiveDocument) {
    let mut doc = LiveDocument::new();
    let texture = doc.db.upsert(
        HERO,
        AssetKind::Texture,
        [224, 63, 13, 255].repeat(4),
        BTreeMap::from([
            ("width".into(), "2".into()),
            ("height".into(), "2".into()),
            ("format".into(), "rgba8".into()),
        ]),
    );
    let mut scene = SceneEditor::new();
    assert!(scene.nodes.is_empty());
    for (name, kind, x, z) in [
        ("Trailhead", "spawn", 1.5, 13.5),
        ("Amber", "crystal", 1.5, 4.5),
        ("Jade", "crystal", 1.5, -10.5),
        ("Cairn", "prop", 10.5, 7.5),
    ] {
        let id = scene.create_node(name, None, [x, 0., z], 10.);
        scene.set_instance_override(id, "kind", kind).unwrap();
        if kind == "spawn" {
            scene.nodes.get_mut(&id).unwrap().asset_id = Some(texture);
        }
    }
    scene.set_brush(6., 0.5);
    scene.add_sculpt_stamp(SculptStamp {
        center: [1.5, 0., 13.5],
        radius: scene.brush_radius,
        delta_y: scene.brush_strength,
    });
    let mut sprint = ScriptGraph::default();
    let score = sprint.add_node(Param("collected".into()));
    let two = sprint.add_node(Const(2.));
    let boosted = sprint.add_node(Mul(score, two));
    let one = sprint.add_node(Const(-1.));
    let threshold = sprint.add_node(Add(boosted, one));
    let output = sprint.add_node(Clamp {
        src: threshold,
        min: 0.,
        max: 1.,
    });
    (
        HabitProject {
            scene,
            name: "Forest Study".into(),
            sprint,
            output,
        },
        doc,
    )
}

fn run() -> InputState {
    InputState {
        forward: true,
        sprint: true,
        ..InputState::default()
    }
}

#[test]
fn reload_run_to_completion_and_reedit_the_same_level() {
    let (author, mut doc) = project();
    let file = env::temp_dir().join(format!("amber-{}.habit", std::process::id()));
    author.save(&file).unwrap();
    let mut p = HabitProject::load(&file).unwrap();
    assert_eq!(author.scene.nodes, p.scene.nodes);
    assert_eq!(author.scene.sculpt_stamps, p.scene.sculpt_stamps);
    assert_eq!(author.sprint.ops, p.sprint.ops);
    assert!(!p.scene.undo());
    let before = p.to_text().unwrap();
    assert_eq!(author.to_text().unwrap(), before);
    let mut pie = p.start_pie(&mut doc).unwrap();
    assert_eq!(pie.game().biome_theme.biome, LevelBiome::Alpine);
    assert_eq!(pie.game().player_pos, [1.5, 0.5, 13.5]);
    assert_eq!(pie.game().terrain_height_at(1.5, 4.5), 0.);
    assert_eq!(pie.game().crystals.len(), 2);
    assert_eq!(pie.game().props.len(), 1);
    assert!(pie.game().drones.is_empty());
    assert_eq!(pie.game().world.entities.len(), 4);
    assert_eq!(pie.game().asset_count, 1);
    assert_eq!(
        pie.game().asset_ids[HERO],
        doc.db.get_by_uri(HERO).unwrap().id
    );
    assert!(!pie.sprint_enabled());

    // An otherwise identical graph requiring two extra pickups cannot sprint.
    p.sprint.ops[3] = Const(-5.);
    let mut walk = p.start_pie(&mut doc).unwrap();
    p.sprint.ops[3] = Const(-1.);
    let mut split = None;
    for tick in 1..=360 {
        pie.step(&run());
        walk.step(&run());
        if split.is_none() {
            assert_eq!(pie.game().player_pos, walk.game().player_pos);
            if pie.game().score() == 1 {
                assert!(pie.sprint_enabled());
                assert!(!walk.sprint_enabled());
                split = Some(tick);
            }
        }
        if pie.game().score() == 2 {
            println!(
                "first={} all={tick} sprint_z={} control_z={}",
                split.unwrap(),
                pie.game().player_pos[2],
                walk.game().player_pos[2]
            );
            break;
        }
    }
    assert_eq!(pie.game().score(), 2);
    assert_eq!(walk.game().score(), 1);
    assert!(pie.game().stamina < walk.game().stamina);
    pie.step(&InputState {
        reset_pressed: true,
        ..InputState::default()
    });
    assert_eq!(pie.game().score(), 0);
    assert!(!pie.sprint_enabled());
    assert!(pie.game().drones.is_empty());
    assert_eq!(p.to_text().unwrap(), before);

    p.scene.move_node(3, [1.5, 0., -20.12500001234]).unwrap();
    assert!(p.scene.undo());
    assert_eq!(p.to_text().unwrap(), before);
    assert!(p.scene.redo());
    p.scene.add_sculpt_stamp(SculptStamp {
        center: [1.5, 0., 13.5],
        radius: 3.,
        delta_y: 0.25,
    });
    assert!(p.scene.undo_sculpt());
    assert_eq!(p.scene.sculpt_stamps, author.scene.sculpt_stamps);
    assert!(p.scene.redo_sculpt());
    p.save(&file).unwrap();
    let revised = HabitProject::load(&file).unwrap();
    assert_eq!(revised.scene.nodes, p.scene.nodes);
    let edit = revised.start_pie(&mut doc).unwrap();
    assert_eq!(edit.game().player_pos, [1.5, 0.75, 13.5]);
    assert_eq!(edit.game().crystals[1].pos[2], -20.125);
    assert_eq!(pie.game().crystals[1].pos[2], -10.5);
    p.sprint.ops[0] = Add(0, 0);
    assert!(p.save(&file).unwrap_err().contains("cycle"));
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        revised.to_text().unwrap()
    );
    fs::remove_file(file).unwrap();
}

#[test]
fn props_change_the_route_and_terrain_can_block_a_goal() {
    let (mut p, mut doc) = project();
    let original = p.start_pie(&mut doc).unwrap();
    let route = original
        .game()
        .world
        .nav
        .astar_path((16, 20), (16, 17))
        .unwrap();
    assert_eq!(route, [(16, 20), (16, 19), (16, 18), (16, 17)]);
    p.scene.move_node(4, [1.5, 0., 7.5]).unwrap();
    let mut detour = p.start_pie(&mut doc).unwrap();
    let alternate = detour
        .game()
        .world
        .nav
        .astar_path((16, 20), (16, 17))
        .unwrap();
    println!("route={route:?} detour={alternate:?}");
    assert_eq!(alternate.len(), 6);
    assert!(!alternate.contains(&(16, 18)));
    for _ in 0..100 {
        detour.step(&run());
    }
    assert!(detour.game().player_pos[2] >= 9.);
    assert_eq!(detour.game().score(), 0);
    p.scene.add_sculpt_stamp(SculptStamp {
        center: [1.5, 0., 4.5],
        radius: 2.,
        delta_y: 12.,
    });
    let Err(err) = p.start_pie(&mut doc) else {
        panic!("accepted inaccessible objective")
    };
    assert!(
        err.contains("no walkable path") && err.contains("Amber"),
        "{err}"
    );
    assert!(p.scene.undo_sculpt());
    assert!(p.scene.undo());
    let restored = p.start_pie(&mut doc).unwrap();
    assert_eq!(restored.game().world.nav, original.game().world.nav);
}

#[test]
fn uses_the_real_hero_texture_and_rejects_missing_or_corrupt_data() {
    let (p, mut doc) = project();
    let mut missing = LiveDocument::new();
    let Err(err) = p.start_pie(&mut missing) else {
        panic!("missing hero accepted")
    };
    assert!(err.contains(HERO));
    let mut pie = p.start_pie(&mut doc).unwrap();
    let (w, h) = (640, 360);
    let mut a = vec![0; w * h * 4];
    pie.render(&mut doc, &mut a, w, h).unwrap();
    let meta = doc.db.get_by_uri(HERO).unwrap().metadata.clone();
    doc.db.upsert(
        HERO,
        AssetKind::Texture,
        [13, 63, 224, 255].repeat(4),
        meta.clone(),
    );
    let mut b = vec![0; a.len()];
    pie.render(&mut doc, &mut b, w, h).unwrap();
    let changed = (180..222)
        .flat_map(|y| (288..352).map(move |x| 4 * (y * w + x)))
        .filter(|&i| a[i..i + 3] != b[i..i + 3])
        .count();
    println!(
        "armor pixels={changed} red={} blue={}",
        sha256_hex(&a),
        sha256_hex(&b)
    );
    assert!(changed > 20);
    assert_eq!(a[..w * 64 * 4], b[..w * 64 * 4]);
    doc.db.upsert(HERO, AssetKind::Texture, vec![0; 3], meta);
    let prev = b.clone();
    assert!(
        pie.render(&mut doc, &mut b, w, h)
            .unwrap_err()
            .contains("RGBA8")
    );
    assert!(prev == b);
}

#[test]
fn reject_hidden_defaults_unsupported_properties_and_corrupt_scripts() {
    let (mut p, mut doc) = project();
    let text = p.to_text().unwrap();
    for (bad, reason) in [
        (text.replace("param,collected", "param,unknown"), "unknown"),
        (text.replace("param,collected", "add,5,3"), "cycle"),
        (text.replace("mul,0,1", "mul,0,999"), "999"),
        (text.replace("const,2", "const,NaN"), "non-finite"),
        (text.replace("node,2,", "node,1,"), "duplicate"),
        (text.replace(",crystal,", ",drone,"), "Habit"),
        (text.clone() + "add,6,6\n", "cycle"),
        (text.clone() + "junk\n", "record"),
        ("x".repeat(1024 * 1024 + 1), "1 MiB"),
    ] {
        let Err(error) = HabitProject::from_text(&bad) else {
            panic!("accepted {reason}")
        };
        assert!(error.contains(reason), "{reason} {error}");
    }
    let mut level = p.scene.export_playable_level("checked");
    level.sculpt_stamps[0].delta_y = f32::MAX;
    assert!(
        PlayableGame::validate_habit(&level)
            .unwrap_err()
            .contains("stamp")
    );
    p.sprint.ops[1] = Const(f64::MAX);
    assert!(p.to_text().unwrap_err().contains("score 2"));
    p.sprint.ops[1] = Const(2.);
    p.scene.set_instance_override(2, "foo", "bar").unwrap();
    assert!(p.to_text().unwrap_err().contains("node 2"));
    assert!(p.scene.undo());
    p.scene.nodes.get_mut(&2).unwrap().props.clear();
    assert!(p.to_text().unwrap_err().contains("kind"));
    assert!(p.scene.delete_node(2));
    assert!(p.scene.delete_node(3));
    let Err(err) = p.start_pie(&mut doc) else {
        panic!("demo crystals substituted")
    };
    assert!(err.contains("crystal"));
}
