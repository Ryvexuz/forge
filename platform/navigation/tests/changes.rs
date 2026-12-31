//! Walkers while the ground changes under and around them.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use common::*;
use foundation::rng::Rng;
use navigation::{
    AgentParams, AgentShape, BuildSettings, Crowd, CrowdSettings, Filter, Geometry, Link, Method,
    NavMesh, Status, Volume,
};

/// 80 walkers that all go from one side of a floor of 60 by 40 m to the other, side by side.
fn walkers() -> Crowd {
    // As much for each as in a crowd of a thousand.
    let mut crowd = Crowd::new(CrowdSettings {
        paths_per_step: 5,
        search_nodes_per_step: 256,
        ..CrowdSettings::default()
    });
    for id in 0..80u64 {
        let z = 1.0 + (id % 40) as f32 * 0.97;
        let x = 1.5 + (id / 40) as f32 * 2.0;
        crowd.add(id, AgentParams::default(), v(x, 0.0, z)).unwrap();
        crowd.move_to(id, v(x + 54.0, 0.0, z));
    }
    crowd
}

fn crate_at(x: f32, z: f32) -> Arc<Geometry> {
    let mut geometry = Geometry::default();
    solid(&mut geometry, v(x, 0.0, z), v(x + 0.6, 1.2, z + 0.6));
    Arc::new(geometry)
}

/// Steps in which one of them, on its way, wanted to go at less than half of its speed.
fn halts(crowd: &Crowd) -> usize {
    let slow = |id: &u64| {
        let state = crowd.state(*id).unwrap();
        state.remaining > 3.0 && state.wanted.length() < 1.75
    };
    crowd.ids().filter(slow).count()
}

#[test]
fn nobody_stops_because_a_crate_is_put_down_somewhere() {
    let mut surfaces = [build(floor_only(60.0, 40.0))];
    let mut crowd = walkers();
    for _ in 0..90 {
        tick(&mut crowd, &surfaces);
    }
    let mut halted = 0;
    for n in 0..60u64 {
        // Every tenth of a second one comes, or one goes, at places all over the floor.
        let (x, z) = ((n * 23 % 56) as f32 + 2.0, (n * 17 % 37) as f32 + 1.0);
        let is_free = crowd.ids().all(|id| {
            let away = crowd.state(id).unwrap().position - v(x, 0.0, z);
            away.x.abs() > 3.0 || away.z.abs() > 3.0
        });
        if n % 3 == 2 {
            surfaces[0].remove_source(100 + n - 2);
        } else if is_free {
            surfaces[0].set_source(100 + n, crate_at(x, z)).unwrap();
        }
        surfaces[0].rebuild();
        for _ in 0..6 {
            tick(&mut crowd, &surfaces);
            halted += halts(&crowd);
        }
    }
    // Of 28,800. Some of them meet at a crate and have to wait for each other there.
    assert!(halted < 150, "{halted}");
}

/// A wall across a floor of 40 by 40 m, open from z = 36 on, with a door of 2 m at z = 20.
fn with_a_door() -> [NavMesh; 1] {
    let mut geometry = floor_only(40.0, 40.0);
    solid(&mut geometry, v(19.8, 0.0, -0.2), v(20.2, 3.0, 19.0));
    solid(&mut geometry, v(19.8, 0.0, 21.0), v(20.2, 3.0, 36.0));
    [build(geometry)]
}

fn set_door(mesh: &mut NavMesh, is_open: bool) {
    if is_open {
        mesh.remove_source(7);
    } else {
        let mut geometry = Geometry::default();
        solid(&mut geometry, v(19.8, 0.0, 18.9), v(20.2, 3.0, 21.1));
        mesh.set_source(7, Arc::new(geometry)).unwrap();
    }
    mesh.rebuild();
}

