//! One table of commands for everything that can be done to a level.

use std::fs;
use std::path::{Path, PathBuf};

use foundation::quat::Quat;
use game_editor::commands::fields::{self, Files};
use game_editor::commands::{Paths, Step, call, degrees, level_commands, parts, world};
use game_editor::session::Session;
use live_link::level_document::{
    AssetKind, Body, Components, Content, GroundLayer, LevelDocument, Moon, Plant, Shape, ZoneShape,
};
use reflect::command::{Commands, Effect, Loose, Refusal, read, write};
use reflect::desc::Kind;
use reflect::value::Value;

/// An empty project that is gone when the test is over.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let to = std::env::temp_dir().join(format!("forge-commands-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&to);
        fs::create_dir_all(to.join("levels")).unwrap();
        Self(to.canonicalize().unwrap())
    }

    fn with_game(name: &str) -> Self {
        let folder = Self::new(name);
        copy(
            &forge().join("platform/game-script/examples/key_and_door"),
            &folder.0,
        );
        folder
    }

    fn session(&self) -> Session {
        let level = LevelDocument::new("New");
        Session::create(&self.0.join("levels/new.bslevel"), level).unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn forge() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

struct Bench {
    all: Commands<Session>,
    session: Session,
}

impl Bench {
    fn new(session: Session) -> Self {
        let all = level_commands();
        Self { all, session }
    }

    fn try_to(&mut self, name: &str, inputs: impl Into<Loose>) -> Result<Loose, Refusal> {
        call(
            &self.all,
            &mut self.session,
            name,
            &inputs.into(),
            Step::default(),
        )
    }

    #[track_caller]
    fn run(&mut self, name: &str, inputs: impl Into<Loose>) -> Loose {
        match self.try_to(name, inputs) {
            Ok(answer) => answer,
            Err(problem) => panic!("{name}: {problem}"),
        }
    }

    #[track_caller]
    fn made(&mut self, name: &str, inputs: impl Into<Loose>) -> u64 {
        let answer = self.run(name, inputs);
        answer.get("id").and_then(Loose::number).unwrap() as u64
    }

    #[track_caller]
    fn fails(&mut self, name: &str, inputs: impl Into<Loose>, why: &str) {
        let before = self.session.editor.level().clone();
        let steps = self.session.editor.undo_label().map(str::to_owned);
        let problem = match self.try_to(name, inputs) {
            Ok(answer) => panic!("{name} worked: {answer:?}"),
            Err(problem) => problem,
        };
        assert!(problem.why().contains(why), "{problem}");
        assert_eq!(
            *self.session.editor.level(),
            before,
            "{name} has changed something"
        );
        assert_eq!(self.session.editor.undo_label().map(str::to_owned), steps);
    }

    fn parts(&self, id: u64) -> Components {
        self.session.editor.components(id).unwrap().into_owned()
    }
}

fn map<const N: usize>(values: [(&str, Loose); N]) -> Loose {
    values.into()
}

fn list<const N: usize>(values: [f64; N]) -> Loose {
    Loose::List(values.map(Loose::Number).to_vec())
}

const NONE: [(&str, Loose); 0] = [];

#[test]
fn the_table_says_all_that_somebody_has_to_know() {
    let all = level_commands::<Session>();
    let mut count = 0;
    for command in all.iter() {
        count += 1;
        let desc = command.desc();
        assert!(desc.help.ends_with('.'), "{}: {}", desc.name, desc.help);
        assert!(!desc.title.ends_with('.'), "{}", desc.name);
        let words = desc.title.split(' ').all(|word| {
            word.starts_with(|c: char| c.is_uppercase())
                || matches!(word, "on" | "from" | "by" | "to")
        });
        assert!(words, "{}: {}", desc.name, desc.title);
    }
    assert!(count > 50, "{count}");
    // Nobody has to give anything to look at a level.
    for name in [
        "level.read",
        "world.read",
        "object.list",
        "file.list",
        "prefab.list",
    ] {
        assert_eq!(all.get(name).unwrap().desc().effect, Effect::Looks);
        let inputs = &all.get(name).unwrap().desc().inputs;
        read(inputs, &map([])).unwrap();
    }
}

fn levels(folder: &Path, into: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            levels(&path, into);
        } else if path.extension().is_some_and(|ending| ending == "bslevel") {
            into.push(path);
        }
    }
}

