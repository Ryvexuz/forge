//! Colours of single materials, and colours that take their time.

use std::path::PathBuf;

use game_runtime::world::{Game, GameOptions, Project, Saves, Show};
use gpu::scene::{Paint, SceneCapture};

use crate::looks::say;
use crate::net::{pairs, printed, write_scripts};
use crate::support::{Folder, glb, start, wait};

/// Two white squares side by side that look along z: the left one of the material `shell` and the
/// right one of `barrel`.
pub fn squares() -> Vec<u8> {
    let corners = |x: f32| {
        [
            [x, 0.0, 0.0],
            [x + 0.8, 0.0, 0.0],
            [x + 0.8, 0.8, 0.0],
            [x, 0.8, 0.0],
        ]
    };
    let places = [corners(-1.0), corners(0.2)].concat();
    let numbers = places.iter().copied().chain([[0.0, 0.0, 1.0]; 8]).flatten();
    let mut data: Vec<u8> = numbers.flat_map(f32::to_le_bytes).collect();
    let corners = [0_u16, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7];
    data.extend(corners.iter().flat_map(|corner| corner.to_le_bytes()));
    let part = |material: usize| {
        format!(
            r#"{{"attributes":{{"POSITION":0,"NORMAL":1}},"indices":{},"material":{material}}}"#,
            2 + material
        )
    };
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],
"materials":[{{"name":"shell"}},{{"name":"barrel"}}],"meshes":[{{"primitives":[{},{}]}}],
"accessors":[{{"bufferView":0,"componentType":5126,"count":8,"type":"VEC3","min":[-1,0,0],"max":[1,0.8,0]}},
{{"bufferView":1,"componentType":5126,"count":8,"type":"VEC3"}},
{{"bufferView":2,"componentType":5123,"count":6,"type":"SCALAR"}},
{{"bufferView":3,"componentType":5123,"count":6,"type":"SCALAR"}}],
"bufferViews":[{{"buffer":0,"byteLength":96}},{{"buffer":0,"byteOffset":96,"byteLength":96}},
{{"buffer":0,"byteOffset":192,"byteLength":12}},{{"buffer":0,"byteOffset":204,"byteLength":12}}],
"buffers":[{{"byteLength":{}}}]}}"#,
        part(0),
        part(1),
        data.len()
    );
    glb(&json, &data)
}

const SCRIPT: &str = r#"
    local red, blue = vector.create(4, 0, 0), vector.create(0, 0, 4)
    local every = nil
    function on_event(name)
        if name == "hot" then
            entity:set_glow(red, { material = "barrel" })
            entity:set_tint(vector.create(0.5, 1, 1), { material = "barrel" })
        end
        if name == "all" then
            entity:set_glow(blue)
            entity:set_tint(vector.create(1, 0.5, 1))
        end
        if name == "cold" then
            entity:set_glow(nil, { material = "barrel" })
            entity:set_tint(nil, { material = "barrel" })
        end
        if name == "slowly" then entity:set_glow(red, { material = "barrel", seconds = 1 }) end
        if name == "again" then every = red end
        if name == "back" then every = nil entity:set_glow(nil, { material = "barrel", seconds = 1 }) end
        if name == "flash" then
            entity:set_glow(blue)
            entity:set_glow(nil, { seconds = 0.5 })
        end
        if name == "wrong" then
            print(select(2, pcall(entity.set_glow, entity, red, { material = "muzzle" })))
        end
    end
    function fixed_update()
        if every then entity:set_glow(every, { material = "barrel", seconds = 1 }) end
    end
"#;

pub fn build(folder: &Folder) -> PathBuf {
    folder.write("squares.glb", &squares());
    let mut assets = write_scripts(folder, &[("gun", SCRIPT)]);
    assets.push(("squares".to_owned(), "squares.glb".to_owned()));
    let body = "world\n  gravity 0 -9.81 0\n  remember\nentity 1 \"Gun\"\n  model squares\n  script gun\n\
        entity 9 \"Eye\"\n  position 0 0.4 3\n  camera fov 40 near 0.1 far 100\n";
    folder.level("gun", &pairs(&assets), body)
}

/// Tint and glow of the whole gun, and what is said about its materials.
pub fn look(game: &Game) -> ([f32; 3], [f32; 3], Vec<Paint>) {
    let picture = game.picture();
    let gun = picture.models.iter().find(|model| model.entity == 1);
    let gun = gun.unwrap();
    (gun.tint, gun.glow, gun.paints.clone())
}

/// How much red the barrel gives off.
pub fn heat(game: &Game) -> f32 {
    let (.., paints) = look(game);
    let barrel = paints.iter().find(|paint| paint.material == 1);
    barrel.map_or(0.0, |paint| paint.glow[0])
}

fn paint(tint: [f32; 3], glow: [f32; 3]) -> Vec<Paint> {
    let material = 1;
    vec![Paint {
        material,
        tint,
        glow,
    }]
}