/// One walker on its way across, once it is at full speed.
fn under_way(surfaces: &[NavMesh]) -> Crowd {
    let mut crowd = Crowd::new(CrowdSettings::default());
    crowd
        .add(1, AgentParams::default(), v(4.0, 0.0, 20.0))
        .unwrap();
    crowd.move_to(1, v(36.0, 0.0, 20.0));
    for _ in 0..60 {
        tick(&mut crowd, surfaces);
    }
    crowd
}

/// Walks on until it is there. Returns how many steps that took and how slow it was on the way.
fn arrive(crowd: &mut Crowd, surfaces: &[NavMesh]) -> (usize, f32) {
    let mut slowest = f32::MAX;
    for step in 0..1500 {
        tick(crowd, surfaces);
        let state = crowd.state(1).unwrap();
        if state.status == Status::Arrived {
            return (step, slowest);
        }
        if state.remaining > 3.0 {
            slowest = slowest.min(state.wanted.length());
        }
    }
    panic!("not there: {:?}", crowd.state(1));
}

#[test]
fn a_walker_takes_the_hole_in_a_wall_from_the_next_step_on() {
    let mut surfaces = with_a_door();
    set_door(&mut surfaces[0], false);
    let mut crowd = under_way(&surfaces);
    let round = crowd.state(1).unwrap().remaining;
    assert!(round > 35.0, "{round}");
    set_door(&mut surfaces[0], true);
    tick(&mut crowd, &surfaces);
    let through = crowd.state(1).unwrap().remaining;
    assert!(through < 31.0, "{through}");
    let (_, slowest) = arrive(&mut crowd, &surfaces);
    // It turns on the spot where it was, by less than half a circle.
    assert!(slowest > 2.0, "{slowest}");
}

#[test]
fn a_walker_turns_away_from_a_door_that_closes_without_standing_still() {
    let mut surfaces = with_a_door();
    let mut crowd = under_way(&surfaces);
    assert!(crowd.state(1).unwrap().remaining < 31.0);
    set_door(&mut surfaces[0], false);
    tick(&mut crowd, &surfaces);
    let state = crowd.state(1).unwrap();
    assert_eq!(state.status, Status::Moving);
    assert!(state.remaining > 35.0 && !state.partial, "{state:?}");
    let (_, slowest) = arrive(&mut crowd, &surfaces);
    assert!(slowest > 2.0, "{slowest}");
}

#[test]
fn a_way_that_a_change_does_not_touch_stays_as_it_is() {
    let mut surfaces = with_a_door();
    let mut crowd = under_way(&surfaces);
    let mut other = under_way(&surfaces);
    // In a tile that the way leads through, and in one far from it.
    for (n, (x, z)) in [(28.0, 23.5), (30.0, 5.0), (6.0, 36.0)]
        .into_iter()
        .enumerate()
    {
        surfaces[0]
            .set_source(50 + n as u64, crate_at(x, z))
            .unwrap();
        surfaces[0].rebuild();
    }
    let still = with_a_door();
    for _ in 0..600 {
        tick(&mut crowd, &surfaces);
        tick(&mut other, &still);
        let at = |crowd: &Crowd| crowd.state(1).unwrap().position;
        assert!(at(&crowd).distance(at(&other)) < 0.02);
    }
}

