//! Each test compares the simulation with an answer worked out by hand.

mod common;

use common::*;
use foundation::quat::Quat;
use foundation::vec::Vec3;
use game_physics::*;
use threads::Pool;

fn at(w: &World, id: Id) -> Vec3 {
    w.body(id).unwrap().transform.translation
}

fn speed(a: Vec3) -> f32 {
    (a.x * a.x + a.y * a.y + a.z * a.z).sqrt()
}

/// Distance a box of friction 0.5 slides in 3 s down a slab tilted `degrees`.
fn slide(degrees: f32) -> f32 {
    let mut w = world();
    let angle = degrees.to_radians();
    let turn = Quat::from_axis_angle(v(1.0, 0.0, 0.0), angle);
    let mut slab = fixed(cube(v(4.0, 1.0, 100.0)), Vec3::ZERO);
    slab.transform.rotation = turn;
    w.add(1, &slab).unwrap();
    let up = turn.rotate_vec(v(0.0, 0.75, 0.0));
    let mut block = dynamic(cube(v(0.5, 0.5, 0.5)), 1.0, up);
    block.transform.rotation = turn;
    block.can_sleep = false;
    w.add(2, &block).unwrap();
    run(&mut w, 3.0);
    let end = at(&w, 2);
    speed(v(end.x - up.x, end.y - up.y, end.z - up.z))
}

#[test]
fn a_box_starts_sliding_where_the_slope_beats_friction() {
    // It holds while tan(angle) < 0.5, which is up to 26.6 degrees.
    assert!(slide(25.0) < 0.02, "moved {}", slide(25.0));
    let angle = 32f32.to_radians();
    let expected = 0.5 * G * (angle.sin() - 0.5 * angle.cos()) * 9.0;
    close(slide(32.0), expected, expected * 0.03);
}

#[test]
fn a_sliding_box_stops_after_the_friction_distance() {
    let mut w = world();
    floor(&mut w, 1);
    let mut block = dynamic(cube(v(1.0, 0.5, 1.0)), 3.0, v(0.0, 0.25, 0.0));
    block.velocity = v(10.0, 0.0, 0.0);
    w.add(2, &block).unwrap();
    run(&mut w, 4.0);
    // v² / (2 µ g)
    let expected = 100.0 / (2.0 * 0.5 * G);
    close(at(&w, 2).x, expected, expected * 0.02);
}

#[test]
fn a_pendulum_swings_with_its_period() {
    let mut w = world();
    let (length, radius, amplitude) = (2.0f32, 0.1f32, 0.1f32);
    w.add(1, &fixed(ball(0.05), v(0.0, 5.0, 0.0))).unwrap();
    let start = v(
        length * amplitude.sin(),
        5.0 - length * amplitude.cos(),
        0.0,
    );
    let mut bob = dynamic(ball(radius), 1.0, start);
    bob.can_sleep = false;
    w.add(2, &bob).unwrap();
    let anchor = v(0.0, 5.0, 0.0);
    w.add_joint(1, 2, &JointSpec::Ball { anchor }).unwrap();

    let mut crossings = Vec::new();
    let mut last = at(&w, 2).x;
    for step in 1..=1200 {
        w.step(DT).unwrap();
        let x = at(&w, 2).x;
        if x.signum() != last.signum() {
            let fraction = last / (last - x);
            crossings.push((step as f32 - 1.0 + fraction) * DT);
        }
        last = x;
    }
    assert!(crossings.len() >= 6, "{crossings:?}");
    let halves = (crossings.len() - 1) as f32;
    let period = 2.0 * (crossings[crossings.len() - 1] - crossings[0]) / halves;
    // A solid bob has its own inertia, and a finite swing lengthens the period.
    let effective = (length * length + 0.4 * radius * radius) / (G * length);
    let expected = std::f32::consts::TAU * effective.sqrt() * (1.0 + amplitude * amplitude / 16.0);
    close(period, expected, expected * 0.01);
}

/// Velocities after a 2 kg ball at 3 m/s strikes a resting 1 kg ball.
fn collide(bounce: f32) -> (f32, f32) {
    let mut w = World::new(Config {
        gravity: Vec3::ZERO,
        ..Config::default()
    })
    .unwrap();
    for (id, mass, x, speed) in [(1, 2.0, -1.0, 3.0), (2, 1.0, 1.0, 0.0)] {
        let mut spec = dynamic(ball(0.5), mass, v(x, 0.0, 0.0));
        spec.velocity = v(speed, 0.0, 0.0);
        spec.bounce = bounce;
        spec.friction = 0.0;
        w.add(id, &spec).unwrap();
    }
    run(&mut w, 1.5);
    (w.velocity(1).unwrap().x, w.velocity(2).unwrap().x)
}

#[test]
fn elastic_and_inelastic_collisions_keep_momentum() {
    let (a, b) = collide(1.0);
    close(a, 1.0, 0.03);
    close(b, 4.0, 0.12);
    let (a, b) = collide(0.0);
    close(a, 2.0, 0.06);
    close(b, 2.0, 0.06);
}

fn car(w: &mut World) {
    car_facing(w, false);
}

fn car_facing(w: &mut World, backwards: bool) {
    let side: f32 = if backwards { -1.0 } else { 1.0 };
    let chassis = dynamic(cube(v(1.8, 0.6, 4.0)), 1200.0, v(0.0, 0.9, 0.0));
    w.add(10, &chassis).unwrap();
    let wheel = |x: f32, z: f32, steered, driven| WheelSpec {
        attach: v(x * side, -0.1, z * side),
        radius: 0.35,
        rest_length: 0.3,
        travel: 0.2,
        stiffness: 60.0,
        damping: 10.0,
        steered,
        driven,
        braked: true,
    };
    let spec = VehicleSpec {
        wheels: vec![
            wheel(0.85, 1.35, true, false),
            wheel(-0.85, 1.35, true, false),
            wheel(0.85, -1.35, false, true),
            wheel(-0.85, -1.35, false, true),
        ],
        drive_force: 6000.0,
        top_speed: 40.0,
        brake_force: 9000.0,
        max_steer: 0.3,
        grip: 1.2,
        drag: 1.0,
        down_force: 0.0,
        stabilizer: 0.0,
        lock: 0.0,
        roll: 0.3,
        gears: 0,
        backwards,
    };
    w.add_vehicle(10, &spec).unwrap();
}

#[test]
fn a_vehicle_that_faces_the_other_way_drives_the_same() {
    let trip = |backwards| {
        let mut w = world();
        floor(&mut w, 1);
        car_facing(&mut w, backwards);
        let input = VehicleInput {
            throttle: 0.5,
            steer: 0.5,
            brake: 0.0,
            ..VehicleInput::default()
        };
        w.drive(10, input).unwrap();
        run(&mut w, 2.5);
        let state = w.vehicle(10).unwrap();
        assert!(state.wheels.iter().all(|w| w.on_ground && w.spin > 5.0));
        // The wheel on the inside of the bend turns further.
        let steers = [0, 1].map(|wheel: usize| state.wheels[wheel].steer);
        close((steers[0] + steers[1]) * 0.5, 0.15, 1.0e-3);
        assert!((steers[0] - steers[1]).abs() > 0.01, "{steers:?}");
        (at(&w, 10), state.speed)
    };
    let (there, speed) = trip(false);
    let (back, same) = trip(true);
    assert!(speed > 5.0 && there.z > 5.0 && there.x < -0.5, "{there:?}");
    close(same, speed, 0.01);
    close(back.x, -there.x, 0.02);
    close(back.z, -there.z, 0.02);
}

#[test]
fn a_vehicle_reaches_its_steady_speed_and_brakes() {
    let mut w = world();
    // Long enough for 45 s near 30 m/s.
    let road = fixed(cube(v(20.0, 2.0, 4000.0)), v(0.0, -1.0, 1900.0));
    w.add(1, &road).unwrap();
    car(&mut w);
    let pedal = VehicleInput {
        throttle: 1.0,
        ..VehicleInput::default()
    };
    w.drive(10, pedal).unwrap();
    run(&mut w, 45.0);
    // Drive F (1 - v / top) balances drag c v².
    let (force, top, drag) = (6000.0f32, 40.0f32, 1.0f32);
    let slope = force / top;
    let expected = (-slope + (slope * slope + 4.0 * drag * force).sqrt()) / (2.0 * drag);
    let state = w.vehicle(10).unwrap();
    close(state.speed, expected, expected * 0.03);
    assert!(state.wheels.iter().all(|wheel| wheel.on_ground));

    let brake = VehicleInput {
        brake: 1.0,
        ..VehicleInput::default()
    };
    w.drive(10, brake).unwrap();
    run(&mut w, 10.0);
    close(w.vehicle(10).unwrap().speed, 0.0, 0.2);
}