/// Files of the example levels, whose models nobody has read here.
struct Known<'a>(Paths<'a>);

impl Files for Known<'_> {
    fn path(&self, asset: &str) -> String {
        self.0.path(asset)
    }

    fn asset(&mut self, kind: Option<AssetKind>, path: &str) -> Result<String, String> {
        // An event of a sound bank is no file.
        self.0.asset(kind, path).or_else(|_| Ok(path.to_owned()))
    }

    fn bounds(&self, _: &str) -> Option<[[f32; 3]; 2]> {
        None
    }
}

/// As a script gets it, and as it comes back from there.
#[track_caller]
fn through_a_script(kind: &Kind, value: Value) -> Value {
    let Kind::Struct(desc) = kind else {
        panic!("{kind:?}");
    };
    let loose = write(kind, &value);
    read(desc, &loose).unwrap_or_else(|why| panic!("{why}\n{loose:?}"))
}

#[test]
fn whatever_a_level_has_can_be_read_and_written_again() {
    let mut files = Vec::new();
    for folder in [
        "domains/game/game-runtime/examples",
        "platform/game-script/examples",
        "host/studio/templates",
    ] {
        levels(&forge().join(folder), &mut files);
    }
    assert!(files.len() >= 9, "{files:?}");
    let mut count = 0;
    for file in files {
        let level = LevelDocument::load_from_path(&file).unwrap();
        let own = level
            .entities
            .values()
            .filter_map(|entity| match &entity.content {
                Content::Own(parts) => Some(&**parts),
                Content::Instance(_) => None,
            });
        let inside = level
            .prefabs
            .values()
            .flat_map(|prefab| prefab.nodes.values());
        for before in own.chain(inside.map(|node| &*node.components)) {
            let change =
                fields::compare(&Components::default(), before, &Paths(&level), parts::parts);
            let change = through_a_script(&parts::kind(), change);
            let mut after = Components::default();
            let mut files = Known(Paths(&level));
            fields::write(&mut after, change, &mut files, parts::parts).unwrap();
            assert_eq!(after, *before, "{}", file.display());
            count += 1;
        }
        let mut world_after = Default::default();
        let mut files = Known(Paths(&level));
        let change = fields::compare(&world_after, &level.world, &Paths(&level), world::world);
        let change = through_a_script(&world::kind(), change);
        fields::write(&mut world_after, change, &mut files, world::world).unwrap();
        assert_eq!(world_after, level.world, "{}", file.display());
        if let Some(ground) = &level.terrain {
            for before in &ground.layers {
                let mut after = GroundLayer::new(before.name.clone());
                let change = fields::compare(&after, before, &Paths(&level), world::layer);
                let change = through_a_script(&world::layer_kind(), change);
                fields::write(&mut after, change, &mut files, world::layer).unwrap();
                assert_eq!(after, *before);
            }
            for before in &ground.plants {
                let mut after = Plant::blades(before.name.clone());
                let change = fields::compare(&after, before, &Paths(&level), world::plant);
                let change = through_a_script(&world::plant_kind(), change);
                fields::write(&mut after, change, &mut files, world::plant).unwrap();
                assert_eq!(after, *before);
            }
        }
    }
    assert!(count > 350, "{count}");
}

