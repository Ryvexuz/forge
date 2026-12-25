//! Shapes of models, such as faces, that clips and scripts change.

use game_runtime::world::{Game, NetSettings, Show};
use game_script::GameHost as _;
use gpu::scene::SceneCapture;

use crate::net::{Table, bad_line};
use crate::support::{Folder, start, wait};

/// Two squares beside each other. `up` lifts either by a metre, and `wide` the left one to the
/// side. The clip `nod` lifts the left one halfway, for good.
fn squares() -> Vec<u8> {
    let square = |x: f32| {
        [
            x,
            0.0,
            0.0,
            x + 0.8,
            0.0,
            0.0,
            x + 0.8,
            0.8,
            0.0,
            x,
            0.8,
            0.0,
        ]
    };
    let floats = [
        square(-1.0).to_vec(),
        square(0.2).to_vec(),
        [0.0, 1.0, 0.0].repeat(4),
        [-1.0, 0.0, 0.0].repeat(4),
        [0.0, 0.0, 1.0].repeat(4),
        vec![0.0, 1.0],
        vec![0.5, 0.0, 0.5, 0.0],
    ];
    let mut views = Vec::new();
    let mut at = 0;
    for part in &floats {
        views.push(format!(
            r#"{{"buffer":0,"byteOffset":{at},"byteLength":{}}}"#,
            part.len() * 4
        ));
        at += part.len() * 4;
    }
    let mut data: Vec<u8> = floats
        .concat()
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    views.push(format!(
        r#"{{"buffer":0,"byteOffset":{at},"byteLength":12}}"#
    ));
    data.extend([0_u16, 1, 2, 0, 2, 3].iter().flat_map(|v| v.to_le_bytes()));
    let accessor = |view: usize, count: usize, kind: &str| {
        format!(r#"{{"bufferView":{view},"componentType":5126,"count":{count},"type":"{kind}"}}"#)
    };
    let mut accessors: Vec<String> = (0..5).map(|view| accessor(view, 4, "VEC3")).collect();
    accessors.push(accessor(5, 2, "SCALAR"));
    accessors.push(accessor(6, 4, "SCALAR"));
    accessors.push(r#"{"bufferView":7,"componentType":5123,"count":6,"type":"SCALAR"}"#.into());
    let mesh = |position: usize, names: &str, targets: &str| {
        format!(
            r#"{{"extras":{{"targetNames":[{names}]}},"primitives":[{{"indices":7,"material":0,
               "attributes":{{"POSITION":{position},"NORMAL":4}},"targets":[{targets}]}}]}}"#
        )
    };
    let left = mesh(0, r#""up","wide""#, r#"{"POSITION":2},{"POSITION":3}"#);
    let right = mesh(1, r#""up""#, r#"{"POSITION":2}"#);
    let mut json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0,1]}}],
        "materials":[{{"doubleSided":true,"emissiveFactor":[1,1,1]}}],
        "buffers":[{{"byteLength":{}}}],"bufferViews":[{}],"accessors":[{}],
        "meshes":[{left},{right}],"nodes":[{{"mesh":0}},{{"mesh":1}}],
        "animations":[{{"name":"nod","samplers":[{{"input":5,"output":6}}],
            "channels":[{{"sampler":0,"target":{{"node":0,"path":"weights"}}}}]}}]}}"#,
        data.len(),
        views.join(","),
        accessors.join(",")
    );
    while !json.len().is_multiple_of(4) {
        json.push(' ');
    }
    let word = |value: usize| (value as u32).to_le_bytes();
    let mut out = b"glTF".to_vec();
    out.extend(word(2));
    out.extend(word(28 + json.len() + data.len()));
    out.extend(word(json.len()));
    out.extend(b"JSON");
    out.extend(json.as_bytes());
    out.extend(word(data.len()));
    out.extend(b"BIN\0");
    out.extend(data);
    out
}

fn shapes(game: &Game) -> Vec<f32> {
    let picture = game.picture();
    let pose = picture.models[0].pose.as_ref();
    pose.map_or_else(Vec::new, |pose| pose.shapes.clone())
}

fn game(folder: &Folder, script: &str) -> Game {
    folder.write("squares.glb", &squares());
    folder.write("face.luau", script.as_bytes());
    let level = folder.level(
        "face",
        &[("squares", "squares.glb"), ("face", "face.luau")],
        "entity 1 \"Face\"\n  model squares\n  script face\n\
         entity 2 \"Camera\"\n  position 0 1 4\n  camera fov 60 near 0.1 far 100\n",
    );
    start(&level)
}

