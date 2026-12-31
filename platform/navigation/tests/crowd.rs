//! Many agents together, moved exactly as the crowd wants them to.

mod common;

use std::sync::Arc;

use common::*;
use foundation::vec::Vec3;
use navigation::{AgentParams, Crowd, CrowdSettings, Geometry, Link, NavMesh, Status};
use threads::Pool;

fn crowd_of(places: &[(f32, f32)]) -> Crowd {
    let mut crowd = Crowd::new(CrowdSettings::default());
    for (id, &(x, z)) in places.iter().enumerate() {
        crowd
            .add(id as u64 + 1, AgentParams::default(), v(x, 0.0, z))
            .unwrap();
    }
    crowd
}

#[test]
fn an_agent_walks_around_a_box_and_stops_at_the_goal() {
    let mut geometry = floor_only(20.0, 20.0);
    solid(&mut geometry, v(8.0, 0.0, 6.0), v(12.0, 3.0, 13.0));
    let surfaces = [build(geometry)];
    let mut crowd = crowd_of(&[(4.0, 10.0)]);
    crowd.move_to(1, v(16.0, 0.0, 10.0));
    assert_eq!(status(&crowd, 1), Status::Planning);
    let mut walked = 0.0;
    for _ in 0..600 {
        let before = crowd.state(1).unwrap().position;
        tick(&mut crowd, &surfaces);
        let state = crowd.state(1).unwrap();
        walked += before.distance(state.position);
        assert!(state.wanted.length() <= 3.5 + 1.0e-3);
        let p = state.position;
        // It is 0.4 m wide to each side, and goes around the corners in short straight pieces.
        let off = v(p.x - p.x.clamp(8.0, 12.0), 0.0, p.z - p.z.clamp(6.0, 13.0));
        assert!(off.length() > 0.35, "too close to the box: {p:?}");
    }
    let state = crowd.state(1).unwrap();
    assert_eq!(state.status, Status::Arrived);
    assert!(
        state.position.distance(v(16.0, 0.0, 10.0)) < 0.2,
        "{state:?}"
    );
    assert!((walked - 14.7).abs() < 0.6, "{walked}");
    assert_eq!(state.wanted, v(0.0, 0.0, 0.0));
}

/// Two groups that change places in a corridor 6 m wide.
fn crossing() -> (Crowd, [NavMesh; 1], f32) {
    let mut geometry = floor_only(30.0, 6.8);
    solid(&mut geometry, v(-0.2, 0.0, -0.4), v(30.2, 2.5, 0.0));
    solid(&mut geometry, v(-0.2, 0.0, 6.8), v(30.2, 2.5, 7.2));
    let surfaces = [build(geometry)];
    let mut places = Vec::new();
    for column in 0..3u8 {
        for row in 0..5u8 {
            let z = 1.0 + f32::from(row) * 1.2;
            places.push((2.0 + f32::from(column) * 1.2, z));
            places.push((28.0 - f32::from(column) * 1.2, z));
        }
    }
    let mut crowd = Crowd::new(CrowdSettings {
        pool: Pool::one(),
        ..CrowdSettings::default()
    });
    for (id, &(x, z)) in places.iter().enumerate() {
        let id = id as u64 + 1;
        crowd.add(id, AgentParams::default(), v(x, 0.0, z)).unwrap();
        crowd.move_to(id, v(30.0 - x, 0.0, z));
    }
    let mut closest = f32::MAX;
    for _ in 0..1500 {
        tick(&mut crowd, &surfaces);
        closest = closest.min(closest_pair(&crowd));
        for id in crowd.ids() {
            let p = crowd.state(id).unwrap().position;
            assert!(p.z > 0.3 && p.z < 6.5, "agent {id} in the wall: {p:?}");
        }
    }
    (crowd, surfaces, closest)
}

#[test]
fn two_groups_cross_in_a_corridor_and_all_arrive_without_overlap() {
    let (crowd, _, closest) = crossing();
    for id in crowd.ids() {
        let state = crowd.state(id).unwrap();
        assert_eq!(state.status, Status::Arrived, "agent {id}: {state:?}");
    }
    // Radius 0.4 each; 2 cm of give for the step they take towards each other.
    assert!(closest > 0.78, "came as close as {closest}");
}

