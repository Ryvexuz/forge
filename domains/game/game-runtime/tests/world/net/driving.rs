//! Cars that players drive: they answer the wheel at once, and what the server saw differently is
//! put right without a jump.

use foundation::vec::Vec3;
use game_runtime::world::NetSettings;
use game_script::JointHost as _;
use window_input::events::GamepadButton;

use super::*;
use crate::support::{stick, tap};

/// The left stick steers and gives gas, a car brakes without any, and one in which nobody sits has its brake on.
const WHEEL: &str = r#"
calls({ shoot = { to = "server", args = { "vector" }, per_second = 60, run = function(from, way)
    entity:set("shots", (entity:get("shots") or 0) + 1)
    if net.raycast(entity.position, way, 50, entity) then
        entity:set("hits", (entity:get("hits") or 0) + 1)
    end
end } })
function frame_update()
    if input.pressed("jump") and net.owner(entity) == net.player() then
        for _, other in world.find_all("car") do
            if other ~= entity then entity:call("shoot", other.position - entity.position) end
        end
    end
end
function control()
    if net.owner(entity) then
        local gas = -input.value("move_z")
        entity:drive(gas, input.value("move_x"), gas == 0 and 0.5 or 0)
    else
        entity:drive(0, 0, 1)
    end
end
"#;

/// Whoever joins sits in the first car that nobody drives and that is to be driven.
const SEATS: &str = r#"
function on_player_joined(player)
    for _, car in world.find_all("car") do
        if car:get("seat") and not net.owner(car) then
            net.set_owner(car, player)
            break
        end
    end
end
function on_event(name, data)
    for _, car in world.find_all("car") do
        if name == "leave" then net.set_owner(car, nil)
        elseif name == "enter" then net.set_owner(car, net.players()[1]) end
    end
end
"#;

/// A car of 1.2 t that stands at a place, for a player or not.
fn car(id: EntityId, at: [f32; 3], seat: bool) -> String {
    let [x, y, z] = at;
    let mut out = format!(
        "entity {id} \"Car {id}\"\n  position {x} {y} {z}\n  collider box 1.8 0.6 4 dynamic 1200\n  \
         vehicle force 6000 top 40 brake 12000 steer 32 grip 1.2 drag 0.5\n  script wheel\n  \
         tags car\n  property seat bool {seat}\n"
    );
    for (number, x, z, kind) in [
        (1, -0.85, -1.35, "steered"),
        (2, 0.85, -1.35, "steered"),
        (3, -0.85, 1.35, "driven"),
        (4, 0.85, 1.35, "driven"),
    ] {
        out += &format!(
            "entity {} \"Wheel\"\n  parent {id}\n  position {x} -0.4 {z}\n  \
             wheel radius 0.35 {kind} braked\n",
            id + number
        );
    }
    out
}

fn road(name: &str, line: Conditions, rest: &str) -> Table {
    let scripts = [("rules", SEATS), ("wheel", WHEEL)];
    let floor = FLOOR.replace("200", "3000");
    let body = format!("{floor}entity 99 \"Rules\"\n  script rules\n{rest}");
    Table::new(name, line, NetSettings::default(), None, &scripts, &body)
}

fn play(table: &mut Table) {
    table.until(900, "everybody plays", |table| {
        let mut guests = table.guests.iter();
        guests.all(|game| game.connection() == Connection::Playing)
    });
    table.wait(120);
}

fn drawn(game: &Game, id: EntityId) -> Vec3 {
    game.world()
        .entities()
        .get(id)
        .unwrap()
        .drawn(1.0)
        .translation
}

/// The greatest change of the way from frame to frame, in metres.
#[derive(Default)]
struct Ride {
    last: Option<Vec3>,
    way: Option<Vec3>,
    jolt: f32,
}

impl Ride {
    fn look(&mut self, at: Vec3) {
        let way = self.last.replace(at).map(|last| at - last);
        if let (Some(way), Some(before)) = (way, self.way) {
            self.jolt = self.jolt.max((way - before).length());
        }
        self.way = way;
    }
}

