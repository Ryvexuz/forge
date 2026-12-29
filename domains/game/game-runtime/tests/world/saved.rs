//! A game that was saved and opened again goes on exactly like one that was not.

use std::path::Path;

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, Project, Saves};
use game_script::{CarryHost as _, GameHost as _, LimpHost as _, ScriptValue};

use crate::graphs::{self, climbing, walking_ahead};
use crate::limp::{FLOOR, tell, worker, worker_model};
use crate::support::{Folder, step, wait};
use crate::{balance, decals, net, paint};

fn open(folder: &Folder, level: &Path) -> Game {
    let options = GameOptions {
        saves: Saves::open(&folder.0.join("data"), "one").unwrap(),
        ..GameOptions::default()
    };
    Game::new(Project::open(level).unwrap(), options).unwrap()
}

/// The game after `before`, and the same one from the saved game.
fn twins(folder: &Folder, level: &Path, before: impl FnOnce(&mut Game)) -> [Game; 2] {
    let mut game = open(folder, level);
    before(&mut game);
    game.save().unwrap();
    let again = open(folder, level);
    [game, again]
}

#[test]
fn a_colour_goes_on_to_where_it_was_going() {
    let folder = Folder::new("saved-colour");
    let level = paint::build(&folder);
    let mut both = twins(&folder, &level, |game| {
        wait(game, 5);
        tell(game, "Gun", "slowly");
        wait(game, 20);
    });
    for at in 0..60 {
        both.iter_mut().for_each(step);
        let [one, two] = both.each_ref().map(paint::heat);
        assert!((one - two).abs() < 1e-4, "step {at}: {one} and {two}");
        assert!(at > 10 || (1.0..3.0).contains(&two), "step {at}: {two}");
    }
    assert_eq!(both.each_ref().map(paint::heat), [4.0; 2]);
}

#[test]
fn the_evening_goes_on() {
    let folder = Folder::new("saved-evening");
    let day = "function on_event(name)
        if name == 'evening' then world.daylight({ from = vector.create(-1, 0.1, 0), sky = 0.2, stars = 1, ice = 0.5,
            moon = 3, moonlight = 2, moon_from = vector.create(0, 1, 1) }, 2)
        else world.daylight() end
    end";
    folder.write("day.luau", day.as_bytes());
    let body = "world\n  remember\n  sky-ambient 0.6\n  sky-air 1\n  sun 0 -1 0 intensity 4\n\
                entity 1 \"Day\"\n  script day\n";
    let level = folder.level("evening", &[("day", "day.luau")], body);
    let light = |game: &Game| {
        let picture = game.picture();
        (picture.sky, picture.sun)
    };
    // On its way, and long after it.
    for steps in [40, 200] {
        let mut both = twins(&folder, &level, |game| {
            wait(game, 5);
            tell(game, "Day", "evening");
            wait(game, steps);
        });
        let begin = light(&both[1]);
        assert_ne!(begin.1.unwrap().direction, [0.0, -1.0, 0.0]);
        for at in 0..100 {
            let [one, two] = both.each_ref().map(light);
            assert_eq!(one, two, "step {at} after {steps}");
            both.iter_mut().for_each(step);
        }
        assert!(light(&both[1]).1.unwrap().direction[0] > 0.99);
        // Back to how the level has it.
        both.iter_mut()
            .for_each(|game| tell(game, "Day", "morning"));
        both.iter_mut().for_each(|game| wait(game, 3));
        assert_eq!(light(&both[1]).1.unwrap().direction, [0.0, -1.0, 0.0]);
        // The next pair begins without a saved game.
        std::fs::remove_dir_all(folder.0.join("data")).unwrap();
    }
}

const MARKS: &str = r#"
local kept = persist({ sign = 0 })
function on_event(name)
    local at = entity.position + vector.create(0, 0, 0.5)
    if name == "shot" then
        decals.place("hole", { at = at, on = entity, tint = vector.create(1, 0.5, 0) })
    elseif name == "sign" then
        kept.sign = decals.place("sign", { at = at, normal = vector.create(0, 0, 1), on = entity })
        decals.place("sign", { at = vector.create(7, 0, 0) })
    elseif name == "remove" then decals.remove(kept.sign)
    end
end
"#;

#[test]
fn marks_are_where_they_were_and_fade_when_they_would_have() {
    let folder = Folder::new("saved-marks");
    decals::files(&folder);
    folder.write("marks.luau", MARKS.as_bytes());
    let mut assets = decals::FILES.to_vec();
    assets.push(("marks", "marks.luau"));
    let body = "world\n  gravity 0 -9.81 0\n  remember\n\
        entity 1 \"Barrel\"\n  position 0 9 0\n  collider box 1 1 1 dynamic 10\n  script marks\n";
    let level = folder.level("marks", &assets, body);
    let mut both = twins(&folder, &level, |game| {
        wait(game, 2);
        tell(game, "Barrel", "sign");
        // The first has to make room for the last.
        for _ in 0..4 {
            tell(game, "Barrel", "shot");
            wait(game, 5);
        }
    });
    let marks = |game: &Game| -> Vec<(Transform, [f32; 4], [f32; 4])> {
        let picture = game.picture();
        let marks = picture.decals.iter();
        marks.map(|m| (m.place, m.part, m.tint)).collect()
    };
    let same = |both: &[Game; 2]| {
        let [one, two] = both.each_ref().map(marks);
        assert_eq!(one.len(), two.len());
        for (one, two) in one.iter().zip(&two) {
            let apart = (one.0.translation - two.0.translation).length();
            assert!(apart < 1e-3, "{one:?} and {two:?}");
            assert!((one.0.rotation.dot(two.0.rotation)).abs() > 0.9999);
            assert_eq!((one.0.scale, one.1), (two.0.scale, two.1));
            let faded = (one.2[3] - two.2[3]).abs();
            assert!(faded < 1e-4, "{one:?} and {two:?}");
        }
        one.len()
    };
    // Between two steps things are drawn on their way from where they were in the last one, and
    // that no saved game has.
    both.iter_mut().for_each(step);
    assert_eq!(same(&both), 6);
    for _ in 0..99 {
        both.iter_mut().for_each(step);
        same(&both);
    }
    assert_eq!(same(&both), 2, "the holes are gone and the signs are not");
    // The script still knows its own.
    both.iter_mut()
        .for_each(|game| tell(game, "Barrel", "remove"));
    for _ in 0..60 {
        both.iter_mut().for_each(step);
        same(&both);
    }
    assert_eq!(same(&both), 1);
}