#[test]
fn a_vehicle_turns_on_its_steering_radius_to_the_right() {
    let mut w = world();
    floor(&mut w, 1);
    car(&mut w);
    let input = VehicleInput {
        throttle: 0.12,
        steer: 1.0,
        brake: 0.0,
        ..VehicleInput::default()
    };
    w.drive(10, input).unwrap();
    run(&mut w, 8.0);
    let speed = w.vehicle(10).unwrap().speed;
    assert!(speed > 0.5 && speed < 8.0, "{speed}");
    // Turning right while facing +z turns towards -x: negative about +y.
    let yaw_rate = w.body(10).unwrap().angular_velocity.y;
    assert!(yaw_rate < 0.0, "{yaw_rate}");
    // Rear wheels follow wheelbase / tan(steer); the centre is half a
    // wheelbase ahead of them.
    let rear = 2.7 / 0.3f32.tan();
    let expected = (rear * rear + 1.35 * 1.35).sqrt();
    close(speed / -yaw_rate, expected, expected * 0.08);
}

fn walker(w: &mut World, max_slope: f32) {
    let spec = CharacterSpec {
        max_slope: max_slope.to_radians(),
        ..CharacterSpec::default()
    };
    w.add_character(5, &spec, v(0.0, 0.95, 0.0)).unwrap();
}

/// Where a character walking +z at 2 m/s ends up after meeting a ramp.
fn climb(degrees: f32) -> Vec3 {
    let mut w = world();
    floor(&mut w, 1);
    let angle = degrees.to_radians();
    let turn = Quat::from_axis_angle(v(1.0, 0.0, 0.0), -angle);
    // A slab whose top face rises from the floor at z = 2.
    let along = turn.rotate_vec(v(0.0, 0.0, 4.0));
    let down = turn.rotate_vec(v(0.0, -0.25, 0.0));
    let mut ramp = fixed(
        cube(v(3.0, 0.5, 8.0)),
        v(0.0, along.y + down.y, 2.0 + along.z + down.z),
    );
    ramp.transform.rotation = turn;
    w.add(2, &ramp).unwrap();
    walker(&mut w, 45.0);
    w.walk(5, v(0.0, 0.0, 2.0)).unwrap();
    run(&mut w, 4.0);
    w.character(5).unwrap().position
}

#[test]
fn a_character_climbs_only_slopes_within_its_limit() {
    let gentle = climb(35.0);
    assert!(gentle.y > 3.0, "{gentle:?}");
    let steep = climb(60.0);
    assert!(steep.y < 1.4, "{steep:?}");
}

/// Where a character walking into a ledge of this height ends up.
fn mount(height: f32) -> Vec3 {
    let mut w = world();
    floor(&mut w, 1);
    let ledge = fixed(cube(v(6.0, height, 6.0)), v(0.0, height / 2.0, 5.0));
    w.add(2, &ledge).unwrap();
    walker(&mut w, 50.0);
    w.walk(5, v(0.0, 0.0, 2.0)).unwrap();
    run(&mut w, 2.5);
    w.character(5).unwrap().position
}

#[test]
fn a_character_steps_onto_low_ledges_only() {
    let low = mount(0.3);
    assert!(low.z > 3.0, "{low:?}");
    close(low.y, 1.2, 0.05);
    let high = mount(0.6);
    assert!(high.z < 2.0, "{high:?}");
    close(high.y, 0.9, 0.05);
}

#[test]
fn a_character_rides_a_moving_platform() {
    let mut w = world();
    let platform = BodySpec::new(
        cube(v(6.0, 0.5, 6.0)),
        BodyType::Kinematic,
        v(0.0, 2.0, 0.0),
    );
    w.add(2, &platform).unwrap();
    w.add_character(5, &CharacterSpec::default(), v(0.0, 3.16, 0.0))
        .unwrap();
    run(&mut w, 0.5);
    for step in 1..=240 {
        let to = v(2.0 * step as f32 * DT, 2.0, 0.0);
        w.set_transform(2, to, Quat::IDENTITY).unwrap();
        w.step(DT).unwrap();
    }
    let state = w.character(5).unwrap();
    assert_eq!(state.ground, Some(2));
    close(state.position.x - at(&w, 2).x, 0.0, 0.1);
    close(at(&w, 2).x, 8.0, 0.01);
}

#[test]
fn a_teleported_character_leaves_its_platform_behind() {
    let mut w = world();
    let mut platform = BodySpec::new(
        cube(v(6.0, 0.5, 6.0)),
        BodyType::Kinematic,
        v(0.0, 2.0, 0.0),
    );
    platform.velocity = v(3.0, 0.0, 0.0);
    w.add(2, &platform).unwrap();
    w.add_character(5, &CharacterSpec::default(), v(0.0, 3.16, 0.0))
        .unwrap();
    run(&mut w, 0.5);
    assert_eq!(w.character(5).unwrap().ground, Some(2));
    w.teleport(5, v(20.0, 30.0, 0.0), Quat::IDENTITY).unwrap();
    w.step(DT).unwrap();
    let state = w.character(5).unwrap();
    assert_eq!(state.ground, None);
    close(state.position.x, 20.0, 1e-4);
}

#[test]
fn a_character_pushes_a_box() {
    let mut w = world();
    floor(&mut w, 1);
    let crate_ = dynamic(cube(v(0.8, 0.8, 0.8)), 10.0, v(0.0, 0.4, 1.5));
    w.add(2, &crate_).unwrap();
    walker(&mut w, 50.0);
    w.walk(5, v(0.0, 0.0, 2.0)).unwrap();
    run(&mut w, 3.0);
    let pushed = at(&w, 2).z;
    let walker = w.character(5).unwrap().position.z;
    assert!(pushed > 2.5, "{pushed}");
    assert!(walker < pushed - 0.6, "{walker} {pushed}");
}

#[test]
fn a_character_jumps_to_the_height_its_speed_gives() {
    let mut w = world();
    floor(&mut w, 1);
    walker(&mut w, 50.0);
    run(&mut w, 0.5);
    let start = w.character(5).unwrap().position.y;
    w.jump(5, 4.0).unwrap();
    let mut top = start;
    for _ in 0..120 {
        w.step(DT).unwrap();
        top = top.max(w.character(5).unwrap().position.y);
    }
    // v² / 2g, less at most one step of travel.
    close(top - start, 16.0 / (2.0 * G), 0.07);
    assert!(w.character(5).unwrap().grounded);
}

#[test]
fn a_sensor_reports_entry_and_exit_and_blocks_nothing() {
    let mut w = world();
    let zone = BodySpec::new(cube(v(2.0, 1.0, 2.0)), BodyType::Sensor, v(0.0, 2.0, 0.0));
    w.add(9, &zone).unwrap();
    w.add(3, &dynamic(ball(0.2), 1.0, v(0.0, 5.0, 0.0)))
        .unwrap();
    let mut seen = Vec::new();
    for _ in 0..120 {
        w.step(DT).unwrap();
        seen.extend_from_slice(w.events());
    }
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(matches!(
        seen[0],
        ContactEvent::Begin {
            a: 9,
            b: 3,
            sensor: true,
            ..
        }
    ));
    assert_eq!(
        seen[1],
        ContactEvent::End {
            a: 9,
            b: 3,
            sensor: true
        }
    );
    let fall = 0.5 * G * 4.0;
    close(5.0 - at(&w, 3).y, fall, fall * 0.01);
}

#[test]
fn a_sensor_notices_a_character() {
    let mut w = world();
    floor(&mut w, 1);
    let zone = BodySpec::new(cube(v(2.0, 2.0, 1.0)), BodyType::Sensor, v(0.0, 1.0, 2.0));
    w.add(9, &zone).unwrap();
    walker(&mut w, 50.0);
    w.walk(5, v(0.0, 0.0, 2.0)).unwrap();
    let mut seen = Vec::new();
    for _ in 0..180 {
        w.step(DT).unwrap();
        seen.extend(w.events().iter().filter(|e| e.pair() == (9, 5)).copied());
    }
    assert!(
        matches!(
            seen[..],
            [ContactEvent::Begin { .. }, ContactEvent::End { .. }]
        ),
        "{seen:?}"
    );
}

#[test]
fn a_contact_reports_its_normal_and_impulse() {
    let mut w = world();
    floor(&mut w, 1);
    let mut drop = dynamic(ball(0.25), 2.0, v(0.0, 1.25, 0.0));
    drop.can_sleep = false;
    w.add(2, &drop).unwrap();
    for _ in 0..60 {
        w.step(DT).unwrap();
        if let Some(ContactEvent::Begin {
            a,
            b,
            normal,
            impulse,
            point,
            ..
        }) = w.events().first().copied()
        {
            assert_eq!((a, b), (1, 2));
            assert!(normal.y > 0.99, "{normal:?}");
            close(point.y, 0.0, 0.1);
            // Stopping 2 kg that fell one metre.
            let expected = 2.0 * (2.0 * G * 1.0).sqrt();
            close(impulse, expected, expected * 0.15);
            return;
        }
    }
    panic!("the ball never touched the floor");
}

