//! Marks on things, and tracks.

use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, NetSettings, Project, ShownDecal, Source, rehearse};
use game_script::{GameHost as _, JointHost as _};

use crate::effects::say;
use crate::net::{HERO, RULES, Table, arena, bad_line, no_line, pairs, write_scripts};
use crate::support::{Folder, key, start, wait};

/// Three at most, that stay for a second and fade in half of one.
const HOLE: &str = r#"{
  "format": "decal", "version": 1, "color": "../textures/hole.png", "grid": [2, 2],
  "size": [0.2, 0.1], "depth": 0.3, "seconds": 1, "fade": 0.5, "most": 3
}"#;
const SIGN: &str = r#"{ "format": "decal", "version": 1, "size": [2, 1], "grid": [2, 1] }"#;
const RUBBER: &str = r#"{
  "format": "decal", "version": 1, "size": [0.2, 1], "seconds": 1, "fade": 1, "repeat": 0.5
}"#;
pub const FILES: [(&str, &str); 4] = [
    ("hole", "decals/hole.bsdecal"),
    ("sign", "decals/sign.bsdecal"),
    ("rubber", "decals/rubber.bsdecal"),
    ("hole_picture", "textures/hole.png"),
];

pub fn files(folder: &Folder) {
    folder.write(FILES[0].1, HOLE.as_bytes());
    folder.write(FILES[1].1, SIGN.as_bytes());
    folder.write(FILES[2].1, RUBBER.as_bytes());
    folder.write(FILES[3].1, b"a picture");
}

const MARKS: &str = r#"
local marks = {}
local x = 0
function on_event(name)
    if name == "hole" then
        x += 1
        decals.place("hole", { at = vector.create(x, 0, 0) })
    end
    if name == "sign" then
        marks[#marks + 1] = decals.place("sign", { at = entity.position + vector.create(0, 0, 0.5),
            normal = vector.create(0, 0, 1), on = entity, size = 0.5, tint = vector.create(1, 0.5, 0), opacity = 0.5 })
    end
    if name == "free" then decals.place("sign", { at = vector.create(7, 0, 0) }) end
    if name == "remove" then decals.remove(table.remove(marks)) end
    if name == "move" then
        entity.position = vector.create(0, 20, 0)
        entity.rotation = vector.create(0, 90, 0)
    end
    if name == "gone" then entity:destroy() end
end
local track
function frame_update()
    if entity.position.y > 15 then
        track = track or decals.track("rubber")
        x += 0.1
        decals.extend(track, vector.create(x, 0, 0), vector.create(0, 1, 0), 0.5)
        if x > 5 then decals.finish(track) end
    end
end
"#;

/// Those from one file, by the width that it gives.
fn shown(game: &Game, width: f32) -> Vec<ShownDecal<'_>> {
    let all = game.picture().decals.into_iter();
    all.filter(|mark| mark.decal.def.size[0] == width).collect()
}

fn close(a: Vec3, b: Vec3) -> bool {
    (a - b).length() < 1e-3
}

#[test]
fn a_sign_of_the_level_hangs_where_the_level_says() {
    let folder = Folder::new("decal-part");
    files(&folder);
    let body = "entity 1 \"Wall\"\n  position 0 3 0\n  rotation-degrees 90 0 0\n  scale 2 1 1\n\
        \x20 decal sign size 0.5 picture 1 tint 1 0.5 0.25 0.75\n";
    let game = start(&folder.level("sign", &FILES, body));
    let picture = game.picture();
    let [sign] = &picture.decals[..] else {
        panic!("{:?}", picture.decals);
    };
    assert!(close(sign.place.translation, Vec3::Y * 3.0));
    assert!(close(sign.place.scale, Vec3::new(2.0, 0.5, 0.5)));
    let out = sign.place.rotation.rotate_vec(Vec3::Y);
    assert!(close(out, Vec3::Z), "{out:?}");
    assert_eq!(sign.part, [0.5, 0.0, 0.5, 1.0]);
    assert_eq!(sign.tint, [1.0, 0.5, 0.25, 0.75]);
    assert_eq!(sign.decal.pictures, [None, None, None, None]);
}

fn barrel(folder: &Folder) -> Game {
    files(folder);
    let mut assets = write_scripts(folder, &[("marks", MARKS)]);
    assets.extend(FILES.map(|(a, b)| (a.to_owned(), b.to_owned())));
    let body = "entity 1 \"Barrel\"\n  position 0 9 0\n  scale 1 2 1\n  script marks\n";
    start(&folder.level("marks", &pairs(&assets), body))
}

#[test]
fn marks_make_room_for_new_ones_and_fade() {
    let folder = Folder::new("decal-marks");
    let mut game = barrel(&folder);
    for _ in 0..4 {
        say(&mut game, "hole");
        wait(&mut game, 2);
    }
    let marks = shown(&game, 0.2);
    let opacity: Vec<f32> = marks.iter().map(|mark| mark.tint[3]).collect();
    // The oldest is on its way out.
    assert!(opacity[0] < 1.0 && opacity[1..] == [1.0; 3], "{opacity:?}");
    let picture = marks[0].decal.pictures[0].as_deref();
    assert_eq!(picture, Some("hole_picture"));
    wait(&mut game, 32);
    assert_eq!(shown(&game, 0.2).len(), 3);
    wait(&mut game, 35);
    let left = shown(&game, 0.2);
    assert!(left.iter().any(|mark| mark.tint[3] < 0.9), "{left:?}");
    wait(&mut game, 32);
    assert_eq!(shown(&game, 0.2).len(), 0);
}

