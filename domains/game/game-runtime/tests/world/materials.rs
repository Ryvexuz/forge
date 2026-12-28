//! Materials of nodes on the things of a level, and what scripts change about them.

use std::path::PathBuf;

use game_runtime::world::{Game, GameOptions, Project, Saves, Show, ShownDress};
use gpu::scene::{GraphState, SceneCapture};

use crate::looks::say;
use crate::net::{pairs, printed, write_scripts};
use crate::paint::squares;
use crate::support::{Folder, start, wait};

/// It shows its colour as it is, so that a test can tell which one.
const FLAT: &str = r#"{ "format": "material", "version": 1, "unlit": true,
    "parameters": [
        { "name": "paint", "type": "color", "value": [0, 0, 0, 1] },
        { "name": "amount", "type": "number", "value": 1 }
    ],
    "nodes": [
        { "id": 1, "kind": "parameter", "set": { "name": "paint" } },
        { "id": 2, "kind": "parameter", "set": { "name": "amount" } },
        { "id": 3, "kind": "multiply", "in": { "a": "1", "b": "2" } }
    ],
    "output": { "in": { "color": "3" } } }"#;

/// For two seconds it gets darker, and then it stays like this.
const FADE: &str = r#"{ "format": "sequence", "version": 1, "length": 2, "ends": "stay",
    "roles": [{ "name": "Gun", "values": [
        { "of": "material.amount", "parts": [[[0, 1, "linear"], [2, 0.5]]] },
        { "of": "material.gone", "parts": [1] }] }] }"#;