#[test]
fn removing_a_body_ends_its_contacts_and_wakes_what_rested_on_it() {
    let mut w = world();
    floor(&mut w, 1);
    let shelf = fixed(cube(v(2.0, 0.2, 2.0)), v(0.0, 1.0, 0.0));
    w.add(2, &shelf).unwrap();
    w.add(3, &dynamic(cube(v(0.5, 0.5, 0.5)), 1.0, v(0.0, 1.35, 0.0)))
        .unwrap();
    run(&mut w, 4.0);
    assert!(w.body(3).unwrap().sleeping);
    w.remove(2).unwrap();
    w.step(DT).unwrap();
    assert!(w.events().contains(&ContactEvent::End {
        a: 2,
        b: 3,
        sensor: false
    }));
    run(&mut w, 2.0);
    close(at(&w, 3).y, 0.25, 0.01);
}

#[test]
fn layers_that_do_not_collide_pass_through() {
    let mut layers = LayerMatrix::default();
    layers.set(Layer(1), Layer(3), false);
    let mut w = World::new(Config {
        layers,
        ..Config::default()
    })
    .unwrap();
    let mut ground = fixed(cube(v(20.0, 1.0, 20.0)), v(0.0, -0.5, 0.0));
    ground.layer = Layer(1);
    w.add(1, &ground).unwrap();
    for (id, x, layer) in [(2, -2.0, Layer(3)), (3, 2.0, Layer(0))] {
        let mut spec = dynamic(cube(v(1.0, 1.0, 1.0)), 1.0, v(x, 2.0, 0.0));
        spec.layer = layer;
        w.add(id, &spec).unwrap();
    }
    run(&mut w, 2.0);
    assert!(at(&w, 2).y < -5.0);
    close(at(&w, 3).y, 0.5, 0.01);
}

#[test]
fn a_compound_table_rests_on_a_triangle_mesh() {
    let mut w = world();
    let ground = Shape::TriMesh {
        vertices: vec![
            v(-5.0, 0.0, -5.0),
            v(5.0, 0.0, -5.0),
            v(5.0, 0.0, 5.0),
            v(-5.0, 0.0, 5.0),
        ],
        indices: vec![[0, 2, 1], [0, 3, 2]],
    };
    w.add(1, &fixed(ground, Vec3::ZERO)).unwrap();
    let leg = cube(v(0.2, 0.5, 0.2));
    let table = Shape::Compound(vec![
        (Vec3::ZERO, Quat::IDENTITY, cube(v(2.0, 0.5, 1.0))),
        (v(-0.75, -0.5, 0.0), Quat::IDENTITY, leg.clone()),
        (v(0.75, -0.5, 0.0), Quat::IDENTITY, leg),
    ]);
    w.add(2, &dynamic(table, 5.0, v(0.0, 1.0, 0.0))).unwrap();
    run(&mut w, 3.0);
    close(at(&w, 2).y, 0.75, 0.015);
    assert!(speed(w.velocity(2).unwrap()) < 0.01);
}

#[test]
fn scale_and_offset_place_the_shape_in_entity_space() {
    let mut w = world();
    floor(&mut w, 1);
    let mut spec = dynamic(cube(v(1.0, 1.0, 1.0)), 1.0, v(0.0, 3.0, 0.0));
    spec.transform.scale = v(1.0, 2.0, 1.0);
    spec.offset = v(0.0, 0.5, 0.0);
    w.add(2, &spec).unwrap();
    run(&mut w, 3.0);
    // The box is 2 tall with its centre 1 above the entity, so the entity
    // rests on the floor.
    close(at(&w, 2).y, 0.0, 0.01);
    assert_eq!(w.body(2).unwrap().transform.scale, v(1.0, 2.0, 1.0));
}

#[test]
fn a_resting_body_sleeps_until_struck() {
    let mut w = world();
    floor(&mut w, 1);
    w.add(2, &dynamic(cube(v(1.0, 1.0, 1.0)), 2.0, v(0.0, 0.5, 0.0)))
        .unwrap();
    run(&mut w, 5.0);
    assert!(w.body(2).unwrap().sleeping);
    let mut shot = dynamic(ball(0.2), 5.0, v(-3.0, 0.5, 0.0));
    shot.velocity = v(15.0, 0.0, 0.0);
    w.add(3, &shot).unwrap();
    run(&mut w, 1.0);
    assert!(at(&w, 2).x > 0.1, "{:?}", at(&w, 2));
}

#[test]
fn a_body_that_is_put_to_sleep_stays_where_it_is() {
    let mut w = world();
    floor(&mut w, 1);
    // On its edge, a little past the middle.
    let mut spec = dynamic(cube(v(1.0, 1.0, 1.0)), 2.0, v(0.0, 0.708, 0.0));
    spec.transform.rotation = Quat::from_axis_angle(v(0.0, 0.0, 1.0), 0.8);
    w.add(2, &spec).unwrap();
    w.step(DT).unwrap();
    w.sleep(2).unwrap();
    let before = w.body(2).unwrap();
    assert!(before.sleeping);
    run(&mut w, 2.0);
    assert_eq!(w.body(2).unwrap(), before);
    w.apply_impulse(2, v(0.01, 0.0, 0.0)).unwrap();
    run(&mut w, 2.0);
    assert!(at(&w, 2).y < 0.55, "{:?}", at(&w, 2));
    assert!(w.sleep(1).is_err() && w.sleep(9).is_err());
}

#[test]
fn casts_and_overlaps_find_what_is_there() {
    let mut w = world();
    w.add(4, &fixed(cube(v(1.0, 4.0, 4.0)), v(5.0, 0.0, 0.0)))
        .unwrap();
    let all = QueryFilter::default();
    let x = v(1.0, 0.0, 0.0);
    let hit = w.raycast(Vec3::ZERO, x, 100.0, &all).unwrap();
    assert_eq!(hit.id, 4);
    close(hit.distance, 4.5, 1e-4);
    assert!(hit.normal.x < -0.999);
    assert!(
        w.raycast(Vec3::ZERO, v(-1.0, 0.0, 0.0), 100.0, &all)
            .is_none()
    );
    let ignoring = QueryFilter {
        ignore: &[4],
        ..QueryFilter::default()
    };
    assert!(w.raycast(Vec3::ZERO, x, 100.0, &ignoring).is_none());
    // Within a thing there is no side to meet, so it is the one a ray came from.
    let within = w.raycast(v(5.1, 0.0, 0.0), x, 100.0, &all).unwrap();
    assert_eq!((within.id, within.distance), (4, 0.0));
    assert_eq!(within.normal, v(-1.0, 0.0, 0.0));
    let turn = (v(9.0, 0.0, 0.0), Quat::IDENTITY);
    let moved = w.raycast_moved(4, turn, v(9.1, 0.0, 0.0), x, 100.0);
    assert_eq!(moved.unwrap().normal, v(-1.0, 0.0, 0.0));

    let probe = ball(0.5);
    let swept = w
        .shape_cast(&probe, Vec3::ZERO, Quat::IDENTITY, x, 100.0, &all)
        .unwrap()
        .unwrap();
    close(swept.distance, 4.0, 1e-3);
    close(swept.point.x, 4.5, 1e-3);
    let found = |from| {
        w.overlap(&probe, v(from, 0.0, 0.0), Quat::IDENTITY, &all)
            .unwrap()
    };
    assert_eq!(found(4.2), [4]);
    assert!(found(3.0).is_empty());
}

fn joined(a: u64, b: u64, spec: JointSpec) -> Joining {
    Joining {
        a: Some(a),
        b,
        spec,
        settings: JointSettings::default(),
        rest: None,
    }
}

#[test]
fn a_ragdoll_knee_bends_within_its_limits_and_stays_joined() {
    let mut w = World::new(Config {
        gravity: Vec3::ZERO,
        ..Config::default()
    })
    .unwrap();
    let bone = || Shape::Capsule {
        radius: 0.08,
        height: 0.46,
    };
    let ragdoll = RagdollSpec {
        bones: vec![
            (1, dynamic(bone(), 8.0, v(0.0, 2.0, 0.0))),
            (2, dynamic(bone(), 4.0, v(0.0, 1.5, 0.0))),
        ],
        joints: vec![joined(
            1,
            2,
            JointSpec::Hinge {
                anchor: v(0.0, 1.75, 0.0),
                axis: v(1.0, 0.0, 0.0),
                limits: Some([0.0, 2.0]),
            },
        )],
        ..RagdollSpec::default()
    };
    assert_eq!(w.add_ragdoll(&ragdoll).unwrap().len(), 1);
    w.set_velocity(2, v(0.0, 0.0, 8.0)).unwrap();
    for _ in 0..180 {
        w.step(DT).unwrap();
        let a = w.body(1).unwrap().transform;
        let b = w.body(2).unwrap().transform;
        let [x, _, _, qw] = (a.rotation.conjugate() * b.rotation).to_xyzw();
        let angle = 2.0 * (x * qw.signum()).atan2(qw.abs());
        assert!((-0.1..=2.1).contains(&angle), "{angle}");
        // Where each bone thinks the knee is.
        let end = |t: &foundation::transform::Transform, y| {
            let r = t.rotation.rotate_vec(v(0.0, y, 0.0));
            v(
                t.translation.x + r.x,
                t.translation.y + r.y,
                t.translation.z + r.z,
            )
        };
        let (p, q) = (end(&a, -0.25), end(&b, 0.25));
        assert!(speed(v(p.x - q.x, p.y - q.y, p.z - q.z)) < 0.05);
    }
}