#[test]
fn the_same_steps_give_the_same_crowd_with_any_number_of_threads() {
    let positions = |crowd: &Crowd| -> Vec<[u32; 3]> {
        crowd
            .ids()
            .map(|id| {
                crowd
                    .state(id)
                    .unwrap()
                    .position
                    .to_array()
                    .map(f32::to_bits)
            })
            .collect()
    };
    // Enough agents that the passes really are split between threads.
    let run = |pool| {
        let surfaces = [build(floor_only(40.0, 40.0))];
        let mut crowd = Crowd::new(CrowdSettings {
            pool,
            ..CrowdSettings::default()
        });
        for i in 0..200u64 {
            let (column, row) = ((i % 20) as f32, (i / 20) as f32);
            let at = v(2.0 + column * 1.8, 0.0, 2.0 + row * 3.6);
            crowd.add(i, AgentParams::default(), at).unwrap();
            crowd.move_to(i, v(38.0 - column * 1.8, 0.0, 38.0 - row * 3.6));
        }
        for _ in 0..240 {
            tick(&mut crowd, &surfaces);
        }
        positions(&crowd)
    };
    let one = run(Pool::one());
    assert_eq!(one, run(Pool::new(4)));
    assert_eq!(one, run(Pool::one()));
}

#[test]
fn a_group_gets_through_a_doorway_and_spreads_out_behind_it() {
    let mut geometry = floor_only(24.0, 12.0);
    solid(&mut geometry, v(11.8, 0.0, -0.2), v(12.2, 2.5, 5.0));
    solid(&mut geometry, v(11.8, 0.0, 7.0), v(12.2, 2.5, 12.2));
    let surfaces = [build(geometry)];
    let mut places = Vec::new();
    for column in 0..5u8 {
        for row in 0..6u8 {
            places.push((2.0 + f32::from(column), 3.0 + f32::from(row)));
        }
    }
    let mut crowd = crowd_of(&places);
    let ids: Vec<u64> = crowd.ids().collect();
    assert!(crowd.move_group(&ids, v(19.0, 0.0, 6.0), &surfaces));
    let mut closest = f32::MAX;
    for _ in 0..1800 {
        tick(&mut crowd, &surfaces);
        closest = closest.min(closest_pair(&crowd));
    }
    for id in crowd.ids() {
        let state = crowd.state(id).unwrap();
        assert_eq!(state.status, Status::Arrived, "agent {id}: {state:?}");
        assert!(state.position.x > 13.0, "agent {id}: {state:?}");
    }
    assert!(closest > 0.78, "came as close as {closest}");
}

/// Narrow and wide doorways, straight and at an angle, in thin and thick walls: a crowd may wait for
/// each other in front of one, but not for ever, and nobody is pushed off the ground.
#[test]
fn a_crowd_does_not_jam_in_any_doorway() {
    let doorways: Vec<(f32, f32, f32)> = [1.15, 1.3, 1.5, 1.8]
        .into_iter()
        .flat_map(|wide| [0.0f32, 0.45, -0.3].map(|turn| (wide, turn)))
        .enumerate()
        .map(|(n, (wide, turn))| (wide, turn, 0.15 + 0.05 * n as f32))
        .collect();
    let stuck = Pool::new(4).map(doorways, |(wide, turn, thick)| {
        let middle = v(12.0, 0.0, 10.0);
        let (sin, cos) = turn.sin_cos();
        let mut geometry = floor_only(24.0, 20.0);
        for (from, to) in [(-30.0, -0.5 * wide), (0.5 * wide, 30.0)] {
            let first = geometry.vertices.len();
            let half = 0.5 * thick;
            solid(&mut geometry, v(-half, -0.5, from), v(half, 2.5, to));
            for p in &mut geometry.vertices[first..] {
                *p = middle + v(p.x * cos - p.z * sin, p.y, p.x * sin + p.z * cos);
            }
        }
        let surfaces = [build(geometry)];
        let mut crowd = Crowd::new(CrowdSettings::default());
        for id in 0..24u8 {
            let at = v(
                4.0 + 0.9 * f32::from(id % 6),
                0.0,
                8.0 + 1.2 * f32::from(id / 6),
            );
            let params = AgentParams {
                radius: 0.35,
                max_speed: 4.0,
                ..AgentParams::default()
            };
            crowd.add(u64::from(id), params, at).unwrap();
            crowd.move_to(u64::from(id), v(20.0, 0.0, 10.0));
        }
        let before = |crowd: &Crowd| {
            let ids = crowd.ids().filter(|&id| {
                let off = crowd.state(id).unwrap().position - middle;
                off.x * cos + off.z * sin < 0.5 * thick
            });
            ids.count()
        };
        let mut steps = 0;
        while before(&crowd) > 0 && steps < 1800 {
            tick(&mut crowd, &surfaces);
            steps += 1;
        }
        (wide, turn, before(&crowd), steps)
    });
    assert!(stuck.iter().all(|s| s.2 == 0), "{stuck:?}");
}