#[test]
fn one_material_has_its_own_colours_on_top_of_all() {
    let folder = Folder::new("paint");
    let mut game = start(&build(&folder));
    wait(&mut game, 2);
    assert_eq!(look(&game), ([1.0; 3], [0.0; 3], vec![]));
    say(&mut game, "hot");
    wait(&mut game, 2);
    let hot = paint([0.5, 1.0, 1.0], [4.0, 0.0, 0.0]);
    assert_eq!(look(&game), ([1.0; 3], [0.0; 3], hot));
    say(&mut game, "all");
    wait(&mut game, 2);
    let (tint, glow) = ([1.0, 0.5, 1.0], [0.0, 0.0, 4.0]);
    let both = paint([0.5, 0.5, 1.0], [4.0, 0.0, 4.0]);
    assert_eq!(look(&game), (tint, glow, both));
    say(&mut game, "cold");
    wait(&mut game, 2);
    let (.., cold) = look(&game);
    assert!(
        cold.iter().all(|p| (p.tint, p.glow) == (tint, glow)),
        "{cold:?}"
    );
    say(&mut game, "wrong");
    wait(&mut game, 2);
    let lines = printed(&mut game);
    let said = "model `squares` has no material `muzzle`, only `barrel`, `shell`";
    assert!(lines[0].contains(said), "{lines:?}");
}

#[test]
fn colours_take_their_time() {
    let folder = Folder::new("paint-time");
    let mut game = start(&build(&folder));
    say(&mut game, "slowly");
    wait(&mut game, 31);
    let half = heat(&game);
    assert!((half - 2.0).abs() < 0.2, "{half}");
    wait(&mut game, 31);
    assert_eq!(heat(&game), 4.0);
    // It turns round where it is.
    say(&mut game, "back");
    wait(&mut game, 31);
    say(&mut game, "slowly");
    wait(&mut game, 2);
    let turned = heat(&game);
    assert!((turned - 2.0).abs() < 0.2, "{turned}");
    wait(&mut game, 31);
    let on = heat(&game);
    assert!((on - 3.0).abs() < 0.2, "{on}");
    say(&mut game, "cold");
    wait(&mut game, 2);
    assert_eq!(heat(&game), 0.0);
    // Saying the same in every step does not start it again.
    say(&mut game, "again");
    wait(&mut game, 63);
    assert_eq!(heat(&game), 4.0);
    // One colour at once, and from there to another one, in one step.
    say(&mut game, "flash");
    wait(&mut game, 1);
    let (_, bright, _) = look(&game);
    assert!(bright[2] > 3.7, "{bright:?}");
    wait(&mut game, 32);
    assert_eq!(look(&game).1, [0.0; 3]);
}

#[test]
fn saved_games_have_the_colour_that_comes() {
    let folder = Folder::new("paint-saved");
    let level = build(&folder);
    let data = folder.0.join("data");
    let play = || {
        let options = GameOptions {
            saves: Saves::open(&data, "one").unwrap(),
            ..GameOptions::default()
        };
        let mut game = Game::new(Project::open(&level).unwrap(), options).unwrap();
        wait(&mut game, 5);
        game
    };
    let mut game = play();
    say(&mut game, "hot");
    wait(&mut game, 5);
    say(&mut game, "back");
    wait(&mut game, 5);
    say(&mut game, "slowly");
    wait(&mut game, 5);
    game.save().unwrap();
    drop(game);
    let mut game = play();
    // It is still on its way there.
    assert!(heat(&game) < 3.9, "{}", heat(&game));
    wait(&mut game, 60);
    let (.., paints) = look(&game);
    assert_eq!(paints, paint([0.5, 1.0, 1.0], [4.0, 0.0, 0.0]));
}

/// Only the square of that material changes in the picture.
#[test]
fn the_gpu_draws_materials_in_their_own_colours() {
    let folder = Folder::new("paint-drawn");
    let mut game = start(&build(&folder));
    let (width, height) = (320, 240);
    game.set_window(width as usize, height as usize);
    let mut capture = SceneCapture::new().unwrap();
    let mut show = Show::default();
    let mut both = |game: &Game| {
        show.sync(game, capture.renderer_mut()).unwrap();
        let image = show
            .frame(&game.picture(), 0.0, |frame| {
                capture.capture_with(frame, width, height, |_, _| Ok(()))
            })
            .unwrap();
        [width / 2 - 60, width / 2 + 60].map(|x| image.pixel(x, height / 2))
    };
    wait(&mut game, 2);
    let [left, right] = both(&game);
    say(&mut game, "hot");
    wait(&mut game, 2);
    let [shell, barrel] = both(&game);
    assert!(
        barrel[0] > right[0].saturating_add(40),
        "{right:?} {barrel:?}"
    );
    let same = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) < 6);
    assert!(same(left, shell), "{left:?} {shell:?}");
    say(&mut game, "cold");
    wait(&mut game, 2);
    assert!(same(both(&game)[1], right));
}