#[test]
fn an_object_is_made_changed_and_taken_away() {
    let folder = Folder::new("objects");
    let mut bench = Bench::new(folder.session());
    let before = bench.session.editor.level().clone();
    let wall = bench.made(
        "object.create",
        [
            ("name", "Wall".into()),
            ("at", list([1.0, 1.5, -2.0])),
            ("turn", list([0.0, 90.0, 0.0])),
            ("collider", map([("size", list([4.0, 3.0, 0.5]))])),
        ],
    );
    let editor = &bench.session.editor;
    assert_eq!(editor.name(wall), Some("Wall"));
    assert_eq!(editor.undo_label(), Some("Create Object"));
    let collider = bench.parts(wall).collider.unwrap();
    assert_eq!(collider.body, Body::Static);
    let Shape::Box(size) = collider.shape else {
        panic!("{:?}", collider.shape);
    };
    assert_eq!(size, [4.0, 3.0, 0.5]);

    // A group and copies are chosen afterwards, whatever was chosen before.
    let ids = Loose::List(vec![(wall as f64).into()]);
    bench.run("object.choose", [("ids", Loose::List(Vec::new()))]);
    let copy = bench.run("object.duplicate", [("ids", ids.clone())]);
    let copy = copy.get("ids").unwrap().list().unwrap()[0]
        .number()
        .unwrap();
    assert_eq!(
        bench.session.editor.selection().first(),
        Some(&(copy as u64))
    );
    let group = bench.made("object.group", [("ids", ids)]);
    assert_eq!(bench.session.editor.selection().first(), Some(&group));
    bench.run("level.undo", [("steps", 2.0.into())]);
    bench.run(
        "object.choose",
        [("ids", Loose::List(vec![(wall as f64).into()]))],
    );

    // What is not named stays.
    bench.run(
        "object.change",
        [("collider", map([("friction", 0.9.into())]))],
    );
    let collider = bench.parts(wall).collider.unwrap();
    assert_eq!(collider.friction, 0.9);
    assert_eq!(collider.shape, Shape::Box([4.0, 3.0, 0.5]));
    bench.run(
        "object.change",
        [
            ("collider", false.into()),
            ("light", map([("intensity", 8.0.into())])),
        ],
    );
    let parts = bench.parts(wall);
    assert_eq!(parts.collider, None);
    assert_eq!(parts.light.unwrap().intensity, 8.0);

    let about = bench.run("object.read", NONE);
    assert_eq!(about.get("name"), Some(&"Wall".into()));
    assert_eq!(about.get("turn"), Some(&list([0.0, 90.0, 0.0])));
    assert_eq!(about.get("collider"), None);
    assert_eq!(
        about.get("light").unwrap().get("intensity"),
        Some(&8.0.into())
    );

    // Every command was one step.
    for label in ["Change Object", "Change Object", "Create Object"] {
        assert_eq!(bench.session.editor.undo_label(), Some(label));
        bench.run("level.undo", NONE);
    }
    assert_eq!(*bench.session.editor.level(), before);
    bench.fails("level.undo", NONE, "nothing to undo");
}

#[test]
fn lenses_and_the_finish_of_pictures_are_set() {
    let folder = Folder::new("finish");
    let table = "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
    fs::write(folder.0.join("warm.cube"), table).unwrap();
    let mut bench = Bench::new(folder.session());
    let finish = map([("grain", 0.3.into()), ("dark", list([1.2, 1.0, 0.9]))]);
    let world = [("finish", finish), ("color_table", "warm.cube".into())];
    bench.run("world.change", world);
    let world = &bench.session.editor.level().world;
    assert_eq!(
        (world.finish.grain, world.finish.dark),
        (0.3, [1.2, 1.0, 0.9])
    );
    let read = bench.run("world.read", Loose::None);
    assert_eq!(read.get("color_table"), Some(&"warm.cube".into()));

    let lens = [("focus", 4.0), ("stop", 1.4), ("blades", 6.0)];
    let lens = map(lens.map(|(name, value)| (name, value.into())));
    let inside = map([("warmth", 0.5.into())]);
    let zone = [
        ("shape", "sphere".into()),
        ("radius", 5.0.into()),
        ("priority", 2.0.into()),
        ("finish", inside),
    ];
    let parts = [("camera", lens), ("finish", map(zone))];
    let id = bench.made("object.create", parts);
    let camera = bench.parts(id).camera.unwrap();
    let lens = (camera.focus, camera.stop, camera.blades);
    assert_eq!(lens, (Some(4.0), 1.4, 6));
    let zone = bench.parts(id).finish.unwrap();
    assert_eq!(zone.shape, ZoneShape::Sphere { radius: 5.0 });
    assert_eq!((zone.priority, zone.finish.warmth), (2, 0.5));

    // One that is added begins as the level is.
    let other = bench.made("object.create", Loose::None);
    bench.run("object.add_part", [("part", "finish".into())]);
    assert_eq!(bench.parts(other).finish.unwrap().finish.grain, 0.3);
    let sharp = map([("focus", false.into())]);
    let ids = Loose::List(vec![(id as f64).into()]);
    bench.run("object.change", [("ids", ids), ("camera", sharp)]);
    assert_eq!(bench.parts(id).camera.unwrap().focus, None);
    let dark = map([("grain", 2.0.into())]);
    bench.fails("world.change", [("finish", dark)], "grain");
}