/// Two rooms with a doorway between them, `wide` metres, in a wall that is turned.
struct Doorway {
    surfaces: [NavMesh; 1],
    turn: f32,
    thick: f32,
}

const DOOR: Vec3 = Vec3::new(30.0, 0.0, 15.0);

impl Doorway {
    fn new(wide: f32, turn: f32, thick: f32) -> Self {
        let (sin, cos) = turn.sin_cos();
        let mut geometry = floor_only(60.0, 30.0);
        for (from, to) in [(-40.0, -0.5 * wide), (0.5 * wide, 40.0)] {
            let first = geometry.vertices.len();
            solid(
                &mut geometry,
                v(-0.5 * thick, -0.5, from),
                v(0.5 * thick, 2.5, to),
            );
            for p in &mut geometry.vertices[first..] {
                *p = DOOR + v(p.x * cos - p.z * sin, p.y, p.x * sin + p.z * cos);
            }
        }
        Self {
            surfaces: [build(geometry)],
            turn,
            thick,
        }
    }

    /// How far somebody is behind the door, seen from `side`.
    fn behind(&self, at: Vec3, side: f32) -> f32 {
        let (sin, cos) = self.turn.sin_cos();
        let off = at - DOOR;
        -side * (off.x * cos + off.z * sin) - 0.5 * self.thick
    }

    /// Sends a crowd through it, from one side or from both. How many never get through, how many
    /// of the others never come to rest, how far somebody was off the ground, and where all are in
    /// the end.
    fn send(
        &self,
        count: u8,
        both: bool,
        group: bool,
        shift: f32,
        pool: Pool,
    ) -> (usize, usize, f32, Vec<Vec3>) {
        let mut crowd = Crowd::new(CrowdSettings {
            pool,
            ..CrowdSettings::default()
        });
        let side = |id: u64| if both && id % 2 == 1 { 1.0 } else { -1.0 };
        for id in 0..count {
            let place = if both { id / 2 } else { id };
            // Not all alike, and in no even rows.
            let odd = f32::from(id % 11 * 7 % 11) / 11.0;
            let at = v(
                side(u64::from(id)) * (6.5 + 1.1 * f32::from(place / 8) + 0.1 * odd),
                0.0,
                shift + 1.1 * (f32::from(place % 8) - 3.5) + 0.07 * odd,
            );
            let params = AgentParams {
                radius: 0.27 + 0.12 * odd,
                max_speed: 4.5 - 1.7 * odd,
                ..AgentParams::default()
            };
            crowd.add(u64::from(id), params, DOOR + at).unwrap();
        }
        let ids: Vec<u64> = crowd.ids().collect();
        for from in [-1.0, 1.0] {
            let ids: Vec<u64> = ids.iter().copied().filter(|&id| side(id) == from).collect();
            let goal = DOOR - v(from * 15.0, 0.0, 0.0);
            if group {
                crowd.move_group(&ids, goal, &self.surfaces);
            } else {
                ids.iter().for_each(|&id| assert!(crowd.move_to(id, goal)));
            }
        }
        let mut waiting: Vec<u64> = ids.clone();
        let mut furthest = 0.0f32;
        let restless = |crowd: &Crowd| {
            let all = crowd.ids().map(|id| status(crowd, id));
            all.filter(|&now| now != Status::Arrived).count()
        };
        for step in 0..6000 {
            tick(&mut crowd, &self.surfaces);
            let at = |id: u64| crowd.state(id).unwrap().position;
            waiting.retain(|&id| self.behind(at(id), side(id)) < 0.0);
            if step % 10 == 0 {
                let mesh = &self.surfaces[0];
                for &id in &ids {
                    let ground = mesh.nearest(
                        at(id),
                        mesh.default_extent(),
                        &AgentParams::default().filter,
                    );
                    let ground = ground.map_or(f32::MAX, |ground| {
                        (ground.position.x - at(id).x).hypot(ground.position.z - at(id).z)
                    });
                    furthest = furthest.max(ground);
                }
            }
            if waiting.is_empty() && restless(&crowd) == 0 {
                break;
            }
        }
        let places = ids.iter().map(|&id| crowd.state(id).unwrap().position);
        (waiting.len(), restless(&crowd), furthest, places.collect())
    }
}