const SLOPE: &str = "entity 200 \"Ramp\"\n  position 0 0.3 -30\n  rotation 0.052336 0 0 0.99863\n  \
                     collider box 8 0.6 12 static\n";

fn bumps() -> String {
    let bump = |i: u32| {
        let (x, z) = ((i % 5) as f32 * 9.0 - 18.0, (i / 5) as f32 * -12.0 - 10.0);
        format!(
            "entity {} \"Bump\"\n  position {x} -0.05 {z}\n  collider box 3 0.3 0.6 static\n",
            300 + i
        )
    };
    (0..150).map(bump).collect()
}

#[test]
fn a_car_answers_its_driver_at_once() {
    let body = format!("{}{SLOPE}{}", car(1, [0.0, 0.75, 0.0], true), bumps());
    let mut table = road("drive", bad_line(), &body);
    table.join(1);
    play(&mut table);
    let (mut here, mut there) = (None, None);
    let (mut seen, mut real) = (Ride::default(), Ride::default());
    let mut fastest = 0.0_f32;
    for frame in 0..1200 {
        // Full gas, and from one side to the other.
        let steer = match frame / 60 % 4 {
            _ if frame < 60 => 0.0,
            0 => 0.6,
            2 => -0.6,
            _ => 0.0,
        };
        stick(&mut table.guests[0], steer, -1.0);
        table.frame();
        if here.is_none() && at(&table.guests[0], 1).z < -0.01 {
            here = Some(frame);
        }
        if there.is_none() && at(&table.server, 1).z < -0.01 {
            there = Some(frame);
        }
        seen.look(drawn(&table.guests[0], 1));
        real.look(drawn(&table.server, 1));
        fastest = fastest.max(table.guests[0].world().vehicle(1).unwrap().speed);
    }
    stick(&mut table.guests[0], 0.0, 0.0);
    let report = table.guests[0].net_report().unwrap();
    println!(
        "here {here:?}, at the server {there:?}, jolts {} and {}, up to {fastest} m/s, {report:?}",
        seen.jolt, real.jolt
    );
    let (here, there) = (here.unwrap(), there.unwrap());
    assert!(here <= 8 && there > here + 5, "{here} {there}");
    assert!(fastest > 12.0);
    assert!(report.compared > 300);
    assert!(report.corrections <= 2 && report.worst < 0.1, "{report:?}");
    assert!(seen.jolt < real.jolt + 0.02);
    table.wait(600);
    same_world(&table.server, &table.guests[0]);
}

/// Two cars in a row that nobody drives. The first is hit more or less in the middle, and hits the second.
#[test]
fn parked_cars_give_way_at_once() {
    std::thread::scope(|all| {
        for aside in [0.45, 0.6, 0.7, 0.775] {
            all.spawn(move || parked_cars_give_way(aside));
        }
    });
}