#[test]
fn scripts_set_shapes_and_give_them_back_to_clips() {
    let folder = Folder::new("shapes-script");
    let mut game = game(
        &folder,
        r#"
        local steps = 0
        function start()
            local known = entity:shapes()
            assert(known.up == 0 and known.wide == 0)
            assert(not pcall(entity.set_shape, entity, "smile", 1))
        end
        function fixed_update()
            steps += 1
            if steps == 10 then entity:set_shape("up", 1) end
            if steps == 20 then entity:set_shape("up", 0.25) end
            if steps == 30 then entity:play_animation("nod", { loop = true, blend = 0 }) end
            if steps == 40 then entity:set_shape("up", nil) end
        end"#,
    );
    wait(&mut game, 5);
    assert_eq!(
        shapes(&game),
        [0.0; 0],
        "it stands still until something changes it"
    );
    wait(&mut game, 10);
    assert_eq!(shapes(&game), [1.0, 0.0, 1.0], "both parts have the shape");
    wait(&mut game, 10);
    assert_eq!(shapes(&game), [0.25, 0.0, 0.25]);
    wait(&mut game, 10);
    assert_eq!(
        shapes(&game),
        [0.25, 0.0, 0.25],
        "a script goes before a clip"
    );
    wait(&mut game, 10);
    assert_eq!(shapes(&game), [0.5, 0.0, 0.0], "only the left one nods");
    let world = game.world_mut();
    let error = world.set_shape(1, "smile", Some(1.0), true).unwrap_err();
    assert!(
        error.contains("no shape `smile`, only `up`, `wide`"),
        "{error}"
    );
    let error = world.set_shape(2, "up", Some(1.0), true).unwrap_err();
    assert!(error.contains("no model"), "{error}");
}

#[test]
fn every_part_of_a_model_is_drawn_in_its_own_shape() {
    let folder = Folder::new("shapes-drawn");
    let mut game = game(&folder, "");
    let mut capture = SceneCapture::new().unwrap();
    let mut show = Show::default();
    // Bright pixels in the left and the right half, below and above the first metre.
    let mut look = |game: &Game| {
        show.sync(game, capture.renderer_mut()).unwrap();
        let picture = game.picture();
        let image = show.frame(&picture, 0.0, |frame| capture.capture(frame, 128, 128));
        let image = image.unwrap();
        let mut out = [0; 4];
        for (i, pixel) in image.rgba.chunks(4).enumerate() {
            if pixel[..3].iter().all(|v| *v > 240) {
                out[(i % 128) / 64 + 2 * usize::from(i / 128 < 64)] += 1;
            }
        }
        out
    };
    wait(&mut game, 2);
    let [left, right, over_left, over_right] = look(&game);
    assert!(left > 100 && right > 100 && over_left + over_right == 0);
    game.world_mut()
        .set_shape(1, "up", Some(1.0), true)
        .unwrap();
    let [left, right, over_left, over_right] = look(&game);
    assert!(over_left > 100 && over_right > 100 && left + right == 0);
    let world = game.world_mut();
    world.set_shape(1, "up", None, true).unwrap();
    let request = game_script::AnimationRequest {
        clip: Some("nod".into()),
        looping: true,
        speed: 1.0,
        blend: 0.0,
        everyone: true,
    };
    world.play_animation(1, request).unwrap();
    let [_, right, over_left, over_right] = look(&game);
    assert!(over_left > 20 && right > 100 && over_right == 0);
}

#[test]
fn every_player_sees_the_shapes_that_the_server_sets() {
    let (conditions, settings) = (bad_line(), NetSettings::default());
    let mut table = Table::build("shapes", conditions, settings, None, |folder| {
        folder.write("squares.glb", &squares());
        let body = "entity 1 \"Face\"\n  model squares\n";
        folder.level("arena", &[("squares", "squares.glb")], body)
    });
    table.join(1);
    table.all_playing();
    let wide = |game: &Game| game.world().shapes(1).unwrap()["wide"];
    let world = table.server.world_mut();
    world.set_shape(1, "wide", Some(0.75), true).unwrap();
    table.until(60, "the shape", |table| wide(&table.guests[0]) == 0.75);
    // Somebody who comes later sees it as well.
    table.join(2);
    table.all_playing();
    table.until(60, "the shape", |table| wide(&table.guests[1]) == 0.75);
    table
        .server
        .world_mut()
        .set_shape(1, "wide", None, true)
        .unwrap();
    table.until(60, "the old shape", |table| {
        table.guests.iter().all(|guest| wide(guest) == 0.0)
    });
}