/// Crowds of many kinds in front of narrow and wide doorways. However they stand, they come through,
/// rest behind it, and nobody is pushed over a wall. Of a group everybody has another place to go
/// to, so who has the least way left says nothing about who is at the door.
#[test]
fn every_crowd_gets_through_and_comes_to_rest() {
    let mut crowds = Vec::new();
    for (n, wide) in [1.15f32, 1.3, 1.5, 2.0].into_iter().enumerate() {
        let n = n as f32;
        for (both, group) in [(false, true), (false, false), (true, true), (true, false)] {
            let turn = 0.5 - 0.31 * n;
            crowds.push((wide, turn, 0.2 + 0.2 * n, both, group, 1.7 * n - 2.0));
        }
    }
    let ends = Pool::new(4).map(crowds, |crowd| {
        let (wide, turn, thick, both, group, shift) = crowd;
        let door = Doorway::new(wide, turn, thick);
        let (waiting, restless, off, _) = door.send(48, both, group, shift, Pool::one());
        (crowd, waiting, restless, off)
    });
    let wrong: Vec<_> = ends
        .iter()
        .filter(|(_, waiting, restless, off)| *waiting > 0 || *restless > 0 || *off > 0.051)
        .collect();
    assert!(
        wrong.is_empty(),
        "{} of {}: {wrong:?}",
        wrong.len(),
        ends.len()
    );
}

/// Two crowds that filled a narrow doorway from both sides, with nobody able to make room for more
/// than who was next to them. 27 of the 60 stood there for ever.
#[test]
fn one_side_walks_back_where_neither_gets_through() {
    let door = Doorway::new(1.3, 0.5 - 0.77, 0.55);
    let (waiting, restless, off, _) = door.send(60, true, true, -0.45, Pool::one());
    assert_eq!((waiting, restless), (0, 0));
    assert!(off < 0.051, "{off}");
}

#[test]
fn a_jam_comes_loose_in_the_same_way_with_any_number_of_threads() {
    let door = Doorway::new(1.3, 0.2, 0.4);
    let one = door.send(40, true, true, 0.5, Pool::one());
    assert_eq!(one, door.send(40, true, true, 0.5, Pool::new(4)));
}

/// Fifty in front of a doorway that three fit through side by side. From these starts 8 to 20 of
/// them stood beside it for ever, and from the first ones the last of them never came to rest.
#[test]
fn everybody_in_a_large_group_comes_to_rest() {
    let starts = vec![0u16, 1, 5, 9, 14, 103, 178, 184, 195, 240];
    let restless = Pool::new(4).map(starts, |start| {
        let mut geometry = floor_only(30.0, 22.0);
        solid(&mut geometry, v(14.75, 0.0, 0.0), v(15.25, 2.0, 10.0));
        solid(&mut geometry, v(14.75, 0.0, 12.0), v(15.25, 2.0, 22.0));
        let surfaces = [build(geometry)];
        let mut crowd = Crowd::new(CrowdSettings::default());
        let off = 0.37 * f32::from(start);
        for id in 0..50u8 {
            let at = v(
                11.0 - f32::from(id % 10) - 0.013 * off,
                0.0,
                8.6 + 1.2 * f32::from(id / 10) + 0.007 * off,
            );
            let params = AgentParams {
                radius: 0.3,
                max_speed: 4.0,
                ..AgentParams::default()
            };
            crowd.add(u64::from(id), params, at).unwrap();
        }
        let ids: Vec<u64> = crowd.ids().collect();
        assert!(crowd.move_group(&ids, v(25.0, 0.0, 11.0), &surfaces));
        for _ in 0..2100 {
            tick(&mut crowd, &surfaces);
        }
        let mut walking = Vec::new();
        for id in ids {
            let state = crowd.state(id).unwrap();
            let away = state.position.distance(v(25.0, 0.0, 11.0));
            if state.status != Status::Arrived || away > 6.0 {
                walking.push((id, state.status, state.position));
            }
        }
        (start, walking)
    });
    assert!(restless.iter().all(|s| s.1.is_empty()), "{restless:?}");
}