fn parked_cars_give_way(aside: f32) {
    let cars = [
        car(1, [0.0, 0.75, 0.0], true),
        car(11, [aside, 0.75, -40.0], false),
        car(21, [0.0, 0.75, -47.0], false),
    ];
    let mut table = road(&format!("parked-{aside}"), bad_line(), &cars.concat());
    table.join(1);
    play(&mut table);
    let mut seen: Vec<Ride> = (0..3).map(|_| Ride::default()).collect();
    let mut real: Vec<Ride> = (0..3).map(|_| Ride::default()).collect();
    let (mut here, mut there) = (None, None);
    let mut nearest = f32::MAX;
    for frame in 0..420 {
        let gas = if frame < 270 { -1.0 } else { 0.0 };
        stick(&mut table.guests[0], 0.0, gas);
        table.frame();
        for (index, id) in [1, 11, 21].into_iter().enumerate() {
            seen[index].look(drawn(&table.guests[0], id));
            real[index].look(drawn(&table.server, id));
        }
        let gap = drawn(&table.guests[0], 1) - drawn(&table.guests[0], 11);
        nearest = nearest.min(gap.length());
        if here.is_none() && at(&table.guests[0], 11).z < -40.05 {
            here = Some(frame);
        }
        if there.is_none() && at(&table.server, 11).z < -40.05 {
            there = Some(frame);
        }
    }
    let report = table.guests[0].net_report().unwrap();
    println!("here {here:?}, at the server {there:?}, nearest {nearest}, {report:?}");
    let (here, there) = (here.unwrap(), there.unwrap());
    assert!(there > here + 5, "{here} {there}");
    // Neither goes through the other nor do they jump more than such a blow does.
    assert!(nearest > 3.8, "{nearest}");
    for (seen, real) in seen.iter().zip(&real) {
        assert!(seen.jolt < real.jolt + 0.02, "{} {}", seen.jolt, real.jolt);
    }
    println!(
        "pushed to {:?} and {:?}",
        at(&table.server, 11),
        at(&table.server, 21)
    );
    assert!(at(&table.server, 11).z < -43.0 && at(&table.server, 21).z < -47.3);
    // The place of a parked car is told in millimetres, so a crash goes a little differently here.
    // Nobody sees that, and once both stand it is put right. Over 14 places of the first car the worst was
    // 0.031 to 0.053 m and once 0.48 with Rapier. With our engine it was 0.041 to 0.089 as long as a car
    // that was hit in its sleep fell through its springs for a step, and is 0.0004 since.
    assert!(report.corrections <= 3 && report.worst < 0.05, "{report:?}");
    assert!(report.pushed_corrections <= 2, "{report:?}");
    table.wait(400);
    same_world(&table.server, &table.guests[0]);
}

/// A wall of crates, through which somebody drives.
#[test]
fn a_car_goes_through_a_pile_of_crates() {
    let mut body = car(1, [0.0, 0.75, 0.0], true);
    for i in 0..12 {
        let (x, y) = ((i % 4) as f32 - 1.5, (i / 4) as f32 + 0.5);
        body += &format!(
            "entity {} \"Crate\"\n  position {x} {y} -40\n  collider box 0.96 1 0.96 dynamic 20\n",
            50 + i
        );
    }
    let mut table = road("crates", bad_line(), &body);
    table.join(1);
    play(&mut table);
    let (mut seen, mut real) = (Ride::default(), Ride::default());
    for frame in 0..420 {
        let gas = if frame < 240 { -1.0 } else { 0.0 };
        stick(&mut table.guests[0], 0.0, gas);
        table.frame();
        seen.look(drawn(&table.guests[0], 1));
        real.look(drawn(&table.server, 1));
    }
    let report = table.guests[0].net_report().unwrap();
    println!("crates: jolts {} and {}, {report:?}", seen.jolt, real.jolt);
    assert!(at(&table.server, 1).z < -50.0);
    assert!(seen.jolt < real.jolt + 0.02);
    assert!(report.corrections <= 1 && report.worst < 0.1, "{report:?}");
    assert!(
        report.pushed_compared > 400 && report.pushed_corrections < 20,
        "{report:?}"
    );
    table.wait(600);
    same_world(&table.server, &table.guests[0]);
}

/// What happened in a part of a race: how far the other is from where they are at the server next to
/// the own car, the greatest jolts more than at the server, and the reports.
struct Stage {
    apart: f32,
    jolt: f32,
    corrections: u64,
    guesses: [u64; 2],
    worst: f64,
}

