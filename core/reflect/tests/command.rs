//! The table of commands: what goes in is checked before anything runs, and errors say what to do.

use reflect::command::{
    Command, Commands, Effect, Loose, Nothing, Refusal, choice_name, read, write,
};
use reflect::desc::{Kind, Reflect};
use reflect::reflect;

reflect! {
    enum Shape { Box, PointedStone }
}

reflect! {
    #[reflect(version = 1)]
    struct Glow {
        #[reflect(min = 0.0)]
        strength: Option<f64>,
        #[reflect(help = "Leave it out for a glow without an end.")]
        reach: Option<Option<f64>>
    }
}

reflect! {
    #[reflect(version = 2)]
    struct Make {
        #[reflect(help = "What it is called.")]
        name: String,
        #[reflect(min = -10.0, max = 10.0, unit = "m")]
        at: Option<[f64; 3]>,
        #[reflect(default = Shape::Box)]
        shape: Shape,
        #[reflect(default = 1, min = 1.0, max = 5.0, since = 2, renamed_from = "number")]
        count: u64,
        glow: Option<Option<Glow>>,
        #[reflect(default = vec![])]
        tags: Vec<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    struct Made { ids: Vec<u64>, note: Option<String> }
}

#[derive(Default)]
struct World {
    made: Vec<Make>,
    locked: bool,
}

fn table() -> Commands<World> {
    let mut all = Commands::default();
    let make = |world: &mut World, make: Make| {
        if make.name == "nobody" {
            return Err("nobody cannot be made".to_owned());
        }
        let first = world.made.len() as u64;
        let ids = (first..first + make.count).collect();
        world.made.push(make);
        Ok(Made { ids, note: None })
    };
    all.add(
        Command::new(
            "thing.make@2",
            "Make",
            "Makes things.",
            Effect::Changes,
            make,
        )
        .when(|world| {
            if world.locked {
                Err("the world is locked".into())
            } else {
                Ok(())
            }
        }),
    );
    all.add(Command::new(
        "thing.count",
        "Count",
        "Counts.",
        Effect::Looks,
        |world: &mut World, _: Nothing| {
            Ok(Made {
                ids: vec![world.made.len() as u64],
                note: Some("so many".into()),
            })
        },
    ));
    all
}

fn given<const N: usize>(values: [(&str, Loose); N]) -> Loose {
    values.into()
}

fn why(inputs: Loose) -> String {
    let refused = table().run(&mut World::default(), "thing.make", &inputs);
    match refused.expect_err("these inputs should be refused") {
        Refusal::Inputs(why) => why,
        other => panic!("refused for another reason: {other:?}"),
    }
}

#[test]
fn inputs_that_are_left_out_have_their_usual_value() {
    let mut world = World::default();
    let made = table().run(&mut world, "thing.make", &given([("name", "stone".into())]));
    assert_eq!(made, Ok(given([("ids", [0.0].into())])));
    let stone = &world.made[0];
    assert_eq!((stone.shape, stone.count, stone.at), (Shape::Box, 1, None));
    assert_eq!(stone.glow, None);
}

#[test]
fn everything_arrives_as_it_was_written() {
    let mut world = World::default();
    let inputs = given([
        ("name", "stone".into()),
        ("at", [1.0, -2.5, 10.0].into()),
        ("shape", "pointed_stone".into()),
        ("count", 3.0.into()),
        (
            "glow",
            given([("strength", 2.0.into()), ("reach", false.into())]),
        ),
        ("tags", Loose::List(vec!["old".into()])),
    ]);
    let made = table()
        .run(&mut world, "thing.make@2", &inputs)
        .expect("made");
    assert_eq!(made.get("ids"), Some(&[0.0, 1.0, 2.0].into()));
    let stone = &world.made[0];
    assert_eq!(stone.at, Some([1.0, -2.5, 10.0]));
    assert_eq!(stone.shape, Shape::PointedStone);
    let glow = Glow {
        strength: Some(2.0),
        reach: Some(None),
    };
    assert_eq!(stone.glow, Some(Some(glow)));

    // And it can be written out again without a difference.
    let desc = Make::desc();
    let value = read(&desc, &inputs).expect("read");
    assert_eq!(write(&Kind::Struct(Box::new(desc)), &value), inputs);
}

#[test]
fn false_takes_away_and_nothing_leaves_alone() {
    let mut world = World::default();
    let all = table();
    for glow in [Loose::Bool(false), Loose::None] {
        let inputs = given([("name", "stone".into()), ("glow", glow)]);
        all.run(&mut world, "thing.make", &inputs).expect("made");
    }
    assert_eq!(world.made[0].glow, Some(None));
    assert_eq!(world.made[1].glow, None);
}

#[test]
fn wrong_inputs_say_where_and_what_would_be_right() {
    let name = || ("name", Loose::from("stone"));
    for (inputs, expected) in [
        (given([]), "thing.make: `name` is missing"),
        (
            given([name(), ("shap", "box".into())]),
            "thing.make: there is no `shap`. Did you mean `shape`?",
        ),
        (
            given([("name", 3.0.into())]),
            "thing.make: `name` should be a text and not a number",
        ),
        (
            given([name(), ("at", [1.0, 2.0].into())]),
            "thing.make: `at` has 2 values, but should have 3",
        ),
        (
            given([name(), ("at", [1.0, 20.0, 0.0].into())]),
            "thing.make: `at[2]` is 20, but goes from -10 to 10",
        ),
        (
            given([name(), ("count", 1.5.into())]),
            "thing.make: `count` is 1.5, but should be a whole number",
        ),
        (
            given([name(), ("shape", "ball".into())]),
            "thing.make: `shape` is not `ball`; it can be `box` or `pointed_stone`",
        ),
        (
            given([name(), ("glow", given([("strength", (-1.0).into())]))]),
            "thing.make: `glow.strength` is -1, but is at least 0",
        ),
        (
            given([name(), ("at", [f64::NAN, 0.0, 0.0].into())]),
            "thing.make: `at[1]` is not a number that can be used",
        ),
    ] {
        assert_eq!(why(inputs), expected);
    }
}

#[test]
fn an_input_can_still_be_called_what_it_was_called_before() {
    let mut world = World::default();
    let inputs = given([("name", "stone".into()), ("number", 2.0.into())]);
    table()
        .run(&mut world, "thing.make", &inputs)
        .expect("made");
    assert_eq!(world.made[0].count, 2);
}

#[test]
fn a_command_that_cannot_be_used_now_says_why() {
    let all = table();
    let mut world = World {
        locked: true,
        ..World::default()
    };
    let inputs = given([("name", "stone".into())]);
    let refused = all.run(&mut world, "thing.make", &inputs);
    assert_eq!(refused, Err(Refusal::NotNow("the world is locked".into())));
    world.locked = false;
    let refused = all.run(
        &mut world,
        "thing.make",
        &given([("name", "nobody".into())]),
    );
    assert_eq!(
        refused,
        Err(Refusal::Failed("nobody cannot be made".into()))
    );
    assert!(world.made.is_empty());
}

#[test]
fn names_have_a_version_that_callers_can_insist_on() {
    let mut all = table();
    let mut world = World::default();
    let unknown = |refused: Result<Loose, Refusal>| match refused {
        Err(Refusal::Unknown(why)) => why,
        other => panic!("{other:?}"),
    };
    let none = Loose::None;
    assert_eq!(
        unknown(all.run(&mut world, "thing.mak", &none)),
        "there is no command `thing.mak`. Did you mean `thing.make`?"
    );
    assert_eq!(
        unknown(all.run(&mut world, "thing.make@1", &none)),
        "`thing.make` is not there in version 1; the newest is 2"
    );
    // The old one can stay next to the new one, and the list only has the new one.
    all.add(Command::new(
        "thing.make",
        "Make",
        "Makes one.",
        Effect::Changes,
        |_: &mut World, _: Nothing| {
            Ok(Made {
                ids: vec![],
                note: Some("the old way".into()),
            })
        },
    ));
    let old = all
        .run(&mut world, "thing.make@1", &none)
        .expect("the old one");
    assert_eq!(old.get("note").and_then(Loose::text), Some("the old way"));
    let names: Vec<_> = all
        .iter()
        .map(|command| command.desc().full_name())
        .collect();
    assert_eq!(names, ["thing.count@1", "thing.make@2"]);
}

#[test]
#[should_panic(expected = "two commands are called `thing.count@1`")]
fn two_commands_cannot_have_one_name() {
    let mut all = table();
    all.add(Command::new(
        "thing.count",
        "Count",
        "Again.",
        Effect::Looks,
        |_: &mut World, _: Nothing| Ok(Nothing {}),
    ));
}

#[test]
#[should_panic(expected = "a script cannot write the name `thing.do@1`")]
fn a_command_has_a_name_that_scripts_can_write() {
    let mut all = table();
    all.add(Command::new(
        "thing.do",
        "Do",
        "`do` is a word of Luau.",
        Effect::Looks,
        |_: &mut World, _: Nothing| Ok(Nothing {}),
    ));
}

#[test]
fn choices_are_written_small() {
    assert_eq!(choice_name("PointedStone"), "pointed_stone");
    assert_eq!(choice_name("box"), "box");
}
