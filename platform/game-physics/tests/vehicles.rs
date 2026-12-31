//! Cars against what the physics of real ones says.

mod common;

use common::*;
use foundation::quat::Quat;
use foundation::vec::Vec3;
use game_physics::*;

const CAR: u64 = 10;
const GRIP: f32 = 1.1;

fn spec() -> VehicleSpec {
    let wheel = |x: f32, z: f32| WheelSpec {
        attach: v(x, -0.1, z),
        radius: 0.35,
        rest_length: 0.3,
        travel: 0.2,
        stiffness: 60.0,
        damping: 10.0,
        steered: z > 0.0,
        driven: z < 0.0,
        braked: true,
    };
    VehicleSpec {
        wheels: vec![
            wheel(0.85, 1.35),
            wheel(-0.85, 1.35),
            wheel(0.85, -1.35),
            wheel(-0.85, -1.35),
        ],
        drive_force: 6000.0,
        top_speed: 60.0,
        brake_force: 20000.0,
        max_steer: 0.5,
        grip: GRIP,
        drag: 0.4,
        down_force: 0.0,
        stabilizer: 0.0,
        lock: 0.5,
        roll: 0.3,
        gears: 0,
        backwards: false,
    }
}

/// A car of 1.2 t on a plane that is tilted across by some degrees, with some friction.
fn on(spec: &VehicleSpec, degrees: f32, friction: f32) -> World {
    let mut w = World::new(Config::default()).unwrap();
    let mut ground = fixed(cube(v(2000.0, 2.0, 6000.0)), Vec3::ZERO);
    let tilt = Quat::from_axis_angle(v(0.0, 0.0, 1.0), degrees.to_radians());
    ground.transform.rotation = tilt;
    ground.transform.translation = tilt.rotate_vec(v(0.0, -1.0, 0.0));
    ground.friction = friction;
    w.add(1, &ground).unwrap();
    let above = tilt.rotate_vec(v(0.0, 0.75, 0.0));
    let mut car = dynamic(cube(v(1.8, 0.6, 4.0)), 1200.0, above);
    car.transform.rotation = tilt;
    w.add(CAR, &car).unwrap();
    w.add_vehicle(CAR, spec).unwrap();
    w
}

fn road(spec: &VehicleSpec) -> World {
    on(spec, 0.0, 0.5)
}

fn gas(throttle: f32) -> VehicleInput {
    VehicleInput {
        throttle,
        ..VehicleInput::default()
    }
}

fn place(w: &World) -> Vec3 {
    w.body(CAR).unwrap().transform.translation
}

fn pace(w: &World) -> f32 {
    w.vehicle(CAR).unwrap().speed
}

fn roll_out(w: &mut World, speed: f32) {
    w.set_velocity(CAR, v(0.0, 0.0, speed)).unwrap();
    let mut motion = w.vehicle_motion(CAR).unwrap().clone();
    motion.wheels.fill(speed / 0.35);
    w.set_vehicle_motion(CAR, &motion).unwrap();
}

#[test]
fn it_stops_as_soon_as_its_tyres_allow() {
    for start in [15.0_f32, 30.0] {
        // About as hard as the tyres hold: 0.9 of the weight.
        let brake = 0.9 * GRIP * 1200.0 * G / 20000.0;
        let way = |brake: f32| {
            let mut w = w_at(&spec(), start);
            let from = place(&w).z;
            w.drive(CAR, VehicleInput { brake, ..gas(0.0) }).unwrap();
            run(&mut w, 8.0);
            assert!(pace(&w).abs() < 0.01, "{}", pace(&w));
            place(&w).z - from
        };
        let (gentle, locked) = (way(brake), way(1.0));
        let best = start * start / (2.0 * GRIP * G);
        println!("{start} m/s: best {best:.1}, {gentle:.1}, locked {locked:.1}");
        assert!(gentle > best * 0.95 && gentle < best / 0.9 * 1.05);
        // Wheels that stand still slide, and that takes longer.
        assert!(locked > gentle * 1.05 && locked < best * 1.45);
    }
}

fn w_at(spec: &VehicleSpec, speed: f32) -> World {
    let mut w = road(spec);
    run(&mut w, 1.0);
    roll_out(&mut w, speed);
    w
}

