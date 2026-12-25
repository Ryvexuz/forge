//! Things that players push: they answer at once, and what the server saw differently is put right
//! without a jump.

use foundation::transform::Transform;
use game_runtime::world::NetSettings;
use game_script::SequenceHost as _;

use super::breaking::{table as breaking_table, tell};
use super::*;
use crate::sequences::write;
use crate::support::stick;

fn yard(name: &str, line: Conditions, rest: &str, scripts: &[(&str, &str)]) -> Table {
    let mut all = vec![("rules", RULES), ("hero", HERO)];
    all.extend(scripts);
    let settings = NetSettings::default();
    Table::new(name, line, settings, None, &all, &arena(rest))
}

fn crate_at(id: EntityId, x: f32, z: f32) -> String {
    format!(
        "entity {id} \"Crate {id}\"\n  position {x} 0.5 {z}\n  \
         collider box 1 1 1 dynamic 20 friction 0.5 bounce 0\n"
    )
}

fn hero(game: &Game) -> EntityId {
    own(game, game.world().local_player().unwrap()).unwrap()
}

fn drawn(game: &Game, id: EntityId) -> Transform {
    let entity = game.world().entities().get(id);
    entity.unwrap_or_else(|| panic!("no {id}")).drawn(1.0)
}

/// Walks somebody towards a place for one frame.
fn steer(table: &mut Table, guest: usize, to: Vec3) {
    let game = &mut table.guests[guest];
    let at = at(game, hero(game));
    let way = Vec3::new(to.x - at.x, 0.0, to.z - at.z);
    let way = if way.length() < 0.1 {
        Vec3::ZERO
    } else {
        way.normalize()
    };
    stick(game, way.x, way.z);
}

fn go(table: &mut Table, guest: usize, x: f32, z: f32) {
    for _ in 0..600 {
        let to = Vec3::new(x, 0.0, z);
        steer(table, guest, to);
        table.frame();
        let at = at(&table.guests[guest], hero(&table.guests[guest]));
        if (at - Vec3::new(x, at.y, z)).length() < 0.1 {
            break;
        }
    }
    stick(&mut table.guests[guest], 0.0, 0.0);
    table.wait(60);
}

/// How something is drawn in one game, from frame to frame.
struct Drawn {
    last: Transform,
    way: Vec3,
    /// The greatest change of the way per frame, in metres, and of the angle, in degrees.
    stumble: f32,
    turned: f32,
}

impl Drawn {
    fn new(game: &Game, id: EntityId) -> Self {
        Self {
            last: drawn(game, id),
            way: Vec3::ZERO,
            stumble: 0.0,
            turned: 0.0,
        }
    }

    fn look(&mut self, game: &Game, id: EntityId) {
        let now = drawn(game, id);
        let way = now.translation - self.last.translation;
        self.stumble = self.stumble.max((way - self.way).length());
        let turned = now.rotation.angular_distance(self.last.rotation);
        self.turned = self.turned.max(turned.to_degrees());
        self.way = way;
        self.last = now;
    }
}

/// Follows how a guest sees something, and how it really goes.
struct Watched {
    id: EntityId,
    guest: usize,
    seen: Drawn,
    real: Drawn,
}

impl Watched {
    fn new(table: &Table, guest: usize, id: EntityId) -> Self {
        Self {
            id,
            guest,
            seen: Drawn::new(&table.guests[guest], id),
            real: Drawn::new(&table.server, id),
        }
    }

    fn look(&mut self, table: &Table) {
        self.seen.look(&table.guests[self.guest], self.id);
        self.real.look(&table.server, self.id);
    }

    /// How much more it stumbles for the guest than it does by itself: whoever walks into a crate
    /// gives it a real jolt.
    fn jump(&self) -> f32 {
        self.seen.stumble - self.real.stumble
    }

    fn tell(&self) -> String {
        format!(
            "{}: jumps {} m, from frame to frame at most {} m and {}°, at the server {} m and {}°",
            self.id,
            self.jump(),
            self.seen.stumble,
            self.seen.turned,
            self.real.stumble,
            self.real.turned
        )
    }
}