/// Four of a group. The last one is slim, and so has to come closer to its place than the others. It
/// finds the three side by side in its way, `out` metres before their places, where they stand fast,
/// as bodies do that lean on each other. Returns what became of it in twenty seconds, in which
/// others walk past it over and over if `beside`.
fn last_of_a_group(out: f32, beside: bool) -> Status {
    let surfaces = [build(floor_only(30.0, 12.0))];
    let mut crowd = crowd_of(&[(20.0, 5.0), (20.0, 6.0), (20.0, 7.0)]);
    let slim = AgentParams {
        radius: 0.2,
        ..AgentParams::default()
    };
    crowd.add(4, slim, v(5.0, 0.0, 6.0)).unwrap();
    assert!(crowd.move_group(&[1, 2, 3, 4], v(22.0, 0.0, 6.0), &surfaces));
    for _ in 0..120 {
        tick(&mut crowd, &surfaces);
    }
    for id in 1..=3 {
        assert_eq!(status(&crowd, id), Status::Arrived);
    }
    assert_eq!(status(&crowd, 4), Status::Moving);
    for step in 0..1200 {
        for (id, z) in [(1, 5.18), (2, 6.0), (3, 6.82)] {
            crowd.set_state(id, v(22.0 - out, 0.0, z), Vec3::ZERO);
        }
        crowd.set_state(4, v(21.39 - out, 0.0, 6.0), Vec3::ZERO);
        if beside {
            // A new one of them every second.
            let along = (step % 60) as f32 / 60.0;
            if step % 60 == 0 {
                crowd.remove(9);
                let at = v(20.0 - out, 0.0, 5.3);
                crowd.add(9, AgentParams::default(), at).unwrap();
                crowd.move_to(9, v(28.0, 0.0, 1.0));
            }
            crowd.set_state(9, v(20.0 - out + 2.0 * along, 0.0, 5.3), v(2.0, 0.0, 0.0));
        }
        tick(&mut crowd, &surfaces);
        if status(&crowd, 4) == Status::Arrived {
            break;
        }
    }
    status(&crowd, 4)
}

#[test]
fn the_last_of_a_group_rests_beside_the_others() {
    assert_eq!(last_of_a_group(2.5, false), Status::Arrived);
}

/// In a doorway, for one, it would be in their way.
#[test]
fn the_last_of_a_group_does_not_rest_where_others_go_past() {
    assert_eq!(last_of_a_group(2.5, true), Status::Moving);
}

/// Others may have pushed them there, and it is no place to stay.
#[test]
fn the_last_of_a_group_does_not_rest_beside_others_who_were_pushed_away() {
    assert_eq!(last_of_a_group(7.0, false), Status::Moving);
}

#[test]
fn agents_sent_to_one_spot_settle_around_it() {
    let surfaces = [build(floor_only(20.0, 20.0))];
    let places: Vec<(f32, f32)> = (0..12u8)
        .map(|i| (3.0 + f32::from(i % 4) * 4.0, 3.0 + f32::from(i / 4) * 6.0))
        .collect();
    let mut crowd = crowd_of(&places);
    for id in 1..=12 {
        crowd.move_to(id, v(10.0, 0.0, 10.0));
    }
    for _ in 0..900 {
        tick(&mut crowd, &surfaces);
    }
    for id in crowd.ids() {
        let state = crowd.state(id).unwrap();
        assert_eq!(state.status, Status::Arrived, "agent {id}: {state:?}");
        assert!(
            state.position.distance(v(10.0, 0.0, 10.0)) < 3.0,
            "{state:?}"
        );
    }
    assert!(closest_pair(&crowd) > 0.78);
}