/// The greatest sideways acceleration in a bend that gets tighter, in parts of gravity, with how
/// far it leans there, in degrees.
fn bend(spec: &VehicleSpec, start: f32) -> (f32, f32) {
    let mut w = w_at(spec, start);
    let (mut most, mut lean) = (0.0_f32, 0.0_f32);
    let mut last = Vec::new();
    for step in 0..600 {
        let steer = step as f32 / 600.0 * 0.6;
        let speed = w.body(CAR).unwrap().velocity;
        let along = (speed.x * speed.x + speed.z * speed.z).sqrt();
        let throttle = ((start - along) * 0.5).clamp(0.0, 0.6);
        w.drive(
            CAR,
            VehicleInput {
                steer,
                ..gas(throttle)
            },
        )
        .unwrap();
        w.step(DT).unwrap();
        let body = w.body(CAR).unwrap();
        let changed = (body.velocity - speed) * (1.0 / DT);
        let way = speed * (1.0 / along);
        let side = changed - way * changed.dot(way);
        last.push(v(side.x, 0.0, side.z).length() / G);
        if last.len() > 20 {
            let mean = last[last.len() - 20..].iter().sum::<f32>() / 20.0;
            if mean > most {
                most = mean;
                let up = body.transform.rotation.rotate_vec(v(0.0, 1.0, 0.0));
                lean = up.y.min(1.0).acos().to_degrees();
            }
        }
    }
    (most, lean)
}

#[test]
fn it_holds_in_bends_as_its_grip_says() {
    let (plain, lean) = bend(&spec(), 20.0);
    let stiff = VehicleSpec {
        stabilizer: 1.0,
        ..spec()
    };
    let (_, level) = bend(&stiff, 20.0);
    let pressed = VehicleSpec {
        down_force: 6.0,
        ..spec()
    };
    let (slow, _) = bend(&pressed, 20.0);
    let (fast, _) = bend(&pressed, 45.0);
    println!(
        "{plain:.2} g leaning {lean:.1}, {level:.1} with a stabilizer, pressed {slow:.2} and {fast:.2} g"
    );
    assert!(plain > GRIP * 0.85 && plain < GRIP * 1.05, "{plain}");
    assert!(level < lean * 0.7, "{level} {lean}");
    // At 45 m/s the air presses as much as the car weighs.
    assert!(fast > slow * 1.4, "{slow} {fast}");
}

#[test]
fn it_stands_on_a_slope_as_long_as_the_tyres_hold() {
    let held = |degrees: f32, friction: f32| {
        let mut w = on(&spec(), degrees, friction);
        let hold = VehicleInput {
            hand_brake: 1.0,
            ..gas(0.0)
        };
        w.drive(CAR, hold).unwrap();
        run(&mut w, 2.0);
        let from = place(&w);
        run(&mut w, 10.0);
        ((place(&w) - from).length(), w.body(CAR).unwrap().sleeping)
    };
    // The tangent of 35 degrees is 0.7.
    let (crept, sleeps) = held(35.0, 0.5);
    println!("crept {crept}");
    assert!(crept < 0.002 && sleeps, "{crept} {sleeps}");
    // On ice there is a tenth of the grip.
    assert!(held(10.0, 0.05).0 > 5.0);
}

#[test]
fn the_hand_brake_throws_the_rear_out() {
    let turned = |hand_brake: f32| {
        let mut w = w_at(&spec(), 18.0);
        let input = VehicleInput {
            steer: 0.35,
            hand_brake,
            ..gas(0.0)
        };
        w.drive(CAR, input).unwrap();
        run(&mut w, 1.2);
        let body = w.body(CAR).unwrap();
        let nose = body.transform.rotation.rotate_vec(v(0.0, 0.0, 1.0));
        let way = body.velocity.try_normalize_scaled().unwrap();
        nose.dot(way).clamp(-1.0, 1.0).acos().to_degrees()
    };
    let (rolls, slides) = (turned(0.0), turned(1.0));
    println!("across its way by {rolls:.1} and {slides:.1} degrees");
    assert!(rolls < 8.0 && slides > 30.0, "{rolls} {slides}");
}