/// 100 ms to the server and 100 ms back, give or take 20 each, and every twentieth packet lost.
#[test]
fn a_crate_answers_whoever_pushes_it_at_once() {
    let body = crate_at(1, 0.0, -6.0);
    let mut table = yard("push", bad_line(), &body, &[]);
    let guest = table.join(1);
    table.all_playing();
    table.wait(120);
    go(&mut table, guest, 0.0, -3.0);

    let mut watched = Watched::new(&table, guest, 1);
    let (mut touched, mut here, mut there) = (None, None, None);
    for frame in 0..240 {
        let to = Vec3::new(0.0, 0.0, if frame < 120 { -20.0 } else { 20.0 });
        steer(&mut table, guest, to);
        table.frame();
        let game = &table.guests[guest];
        let hero = at(game, hero(game));
        // Its front is half a metre before the middle, and the hero is 0.4 m thick.
        if touched.is_none() && hero.z < -6.0 + 0.5 + 0.4 + 0.06 {
            touched = Some(frame);
        }
        if here.is_none() && at(game, 1).z < -6.02 {
            here = Some(frame);
        }
        if there.is_none() && at(&table.server, 1).z < -6.02 {
            there = Some(frame);
        }
        watched.look(&table);
    }
    stick(&mut table.guests[guest], 0.0, 0.0);
    table.wait(200);
    let report = table.guests[guest].net_report().unwrap();
    println!(
        "touched {touched:?}, moved here {here:?}, at the server {there:?}, {}, {report:?}",
        watched.tell()
    );
    let (touched, here, there) = (touched.unwrap(), here.unwrap(), there.unwrap());
    assert!(here <= touched + 3, "{touched} {here}");
    assert!(there > here + 5, "{here} {there}");
    assert!(watched.jump() < 0.03, "{}", watched.tell());
    assert!(at(&table.server, 1).z < -10.0);
    // It is pushed for two seconds, and every second step brings a snapshot, if none is lost.
    assert!(report.pushed_compared > 45, "{report:?}");
    assert!(
        report.pushed_corrections * 10 <= report.pushed_compared,
        "{report:?}"
    );
    assert!(report.pushed_worst < 0.1, "{report:?}");
    same_world(&table.server, &table.guests[guest]);
}

/// What the player pushes pushes something else.
#[test]
fn a_row_of_crates_moves_together() {
    let body = [
        crate_at(1, 0.0, -6.0),
        crate_at(2, 0.1, -7.3),
        crate_at(3, -0.1, -9.0),
    ]
    .concat();
    let mut table = yard("row", bad_line(), &body, &[]);
    let guest = table.join(1);
    table.all_playing();
    table.wait(120);
    go(&mut table, guest, 0.0, -3.0);
    let mut watched: Vec<Watched> = (1..=3).map(|id| Watched::new(&table, guest, id)).collect();
    for _ in 0..180 {
        steer(&mut table, guest, Vec3::new(0.0, 0.0, -30.0));
        table.frame();
        for watched in &mut watched {
            watched.look(&table);
        }
    }
    stick(&mut table.guests[guest], 0.0, 0.0);
    table.wait(240);
    let report = table.guests[guest].net_report().unwrap();
    for watched in &watched {
        println!("{}", watched.tell());
        assert!(watched.jump() < 0.05, "{}", watched.tell());
        assert!(at(&table.server, watched.id).z < -9.5);
    }
    println!("{report:?}");
    same_world(&table.server, &table.guests[guest]);
}