fn instance(of: &str, values: &str) -> String {
    format!(r#"{{ "format": "material", "version": 1, "of": "{of}", "values": {{ {values} }} }}"#)
}

const SCRIPT: &str = r#"
    local red = vector.create(1, 0, 0)
    function on_event(name)
        if name == "wear" then entity:set_material("deep", { on = "barrel" }) end
        if name == "bare" then entity:set_material("", { on = "barrel" }) end
        if name == "other" then entity:set_material("deep") end
        if name == "back" then
            entity:set_material()
            entity:set_material(nil, { on = "barrel" })
        end
        if name == "red" then entity:set_material_value("paint", red) end
        if name == "gray" then entity:set_material_value("paint", 0.5, { on = "barrel" }) end
        if name == "slowly" then entity:set_material_value("amount", 0, { seconds = 1 }) end
        if name == "usual" then
            entity:set_material_value("paint")
            entity:set_material_value("paint", nil, { on = "barrel" })
            entity:set_material_value("amount", nil, { seconds = 1 })
        end
        if name == "play" then entity:play_sequence() end
        if name == "wrong" then
            local function try(call, ...) print(select(2, pcall(entity[call], entity, ...))) end
            try("set_material", "gold")
            try("set_material", "deep", { on = "muzzle" })
            try("set_material_value", "size", 1)
            try("set_material_value", "amount", red)
        end
    end
"#;

/// The gun of `paint` in green, and materials that scripts can put on it.
pub fn build(folder: &Folder) -> PathBuf {
    build_as(folder, "model squares material green")
}

fn build_as(folder: &Folder, model: &str) -> PathBuf {
    folder.write("squares.glb", &squares());
    folder.write("art/flat.bsmat", FLAT.as_bytes());
    let green = instance("art/flat.bsmat", r#""paint": [0, 1, 0]"#);
    folder.write("green.bsmat", green.as_bytes());
    let deep = instance("../green.bsmat", r#""amount": 0.25"#);
    folder.write("art/deep.bsmat", deep.as_bytes());
    folder.write("fade.bsseq", FADE.as_bytes());
    let mut assets = write_scripts(folder, &[("gun", SCRIPT)]);
    for (name, path) in [
        ("squares", "squares.glb"),
        ("flat", "art/flat.bsmat"),
        ("green", "green.bsmat"),
        ("deep", "art/deep.bsmat"),
        ("fade", "fade.bsseq"),
    ] {
        assets.push((name.to_owned(), path.to_owned()));
    }
    let body = format!(
        "world\n  gravity 0 -9.81 0\n  remember\nentity 1 \"Gun\"\n  {model}\n  script gun\n  \
         sequence fade\n  role \"Gun\" 1\nentity 9 \"Eye\"\n  position 0 0.4 3\n  camera fov 40 near 0.1 far 100\n"
    );
    folder.level("gun", &pairs(&assets), &body)
}

/// One of the materials of the model or all others, what is there, and its values.
type Worn = (Option<u32>, String, Vec<(String, Vec<f32>)>);

pub fn worn(game: &Game) -> Vec<Worn> {
    let picture = game.picture();
    let gun = picture.models.iter().find(|model| model.entity == 1);
    let of = |dress: &ShownDress| {
        let values = dress.values.iter().map(|value| {
            let numbers = value.numbers[..value.count.into()].to_vec();
            (value.name.to_string(), numbers)
        });
        (dress.part, dress.material.to_owned(), values.collect())
    };
    gun.unwrap().dresses.iter().map(of).collect()
}

fn plain(part: Option<u32>, material: &str) -> Worn {
    (part, material.to_owned(), Vec::new())
}

fn with(part: Option<u32>, material: &str, values: &[(&str, &[f32])]) -> Worn {
    let values = values.iter();
    let values = values.map(|(name, numbers)| ((*name).to_owned(), numbers.to_vec()));
    (part, material.to_owned(), values.collect())
}

fn told(game: &mut Game, what: &str) {
    say(game, what);
    wait(game, 2);
}

#[test]
fn scripts_put_materials_on_a_model_or_a_part_of_it() {
    let folder = Folder::new("materials");
    let mut game = start(&build(&folder));
    wait(&mut game, 2);
    assert_eq!(worn(&game), [plain(None, "green")]);
    told(&mut game, "wear");
    assert_eq!(worn(&game), [plain(None, "green"), plain(Some(1), "deep")]);
    // Its own material again, so the other one is dressed by its number.
    told(&mut game, "bare");
    assert_eq!(worn(&game), [plain(Some(0), "green")]);
    told(&mut game, "other");
    assert_eq!(worn(&game), [plain(Some(0), "deep")]);
    told(&mut game, "back");
    assert_eq!(worn(&game), [plain(None, "green")]);
    told(&mut game, "wrong");
    let lines = printed(&mut game);
    for (line, said) in lines.iter().zip([
        "the level has no material `gold`",
        "model `squares` has no material `muzzle`, only `barrel`, `shell`",
        "`green` has no parameter `size`, only `paint`, `amount`",
        "`green` has a parameter `amount` that takes one number, not 3",
    ]) {
        assert!(line.contains(said), "{line}");
    }
    assert_eq!(lines.len(), 4);
}

#[test]
fn parameters_are_each_things_own_and_can_take_their_time() {
    let folder = Folder::new("materials-values");
    let mut game = start(&build(&folder));
    let red: (&str, &[f32]) = ("paint", &[1.0, 0.0, 0.0, 1.0]);
    told(&mut game, "red");
    assert_eq!(worn(&game), [with(None, "green", &[red])]);
    // One number is a gray, and comes after what is said about all.
    told(&mut game, "gray");
    let gray: (&str, &[f32]) = ("paint", &[0.5, 0.5, 0.5, 1.0]);
    let both = [
        with(None, "green", &[red]),
        with(Some(1), "green", &[red, gray]),
    ];
    assert_eq!(worn(&game), both);
    told(&mut game, "usual");
    wait(&mut game, 62);
    assert_eq!(worn(&game)[0], plain(None, "green"));
    say(&mut game, "slowly");
    wait(&mut game, 31);
    let amount = |game: &Game| worn(game)[0].2[0].1[0];
    let half = amount(&game);
    assert!((half - 0.5).abs() < 0.05, "{half}");
    wait(&mut game, 31);
    assert_eq!(amount(&game), 0.0);
    say(&mut game, "usual");
    wait(&mut game, 31);
    let half = amount(&game);
    assert!((half - 0.5).abs() < 0.05, "{half}");
    wait(&mut game, 31);
    assert_eq!(worn(&game)[0], plain(None, "green"));
}

#[test]
fn a_cutscene_changes_parameters_over_those_of_scripts() {
    let folder = Folder::new("materials-scene");
    let mut game = start(&build(&folder));
    told(&mut game, "slowly");
    wait(&mut game, 60);
    say(&mut game, "play");
    wait(&mut game, 60);
    let last = |game: &Game| worn(game)[0].2.last().unwrap().clone();
    let (name, now) = last(&game);
    assert_eq!(name, "amount");
    assert!((now[0] - 0.75).abs() < 0.03, "{now:?}");
    let log = game.world_mut().take_log();
    let said = "`green` has no parameter `gone`, only `paint`, `amount`";
    assert!(log.iter().any(|(_, line)| line.contains(said)), "{log:?}");
    wait(&mut game, 90);
    // It stays as if a script had said it.
    assert_eq!(last(&game), ("amount".to_owned(), vec![0.5]));
    told(&mut game, "usual");
    wait(&mut game, 62);
    assert_eq!(worn(&game)[0], plain(None, "green"));
}

#[test]
fn saved_games_have_what_things_wear() {
    let folder = Folder::new("materials-saved");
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
    for what in ["wear", "red", "slowly"] {
        told(&mut game, what);
    }
    game.save().unwrap();
    drop(game);
    let mut game = play();
    // The amount takes a second to get there.
    wait(&mut game, 60);
    let values: &[(&str, &[f32])] = &[("amount", &[0.0]), ("paint", &[1.0, 0.0, 0.0, 1.0])];
    let both = [with(None, "green", values), with(Some(1), "deep", values)];
    assert_eq!(worn(&game), both);
}

#[test]
fn a_level_says_what_is_wrong_with_its_materials() {
    let folder = Folder::new("materials-wrong");
    let level = build_as(&folder, "model squares material green on \"muzzle\"");
    let error = |level: &PathBuf| {
        let game = Project::open(level).and_then(|p| Game::new(p, GameOptions::default()));
        game.err().unwrap()
    };
    let said = error(&level);
    let has = "model `squares` has no material `muzzle`, only `barrel`, `shell`";
    assert!(said.contains(has), "{said}");
    let level = build(&folder);
    let write = |path: &str, text: &str| {
        folder.write(path, text.as_bytes());
        game_runtime::world::refresh(&level, true).unwrap();
    };
    write(
        "art/deep.bsmat",
        &instance("../green.bsmat", r#""size": 2"#),
    );
    let said = error(&level);
    let has = "asset `deep` (art/deep.bsmat): what it is made from has no such parameter: `size`";
    assert!(said.contains(has), "{said}");
    write("art/deep.bsmat", &instance("deep.bsmat", ""));
    let said = error(&level);
    assert!(said.contains("it is an instance of itself"), "{said}");
    write("art/deep.bsmat", &instance("gold.bsmat", ""));
    let said = error(&level);
    let has = "it needs `art/gold.bsmat`, which is no asset of the level";
    assert!(said.contains(has), "{said}");
}

/// The colours in the picture are those of the materials.
#[test]
fn the_gpu_draws_what_things_wear() {
    let folder = Folder::new("materials-drawn");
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
        assert_eq!(show.take_notes(), [""; 0]);
        let id = show.wardrobe().id("green").unwrap();
        let state = capture.renderer().graph_state(id);
        assert_eq!(state, Some(GraphState::Ready));
        [width / 2 - 60, width / 2 + 60].map(|x| image.pixel(x, height / 2))
    };
    wait(&mut game, 2);
    let green = |[r, g, b]: [u8; 3]| g > 100 && r < 90 && b < 90;
    let [left, right] = both(&game);
    assert!(green(left) && green(right), "{left:?} {right:?}");
    told(&mut game, "wear");
    let [left, darker] = both(&game);
    assert!(
        green(left) && darker[1] + 40 < right[1],
        "{left:?} {darker:?}"
    );
    told(&mut game, "red");
    let [red, _] = both(&game);
    assert!(red[0] > 100 && red[1] < 90, "{red:?}");
}