#[test]
fn it_goes_through_its_gears() {
    let geared = VehicleSpec { gears: 5, ..spec() };
    let mut w = road(&geared);
    // From one end of the road.
    w.teleport(CAR, v(0.0, 0.75, -2900.0), Quat::IDENTITY)
        .unwrap();
    run(&mut w, 1.0);
    w.drive(CAR, gas(1.0)).unwrap();
    let (mut gears, mut hundred, mut highest) = (Vec::new(), None, 0.0_f32);
    for step in 0..(60.0 / DT) as usize {
        w.step(DT).unwrap();
        let state = w.vehicle(CAR).unwrap();
        if gears.last() != Some(&state.gear) {
            gears.push(state.gear);
        }
        highest = highest.max(state.turns);
        if hundred.is_none() && state.speed > 100.0 / 3.6 {
            hundred = Some(step as f32 * DT);
        }
    }
    println!(
        "{gears:?}, 100 km/h after {hundred:?} s, {} m/s, {highest}",
        pace(&w)
    );
    assert_eq!(gears, [1, 2, 3, 4, 5]);
    assert!((6.0..12.0).contains(&hundred.unwrap()));
    assert!((45.0..61.0).contains(&pace(&w)) && highest < 1.1);
    // The engine holds it back more than air and tyres do.
    w.drive(CAR, gas(0.0)).unwrap();
    run(&mut w, 5.0);
    let slower = 52.0 - pace(&w);
    let alone = (0.4 * 48.0 * 48.0 / 1200.0 + 0.01 * G) * 5.0;
    assert!(slower > alone * 1.1 && slower < 15.0, "{slower} {alone}");
    // The gears go down again.
    let brake = VehicleInput {
        brake: 0.3,
        ..gas(0.0)
    };
    w.drive(CAR, brake).unwrap();
    while pace(&w) > 7.0 {
        run(&mut w, DT);
    }
    run(&mut w, 0.3);
    assert_eq!(w.vehicle(CAR).unwrap().gear, 1);
    // Gas against its way brakes first, and then it goes backwards.
    w.drive(CAR, gas(-1.0)).unwrap();
    run(&mut w, 8.0);
    let state = w.vehicle(CAR).unwrap();
    assert!(
        state.gear == -1 && (-20.0..-5.0).contains(&state.speed),
        "{state:?}"
    );
    // By hand it stays in a gear and ends where that does.
    let second = VehicleInput {
        gear: Some(2),
        ..gas(1.0)
    };
    w.drive(CAR, second).unwrap();
    run(&mut w, 30.0);
    let state = w.vehicle(CAR).unwrap();
    assert_eq!(state.gear, 2);
    assert!((15.0..30.0).contains(&state.speed), "{}", state.speed);
}

/// One of the driven wheels stands on ice.
#[test]
fn a_locked_axle_pulls_out_of_the_ice() {
    let way = |lock: f32| {
        let mut w = road(&VehicleSpec { lock, ..spec() });
        let mut ice = fixed(cube(v(1.0, 0.1, 3000.0)), v(1.0, -0.04, 1400.0));
        ice.friction = 0.01;
        w.add(2, &ice).unwrap();
        w.drive(CAR, gas(0.6)).unwrap();
        run(&mut w, 4.0);
        place(&w).z
    };
    let (open, locked) = (way(0.0), way(1.0));
    println!("open {open}, locked {locked}");
    assert!(locked > open * 1.5, "{open} {locked}");
}

#[test]
fn it_goes_on_exactly_from_what_was_kept() {
    let geared = VehicleSpec { gears: 4, ..spec() };
    let input = VehicleInput {
        steer: 0.2,
        ..gas(1.0)
    };
    let mut w = road(&geared);
    w.drive(CAR, input).unwrap();
    run(&mut w, 2.5);
    let body = w.body(CAR).unwrap();
    let motion: VehicleMotion = w.vehicle_motion(CAR).unwrap().clone();
    let mut other = road(&geared);
    run(&mut other, 0.5);
    other.drive(CAR, input).unwrap();
    let there = body.transform;
    other
        .teleport(CAR, there.translation, there.rotation)
        .unwrap();
    other.set_velocity(CAR, body.velocity).unwrap();
    other
        .set_angular_velocity(CAR, body.angular_velocity)
        .unwrap();
    other.set_vehicle_motion(CAR, &motion).unwrap();
    for w in [&mut w, &mut other] {
        run(w, 1.0);
    }
    let off = (place(&w) - place(&other)).length();
    assert!(off < 1.0e-3, "{off}");
    assert_eq!(
        w.vehicle_motion(CAR).unwrap().gear,
        other.vehicle_motion(CAR).unwrap().gear
    );
}