/// Whoever only stands by sees the crate where they see the one who pushes it.
#[test]
fn what_others_push_goes_on_as_the_server_says() {
    let mut table = yard("by", bad_line(), &crate_at(1, 0.0, -6.0), &[]);
    let (guest, other) = (table.join(1), table.join(2));
    table.all_playing();
    table.wait(120);
    go(&mut table, other, 1.8, -7.0);
    go(&mut table, guest, 0.0, -3.0);
    let mut watched = Watched::new(&table, other, 1);
    let pusher = hero(&table.guests[guest]);
    let mut nearest = f32::MAX;
    let mut furthest = 0.0_f32;
    for frame in 0..200 {
        steer(&mut table, guest, Vec3::new(0.0, 0.0, -30.0));
        table.frame();
        let game = &table.guests[other];
        watched.look(&table);
        if frame > 100 {
            let gap = at(game, pusher).z - at(game, 1).z;
            nearest = nearest.min(gap);
            furthest = furthest.max(gap);
        }
    }
    let report = table.guests[other].net_report().unwrap();
    println!("{nearest} to {furthest}, {}, {report:?}", watched.tell());
    // Half a crate and the 0.4 m of the hero lie between them.
    assert!(nearest > 0.8 && furthest < 1.05, "{nearest} to {furthest}");
    assert!(watched.jump() < 0.05, "{}", watched.tell());
    stick(&mut table.guests[guest], 0.0, 0.0);
    table.wait(240);
    for guest in &table.guests {
        same_world(&table.server, guest);
    }
}

/// A script of the server throws the crate aside while somebody pushes it, which nobody could know.
/// It gets to where it is within a moment, but not in one frame.
#[test]
fn what_the_server_does_to_a_crate_is_put_right_smoothly() {
    let kick = r#"
function start()
    task.delay(8, function()
        world.find("Crate 1").velocity = vector.create(4, 0, 0)
    end)
end
"#;
    let body = crate_at(1, 0.0, -6.0) + "entity 50 \"Kicker\"\n  script kick\n";
    let mut table = yard("kick", bad_line(), &body, &[("kick", kick)]);
    let guest = table.join(1);
    table.all_playing();
    table.wait(60);
    go(&mut table, guest, 0.0, -4.6);
    let mut watched = Watched::new(&table, guest, 1);
    for frame in 0..600 {
        // Now and then a push.
        let z = if frame % 60 < 20 { -30.0 } else { -4.0 };
        steer(&mut table, guest, Vec3::new(0.0, 0.0, z));
        table.frame();
        watched.look(&table);
    }
    stick(&mut table.guests[guest], 0.0, 0.0);
    table.wait(240);
    let report = table.guests[guest].net_report().unwrap();
    println!("{}, {report:?}", watched.tell());
    assert!(at(&table.server, 1).x > 0.3, "the kick did nothing");
    assert!(report.pushed_worst < 2.0, "{report:?}");
    assert!(watched.jump() < 0.28, "{}", watched.tell());
    same_world(&table.server, &table.guests[guest]);
}

/// Something round goes on for a long time and leaves the player behind.
#[test]
fn a_ball_that_rolls_away_ends_where_it_does_at_the_server() {
    let body = "entity 1 \"Ball\"\n  position 0 0.5 -6\n  collider sphere 0.5 dynamic 10 friction 0.5 bounce 0.3\n\
                entity 2 \"Wall\"\n  position 0 1 -26\n  collider box 20 2 1 static\n";
    let mut table = yard("ball", bad_line(), body, &[]);
    let guest = table.join(1);
    table.all_playing();
    table.wait(120);
    go(&mut table, guest, 0.0, -3.0);
    let mut watched = Watched::new(&table, guest, 1);
    for frame in 0..900 {
        let z = if frame < 60 { -30.0 } else { -3.0 };
        steer(&mut table, guest, Vec3::new(0.0, 0.0, z));
        table.frame();
        watched.look(&table);
    }
    let report = table.guests[guest].net_report().unwrap();
    println!("{}, {report:?}", watched.tell());
    let off = (at(&table.guests[guest], 1) - at(&table.server, 1)).length();
    assert!(off < 0.5, "{off} m");
    assert!(watched.jump() < 0.28, "{}", watched.tell());
}