fn race(table: &mut Table, name: &str, frames: u32, sticks: &dyn Fn(u32) -> [f32; 2]) -> Stage {
    let gap = |game: &Game| drawn(game, 11) - drawn(game, 1);
    let mut rides: Vec<Ride> = (0..6).map(|_| Ride::default()).collect();
    let reports = |table: &Table| -> Vec<_> {
        let guests = table.guests.iter();
        guests.map(|game| game.net_report().unwrap()).collect()
    };
    let before = reports(table);
    let mut gaps = [const { Vec::new() }; 2];
    for frame in 0..frames {
        for (game, steer) in table.guests.iter_mut().zip(sticks(frame)) {
            stick(game, steer, -1.0);
        }
        table.frame();
        let games = [&table.server, &table.guests[0], &table.guests[1]];
        for (index, ride) in rides.iter_mut().enumerate() {
            ride.look(drawn(games[index / 2], [1, 11][index % 2]));
        }
        for (gaps, game) in gaps.iter_mut().zip(&table.guests) {
            gaps.push(gap(game));
        }
    }
    let real = gap(&table.server);
    // The server gets to a step up to half a second after whoever drives.
    let apart = gaps.iter().map(|gaps| {
        let then = gaps.iter().rev().take(30);
        then.map(|gap| (*gap - real).length())
            .fold(f32::MAX, f32::min)
    });
    let more = (2..6).map(|index| rides[index].jolt - rides[index % 2].jolt);
    let mut stage = Stage {
        apart: apart.fold(0.0, f32::max),
        jolt: more.fold(0.0, f32::max),
        corrections: 0,
        guesses: [0; 2],
        worst: 0.0,
    };
    for (now, before) in reports(table).iter().zip(&before) {
        stage.corrections += now.corrections - before.corrections;
        stage.guesses[0] += now.rivals_corrections - before.rivals_corrections;
        stage.guesses[1] += now.rivals_compared - before.rivals_compared;
        stage.worst = stage.worst.max(now.rivals_worst);
    }
    println!(
        "{name}: {:.2} m apart, jolts {:.3} m more, own {}, others {:?}, at most {:.2} m, gap {real:?}",
        stage.apart, stage.jolt, stage.corrections, stage.guesses, stage.worst
    );
    stage
}

/// Two who race side by side, weave, and run into each other.
#[test]
fn whoever_races_sees_the_other_where_they_are() {
    let cars = [
        car(1, [-3.0, 0.75, 0.0], true),
        car(11, [3.0, 0.75, 0.0], true),
    ];
    let cars = cars.concat().replace("drag 0.5", "drag 0.5 gears 5");
    let mut table = road("race", bad_line(), &cars);
    table.join(1);
    table.join(2);
    play(&mut table);
    let stage = race(&mut table, "straight", 300, &|_| [0.0, 0.0]);
    // Shown as late as everything else, the other would be about ten metres behind.
    assert!(stage.apart < 0.1 && stage.corrections == 0);
    for _ in 0..40 {
        tap(&mut table.guests[0], GamepadButton::South);
        table.wait(8);
    }
    table.wait(40);
    let count = |key| number(&table.server, 1, key).unwrap();
    println!("{} of {} hit", count("hits"), count("shots"));
    // A shot that comes late because its packet was lost starts where the shooter is by then.
    assert!(count("shots") == 40.0 && count("hits") >= 36.0);
    let stage = race(&mut table, "weaving", 300, &|frame| {
        let way = (frame as f32 / 25.0).sin() * 0.15;
        [way, way]
    });
    assert!(stage.apart < 0.5 && stage.corrections == 0 && stage.worst < 1.5);
    assert!(
        stage.guesses[0] * 4 < stage.guesses[1],
        "{:?}",
        stage.guesses
    );
    race(&mut table, "into the other", 60, &|_| [0.15, 0.0]);
    let stage = race(&mut table, "after that", 240, &|_| [0.0, 0.0]);
    assert!(stage.apart < 1.0);
    for guest in &mut table.guests {
        stick(guest, 0.0, 0.0);
    }
    table.wait(900);
    for guest in &table.guests {
        same_world(&table.server, guest);
    }
}