/// An arm of 4 kg that hangs on something heavy by a shoulder, after some seconds of pulling itself
/// into a pose. Returns how it is turned and whether it sleeps.
fn lifted(spec: JointSpec, wanted: Quat, torque: f32) -> (Quat, bool) {
    let mut w = world();
    let arm = Shape::Capsule {
        radius: 0.05,
        height: 0.6,
    };
    let body = BodySpec::new(ball(0.1), BodyType::Static, v(0.0, 2.0, 0.0));
    w.add(1, &body).unwrap();
    let mut arm = dynamic(arm, 4.0, v(0.0, 1.7, 0.0));
    arm.angular_damping = 1.0;
    w.add(2, &arm).unwrap();
    let joint = w.add_joint(1, 2, &spec).unwrap();
    let muscle = Muscle {
        pose: [Quat::IDENTITY, wanted],
        stiffness: 2000.0,
        damping: 60.0,
        torque,
    };
    for _ in 0..240 {
        w.set_muscle(joint, Some(&muscle)).unwrap();
        w.step(DT).unwrap();
    }
    let arm = w.body(2).unwrap();
    let end = arm.transform.translation + arm.transform.rotation.rotate_vec(v(0.0, 0.3, 0.0));
    assert!((end - v(0.0, 2.0, 0.0)).length() < 0.01, "{end:?}");
    // Without strength it falls.
    w.set_muscle(joint, None).unwrap();
    for _ in 0..1200 {
        w.step(DT).unwrap();
    }
    let hangs = w.body(2).unwrap().transform.rotation.rotate_vec(Vec3::Y);
    assert!(hangs.y > 0.99, "{hangs:?}");
    (arm.transform.rotation, arm.sleeping)
}

#[test]
fn muscles_hold_a_limb_in_a_pose_as_far_as_they_are_strong_enough() {
    let anchor = v(0.0, 2.0, 0.0);
    let shoulder = JointSpec::SwingTwist {
        anchor,
        axis: v(0.0, -1.0, 0.0),
        swing: 1.9,
        twist: [-0.8, 0.8],
    };
    // Up and forward, and turned about itself as well.
    let wanted = Quat::from_axis_angle(v(1.0, 0.0, 0.0), 1.1)
        * Quat::from_axis_angle(v(0.0, 0.0, 1.0), 0.6)
        * Quat::from_axis_angle(v(0.0, 1.0, 0.0), 0.4);
    // It needs 11 newton metres to hold the arm out.
    let (turn, sleeps) = lifted(shoulder, wanted, 40.0);
    assert!(turn.angular_distance(wanted) < 0.02, "{turn:?} {wanted:?}");
    assert!(sleeps, "it holds still and could rest");
    let (weak, _) = lifted(shoulder, wanted, 3.0);
    assert!(weak.angular_distance(wanted) > 0.5, "{weak:?}");

    // An elbow does not bend farther than it can.
    let elbow = JointSpec::Hinge {
        anchor,
        axis: v(1.0, 0.0, 0.0),
        limits: Some([0.0, 0.8]),
    };
    let about = |angle| Quat::from_axis_angle(v(1.0, 0.0, 0.0), angle);
    let (turn, _) = lifted(elbow, about(0.5), 40.0);
    assert!(turn.angular_distance(about(0.5)) < 0.02, "{turn:?}");
    let (turn, _) = lifted(elbow, about(1.5), 40.0);
    assert!(turn.angular_distance(about(0.8)) < 0.03, "{turn:?}");

    // Nor does a shoulder twist farther, and not the same both ways.
    let axis = v(0.0, -1.0, 0.0);
    let shoulder = JointSpec::SwingTwist {
        anchor,
        axis,
        swing: 1.0,
        twist: [-0.2, 0.6],
    };
    for (to, stops) in [(1.0, 0.6), (-1.0, -0.2), (0.4, 0.4)] {
        let (turn, _) = lifted(shoulder, Quat::from_axis_angle(axis, to), 40.0);
        let off = turn.angular_distance(Quat::from_axis_angle(axis, stops));
        assert!(off < 0.03, "{to} {stops}: {turn:?}");
    }
}