#[test]
fn a_door_that_closes_sends_the_walkers_the_other_way() {
    let mut geometry = floor_only(20.0, 20.0);
    for (z0, z1) in [(-0.2, 4.0), (6.0, 14.0), (16.0, 20.2)] {
        solid(&mut geometry, v(9.8, 0.0, z0), v(10.2, 2.5, z1));
    }
    let mut surfaces = [build(geometry)];
    let mut crowd = crowd_of(&[(3.0, 4.4), (3.0, 5.6), (2.0, 5.0), (1.2, 4.6)]);
    for id in 1..=4 {
        crowd.move_to(id, v(17.0, 0.0, 3.0 + id as f32));
    }
    for _ in 0..30 {
        tick(&mut crowd, &surfaces);
    }
    let mut door = Geometry::default();
    solid(&mut door, v(9.9, 0.0, 4.0), v(10.1, 2.5, 6.0));
    surfaces[0].set_source(100, Arc::new(door)).unwrap();
    let report = surfaces[0].rebuild();
    assert!(report.built > 0 && report.built <= 2, "{report:?}");
    let mut furthest = 0.0f32;
    for _ in 0..1200 {
        tick(&mut crowd, &surfaces);
        for id in crowd.ids() {
            let p = crowd.state(id).unwrap().position;
            assert!(
                !(p.x > 9.5 && p.x < 10.5 && p.z > 3.0 && p.z < 7.0),
                "agent {id} at the closed door: {p:?}"
            );
            furthest = furthest.max(p.z);
        }
    }
    assert!(furthest > 13.5, "{furthest}");
    for id in crowd.ids() {
        assert_eq!(status(&crowd, id), Status::Arrived);
    }
}

#[test]
fn a_walker_that_cannot_get_there_says_so_and_goes_on_when_it_can() {
    let mut geometry = floor_only(8.0, 8.0);
    floor(&mut geometry, 12.0, 0.0, 20.0, 8.0, 0.0);
    let mut surfaces = [build(geometry)];
    let mut crowd = crowd_of(&[(2.0, 4.0)]);
    crowd.move_to(1, v(18.0, 0.0, 4.0));
    for _ in 0..300 {
        tick(&mut crowd, &surfaces);
    }
    let state = crowd.state(1).unwrap();
    assert_eq!(state.status, Status::Unreachable);
    // The floor ends at x = 8. The surface stops the agent's radius before
    // that, and it is done 0.15 m before the end.
    assert!(state.partial && state.position.x > 7.2, "{state:?}");

    surfaces[0]
        .set_link(3, Link::new(v(7.2, 0.0, 4.0), v(12.8, 0.0, 4.0)))
        .unwrap();
    let mut crossed = false;
    for _ in 0..600 {
        tick(&mut crowd, &surfaces);
        let state = crowd.state(1).unwrap();
        if let Some(hop) = state.link {
            assert_eq!((hop.link, state.status), (3, Status::OnLink));
            crossed = true;
        }
    }
    assert!(crossed);
    let state = crowd.state(1).unwrap();
    assert_eq!(state.status, Status::Arrived, "{state:?}");
    assert!(!state.partial);
    assert!(state.position.distance(v(18.0, 0.0, 4.0)) < 0.2);
}

#[test]
fn a_goal_out_of_reach_that_moves_about_does_not_make_a_walker_pace() {
    let mut geometry = floor_only(20.0, 20.0);
    solid(&mut geometry, v(9.8, 0.0, -0.2), v(10.2, 2.5, 20.2));
    let surfaces = [build(geometry)];
    let mut crowd = crowd_of(&[(3.0, 10.0)]);
    // Behind the wall the goal sways by a metre to either side, as something that is chased.
    let sway = |step: u32, middle: f32| v(15.0, 0.0, middle + (step as f32 * 0.05).sin());
    for step in 0..300 {
        crowd.move_to(1, sway(step, 10.0));
        tick(&mut crowd, &surfaces);
    }
    let stood = crowd.state(1).unwrap().position;
    assert!(stood.x > 8.5 && stood.x < 9.8, "{stood:?}");
    for step in 300..900 {
        crowd.move_to(1, sway(step, 10.0));
        tick(&mut crowd, &surfaces);
        let state = crowd.state(1).unwrap();
        assert_eq!(state.status, Status::Unreachable, "step {step}");
        assert!(
            state.position.distance(stood) < 0.05,
            "step {step}: {state:?}"
        );
    }
    // Far along the wall, another place is much closer to it.
    for step in 0..600 {
        crowd.move_to(1, sway(step, 17.0));
        tick(&mut crowd, &surfaces);
    }
    let state = crowd.state(1).unwrap();
    assert_eq!(state.status, Status::Unreachable);
    assert!(
        state.position.z > 15.0 && state.position.x > 8.5,
        "{state:?}"
    );
    crowd.move_to(1, v(3.0, 0.0, 3.0));
    for _ in 0..600 {
        tick(&mut crowd, &surfaces);
    }
    assert_eq!(status(&crowd, 1), Status::Arrived);
}