#[test]
fn a_level_gets_another_moon_and_ice_by_a_command() {
    let folder = Folder::new("moon");
    let mut bench = Bench::new(folder.session());
    fn sky<const N: usize>(moon: [(&str, Loose); N]) -> [(&'static str, Loose); 1] {
        [("sky", map([("air", map([("moon", map(moon))]))]))]
    }
    let moon = |bench: &Bench| bench.session.editor.level().world.sky.air.unwrap().moon;
    bench.run("world.change", sky([("day", 7.5.into())]));
    assert_eq!(
        moon(&bench),
        Moon {
            day: 7.5,
            ..Moon::default()
        }
    );
    let own = [
        ("from", list([0.0, 1.0, 1.0])),
        ("light", 3.0.into()),
        ("full", true.into()),
    ];
    bench.run("world.change", sky(own));
    let now = moon(&bench);
    assert_eq!(
        (now.day, now.light, now.from, now.full),
        (7.5, 3.0, Some([0.0, 1.0, 1.0]), true)
    );
    bench.run("world.change", sky([("from", false.into())]));
    assert_eq!(moon(&bench).from, None);
    bench.fails("world.change", sky([("day", 31.0.into())]), "day");
    let nowhere = sky([("from", list([0.0; 3]))]);
    bench.fails("world.change", nowhere, "moon direction");
    let ice = |share: f64| [("sky", map([("air", map([("ice", share.into())]))]))];
    bench.run("world.change", ice(0.5));
    let air = bench.session.editor.level().world.sky.air.unwrap();
    assert_eq!((air.ice, air.moon.day), (0.5, 7.5));
    bench.fails("world.change", ice(1.5), "ice");
}

#[test]
fn an_object_is_hidden_from_the_start() {
    let folder = Folder::new("hidden");
    let mut bench = Bench::new(folder.session());
    let ghost = bench.made("object.create", [("hidden", true.into())]);
    let plain = bench.made("object.create", Loose::None);
    assert!(bench.parts(ghost).hidden && !bench.parts(plain).hidden);
    let mut hidden = |id: u64| {
        let look = bench.run("object.read", [("id", (id as f64).into())]);
        look.get("hidden").cloned()
    };
    // Only what there is to say is said.
    assert_eq!(hidden(ghost), Some(true.into()));
    assert!(matches!(hidden(plain), None | Some(Loose::None)));
    let seen = [("ids", list([ghost as f64])), ("hidden", false.into())];
    bench.run("object.change", seen);
    assert!(!bench.parts(ghost).hidden);
}

#[test]
fn a_command_that_fails_says_why_and_changes_nothing() {
    let folder = Folder::new("fails");
    let mut bench = Bench::new(folder.session());
    bench.fails(
        "object.change",
        [("light", true.into())],
        "nothing is chosen",
    );
    bench.fails(
        "object.create",
        [("lihgt", true.into())],
        "Did you mean `light`",
    );
    bench.fails(
        "object.create",
        [("light", map([("intensity", (-1.0).into())]))],
        "intensity",
    );
    bench.fails("object.remove", [("ids", list([7.0]))], "no object 7");
    bench.fails(
        "object.create",
        [("model", map([("file", "../../secret.glb".into())]))],
        "",
    );
    bench.fails(
        "object.create",
        [("model", map([("file", "/etc/passwd".into())]))],
        "does not end with",
    );
    bench.fails("file.add", [("path", "../outside.glb".into())], "");
    bench.fails(
        "level.save_as",
        [("path", "../../outside.bslevel".into())],
        "",
    );
    bench.fails("ground.add_layer", NONE, "no ground");
    bench.fails("object.make", NONE, "object.");
    // The good half goes with the bad one.
    let one = bench.made("object.create", NONE);
    let ids = Loose::List(vec![(one as f64).into(), 99.0.into()]);
    bench.fails(
        "object.place",
        [("ids", ids), ("by", list([1.0, 0.0, 0.0]))],
        "no object 99",
    );
}

#[test]
fn everything_that_a_part_can_be_added_with_works() {
    let folder = Folder::with_game("parts");
    let mut bench = Bench::new(folder.session());
    bench.made("object.create", [("path", true.into())]);
    let words = [
        "collider",
        "falling",
        "breakable",
        "light",
        "reverb",
        "camera",
        "finish",
        "spawn",
        "walker",
        "senses",
        "nav_link",
        "nav_volume",
        "path",
        "rides",
        "water",
        "vehicle",
    ];
    for word in words {
        let id = bench.made("object.from_file", [("path", "models/door.glb".into())]);
        bench.run("object.add_part", [("part", word.into())]);
        let listed = bench.run("object.list", [("part", word.into())]);
        let ids = listed.get("objects").and_then(Loose::list).unwrap();
        let there = ids
            .iter()
            .any(|object| object.get("id") == Some(&(id as f64).into()));
        assert!(there, "{word}: {listed:?}");
        // All of it can be written in the words that it is read in.
        let level = bench.session.editor.level();
        let before = bench.parts(id);
        let all = fields::read(&before, &Paths(level), parts::parts);
        let mut after = Components::default();
        let mut files = Known(Paths(level));
        fields::write(
            &mut after,
            through_a_script(&parts::kind(), all),
            &mut files,
            parts::parts,
        )
        .unwrap();
        assert_eq!(after, before, "{word}");
    }
}

#[test]
fn a_level_is_made_from_nothing_and_opened_again() {
    let folder = Folder::with_game("whole");
    let mut bench = Bench::new(folder.session());
    bench.run("level.rename", [("name", "Meadow".into())]);
    bench.run("ground.create", [("size", 120.0.into())]);
    // Heights for all of these can be given at once, also while it is flat.
    let points = bench.run("ground.read", NONE);
    let points = points.get("points").and_then(Loose::number).unwrap();
    let flat = vec![Loose::Number(0.0); (points * points) as usize];
    bench.run("ground.set_heights", [("heights", Loose::List(flat))]);
    bench.run("level.undo", NONE);
    let shape = [
        ("tool", "raise".into()),
        (
            "through",
            Loose::List(vec![list([20.0, 0.0]), list([30.0, 10.0])]),
        ),
        ("radius", 12.0.into()),
        ("seconds", 2.0.into()),
    ];
    bench.run("ground.shape", shape);
    let heights = bench.run(
        "ground.height",
        [(
            "at",
            Loose::List(vec![list([25.0, 5.0]), list([-40.0, 0.0])]),
        )],
    );
    let heights = heights
        .get("heights")
        .and_then(Loose::list)
        .unwrap()
        .to_vec();
    assert!(heights[0].number().unwrap() > 1.0, "{heights:?}");
    assert_eq!(heights[1].number(), Some(0.0));
    for (name, color) in [("Grass", [0.1, 0.3, 0.05]), ("Rock", [0.3, 0.3, 0.3])] {
        bench.run(
            "ground.add_layer",
            [("name", name.into()), ("color", list(color))],
        );
    }
    let steep = [("layer", "Rock".into()), ("slope", list([10.0, 90.0]))];
    bench.run("ground.paint_by_shape", steep);
    assert!(bench.session.editor.ground_shares([32.0, 0.0])[1] > 0.5);
    bench.run("plant.add", [("on", "Grass".into())]);
    bench.fails("plant.change", [("plant", "Moss".into())], "only Plant1");
    let wears = [
        ("plant", "Plant1".into()),
        ("material", "moss.bsmat".into()),
    ];
    bench.fails(
        "plant.change",
        wears,
        "materials in the file of their model",
    );
    bench.run(
        "plant.change",
        [("plant", "Plant1".into()), ("name", "Blades".into())],
    );
    let place = |radius: f64, plant: &str| {
        let at = ("at", list([4.0, -8.0]));
        map([at, ("radius", radius.into()), ("plant", plant.into())])
    };
    let two = Loose::List(vec![place(3.0, "Blades"), place(5.0, "Blades")]);
    bench.run("plant.clear", [("places", two)]);
    let one = || Loose::List(vec![place(2.5, "Blades")]);
    bench.run("plant.clear", [("places", one()), ("replace", true.into())]);
    let read = bench.run("ground.read", NONE);
    assert_eq!(read.get("clearings").and_then(Loose::number), Some(1.0));
    let moss = Loose::List(vec![place(1.0, "Moss")]);
    bench.fails("plant.clear", [("places", moss)], "only Blades");
    // All of it can go, and comes back with one step.
    bench.run("ground.remove", NONE);
    assert!(bench.session.editor.level().terrain.is_none());
    bench.run("level.undo", NONE);
    let ground = bench.session.editor.level().terrain.as_ref().unwrap();
    assert_eq!(ground.clearings[0].radius, 2.5);
    bench.run(
        "world.change",
        [
            ("fog", true.into()),
            ("sun", map([("intensity", 3.0.into())])),
        ],
    );
    let road = [
        ("kind", "road".into()),
        ("on_ground", true.into()),
        (
            "through",
            Loose::List(vec![
                list([-40.0, 0.0, 0.0]),
                list([0.0, 0.0, 0.0]),
                list([20.0, 0.0, 0.0]),
            ]),
        ),
    ];
    let road = bench.run("path.create", road);
    assert_eq!(road.get("points"), Some(&3.0.into()));
    let door = bench.made("object.from_file", [("path", "models/door.glb".into())]);
    bench.run("object.add_part", [("part", "collider".into())]);
    bench.run("prefab.make", [("name", "Door".into())]);
    bench.run(
        "prefab.place",
        [("name", "Door".into()), ("at", list([5.0, 0.0, 0.0]))],
    );
    let ids = Loose::List(vec![(door as f64).into()]);
    bench.run("object.remove", [("ids", ids)]);
    assert_eq!(
        bench.run("level.check", NONE).get("problems"),
        Some(&Loose::List(vec![]))
    );
    bench.run("level.save", NONE);

    let again = LevelDocument::load_from_path(&folder.0.join("levels/new.bslevel")).unwrap();
    assert_eq!(again, *bench.session.editor.level());
    assert_eq!(again.name, "Meadow");
    assert_eq!(again.prefabs.len(), 1);
    assert_eq!(again.terrain.unwrap().plants[0].name, "Blades");
    let about = bench.run("level.read", NONE);
    assert_eq!(about.get("path"), Some(&"levels/new.bslevel".into()));
    assert_eq!(about.get("unsaved"), Some(&false.into()));
}

/// Objects that nothing depends on are checked alone. Every other change checks the whole level.
#[test]
fn a_change_is_checked_as_well_as_the_whole_level() {
    let folder = Folder::new("checked");
    let mut bench = Bench::new(folder.session());
    let sphere = map([("shape", "sphere".into()), ("body", "dynamic".into())]);
    let car = bench.made("object.create", [("collider", sphere.clone())]);
    let wheel = bench.made("object.create", [("parent", (car as f64).into())]);
    let one = |id: u64| Loose::List(vec![(id as f64).into()]);
    bench.run(
        "object.add_part",
        [("ids", one(car)), ("part", "vehicle".into())],
    );
    bench.run(
        "object.change",
        [("ids", one(wheel)), ("wheel", true.into())],
    );
    // The wheel stays valid only as long as the object above it drives.
    let gone = [("ids", one(car)), ("vehicle", false.into())];
    bench.fails("object.change", gone, "wheel");
    bench.fails("object.create", [("wheel", true.into())], "wheel");
    bench.fails("object.create", [("parent", 99.0.into())], "99");
    let looped = [("ids", one(car)), ("parent", (wheel as f64).into())];
    bench.fails("object.set_parent", looped, "");
    let unknown = [("ids", one(car)), ("layer", "night".into())];
    bench.fails("object.change", unknown, "night");
    bench.session.editor.level().validate().unwrap();
}

/// A broom that leans on a wall to its side: around x and z is about the same then.
#[test]
fn what_leans_and_stands_sideways_is_told_in_the_angles_people_wrote() {
    for x in [-14.0_f32, 0.0, 17.0, 90.0, -120.5] {
        for y in [90.0_f32, -90.0] {
            let [a, b] = [x, y].map(f32::to_radians);
            let told = degrees(Quat::from_euler_xyz(a, b, 0.0));
            assert_eq!(told, [x.into(), y.into(), 0.0]);
        }
    }
}