/// The crate of somebody who pushes it breaks at the server. From then on it goes where that says.
#[test]
fn a_crate_that_breaks_while_it_is_pushed_is_left_to_the_server() {
    let body = "entity 1 \"Wall\"\n  position 0 0.5 -6\n  model cube\n  \
                collider box 1 1 1 dynamic 20 friction 0.5 bounce 0\n  \
                breakable chunks 8 strength 100000\n";
    let mut table = breaking_table("pushbreak", HERO, body, 1);
    go(&mut table, 0, 0.0, -3.0);
    let broken = |game: &Game| game_script::BreakHost::broken(game.world(), 1);
    let pushes = |table: &mut Table| {
        steer(table, 0, Vec3::new(0.0, 0.0, -30.0));
        table.frame();
    };
    for _ in 0..70 {
        pushes(&mut table);
    }
    let moved = at(&table.guests[0], 1).z;
    assert!(moved < -6.5, "{moved}");
    assert_eq!(broken(&table.guests[0]), Some(0.0));
    let before = table.guests[0].net_report().unwrap();
    assert!(before.pushed_compared > 10, "{before:?}");
    tell(&mut table, "all");
    for _ in 0..60 {
        pushes(&mut table);
    }
    assert_eq!(broken(&table.server), Some(1.0));
    assert_eq!(broken(&table.guests[0]), Some(1.0));
    let then = table.guests[0].net_report().unwrap();
    for _ in 0..60 {
        pushes(&mut table);
    }
    stick(&mut table.guests[0], 0.0, 0.0);
    table.wait(240);
    let report = table.guests[0].net_report().unwrap();
    println!("{before:?}\n{then:?}\n{report:?}");
    assert_eq!(report.pushed_compared, then.pushed_compared);
    same_world(&table.server, &table.guests[0]);
}

/// A cutscene takes the crate that somebody pushes, and gives it back.
#[test]
fn a_cutscene_takes_a_crate_that_is_pushed() {
    let scene = r#"{ "format": "sequence", "version": 1, "length": 1.5, "ends": "back",
        "roles": [{ "name": "Crate", "position": [0, [[0, 0.5], [0.5, 3]], -8] }] }"#;
    let body = arena(&format!(
        "{}entity 50 \"Scene\"\n  sequence scene\n  role \"Crate\" 1\n",
        crate_at(1, 0.0, -6.0)
    ));
    let settings = NetSettings::default();
    let mut table = Table::build("push-scene", bad_line(), settings, None, |folder| {
        write(folder, &[("scene", scene.to_owned())], &body)
    });
    table.join(1);
    table.all_playing();
    table.wait(120);
    go(&mut table, 0, 0.0, -3.0);
    let push = |table: &mut Table, frames: usize| {
        for _ in 0..frames {
            steer(table, 0, Vec3::new(0.0, 0.0, -30.0));
            table.frame();
        }
        table.guests[0].net_report().unwrap().pushed_compared
    };
    assert!(push(&mut table, 70) > 10);
    let request = game_script::SequenceRequest::default();
    let world = table.server.world_mut();
    world.play_sequence(50, request).unwrap();
    let playing = |game: &Game| game.world().sequence(50).is_some();
    let mut frames = 0;
    while !playing(&table.guests[0]) {
        push(&mut table, 1);
        frames += 1;
        assert!(frames < 60, "it never plays");
    }
    stick(&mut table.guests[0], 0.0, 0.0);
    table.wait(2);
    let taken = push(&mut table, 0);
    table.wait(50);
    let shown = drawn(&table.guests[0], 1).translation;
    assert!(
        (shown - Vec3::new(0.0, 3.0, -8.0)).length() < 0.01,
        "{shown:?}"
    );
    assert_eq!(push(&mut table, 0), taken);
    table.until(200, "it is over", |table| {
        !playing(&table.guests[0]) && !playing(&table.server)
    });
    table.wait(120);
    same_world(&table.server, &table.guests[0]);
    go(&mut table, 0, 0.0, -3.0);
    let before = push(&mut table, 0);
    let after = push(&mut table, 90);
    println!("{taken} compared before, {before} then, {after} in the end");
    assert!(after > before + 10, "{before} {after}");
    stick(&mut table.guests[0], 0.0, 0.0);
    table.wait(240);
    same_world(&table.server, &table.guests[0]);
}