const CLIMBS: &str = r#"
local ledge = vector.create(-1.5, 1.7, 0.4)
function on_event()
    entity:animate("speed", 1)
    entity:warp("ledge", ledge, 120)
end
function fixed_update()
    local way, turn = entity:animation_motion()
    if entity:animation_state("body") == "go" and entity:get("away") > 0.0005 then
        entity.velocity = way
        entity.rotation += vector.create(0, turn / 60, 0)
        entity:set("away", vector.magnitude(entity.position - ledge))
    end
end
"#;

#[test]
fn a_climb_ends_on_the_ledge() {
    let folder = Folder::new("saved-climb");
    let scripts = [("climbs", CLIMBS)];
    graphs::files(&folder, &climbing(), &walking_ahead(), &scripts);
    let body = format!(
        "world\n  gravity 0 -9.81 0\n  remember\n{}entity 1 \"Hero\"\n  position 0 0.92 0\n  \
         rotation 0 0.70710677 0 0.70710677\n  model figure graph moves\n  \
         collider capsule 0.4 1.8 character 70\n  script climbs\n  property away number 1\n",
        net::FLOOR
    );
    let assets = [graphs::MODEL, graphs::MOVES, ("climbs", "climbs.luau")];
    let level = folder.level("climbs", &assets, &body);
    let mut both = twins(&folder, &level, |game| {
        wait(game, 30);
        tell(game, "Hero", "climb");
        wait(game, 20);
    });
    let at = |game: &Game| game.world().transform(1).unwrap();
    let middle = at(&both[0]).translation;
    let away = |game: &Game| match game.world().property(1, "away") {
        Some(ScriptValue::Number(away)) => away,
        other => panic!("{other:?}"),
    };
    let mut number = 0;
    while away(&both[0]) > 0.0005 {
        number += 1;
        assert!(number < 30, "{:?}", at(&both[0]));
        both.iter_mut().for_each(step);
        let [one, two] = both.each_ref().map(at);
        let apart = (one.translation - two.translation).length();
        assert!(apart < 2e-3, "step {number}: {one:?} and {two:?}");
        assert!(one.rotation.dot(two.rotation).abs() > 0.99999);
    }
    assert!(number > 5, "it was as good as there: {number}");
    let end = at(&both[1]).translation;
    let ledge = Vec3::new(-1.5, 1.7, 0.4);
    assert!((middle - ledge).length() > 0.3, "it was not there yet");
    assert!((end - ledge).length() < 0.01, "{end:?}");
}

#[test]
fn whoever_was_pushed_goes_on_keeping_their_balance() {
    let folder = Folder::new("saved-balance");
    let mut assets = worker_model(&folder);
    folder.write("catches.luau", balance::PUSHED.as_bytes());
    assets.push(("catches".to_owned(), "catches.luau".to_owned()));
    let assets: Vec<(&str, &str)> = assets.iter().map(|(n, p)| (&**n, &**p)).collect();
    // The first only flinches. The last two step after it, and one of them falls.
    let pushes = [(0.4, 8.0), (1.0, 60.0), (2.5, 96.0), (4.0, 180.0)];
    let mut body = format!("world\n  gravity 0 -9.81 0\n  remember\n{FLOOR}");
    for (at, (way, force)) in pushes.iter().enumerate() {
        let rest = format!("  property way number {way}\n  property force number {force}\n");
        body += &worker(at as u64 + 1, &format!("{} 0.9 0", at * 5), &rest);
    }
    let level = folder.level("catch", &assets, &body);
    let count = pushes.len() as u64;
    let mut both = twins(&folder, &level, |game| {
        wait(game, 20);
        for n in 1..=count {
            tell(game, &format!("Worker {n}"), "push");
        }
        wait(game, 12);
    });
    let unsteady = |game: &Game| (1..=count).filter(|n| game.world().is_unsteady(*n)).count();
    assert!(unsteady(&both[0]) >= 2);
    assert_eq!(unsteady(&both[0]), unsteady(&both[1]));
    let figure = |game: &Game, n: u64| {
        ["head", "forearm.l", "foot.l", "foot.r"]
            .map(|name| (game.world().joint_place(n + 200, name).unwrap()).translation)
    };
    let mut most = 0.0_f32;
    for number in 0..150 {
        both.iter_mut().for_each(step);
        for n in 1..=count {
            let [one, two] = both.each_ref().map(|game| game.world().is_limp(n));
            assert_eq!(one, two, "worker {n} in step {number}");
            if one {
                // How limbs come to lie is up to the physics.
                continue;
            }
            let [one, two] = both.each_ref().map(|game| figure(game, n));
            for (one, two) in one.iter().zip(two) {
                let apart = (*one - two).length();
                assert!(
                    apart < 0.01,
                    "worker {n} in step {number}: {one:?} and {two:?}"
                );
                most = most.max(apart);
            }
        }
    }
    println!("they were {most} m apart at most");
}