#[test]
fn what_cannot_have_muscles_says_so() {
    let mut w = world();
    for id in [1, 2] {
        w.add(id, &dynamic(ball(0.1), 1.0, v(id as f32, 0.0, 0.0)))
            .unwrap();
    }
    let good = Muscle {
        pose: [Quat::IDENTITY; 2],
        stiffness: 10.0,
        damping: 1.0,
        torque: 5.0,
    };
    let anchor = v(1.5, 0.0, 0.0);
    for spec in [
        JointSpec::Fixed { anchor },
        JointSpec::Slider {
            anchor,
            axis: Vec3::Y,
            limits: None,
        },
    ] {
        let joint = w.add_joint(1, 2, &spec).unwrap();
        assert!(w.set_muscle(joint, Some(&good)).is_err());
        w.remove_joint(joint).unwrap();
        assert_eq!(w.set_muscle(joint, None), Err(Error::UnknownJoint));
    }
    let joint = w.add_joint(1, 2, &JointSpec::Ball { anchor }).unwrap();
    w.set_muscle(joint, Some(&good)).unwrap();
    for bad in [
        Muscle {
            stiffness: f32::NAN,
            ..good
        },
        Muscle {
            torque: -1.0,
            ..good
        },
        Muscle {
            pose: [Quat::IDENTITY, Quat::from_xyzw([0.0; 4])],
            ..good
        },
    ] {
        assert!(w.set_muscle(joint, Some(&bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn a_refused_ragdoll_leaves_nothing_behind() {
    let mut w = world();
    let ragdoll = RagdollSpec {
        bones: vec![(1, dynamic(ball(0.1), 1.0, Vec3::ZERO))],
        joints: vec![joined(1, 7, JointSpec::Ball { anchor: Vec3::ZERO })],
        ..RagdollSpec::default()
    };
    assert!(w.add_ragdoll(&ragdoll).is_err());
    let ragdoll = RagdollSpec {
        joints: Vec::new(),
        through: vec![(1, 7)],
        ..ragdoll
    };
    assert!(w.add_ragdoll(&ragdoll).is_err());
    assert_eq!(w.ids().count(), 0);
}

#[test]
fn bones_that_touch_at_rest_are_not_pushed_apart() {
    let apart = |through: Vec<(u64, u64)>| {
        let mut w = World::new(Config {
            gravity: Vec3::ZERO,
            ..Config::default()
        })
        .unwrap();
        let ragdoll = RagdollSpec {
            bones: vec![
                (1, dynamic(ball(0.2), 1.0, Vec3::ZERO)),
                (2, dynamic(ball(0.2), 1.0, v(0.3, 0.0, 0.0))),
            ],
            joints: Vec::new(),
            through,
        };
        w.add_ragdoll(&ragdoll).unwrap();
        for _ in 0..60 {
            w.step(DT).unwrap();
        }
        assert!(w.broken_joints().is_empty());
        w.body(2).unwrap().transform.translation.x - w.body(1).unwrap().transform.translation.x
    };
    assert!(apart(Vec::new()) > 0.35);
    close(apart(vec![(1, 2)]), 0.3, 1e-6);
}

#[test]
fn bad_input_is_refused() {
    let mut w = world();
    let good = dynamic(ball(1.0), 1.0, Vec3::ZERO);
    w.add(1, &good).unwrap();
    assert_eq!(w.add(1, &good), Err(Error::Exists(1)));
    assert_eq!(
        w.add(2, &dynamic(ball(0.0), 1.0, Vec3::ZERO)),
        Err(Error::Invalid("shape size"))
    );
    assert_eq!(
        w.add(2, &dynamic(ball(1.0), f32::NAN, Vec3::ZERO)),
        Err(Error::Invalid("mass"))
    );
    assert_eq!(w.remove(2), Err(Error::Unknown(2)));
    assert!(w.step(0.0).is_err());
    assert!(!w.contains(2));
}

/// A floor, a ball, a lift that rises, a car and somebody who walks.
fn little() -> World {
    let mut w = world();
    floor(&mut w, 1);
    w.add(2, &dynamic(ball(0.3), 2.0, v(3.0, 1.0, 0.0)))
        .unwrap();
    let mut lift = fixed(cube(v(1.0, 0.2, 1.0)), v(-3.0, 1.0, 0.0));
    lift.body = BodyType::Kinematic;
    lift.velocity = v(0.0, 0.1, 0.0);
    w.add(3, &lift).unwrap();
    walker(&mut w, 50.0);
    w.walk(5, v(0.0, 0.0, 1.0)).unwrap();
    car(&mut w);
    run(&mut w, 0.5);
    w
}

#[test]
fn numbers_that_are_too_large_are_refused_and_change_nothing() {
    let (far, turn) = (v(0.0, 3e7, 0.0), Quat::IDENTITY);
    type Call<'a> = &'a dyn Fn(&mut World) -> Result<(), Error>;
    let all: [(&str, Call); 20] = [
        ("place", &|w| w.set_transform(2, far, turn)),
        ("jump there", &|w| w.teleport(2, far, turn)),
        ("place of a lift", &|w| w.set_transform(3, far, turn)),
        ("place of a walker", &|w| w.teleport(5, far, turn)),
        ("speed", &|w| w.set_velocity(2, far)),
        ("speed of a lift", &|w| w.set_velocity(3, far)),
        ("speed of a walker", &|w| w.set_velocity(5, far)),
        ("spin", &|w| w.set_angular_velocity(2, far)),
        ("spin of a lift", &|w| w.set_angular_velocity(3, far)),
        ("walk", &|w| w.walk(5, v(3e7, 0.0, 0.0))),
        ("jump", &|w| w.jump(5, 3e7)),
        ("push", &|w| w.apply_impulse(2, v(1e26, 0.0, 0.0))),
        ("force", &|w| w.add_force(2, v(1e26, 0.0, 0.0), None)),
        ("scale", &|w| w.set_scale(2, Vec3::ONE * 3e7)),
        ("scale of a lift", &|w| w.set_scale(3, Vec3::ONE * 3e7)),
        ("scale of a walker", &|w| w.set_scale(5, Vec3::ONE * 3e7)),
        ("a little less", &|w| w.set_scale(5, Vec3::ONE * 9e6)),
        ("short step", &|w| w.step(1e-7)),
        ("long step", &|w| w.step(1e4)),
        ("heavy", &|w| {
            w.add(9, &dynamic(ball(1.0), 1e16, Vec3::ZERO))
        }),
    ];
    let mut usual = little();
    run(&mut usual, 1.0);
    for (what, call) in all {
        let mut w = little();
        assert!(call(&mut w).is_err(), "{what} is taken");
        run(&mut w, 1.0);
        assert_eq!(
            w.state_hash(),
            usual.state_hash(),
            "{what} changes something"
        );
    }
}

#[test]
fn the_world_goes_on_when_something_leaves_it_for_good() {
    // Each is 9,900 km away and goes on at 100 km/s, in every direction.
    for way in [
        v(1.0, 0.0, 0.0),
        v(0.0, 1.0, 0.0),
        v(0.0, -1.0, 0.0),
        v(-0.6, 0.0, 0.8),
    ] {
        let mut w = little();
        let (there, fast) = (way * 9.9e6, way * 1e5);
        for id in [2, 3, 5, 10] {
            w.teleport(id, there + v(id as f32 * 1000.0, 0.0, 0.0), Quat::IDENTITY)
                .unwrap();
            w.set_velocity(id, fast).unwrap();
        }
        w.add(4, &dynamic(ball(0.3), 2.0, v(0.0, 1.0, 5.0)))
            .unwrap();
        for step in 0..600 {
            w.set_velocity(5, fast).unwrap();
            if let Err(error) = w.step(1.0 / 60.0) {
                panic!("step {step}, {way:?}: {error}");
            }
        }
        // Whoever stayed is as well as ever.
        close(at(&w, 4).y, 0.3, 0.01);
        for id in [2, 3, 5, 10] {
            assert!(at(&w, id).is_finite(), "{id}: {:?}", at(&w, id));
        }
        // And everybody can come back.
        w.teleport(5, v(6.0, 0.95, 0.0), Quat::IDENTITY).unwrap();
        w.set_velocity(5, Vec3::ZERO).unwrap();
        run(&mut w, 1.0);
        close(at(&w, 5).y, 0.95, 0.05);
    }
}

/// Boxes, balls, ropes, a vehicle and a character all interacting.
fn busy(threads: usize) -> u64 {
    let mut w = World::new(Config {
        pool: Pool::new(threads),
        ..Config::default()
    })
    .unwrap();
    floor(&mut w, 1);
    car(&mut w);
    for i in 0..216u64 {
        let (x, y, z) = (i % 6, i / 36, i / 6 % 6);
        let place = v(x as f32 * 0.55 - 6.0, 0.4 + y as f32 * 0.6, z as f32 * 0.55);
        let shape = if i % 3 == 0 {
            ball(0.25)
        } else {
            cube(v(0.5, 0.5, 0.5))
        };
        w.add(100 + i, &dynamic(shape, 1.0, place)).unwrap();
    }
    for i in 0..20u64 {
        let (a, b) = (100 + 180 + i, 100 + 181 + i);
        let rope = JointSpec::Rope {
            anchor_a: at(&w, a),
            anchor_b: at(&w, b),
            length: 1.0,
        };
        w.add_joint(a, b, &rope).unwrap();
    }
    walker(&mut w, 50.0);
    w.walk(5, v(-1.5, 0.0, 0.5)).unwrap();
    let input = VehicleInput {
        throttle: 0.6,
        steer: -0.4,
        brake: 0.0,
        ..VehicleInput::default()
    };
    w.drive(10, input).unwrap();
    run(&mut w, 5.0);
    w.state_hash()
}

/// Six hundred boxes that all land in the same steps, on ground of triangles:
/// enough for the work on them to be handed out to the threads. Gives back
/// every event as told, the most that began in one step, and the state.
fn crowd(threads: usize) -> (String, usize, u64) {
    let mut w = World::new(Config {
        pool: Pool::new(threads),
        ..Config::default()
    })
    .unwrap();
    let mesh = Shape::TriMesh {
        vertices: vec![
            v(-40.0, 0.0, -40.0),
            v(40.0, 0.0, -40.0),
            v(40.0, 0.0, 40.0),
            v(-40.0, 0.0, 40.0),
        ],
        indices: vec![[0, 2, 1], [0, 3, 2]],
    };
    w.add(1, &fixed(mesh, Vec3::ZERO)).unwrap();
    for i in 0..600u64 {
        let (x, y, z) = (i % 20, i / 300, i / 20 % 15);
        let place = v(x as f32 - 10.0, 0.45 + y as f32 * 0.7, z as f32 - 7.0);
        let shape = cube(v(0.5, 0.5, 0.5));
        w.add(100 + i, &dynamic(shape, 1.0, place)).unwrap();
    }
    let (mut told, mut most) = (String::new(), 0);
    for _ in 0..120 {
        w.step(DT).unwrap();
        let begun = w.events().iter();
        let begun = begun.filter(|e| matches!(e, ContactEvent::Begin { .. }));
        most = most.max(begun.count());
        told += &format!("{:?}\n", w.events());
    }
    (told, most, w.state_hash())
}

#[test]
fn many_contacts_at_once_are_told_the_same_on_any_thread_count() {
    let first = crowd(1);
    assert!(first.1 > 256, "{} began at once", first.1);
    for threads in [4, 6] {
        let (told, most, state) = crowd(threads);
        assert_eq!((most, state), (first.1, first.2), "{threads} threads");
        assert!(told == first.0, "events differ on {threads} threads");
    }
}

#[test]
fn what_removed_bodies_touched_ends_at_the_next_step() {
    let mut w = world();
    floor(&mut w, 1);
    let size = cube(v(1.0, 1.0, 1.0));
    for id in 2..10 {
        let place = v((id % 2) as f32, 0.5 + ((id - 2) / 2) as f32, 0.0);
        w.add(id, &dynamic(size.clone(), 1.0, place)).unwrap();
    }
    run(&mut w, 0.5);
    let out = [4, 5, 2, 9];
    let gone = |&(a, b): &(Id, Id)| out.contains(&a) || out.contains(&b);
    let theirs: Vec<(Id, Id)> = w.touching().filter(gone).collect();
    assert!(theirs.len() >= 8, "{theirs:?}");
    out.iter().for_each(|&id| w.remove(id).unwrap());
    // Nothing touches them any more, also when an id comes back before the step.
    assert!(!w.touching().any(|pair| gone(&pair)));
    w.add(4, &dynamic(size, 1.0, v(5.0, 3.0, 0.0))).unwrap();
    assert!(!w.touching().any(|pair| gone(&pair)));
    w.step(1.0 / 60.0).unwrap();
    for pair in theirs {
        let ends =
            |e: &&ContactEvent| matches!(e, ContactEvent::End { a, b, .. } if (*a, *b) == pair);
        assert_eq!(w.events().iter().filter(ends).count(), 1, "{pair:?}");
    }
    assert!(!w.touching().any(|pair| gone(&pair)));
    assert_eq!(w.remove(2), Err(Error::Unknown(2)));
}

#[test]
fn the_same_calls_give_the_same_state_on_any_thread_count() {
    let first = busy(1);
    for threads in [1, 2, 4, 6] {
        assert_eq!(busy(threads), first, "{threads} threads");
    }
}

/// Scripts ask who sleeps, and what they ask of went on with the limit that Rapier had: 0.1 m/s for the
/// farthest point, though it was called 0.05.
#[test]
fn what_drifts_slowly_falls_asleep() {
    for (speed, spin, sleeps) in [
        (0.03, 0.0, true),
        (0.06, 0.0, true),
        (0.095, 0.0, true),
        (0.12, 0.0, false),
        (0.0, 0.1, true),
        (0.0, 0.2, false),
    ] {
        let mut w = World::new(Config {
            gravity: Vec3::ZERO,
            ..Config::default()
        })
        .unwrap();
        let mut body = dynamic(cube(Vec3::ONE), 10.0, Vec3::ZERO);
        body.velocity = v(speed, 0.0, 0.0);
        body.angular_velocity = v(0.0, spin, 0.0);
        w.add(1, &body).unwrap();
        for _ in 0..60 {
            w.step(DT).unwrap();
        }
        let asleep = w.body(1).unwrap().sleeping;
        assert_eq!(asleep, sleeps, "{speed} m/s, {spin} rad/s");
    }
}

/// CI runs this on Linux and Windows against the same recorded value.
/// The value belongs to the engine as it is: whoever changes how `bodies` solves
/// or finds contacts records it anew, after the test above has passed.
#[test]
fn the_state_matches_the_recorded_cross_platform_value() {
    let recorded = include_str!("fixtures/cross_platform.hash").trim();
    assert_eq!(format!("{:016x}", busy(4)), recorded);
}

#[test]
fn a_creeping_body_sleeps_only_if_its_own_threshold_says_so() {
    let mut w = World::new(Config {
        gravity: v(0.0, 0.0, 0.0),
        ..Config::default()
    })
    .unwrap();
    let mut creeping = BodySpec::new(
        Shape::Box(v(0.2, 0.2, 0.2)),
        BodyType::Dynamic { mass: 1.0 },
        v(0.0, 0.0, 0.0),
    );
    creeping.velocity = v(0.15, 0.0, 0.0);
    w.add(1, &creeping).unwrap();
    creeping.transform.translation = v(0.0, 3.0, 0.0);
    creeping.sleep_speed = 0.2;
    creeping.sleep_after = 0.3;
    w.add(2, &creeping).unwrap();
    for _ in 0..60 {
        w.step(1.0 / 60.0).unwrap();
    }
    assert!(!w.body(1).unwrap().sleeping);
    let slept = w.body(2).unwrap();
    assert!(slept.sleeping);
    // It stopped where it fell asleep, at about 0.3 s.
    assert!(
        (0.03..0.08).contains(&slept.transform.translation.x),
        "{}",
        slept.transform.translation.x
    );
    creeping.sleep_speed = -1.0;
    assert_eq!(w.add(3, &creeping), Err(Error::Invalid("sleep")));
}

#[test]
fn a_contact_reports_how_fast_it_closed() {
    let mut w = World::new(Config::default()).unwrap();
    let ground = BodySpec::new(
        Shape::Box(v(20.0, 1.0, 20.0)),
        BodyType::Static,
        v(0.0, -0.5, 0.0),
    );
    w.add(1, &ground).unwrap();
    let block = |x: f32, y: f32| {
        BodySpec::new(
            Shape::Box(v(1.0, 1.0, 1.0)),
            BodyType::Dynamic { mass: 500.0 },
            v(x, y, 0.0),
        )
    };
    // One set down on the ground, one dropped from 1.25 m above it.
    w.add(2, &block(0.0, 0.5)).unwrap();
    w.add(3, &block(3.0, 1.75)).unwrap();
    let mut seen = std::collections::BTreeMap::new();
    for _ in 0..90 {
        w.step(1.0 / 60.0).unwrap();
        for event in w.events() {
            if let ContactEvent::Begin { b, closing, .. } = *event {
                seen.entry(b).or_insert(closing);
            }
        }
    }
    assert!(seen[&2] < 0.2, "{seen:?}");
    // sqrt(2 g h) is 4.95 m/s; the step it lands in is not counted.
    assert!((4.4..5.1).contains(&seen[&3]), "{seen:?}");
}

#[test]
fn turns_go_back_into_a_world_bit_for_bit() {
    let mut w = world();
    for i in 0..200_u64 {
        let (a, b) = (i as f32 * 0.37, i as f32 * 0.11);
        let turn = Quat::from_axis_angle(v(a.sin(), b.cos(), 0.3).normalize(), a * 0.5);
        let mut spec = dynamic(ball(0.5), 1.0, v(i as f32 * 3.0, 50.0, 0.0));
        spec.transform.rotation = turn;
        w.add(1000 + i, &spec).unwrap();
        let once = w.body(1000 + i).unwrap().transform.rotation;
        spec.transform.rotation = once;
        w.remove(1000 + i).unwrap();
        w.add(1000 + i, &spec).unwrap();
        let twice = w.body(1000 + i).unwrap().transform.rotation;
        let bits = |q: Quat| q.to_xyzw().map(f32::to_bits);
        assert_eq!(bits(once), bits(twice), "{i}");
        // One rounding step over unit length.
        let long = Quat::from_xyzw(once.to_xyzw().map(|x| x * (1.0 + f32::EPSILON)));
        w.teleport(1000 + i, spec.transform.translation, long)
            .unwrap();
        let read = w.body(1000 + i).unwrap().transform.rotation;
        assert_eq!(bits(long), bits(read), "{i}");
    }
}

/// A static wall of four blocks in a row, a metre each, its top at 1 m.
fn row() -> BodySpec {
    let parts = (0..4)
        .map(|i| {
            let block = Shape::Box(v(1.0, 1.0, 1.0));
            (v(i as f32, 0.0, 0.0), Quat::IDENTITY, block)
        })
        .collect();
    BodySpec::new(Shape::Compound(parts), BodyType::Static, v(0.0, 0.5, 0.0))
}

#[test]
fn parts_of_a_body_can_be_taken_away_and_it_stays_one_body() {
    let mut w = World::new(Config::default()).unwrap();
    w.add_parts(1, &row()).unwrap();
    assert_eq!(w.ids().count(), 1);
    // A plank across the second and third blocks.
    let plank = BodySpec::new(
        Shape::Box(v(1.6, 0.2, 0.5)),
        BodyType::Dynamic { mass: 10.0 },
        v(1.5, 1.1, 0.0),
    );
    w.add(2, &plank).unwrap();
    let mut events = Vec::new();
    let mut run = |w: &mut World, steps: usize| {
        events.clear();
        for _ in 0..steps {
            w.step(1.0 / 60.0).unwrap();
            events.extend_from_slice(w.events());
        }
        events.clone()
    };
    let met = run(&mut w, 120);
    assert!(
        matches!(met[..], [ContactEvent::Begin { a: 1, b: 2, .. }]),
        "{met:?}"
    );
    assert!(w.body(2).unwrap().sleeping);
    let filter = QueryFilter::default();
    assert_eq!(
        w.overlap(
            &Shape::Box(v(3.0, 0.5, 0.5)),
            v(1.5, 0.5, 0.0),
            Quat::IDENTITY,
            &filter
        ),
        Ok(vec![1])
    );
    // Under one end: it still rests on the other block, and is woken.
    w.remove_parts(1, &[2]).unwrap();
    assert!(!w.body(2).unwrap().sleeping);
    assert_eq!(run(&mut w, 2), []);
    // What is gone is passed over, what never was is not.
    w.remove_parts(1, &[2]).unwrap();
    assert_eq!(w.remove_parts(1, &[4]), Err(Error::Invalid("part")));
    let down = v(0.0, -1.0, 0.0);
    let hit = w.raycast(v(3.0, 3.0, 0.0), down, 10.0, &filter).unwrap();
    assert_eq!(hit.id, 1);
    // The last block it rests on goes: the contact ends and the plank falls.
    w.remove_parts(1, &[1]).unwrap();
    let parted = run(&mut w, 1);
    assert!(
        matches!(parted[..], [ContactEvent::End { a: 1, b: 2, .. }]),
        "{parted:?}"
    );
    run(&mut w, 60);
    assert!(w.body(2).unwrap().transform.translation.y < 0.5);
    assert_eq!(
        w.remove_parts(1, &[0, 3]),
        Err(Error::Invalid("the last part"))
    );
    assert_eq!(
        w.set_scale(1, v(2.0, 2.0, 2.0)),
        Err(Error::Invalid("scale of a body of parts"))
    );
    w.remove(1).unwrap();
    assert_eq!(
        w.raycast(v(3.0, 3.0, 0.0), down, 10.0, &filter)
            .map(|h| h.id),
        None
    );
}

#[test]
fn a_blow_on_a_body_of_parts_is_the_whole_blow() {
    // A plank dropped flat across two blocks hits as hard as on one long one.
    let hit = |whole: bool| {
        let mut w = World::new(Config::default()).unwrap();
        if whole {
            let long = Shape::Box(v(4.0, 1.0, 1.0));
            let spec = BodySpec::new(long, BodyType::Static, v(1.5, 0.5, 0.0));
            w.add(1, &spec).unwrap();
        } else {
            w.add_parts(1, &row()).unwrap();
        }
        let plank = BodySpec::new(
            Shape::Box(v(1.6, 0.2, 0.5)),
            BodyType::Dynamic { mass: 10.0 },
            v(1.5, 2.0, 0.0),
        );
        w.add(2, &plank).unwrap();
        for _ in 0..120 {
            w.step(1.0 / 60.0).unwrap();
            if let Some(&ContactEvent::Begin {
                impulse, closing, ..
            }) = w.events().first()
            {
                return (impulse, closing);
            }
        }
        panic!("the plank never landed");
    };
    let (one, parts) = (hit(true), hit(false));
    assert!(one.0 > 0.0 && one.1 > 1.0, "{one:?}");
    assert!((parts.0 - one.0).abs() < 0.2 * one.0, "{parts:?} {one:?}");
    assert!((parts.1 - one.1).abs() < 0.2, "{parts:?} {one:?}");
}

#[test]
fn a_character_stands_on_a_body_of_parts_and_is_stopped_by_it() {
    let mut w = World::new(Config::default()).unwrap();
    // A floor of blocks with two more stacked at its far end, all one body.
    let block = |x: f32, y: f32| {
        let cube = Shape::Box(v(1.0, 1.0, 1.0));
        (v(x, y, 0.0), Quat::IDENTITY, cube)
    };
    let mut parts: Vec<_> = (0..4).map(|i| block(i as f32, 0.0)).collect();
    parts.extend([block(3.0, 1.0), block(3.0, 2.0)]);
    let shape = Shape::Compound(parts);
    let spec = BodySpec::new(shape, BodyType::Static, v(0.0, -0.5, 0.0));
    w.add_parts(1, &spec).unwrap();
    w.add_character(2, &CharacterSpec::default(), v(0.0, 0.95, 0.0))
        .unwrap();
    w.walk(2, v(3.0, 0.0, 0.0)).unwrap();
    let mut events = Vec::new();
    for n in 0..90 {
        w.step(1.0 / 60.0).unwrap();
        let at = w.body(2).unwrap().transform.translation;
        events.extend(w.events().iter().map(|&e| (n, at, e)));
    }
    assert!(
        matches!(events[..], [(_, _, ContactEvent::Begin { a: 1, b: 2, .. })]),
        "{events:#?}"
    );
    assert!(w.character(2).unwrap().grounded);
    let at = w.body(2).unwrap().transform.translation;
    assert!(at.x > 1.8 && at.x < 2.3 && at.y < 1.0, "{at:?}");
    // It moves as one.
    w.teleport(1, v(0.0, -0.5, 10.0), Quat::IDENTITY).unwrap();
    let down = v(0.0, -1.0, 0.0);
    let filter = QueryFilter::default();
    let hit = w.raycast(v(3.0, 5.0, 10.0), down, 10.0, &filter).unwrap();
    assert_eq!(hit.id, 1);
    // The top of the second block stacked on the floor is at 2 m.
    assert!((hit.distance - 3.0).abs() < 1e-3, "{}", hit.distance);
    w.remove(1).unwrap();
    assert!(w.raycast(v(3.0, 5.0, 10.0), down, 10.0, &filter).is_none());
}

#[test]
fn a_ready_shape_collides_as_the_shape_it_was_made_from() {
    let points: Vec<Vec3> = (0..8)
        .map(|i| {
            let side = |bit: i32| if i & bit == 0 { -0.5 } else { 0.5 };
            v(side(1), side(2), side(4))
        })
        .collect();
    let ready = Shape::Ready(ReadyShape::new(&Shape::ConvexHull(points.clone())).unwrap());
    let fall = |shape: &Shape| {
        let mut w = World::new(Config::default()).unwrap();
        let ground = Shape::Box(v(20.0, 1.0, 20.0));
        w.add(
            1,
            &BodySpec::new(ground, BodyType::Static, v(0.0, -0.5, 0.0)),
        )
        .unwrap();
        let body = BodySpec::new(
            shape.clone(),
            BodyType::Dynamic { mass: 5.0 },
            v(0.1, 2.0, 0.0),
        );
        w.add(2, &body).unwrap();
        for _ in 0..90 {
            w.step(1.0 / 60.0).unwrap();
        }
        w.state_hash()
    };
    assert_eq!(fall(&ready), fall(&Shape::ConvexHull(points)));
    assert!(ReadyShape::new(&row().shape).is_err());
    let mut scaled = BodySpec::new(ready, BodyType::Static, v(0.0, 0.0, 0.0));
    scaled.transform.scale = v(2.0, 2.0, 2.0);
    let mut w = World::new(Config::default()).unwrap();
    assert!(w.add(1, &scaled).is_err());
}

fn weightless() -> World {
    World::new(Config {
        gravity: Vec3::ZERO,
        ..Config::default()
    })
    .unwrap()
}

/// Two cubes of side 0.2, side by side as one body.
fn pair() -> Shape {
    let half = v(0.2, 0.2, 0.2);
    Shape::Compound(vec![
        (v(0.0, 0.0, -0.15), Quat::IDENTITY, cube(half)),
        (v(0.0, 0.0, 0.15), Quat::IDENTITY, cube(half)),
    ])
}

/// Every body is kept from passing through what is fixed (`tunnelling.rs`).
/// What `continuous` adds is that a thin wall that moves holds too.
#[test]
fn only_a_continuous_body_is_swept_against_what_moves() {
    let mut w = weightless();
    let wall = cube(v(0.05, 20.0, 20.0));
    w.add(1, &BodySpec::new(wall, BodyType::Kinematic, Vec3::ZERO))
        .unwrap();
    // Each would be 1.7 m on after one step, clear of the wall it started before.
    for (i, shape) in [cube(v(0.2, 0.2, 0.2)), pair()].into_iter().enumerate() {
        for continuous in [false, true] {
            let id = 2 + 2 * i as Id + Id::from(continuous);
            let mut spec = dynamic(shape.clone(), 1.0, v(-1.0, id as f32, 0.0));
            spec.velocity = v(100.0, 0.0, 0.0);
            spec.continuous = continuous;
            w.add(id, &spec).unwrap();
        }
    }
    run(&mut w, 0.1);
    for id in [2, 4] {
        assert!(at(&w, id).x > 1.0, "{id} was held at {}", at(&w, id).x);
    }
    for id in [3, 5] {
        assert!(at(&w, id).x < 0.0, "{id} passed to {}", at(&w, id).x);
    }
}

/// What is swept is every part with its real shape and nothing else: a thin post
/// at a part's side holds the whole, and one that fits between two parts does
/// not, even though it stands right in the way of the body's middle.
#[test]
fn a_fast_compound_is_held_by_what_its_parts_meet() {
    let mut w = weightless();
    // Beside the middle of the single cube, and of the compounds' parts.
    for (id, height, aside) in [
        (1, 0.0, 0.09),
        (2, 3.0, 0.23),
        (3, 6.0, 0.35),
        (4, 9.0, 0.0),
    ] {
        let post = cube(v(0.02, 1.0, 0.02));
        w.add(id, &fixed(post, v(0.0, height, aside))).unwrap();
    }
    for (id, height, shape) in [
        (5, 0.0, cube(v(0.2, 0.2, 0.2))),
        (6, 3.0, pair()),
        (7, 6.0, pair()),
        (8, 9.0, pair()),
    ] {
        let mut spec = dynamic(shape, 1.0, v(-1.0, height, 0.0));
        spec.velocity = v(100.0, 0.0, 0.0);
        w.add(id, &spec).unwrap();
    }
    // At another size its parts are elsewhere.
    w.set_scale(7, v(1.5, 1.5, 1.5)).unwrap();
    run(&mut w, 0.1);
    // Unhindered, each would be 9 m on. They hit the post with an edge.
    for id in [5, 6, 7] {
        assert!(at(&w, id).x < 2.0, "{id} flew past, to {}", at(&w, id).x);
    }
    assert!(at(&w, 8).x > 8.0, "held at {} by nothing", at(&w, 8).x);
}

#[test]
fn being_continuous_does_not_change_how_a_slow_body_moves() {
    let after = |continuous| {
        let mut w = world();
        floor(&mut w, 1);
        // Set down on one corner, to tip over too gently for any sweep.
        let mut spec = dynamic(pair(), 3.0, v(0.0, 0.26, 0.0));
        spec.transform.rotation = Quat::from_axis_angle(v(1.0, 0.0, 0.3), 0.7);
        spec.continuous = continuous;
        w.add(2, &spec).unwrap();
        w.apply_impulse(2, v(0.6, 0.0, 0.3)).unwrap();
        run(&mut w, 1.5);
        w.body(2).unwrap()
    };
    assert_eq!(after(false), after(true));
}

#[test]
fn a_body_sleeps_below_its_sleep_speed_and_not_above() {
    let mut w = weightless();
    for (id, part) in [(1, 0.9), (2, 1.1)] {
        let mut spec = dynamic(ball(0.1), 1.0, v(0.0, id as f32, 0.0));
        spec.velocity = v(spec.sleep_speed * part, 0.0, 0.0);
        w.add(id, &spec).unwrap();
    }
    run(&mut w, 2.0);
    assert!(w.body(1).unwrap().sleeping);
    assert!(!w.body(2).unwrap().sleeping);
}

/// Nothing touches a car that stands but the rays of its wheels.
#[test]
fn a_parked_vehicle_sleeps_until_its_ground_moves() {
    let mut w = world();
    let deck = BodySpec::new(
        cube(v(6.0, 1.0, 10.0)),
        BodyType::Kinematic,
        v(0.0, -0.5, 0.0),
    );
    w.add(1, &deck).unwrap();
    car(&mut w);
    let brake = VehicleInput {
        brake: 1.0,
        ..VehicleInput::default()
    };
    w.drive(10, brake).unwrap();
    run(&mut w, 3.0);
    assert!(w.body(10).unwrap().sleeping);
    let stood = at(&w, 10).y;
    for step in 1..=120 {
        let to = v(0.0, -0.5 + step as f32 * DT, 0.0);
        w.set_transform(1, to, Quat::IDENTITY).unwrap();
        w.step(DT).unwrap();
    }
    run(&mut w, 2.0);
    close(at(&w, 10).y, stood + 2.0, 0.02);
    // It falls once there is no deck any more.
    run(&mut w, 2.0);
    assert!(w.body(10).unwrap().sleeping);
    w.remove(1).unwrap();
    run(&mut w, 1.0);
    assert!(at(&w, 10).y < stood - 1.0);
}

/// What stands on a fixed floor wakes when the floor is changed under it: a car, which only feels it with
/// its wheels, as well as a box.
#[test]
fn sleepers_wake_when_the_fixed_floor_under_them_changes() {
    type Change = fn(&mut World);
    let changes: [(&str, f32, Change); 6] = [
        ("moved away", -5.0, |w| {
            w.teleport(1, v(200.0, -1.0, 0.0), Quat::IDENTITY).unwrap()
        }),
        ("put lower", -1.0, |w| {
            w.set_transform(1, v(-10.0, -2.0, 0.0), Quat::IDENTITY)
                .unwrap()
        }),
        ("put higher", 0.1, |w| {
            w.teleport(1, v(-10.0, -0.9, 0.0), Quat::IDENTITY).unwrap()
        }),
        ("narrower", -5.0, |w| {
            w.set_scale(1, v(0.01, 1.0, 0.01)).unwrap()
        }),
        ("lower", -0.5, |w| w.set_scale(1, v(1.0, 0.5, 1.0)).unwrap()),
        ("gone", -5.0, |w| w.remove(1).unwrap()),
    ];
    for start in 0..4 {
        for (name, sinks, change) in changes {
            let mut w = world();
            w.add(1, &fixed(cube(v(40.0, 2.0, 40.0)), v(-10.0, -1.0, 0.0)))
                .unwrap();
            car(&mut w);
            let aside = 0.13 * start as f32;
            w.teleport(10, v(aside, 0.9, -aside), Quat::IDENTITY)
                .unwrap();
            let brake = VehicleInput {
                brake: 1.0,
                ..VehicleInput::default()
            };
            w.drive(10, brake).unwrap();
            w.add(
                11,
                &dynamic(cube(v(0.5, 0.5, 0.5)), 5.0, v(4.0 + aside, 0.26, 2.0)),
            )
            .unwrap();
            run(&mut w, 4.0);
            let stood = [10, 11].map(|id| {
                assert!(w.body(id).unwrap().sleeping, "{name} {start}: {id}");
                at(&w, id).y
            });
            change(&mut w);
            run(&mut w, 1.5);
            for (id, stood) in [10, 11].into_iter().zip(stood) {
                let sank = at(&w, id).y - stood;
                match sinks < -4.0 {
                    true => assert!(sank < sinks, "{name} {start}: {id} went {sank}"),
                    false => close(sank, sinks, 0.03),
                }
            }
        }
    }
}

#[test]
fn a_low_centre_of_mass_rights_what_stands_on_a_round_foot() {
    // Two balls lie on their side. One has its weight near its bottom.
    let mut world = World::new(Config::default()).unwrap();
    world
        .add(0, &fixed(cube(v(20.0, 1.0, 20.0)), v(0.0, -0.5, 0.0)))
        .unwrap();
    let side = Quat::from_axis_angle(Vec3::X, 1.4);
    for (id, centre) in [(1, None), (2, Some(Vec3::new(0.0, -0.3, 0.0)))] {
        let at = Vec3::new(id as f32 * 3.0, 0.5 * id as f32, 0.0);
        let mut spec = dynamic(Shape::Sphere { radius: 0.5 }, 2.0, at);
        spec.transform.rotation = side;
        spec.centre = centre;
        spec.angular_damping = 0.5;
        world.add(id, &spec).unwrap();
    }
    // The weight stays where it is in the ball as it grows.
    world.set_scale(2, Vec3::new(2.0, 2.0, 2.0)).unwrap();
    let mass = |world: &World| world.mass(2).unwrap();
    assert!((mass(&world) - 2.0).abs() < 1e-4, "{}", mass(&world));
    for _ in 0..900 {
        world.step(1.0 / 60.0).unwrap();
    }
    let up = |id| {
        world
            .body(id)
            .unwrap()
            .transform
            .rotation
            .rotate_vec(Vec3::Y)
            .y
    };
    assert!(up(1) < 0.5 && up(2) > 0.98, "{} {}", up(1), up(2));
}

#[test]
fn a_push_beside_the_middle_turns_and_axes_hold() {
    let mut world = World::new(Config {
        gravity: Vec3::ZERO,
        ..Config::default()
    })
    .unwrap();
    let cube = |at| dynamic(Shape::Box(Vec3::ONE), 6.0, at);
    world.add(1, &cube(Vec3::ZERO)).unwrap();
    let mut held = cube(Vec3::new(5.0, 0.0, 0.0));
    held.locked_translation = [false, true, false];
    held.locked_rotation = [true, false, true];
    world.add(2, &held).unwrap();
    let push = Vec3::new(0.0, 3.0, 6.0);
    world
        .apply_impulse_at(1, push, Vec3::new(0.5, 0.0, 0.0))
        .unwrap();
    world
        .apply_impulse_at(2, push, Vec3::new(5.5, 0.0, 0.0))
        .unwrap();
    // Six newton seconds on six kilograms. A cube of a metre has an inertia of one here.
    let state = world.body(1).unwrap();
    assert!((state.velocity - Vec3::new(0.0, 0.5, 1.0)).length() < 1e-4);
    let spin = Vec3::new(0.0, -3.0, 1.5);
    assert!((state.angular_velocity - spin).length() < 1e-3, "{state:?}");
    world.apply_turn(1, -spin).unwrap();
    assert!(world.body(1).unwrap().angular_velocity.length() < 1e-3);
    world.step(1.0 / 60.0).unwrap();
    let state = world.body(2).unwrap();
    assert!(state.velocity.y.abs() < 1e-6 && (state.velocity.z - 1.0).abs() < 1e-3);
    let turned = state.angular_velocity;
    assert!(turned.x.abs() < 1e-6 && turned.z.abs() < 1e-6 && (turned.y + 3.0).abs() < 0.05);
    assert_eq!(world.apply_turn(7, spin), Err(Error::Unknown(7)));
}

#[test]
fn a_force_as_strong_as_gravity_holds_something_exactly() {
    let mut world = World::new(Config::default()).unwrap();
    world
        .add(1, &dynamic(cube(v(1.0, 1.0, 1.0)), 6.0, v(0.0, 5.0, 0.0)))
        .unwrap();
    for _ in 0..600 {
        world.add_force(1, v(0.0, 6.0 * 9.81, 0.0), None).unwrap();
        world.step(1.0 / 60.0).unwrap();
    }
    assert!((at(&world, 1).y - 5.0).abs() < 1e-3, "{:?}", at(&world, 1));
    // It lasts for one step.
    world.step(1.0 / 60.0).unwrap();
    let fallen = world.body(1).unwrap().velocity.y;
    assert!((fallen + 9.81 / 60.0).abs() < 1e-3, "{fallen}");
}