#[test]
fn a_mark_goes_along_with_what_it_is_on() {
    let folder = Folder::new("decal-on");
    let mut game = barrel(&folder);
    say(&mut game, "sign");
    say(&mut game, "free");
    wait(&mut game, 2);
    let sign = shown(&game, 2.0)[0];
    assert!(close(sign.place.translation, Vec3::new(0.0, 9.0, 0.5)));
    assert!(close(sign.place.scale, Vec3::new(1.0, 0.5, 0.5)));
    assert_eq!(sign.tint, [1.0, 0.5, 0.0, 0.5]);
    say(&mut game, "move");
    wait(&mut game, 3);
    let sign = shown(&game, 2.0)[0];
    let at = sign.place.translation;
    assert!(close(at, Vec3::new(0.5, 20.0, 0.0)), "{at:?}");
    let out = sign.place.rotation.rotate_vec(Vec3::Y);
    assert!(close(out, Vec3::X), "{out:?}");
    say(&mut game, "sign");
    say(&mut game, "remove");
    wait(&mut game, 40);
    assert_eq!(shown(&game, 2.0).len(), 2);
    say(&mut game, "gone");
    wait(&mut game, 2);
    let left = shown(&game, 2.0);
    assert_eq!(left.len(), 1);
    assert!(close(left[0].place.translation, Vec3::X * 7.0));
}

#[test]
fn a_track_grows_and_fades() {
    let folder = Folder::new("decal-track");
    let mut game = barrel(&folder);
    say(&mut game, "move");
    wait(&mut game, 30);
    let picture = game.picture();
    let [track] = picture.tracks[..] else {
        panic!("{:?}", picture.tracks);
    };
    let ends = [track.points[0], track.points[track.points.len() - 1]];
    assert!(ends[1].at.x - ends[0].at.x > 2.0, "{ends:?}");
    assert_eq!((ends[0].opacity, ends[1].opacity), (0.0, 0.5));
    assert_eq!((ends[1].width, track.tint[3]), (0.2, 1.0));
    wait(&mut game, 60);
    assert_eq!(game.picture().tracks[0].points.last().unwrap().opacity, 0.0);
    wait(&mut game, 60);
    let picture = game.picture();
    assert!((0.05..0.95).contains(&picture.tracks[0].tint[3]));
    wait(&mut game, 60);
    assert!(game.picture().tracks.is_empty());
}

#[test]
fn what_is_wrong_with_a_decal_is_said_before_the_level_starts() {
    let folder = Folder::new("decal-wrong");
    files(&folder);
    let level = folder.level("wrong", &FILES[..1], "entity 1 \"Nothing\"\n");
    let error = Game::new(Project::open(&level).unwrap(), GameOptions::default()).unwrap_err();
    assert!(error.contains("textures/hole.png"), "{error}");
}

#[test]
fn everybody_sees_marks_and_those_who_come_later_see_what_is_left() {
    let mut table = Table::build(
        "decals",
        bad_line(),
        NetSettings::default(),
        None,
        |folder| {
            files(folder);
            let scripts = [("rules", RULES), ("hero", HERO), ("marks", MARKS)];
            let mut assets = write_scripts(folder, &scripts);
            assets.extend(FILES.map(|(a, b)| (a.to_owned(), b.to_owned())));
            let barrel = "entity 1 \"Barrel\"\n  position 0 9 0\n  script marks\n";
            folder.level("arena", &pairs(&assets), &arena(barrel))
        },
    );
    table.join(1);
    table.all_playing();
    for mark in ["sign", "free", "hole", "sign", "remove"] {
        say(&mut table.server, mark);
    }
    table.wait(45);
    assert_eq!(shown(&table.guests[0], 0.2).len(), 1);
    table.wait(90);
    table.join(2);
    table.all_playing();
    table.wait(60);
    for guest in &table.guests {
        // The hole is over, and one of the signs was taken off again.
        assert_eq!(shown(guest, 0.2).len(), 0);
        let signs = shown(guest, 2.0);
        assert_eq!(signs.len(), 2);
        assert!(close(signs[0].place.translation, Vec3::new(0.0, 9.0, 0.5)));
        assert_eq!(signs[0].tint, [1.0, 0.5, 0.0, 0.5]);
        assert!(close(signs[1].place.translation, Vec3::X * 7.0));
    }
    // Signs stay on what moves, and go with it.
    table.net.set(no_line());
    say(&mut table.server, "move");
    table.wait(60);
    for guest in &table.guests {
        let at = shown(guest, 2.0)[0].place.translation;
        assert!(close(at, Vec3::new(0.5, 20.0, 0.0)), "{at:?}");
    }
    say(&mut table.server, "gone");
    table.wait(60);
    for guest in &table.guests {
        assert_eq!(shown(guest, 2.0).len(), 1);
    }
}

/// The example is driven around once: rubber on the ground, holes in the wall, soot.
#[test]
fn the_skid_yard_gets_its_marks() {
    let yard = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/skid_yard");
    let level = yard.join("levels/yard.bslevel");
    let play = yard.join("rehearsals/drive.txt");
    rehearse(Source::Level(&level), &play).unwrap();

    let mut game = start(&level);
    let car = game.world().find_by_name("Car").unwrap();
    wait(&mut game, 30);
    let hung = game.picture().decals.len();
    assert_eq!(hung, 11);
    game.event(&key(0x57, true));
    wait(&mut game, 100);
    game.event(&key(0x41, true));
    game.event(&key(0x20, true));
    wait(&mut game, 60);
    let picture = game.picture();
    assert!(!picture.tracks.is_empty(), "nothing slides");
    let speed = game.world().vehicle(car).unwrap().speed;
    for track in &picture.tracks {
        assert_eq!(track.decal.def.size[0], 0.22);
        for point in track.points {
            let height = point.at.y;
            assert!(height.abs() < 0.05, "at {height}, with {speed} m/s");
        }
    }
}