/// Somebody gets out while it drives, and in again.
#[test]
fn a_car_changes_hands_on_the_way() {
    let mut table = road("hands", bad_line(), &car(1, [0.0, 0.75, 0.0], true));
    table.join(1);
    play(&mut table);
    let tell = |table: &mut Table, name: &str| {
        let event = game_script::Event {
            name: name.to_owned(),
            data: None,
            sender: None,
            everywhere: false,
        };
        table.server.send_event(None, event);
    };
    for _ in 0..2 {
        stick(&mut table.guests[0], 0.2, -1.0);
        let from = at(&table.server, 1);
        table.wait(150);
        assert!((at(&table.guests[0], 1) - from).length() > 10.0);
        tell(&mut table, "leave");
        table.wait(300);
        assert_eq!(table.guests[0].world().owner(1), None);
        same_world(&table.server, &table.guests[0]);
        tell(&mut table, "enter");
        table.wait(30);
    }
}

/// Where a trailer goes only the server knows, and so it is with what pulls it.
#[test]
fn a_car_with_a_trailer_is_left_to_the_server() {
    let trailer = "entity 30 \"Trailer\"\n  position 0 0.8 4.5\n  collider box 1.6 0.6 3 dynamic 300 friction 0.1\n  \
                   joint ball to 1 at 0 0 -2\n";
    let body = format!("{}{trailer}", car(1, [0.0, 0.75, 0.0], true));
    let mut table = road("trailer", bad_line(), &body);
    table.join(1);
    play(&mut table);
    stick(&mut table.guests[0], 0.0, -1.0);
    table.wait(240);
    assert!(at(&table.server, 30).z < 0.0);
    let gap = |game: &Game| (at(game, 1) - at(game, 30)).length();
    let (here, there) = (gap(&table.guests[0]), gap(&table.server));
    assert!((here - there).abs() < 0.2, "{here} {there}");
    stick(&mut table.guests[0], 0.0, 0.0);
    table.wait(600);
    same_world(&table.server, &table.guests[0]);
}

/// Not only what has wheels: a ball that goes where the stick says, over bumps and into crates.
#[test]
fn a_ball_answers_whoever_rolls_it_at_once() {
    const ROLL: &str = r#"
function control(dt)
    local way = vector.create(input.value("move_x"), 0, input.value("move_z"))
    entity.velocity += way * 12 * dt
end
"#;
    let mut body = "entity 1 \"Ball\"\n  position 0 0.5 0\n  collider sphere 0.5 dynamic 30\n  \
                    script roll\n  tags car\n  property seat bool true\n"
        .to_owned();
    for i in 0..6 {
        let (x, z) = ((i % 3) as f32 * 1.2 - 1.2, -15.0 - (i / 3) as f32 * 2.0);
        body += &format!(
            "entity {} \"Crate\"\n  position {x} 0.5 {z}\n  collider box 1 1 1 dynamic 10\n",
            50 + i
        );
    }
    let scripts = [("rules", SEATS), ("roll", ROLL)];
    let level = format!("{FLOOR}entity 99 \"Rules\"\n  script rules\n{SLOPE}{body}");
    let settings = NetSettings::default();
    let mut table = Table::new("ball", bad_line(), settings, None, &scripts, &level);
    table.join(1);
    play(&mut table);
    let (mut seen, mut real) = (Ride::default(), Ride::default());
    for frame in 0..500 {
        let side = (frame as f32 / 40.0).sin() * 0.3;
        stick(
            &mut table.guests[0],
            side,
            if frame < 150 { -1.0 } else { 0.5 },
        );
        table.frame();
        seen.look(drawn(&table.guests[0], 1));
        real.look(drawn(&table.server, 1));
    }
    stick(&mut table.guests[0], 0.0, 0.0);
    let report = table.guests[0].net_report().unwrap();
    println!("ball: jolts {} and {}, {report:?}", seen.jolt, real.jolt);
    assert!(
        report.compared > 200 && report.corrections <= 4,
        "{report:?}"
    );
    assert!(seen.jolt < real.jolt + 0.05);
}

