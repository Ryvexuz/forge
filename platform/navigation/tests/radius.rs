//! How close to what is in the way an agent comes, whatever the voxels are.

mod common;

use common::*;
use foundation::vec::Vec3;
use navigation::{AgentShape, BuildSettings, Filter, Geometry, NavMesh};

/// A floor of 30 m by 16 m with a wall across it that leaves a gap of `width`,
/// its middle at x = `middle`.
fn walled(width: f32, middle: f32) -> Geometry {
    let mut geometry = Geometry {
        solid: true,
        ..Geometry::default()
    };
    solid(
        &mut geometry,
        v(-0.4, 0.0, 7.6),
        v(middle - width / 2.0, 2.5, 8.4),
    );
    solid(
        &mut geometry,
        v(middle + width / 2.0, 0.0, 7.6),
        v(30.4, 2.5, 8.4),
    );
    geometry
}

fn built(width: f32, middle: f32, radius: f32, cell: f32) -> NavMesh {
    let shape = AgentShape {
        radius,
        height: 2.0,
        ..AgentShape::default()
    };
    let settings = BuildSettings {
        cell_size: cell,
        ..BuildSettings::default()
    };
    let mut mesh = build_with(floor_only(30.0, 16.0), shape, settings);
    mesh.set_source(2, std::sync::Arc::new(walled(width, middle)))
        .unwrap();
    mesh.rebuild();
    mesh
}

fn passes(mesh: &NavMesh, middle: f32) -> bool {
    path(mesh, v(middle, 0.0, 2.0), v(middle, 0.0, 14.0)).complete
}

/// How far a point of the ground is from the walls of [`walled`], seen from
/// above.
fn clearance(at: Vec3, width: f32, middle: f32) -> f32 {
    let off = |low: f32, high: f32, value: f32| (low - value).max(value - high).max(0.0);
    let back = off(7.6, 8.4, at.z);
    let left = off(-0.4, middle - width / 2.0, at.x).hypot(back);
    let right = off(middle + width / 2.0, 30.4, at.x).hypot(back);
    left.min(right)
}

#[test]
fn a_gap_with_room_to_spare_is_passed_on_a_coarse_grid_wherever_it_lies() {
    // A walker 2.3 m wide in a gap of 3.2 m.
    for cell in [0.2, 0.3, 0.35, 0.4, 0.45] {
        for shift in [0.0, 0.07, 0.13, 0.19, 0.26, 0.33, 0.41] {
            let middle = 15.0 + shift;
            let mesh = built(3.2, middle, 1.15, cell);
            assert!(passes(&mesh, middle), "cell {cell}, shifted {shift}");
        }
    }
}

#[test]
fn a_gap_narrower_than_the_walker_is_never_passed() {
    for cell in [0.2, 0.3, 0.45, 0.6] {
        for shift in [0.0, 0.11, 0.23, 0.37] {
            let middle = 15.0 + shift;
            let mesh = built(2.25, middle, 1.15, cell);
            assert!(!passes(&mesh, middle), "cell {cell}, shifted {shift}");
        }
    }
}

#[test]
fn the_surface_keeps_the_radius_from_walls() {
    for cell in [0.2, 0.3, 0.45] {
        for shift in [0.0, 0.11, 0.23] {
            let (width, middle) = (3.6, 15.0 + shift);
            let mesh = built(width, middle, 1.15, cell);
            let mut closest = f32::MAX;
            for i in 0..=600 {
                // Across the gap and along both sides of the wall.
                let x = 3.0 + i as f32 * 0.04;
                for z in [6.0, 7.0, 8.0, 9.0, 10.0] {
                    let extent = v(0.01, 1.0, 0.01);
                    if let Some(found) =
                        mesh.nearest(v(x, 0.0, z), extent, &navigation::Filter::default())
                    {
                        closest = closest.min(clearance(found.position, width, middle));
                    }
                }
            }
            // Recast draws the outline within its allowed error, a voxel or so.
            assert!(closest > 1.15 - 0.5 * cell, "cell {cell}: {closest}");
            assert!(closest < 1.15 + 1.5 * cell, "cell {cell}: {closest}");
        }
    }
}

#[test]
fn stairs_take_nothing_from_a_wide_walker() {
    // Ten steps of 0.25 m, each 0.4 m deep and 4 m wide, to a platform.
    let mut geometry = floor_only(6.0, 4.0);
    geometry.solid = false;
    let mut steps = Geometry {
        solid: true,
        ..Geometry::default()
    };
    for i in 0..10u8 {
        let x = 6.0 + f32::from(i) * 0.4;
        solid(
            &mut steps,
            v(x, 0.0, 0.0),
            v(x + 0.4, f32::from(i + 1) * 0.25, 4.0),
        );
    }
    solid(&mut steps, v(10.0, 0.0, 0.0), v(16.0, 2.5, 4.0));
    let shape = AgentShape {
        radius: 1.15,
        height: 2.0,
        max_climb: 0.4,
        ..AgentShape::default()
    };
    let settings = BuildSettings {
        cell_size: 0.2,
        ..BuildSettings::default()
    };
    let mut mesh = build_with(geometry, shape, settings);
    mesh.set_source(2, std::sync::Arc::new(steps)).unwrap();
    mesh.rebuild();
    let up = path(&mesh, v(2.0, 0.0, 2.0), v(13.0, 2.5, 2.0));
    assert!(up.complete, "{:?}", up.points);
    assert!(up.length() < 12.0, "{}", up.length());
}

#[test]
fn at_a_corner_the_surface_comes_no_closer_than_a_cell_and_a_half() {
    // The straight edges of the polygons cut across the round that a corner leaves.
    for (radius, cell) in [(1.0, 0.5), (1.0, 0.275), (1.15, 0.2), (0.55, 0.275)] {
        for shift in [0.0, 0.11, 0.23, 0.37] {
            let (low, high) = (
                v(6.0 + shift, 0.0, 6.0 + shift),
                v(9.0 + shift, 2.5, 9.0 + shift),
            );
            let mut pillar = Geometry {
                solid: true,
                ..Geometry::default()
            };
            solid(&mut pillar, low, high);
            let shape = AgentShape {
                radius,
                height: 2.0,
                ..AgentShape::default()
            };
            let settings = BuildSettings {
                cell_size: cell,
                ..BuildSettings::default()
            };
            let mut mesh = build_with(floor_only(16.0, 16.0), shape, settings);
            mesh.set_source(2, std::sync::Arc::new(pillar)).unwrap();
            mesh.rebuild();
            let mut closest = f32::MAX;
            for x in 0..240 {
                for z in 0..240 {
                    let at = v(3.0 + x as f32 * 0.04, 0.0, 3.0 + z as f32 * 0.04);
                    let near = Vec3::new(0.01, 0.5, 0.01);
                    if mesh.nearest(at, near, &Filter::default()).is_some() {
                        let off = |low: f32, high: f32, value: f32| {
                            (low - value).max(value - high).max(0.0)
                        };
                        let away = off(low.x, high.x, at.x).hypot(off(low.z, high.z, at.z));
                        closest = closest.min(away);
                    }
                }
            }
            assert!(
                closest > radius - 1.5 * cell && closest < radius + cell,
                "radius {radius}, cell {cell}, shifted {shift}: {closest}"
            );
        }
    }
}