/// Play changes the same tiles over and over, and only what is new is worked out: the ground has
/// to be the same to the last bit as if it were built at once from what is there now.
#[test]
fn what_is_built_again_in_part_is_the_same_as_built_whole() {
    let settings = BuildSettings {
        method: Method::Own,
        ..BuildSettings::default()
    };
    let mut rng = Rng::from_seed(77);
    let mut between = move |low: f32, high: f32| rng.range_f32(low, high);
    let side = 24usize;
    let mut ground = Geometry::default();
    for z in 0..=side {
        for x in 0..=side {
            let y = between(0.0, 0.25);
            ground.vertices.push(v(x as f32, y, z as f32));
        }
    }
    let at = |x: usize, z: usize| (z * (side + 1) + x) as u32;
    for z in 0..side {
        for x in 0..side {
            let (a, b, c, d) = (at(x, z), at(x, z + 1), at(x + 1, z + 1), at(x + 1, z));
            ground.triangles.extend([[a, b, c], [a, c, d]]);
        }
    }
    let ground = Arc::new(ground);
    let make = || NavMesh::new(AgentShape::default(), settings.clone()).unwrap();
    let mut played = make();
    played.set_source(5, ground.clone()).unwrap();
    played.rebuild();
    played.keep_changes(false);
    let mut things: BTreeMap<u64, Arc<Geometry>> = BTreeMap::new();
    let mut volumes: BTreeMap<u64, Volume> = BTreeMap::new();
    let links = [0u64; 12].map(|_| {
        let mut end = || v(between(0.0, 24.0), between(-0.5, 3.0), between(0.0, 24.0));
        let (start, end) = (end(), end());
        Link {
            start,
            end,
            snap_radius: between(0.2, 1.5),
            bidirectional: true,
            area: 0,
            extra_cost: 0.0,
        }
    });
    for (&link, id) in links.iter().zip(0..) {
        played.set_link(id, link).unwrap();
    }
    let mut joined = 0;
    for round in 0..80 {
        // Before and after the ground in the order of the sources.
        let id = between(1.0, 12.9) as u64;
        let (x, z) = (between(0.0, 23.0), between(0.0, 23.0));
        match between(0.0, 10.0) as u32 {
            0..=6 if id != 5 => {
                let y = between(-0.3, 2.6);
                let size = v(between(0.05, 4.0), between(0.1, 2.0), between(0.05, 4.0));
                let mut thing = Geometry::default();
                solid(&mut thing, v(x, y, z), v(x, y, z) + size);
                thing.solid = round % 3 != 0;
                // Askew, or as straight as most things are.
                if round % 2 == 0 {
                    for at in &mut thing.vertices {
                        *at = v(at.x + 0.3 * (at.z - z), at.y + 0.2 * (at.x - x), at.z);
                    }
                }
                let thing = Arc::new(thing);
                played.set_source(id, thing.clone()).unwrap();
                things.insert(id, thing);
            }
            7..=8 if id != 5 => {
                played.remove_source(id);
                things.remove(&id);
            }
            _ if volumes.len() > 1 => {
                let (first, _) = volumes.pop_first().unwrap();
                played.remove_volume(first);
            }
            _ => {
                let (far_x, far_z) = (x + between(0.5, 5.0), z + between(0.5, 5.0));
                let volume = Volume {
                    outline: vec![[x, z], [far_x, z], [far_x, far_z], [x, far_z]],
                    min_y: -1.0,
                    max_y: between(0.5, 3.0),
                    area: (round % 2 == 0).then_some(3),
                };
                played.set_volume(id, volume.clone()).unwrap();
                volumes.insert(id, volume);
            }
        }
        played.rebuild();
        let mut whole = make();
        whole.set_source(5, ground.clone()).unwrap();
        for (&id, thing) in &things {
            whole.set_source(id, thing.clone()).unwrap();
        }
        for (&id, volume) in &volumes {
            whole.set_volume(id, volume.clone()).unwrap();
        }
        whole.rebuild();
        assert!(whole.polygon_count() >= 4, "{}", whole.polygon_count());
        for (&link, id) in links.iter().zip(0..) {
            whole.set_link(id, link).unwrap();
        }
        assert!(played.to_bytes() == whole.to_bytes(), "round {round}");
        for (link, id) in links.iter().zip(0..) {
            let there = whole.link_is_connected(id);
            assert_eq!(played.link_is_connected(id), there, "round {round}");
            joined += usize::from(there);
            // Over the link itself, unless the ground is shorter.
            let way = |mesh: &NavMesh| {
                let way = mesh.find_path(link.start, link.end, &Filter::default());
                way.map_or(-1.0, |way| way.length())
            };
            let (now, then) = (way(&played), way(&whole));
            assert!((now - then).abs() < 0.01, "round {round}: {now} {then}");
        }
    }
    assert!((100..900).contains(&joined), "{joined}");
}