/// A ship of the player's own making: its script pushes and turns it with forces.
#[test]
fn a_ship_that_forces_drive_answers_at_once() {
    const FLY: &str = r#"
function control()
    local ahead = entity.forward * -input.value("move_z") * 4000
    entity:force(ahead, entity.position + entity.forward)
    entity:torque(vector.create(0, -input.value("move_x") * 3000, 0))
    entity:force(vector.create(0, 9.81 * entity.mass, 0))
end
"#;
    let ship = "entity 1 \"Ship\"\n  position 0 5 0\n  collider box 2 1 4 dynamic 500\n  \
                falling drag 0.5 spin-drag 1.5 center 0 -0.2 0 hold-turn x z\n  script fly\n  \
                tags car\n  property seat bool true\n";
    let scripts = [("rules", SEATS), ("fly", FLY)];
    let level = format!("{FLOOR}entity 99 \"Rules\"\n  script rules\n{ship}");
    let settings = NetSettings::default();
    let mut table = Table::new("ship", bad_line(), settings, None, &scripts, &level);
    table.join(1);
    play(&mut table);
    let (mut seen, mut real) = (Ride::default(), Ride::default());
    for frame in 0..400 {
        let side = (frame as f32 / 40.0).sin() * 0.5;
        stick(&mut table.guests[0], side, -1.0);
        table.frame();
        seen.look(drawn(&table.guests[0], 1));
        real.look(drawn(&table.server, 1));
    }
    let report = table.guests[0].net_report().unwrap();
    println!("ship: jolts {} and {}, {report:?}", seen.jolt, real.jolt);
    assert!(at(&table.server, 1).length() > 30.0);
    assert!(
        report.compared > 200 && report.corrections == 0,
        "{report:?}"
    );
    assert!(seen.jolt < real.jolt + 0.02);
}

/// Wet grass from one side to the other of an otherwise dry field: the car slides there for the one
/// who drives it exactly as it does at the server.
#[test]
fn a_car_slides_on_wet_ground_for_everybody() {
    let ground = "terrain\n  size 600\n  heights 2 2\n  row 0 0 0\n  row 1 0 0\n  \
                  layer Dry\n  layer Wet friction 0.3 grip 0.3\n  mix 2 7\n";
    let rows: String = (0..7)
        .map(|row| {
            let share = if row == 2 { "00ff" } else { "ff00" };
            format!("  mix-row {row} {share}{share}\n")
        })
        .collect();
    let scripts = [("rules", SEATS), ("wheel", WHEEL)];
    let body = format!(
        "{ground}{rows}entity 99 \"Rules\"\n  script rules\n{}",
        car(1, [0.0, 0.75, 0.0], true)
    );
    let mut table = Table::new(
        "wet",
        bad_line(),
        NetSettings::default(),
        None,
        &scripts,
        &body,
    );
    table.join(1);
    play(&mut table);
    let mut seen = Ride::default();
    let mut slid = 0.0_f32;
    for frame in 0..900 {
        let steer = if at(&table.guests[0], 1).z < -60.0 {
            0.5
        } else {
            0.0
        };
        let gas = if frame < 600 { -1.0 } else { 0.0 };
        stick(&mut table.guests[0], steer, gas);
        table.frame();
        seen.look(drawn(&table.guests[0], 1));
        let wheels = table.guests[0].world().wheels(1).unwrap();
        slid = (wheels.iter()).fold(slid, |most, wheel| most.max(wheel.slides[1].abs()));
    }
    stick(&mut table.guests[0], 0.0, 0.0);
    let report = table.guests[0].net_report().unwrap();
    println!("slid at {slid} m/s, jolt {}, {report:?}", seen.jolt);
    assert!(slid > 2.0, "{slid}");
    assert!(report.compared > 300);
    assert!(report.corrections <= 2 && report.worst < 0.1, "{report:?}");
    table.wait(600);
    same_world(&table.server, &table.guests[0]);
}