#[test]
fn a_follower_keeps_its_distance_and_stop_stops() {
    let surfaces = [build(floor_only(30.0, 30.0))];
    let mut crowd = crowd_of(&[(10.0, 5.0), (3.0, 5.0)]);
    assert!(crowd.follow(2, 1, 2.0));
    assert!(!crowd.follow(2, 2, 2.0));
    assert!(!crowd.follow(2, 99, 2.0));
    crowd.move_to(1, v(25.0, 0.0, 25.0));
    for _ in 0..900 {
        tick(&mut crowd, &surfaces);
    }
    let (leader, follower) = (crowd.state(1).unwrap(), crowd.state(2).unwrap());
    assert_eq!(leader.status, Status::Arrived);
    assert_eq!(follower.status, Status::Arrived);
    let gap = leader.position.distance(follower.position);
    assert!(gap > 0.78 && gap <= 2.05, "{gap}");
    crowd.move_to(1, v(5.0, 0.0, 25.0));
    for _ in 0..120 {
        tick(&mut crowd, &surfaces);
    }
    assert_eq!(status(&crowd, 2), Status::Moving);
    assert!(crowd.stop(2));
    for _ in 0..30 {
        tick(&mut crowd, &surfaces);
    }
    assert_eq!(status(&crowd, 2), Status::Idle);
    assert_eq!(crowd.state(2).unwrap().wanted.length(), 0.0);
}

#[test]
fn a_goal_that_moves_is_followed_without_a_new_search_each_step() {
    let surfaces = [build(floor_only(30.0, 30.0))];
    let mut crowd = crowd_of(&[(3.0, 3.0)]);
    for step in 0..600 {
        let goal = v(10.0 + step as f32 * 0.02, 0.0, 15.0);
        crowd.move_to(1, goal);
        tick(&mut crowd, &surfaces);
        if step > 0 {
            assert_ne!(status(&crowd, 1), Status::Planning, "step {step}");
        }
    }
    let end = crowd.state(1).unwrap().position;
    assert!(end.distance(v(22.0, 0.0, 15.0)) < 0.3, "{end:?}");
}

#[test]
fn meeting_others_head_on_does_not_slow_a_walker() {
    let surfaces = [build(floor_only(40.0, 20.0))];
    // One walker, and three coming the other way, 4 m apart.
    let mut crowd = crowd_of(&[(2.0, 10.0), (26.0, 10.3), (30.0, 9.7), (34.0, 10.3)]);
    crowd.move_to(1, v(38.0, 0.0, 10.0));
    for id in 2..=4 {
        crowd.move_to(id, v(2.0, 0.0, 4.0 + 3.0 * id as f32));
    }
    let (mut steps, mut slowest) = (0, f32::MAX);
    while status(&crowd, 1) != Status::Arrived && steps < 1200 {
        tick(&mut crowd, &surfaces);
        steps += 1;
        let state = crowd.state(1).unwrap();
        // Between setting off and braking.
        if state.position.x > 4.0 && state.position.x < 36.0 {
            slowest = slowest.min(state.wanted.length());
        }
    }
    // 36 m at 3.5 m/s is 10.3 s; speeding up, braking and stepping aside
    // take under a second more.
    assert!(steps as f32 * STEP < 11.3, "{steps}");
    assert!(slowest > 2.5, "{slowest}");
    assert!(closest_pair(&crowd) > 0.78);
}