#[test]
fn what_it_stands_on_feels_its_weight() {
    let mut w = road(&spec());
    w.remove(1).unwrap();
    let mut raft = dynamic(cube(v(6.0, 1.0, 8.0)), 1200.0, v(0.0, -0.5, 0.0));
    raft.gravity_scale = 0.0;
    w.add(1, &raft).unwrap();
    run(&mut w, 1.0);
    // Both together weigh twice as much as what gravity pulls at.
    let fall = w.body(1).unwrap().velocity.y;
    assert!((fall + 0.5 * G).abs() < 0.8, "{fall}");
}

#[test]
fn tyres_slide_on_the_wet_part_of_the_ground() {
    // The left half holds as usual, the right one a third of that. The friction is the same.
    let like = |grip: f32| Surface {
        grip,
        ..Surface::default()
    };
    let part = 1.0 / 3.0;
    let points = [1.0, 1.0, part, part].map(like).repeat(2);
    let way = |x: f32| {
        let mut w = World::new(Config::default()).unwrap();
        let flat = GroundTile::new(&[0.0; 4], 2, [900.0; 2], |_, _| false).unwrap();
        w.add_ground(1).unwrap();
        let tile = flat.with_surfaces(4, points.clone()).unwrap();
        w.put_ground_tile(1, [0; 2], &tile, Vec3::ZERO).unwrap();
        let car = dynamic(cube(v(1.8, 0.6, 4.0)), 1200.0, v(x, 0.75, 0.0));
        w.add(CAR, &car).unwrap();
        w.add_vehicle(CAR, &spec()).unwrap();
        run(&mut w, 1.0);
        roll_out(&mut w, 15.0);
        let from = place(&w).z;
        w.drive(
            CAR,
            VehicleInput {
                brake: 1.0,
                ..gas(0.0)
            },
        )
        .unwrap();
        run(&mut w, 12.0);
        assert!(pace(&w).abs() < 0.01, "{}", pace(&w));
        place(&w).z - from
    };
    let (dry, wet) = (way(-300.0), way(300.0));
    println!("dry {dry:.1} m, wet {wet:.1} m");
    // Locked wheels slide three times as far, less what tyres lose with speed.
    assert!(wet > dry * 2.5 && wet < dry * 3.5);
}

#[test]
fn a_thing_can_say_how_tyres_hold_on_it() {
    let way = |grip: Option<f32>| {
        let mut w = road(&spec());
        w.set_grip(1, grip).unwrap();
        roll_out(&mut w, 15.0);
        let from = place(&w).z;
        let input = VehicleInput {
            brake: 1.0,
            ..gas(0.0)
        };
        w.drive(CAR, input).unwrap();
        run(&mut w, 12.0);
        place(&w).z - from
    };
    let (usual, wet) = (way(None), way(Some(1.0 / 3.0)));
    println!("usual {usual:.1} m, wet {wet:.1} m");
    assert!(wet > usual * 2.5 && wet < usual * 3.5);
    let mut w = road(&spec());
    assert!(w.set_grip(1, Some(-1.0)).is_err());
}

/// A car that sleeps does not feel its springs. If something hits it, they have to be there in that very
/// step, or it falls and comes down hard on its tyres: another car than the same one that was awake.
#[test]
fn a_blow_moves_a_parked_car_as_far_asleep_as_awake() {
    for start in 0..8 {
        let aside = 0.1 * start as f32 - 0.4;
        let hit = |awake: bool| {
            let mut w = road(&spec());
            // Until it stands quite still.
            for i in 0..300 {
                if i < 240 {
                    w.wake(CAR);
                }
                w.step(DT).unwrap();
            }
            assert!(w.body(CAR).unwrap().sleeping, "{aside}");
            let mut ram = dynamic(cube(v(1.0, 0.5, 1.0)), 900.0, v(aside, 0.8, -4.0));
            ram.velocity = v(0.0, 0.0, 14.0);
            w.add(CAR + 1, &ram).unwrap();
            let way = (0..40).map(|_| {
                if awake {
                    w.wake(CAR);
                }
                w.step(DT).unwrap();
                place(&w)
            });
            way.collect::<Vec<Vec3>>()
        };
        let (asleep, awake) = (hit(false), hit(true));
        assert!(asleep[39].z > 1.5, "{:?}", asleep[39]);
        let apart = asleep.iter().zip(&awake).map(|(a, b)| (*a - *b).length());
        let apart = apart.fold(0.0, f32::max);
        println!("{aside:.1} aside: {apart} m apart");
        assert!(apart < 0.001, "{aside} m aside: {apart} m apart");
    }
}