#[test]
fn walkers_go_around_a_moving_obstacle_and_unusable_input_changes_nothing() {
    let surfaces = [build(floor_only(20.0, 10.0))];
    let mut crowd = crowd_of(&[(2.0, 5.0)]);
    crowd.move_to(1, v(18.0, 0.0, 5.0));
    let mut obstacle = v(14.0, 0.0, 5.1);
    let velocity = v(-1.5, 0.0, 0.0);
    let mut closest = f32::MAX;
    for _ in 0..600 {
        assert!(crowd.set_obstacle(7, obstacle, velocity, 0.6, 1.8));
        tick(&mut crowd, &surfaces);
        obstacle += velocity * STEP;
        closest = closest.min(crowd.state(1).unwrap().position.distance(obstacle));
    }
    assert_eq!(status(&crowd, 1), Status::Arrived);
    assert!(closest > 0.98, "{closest}");
    assert!(crowd.remove_obstacle(7));

    let nan = v(f32::NAN, 0.0, 0.0);
    assert!(!crowd.move_to(1, nan));
    assert!(!crowd.set_state(1, nan, nan));
    assert!(!crowd.set_obstacle(1, nan, nan, 1.0, 1.0));
    assert!(crowd.add(2, AgentParams::default(), nan).is_err());
    let bad = AgentParams {
        radius: f32::NAN,
        ..AgentParams::default()
    };
    assert!(crowd.add(2, bad, v(1.0, 0.0, 1.0)).is_err());
    crowd.step(&surfaces, f32::NAN);
    crowd.step(&surfaces, 0.0);
    assert_eq!(crowd.len(), 1);

    // No ground, or no such surface.
    crowd
        .add(3, AgentParams::default(), v(100.0, 0.0, 100.0))
        .unwrap();
    let nowhere = AgentParams {
        surface: 4,
        ..AgentParams::default()
    };
    crowd.add(4, nowhere, v(5.0, 0.0, 5.0)).unwrap();
    crowd.move_to(3, v(5.0, 0.0, 5.0));
    crowd.move_to(4, v(8.0, 0.0, 5.0));
    crowd.step(&surfaces, STEP);
    for id in [3, 4] {
        let state = crowd.state(id).unwrap();
        assert_eq!(
            (state.status, state.wanted),
            (Status::OffMesh, v(0.0, 0.0, 0.0))
        );
    }
}

#[test]
fn many_searches_take_turns() {
    let surfaces = [build(floor_only(30.0, 30.0))];
    let mut crowd = Crowd::new(CrowdSettings {
        paths_per_step: 2,
        ..CrowdSettings::default()
    });
    for i in 0..7u64 {
        crowd
            .add(i, AgentParams::default(), v(2.0 + i as f32 * 2.0, 0.0, 2.0))
            .unwrap();
        crowd.move_to(i, v(2.0 + i as f32 * 2.0, 0.0, 25.0));
    }
    let planning = |crowd: &Crowd| {
        crowd
            .ids()
            .filter(|&id| status(crowd, id) == Status::Planning)
            .count()
    };
    for left in [5, 3, 1, 0] {
        tick(&mut crowd, &surfaces);
        assert_eq!(planning(&crowd), left);
    }
}

#[test]
fn a_long_search_goes_on_over_several_steps() {
    // Pillars, so that the way goes over many polygons.
    let mut geometry = floor_only(60.0, 60.0);
    for i in 1..10u8 {
        for k in 1..10u8 {
            let (x, z) = (f32::from(i) * 6.0, f32::from(k) * 6.0);
            solid(&mut geometry, v(x, 0.0, z), v(x + 1.0, 3.0, z + 1.0));
        }
    }
    let goal = v(57.0, 0.0, 57.0);
    let walk = |nodes: usize, wall: bool| {
        let mut surfaces = [build(geometry.clone())];
        let mut crowd = Crowd::new(CrowdSettings {
            search_nodes_per_step: nodes,
            ..CrowdSettings::default()
        });
        crowd
            .add(1, AgentParams::default(), v(3.0, 0.0, 3.0))
            .unwrap();
        crowd.move_to(1, goal);
        let mut planning = 0;
        while status(&crowd, 1) == Status::Planning {
            // While the search is under way, the surface changes under it.
            if wall && planning == 3 {
                let mut across = Geometry::default();
                solid(&mut across, v(-1.0, 0.0, 28.0), v(50.0, 3.0, 29.0));
                surfaces[0].set_source(2, Arc::new(across)).unwrap();
                assert!(surfaces[0].rebuild().built > 0);
            }
            tick(&mut crowd, &surfaces);
            planning += 1;
            assert!(planning < 1000);
        }
        let mut furthest_around = 0.0f32;
        for _ in 0..3000 {
            tick(&mut crowd, &surfaces);
            let at = crowd.state(1).unwrap().position;
            if (27.0..30.0).contains(&at.z) {
                furthest_around = furthest_around.max(at.x);
            }
        }
        let state = crowd.state(1).unwrap();
        assert_eq!(state.status, Status::Arrived, "{state:?}");
        assert!(state.position.distance(goal) < 0.2, "{state:?}");
        (planning, furthest_around)
    };
    assert_eq!(walk(usize::MAX, false).0, 1);
    let (planning, _) = walk(4, false);
    assert!(planning > 3, "{planning}");
    // Through the gap at the end of the wall, which was not there when the
    // search began.
    let (_, furthest_around) = walk(4, true);
    assert!(furthest_around > 50.0, "{furthest_around}");
}
