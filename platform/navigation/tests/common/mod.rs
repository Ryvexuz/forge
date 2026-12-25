//! Geometry with known answers, and a stand-in for the game that moves agents.

#![allow(dead_code)]

use std::sync::Arc;

use foundation::vec::Vec3;
use navigation::{AgentShape, BuildSettings, Crowd, Filter, Geometry, NavMesh, Path, Status};

pub fn v(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3::new(x, y, z)
}

/// Adds a four-cornered face, counter-clockwise seen from its front.
pub fn face(geometry: &mut Geometry, corners: [Vec3; 4]) {
    let first = geometry.vertices.len() as u32;
    geometry.vertices.extend(corners);
    geometry
        .triangles
        .extend([[first, first + 1, first + 2], [first, first + 2, first + 3]]);
}

/// A flat rectangle at height `y`, facing up.
pub fn floor(geometry: &mut Geometry, x0: f32, z0: f32, x1: f32, z1: f32, y: f32) {
    face(
        geometry,
        [v(x0, y, z0), v(x0, y, z1), v(x1, y, z1), v(x1, y, z0)],
    );
}

/// A closed box with all faces outward.
pub fn solid(geometry: &mut Geometry, a: Vec3, b: Vec3) {
    floor(geometry, a.x, a.z, b.x, b.z, b.y);
    face(
        geometry,
        [
            v(a.x, a.y, a.z),
            v(b.x, a.y, a.z),
            v(b.x, a.y, b.z),
            v(a.x, a.y, b.z),
        ],
    );
    face(
        geometry,
        [
            v(b.x, a.y, a.z),
            v(b.x, b.y, a.z),
            v(b.x, b.y, b.z),
            v(b.x, a.y, b.z),
        ],
    );
    face(
        geometry,
        [
            v(a.x, a.y, a.z),
            v(a.x, a.y, b.z),
            v(a.x, b.y, b.z),
            v(a.x, b.y, a.z),
        ],
    );
    face(
        geometry,
        [
            v(a.x, a.y, b.z),
            v(b.x, a.y, b.z),
            v(b.x, b.y, b.z),
            v(a.x, b.y, b.z),
        ],
    );
    face(
        geometry,
        [
            v(a.x, a.y, a.z),
            v(a.x, b.y, a.z),
            v(b.x, b.y, a.z),
            v(b.x, a.y, a.z),
        ],
    );
}

pub fn floor_only(x1: f32, z1: f32) -> Geometry {
    let mut geometry = Geometry::default();
    floor(&mut geometry, 0.0, 0.0, x1, z1, 0.0);
    geometry
}

pub fn build_with(geometry: Geometry, shape: AgentShape, settings: BuildSettings) -> NavMesh {
    let mut mesh = NavMesh::new(shape, settings).unwrap();
    mesh.set_source(1, Arc::new(geometry)).unwrap();
    let report = mesh.rebuild();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    mesh
}

pub fn build(geometry: Geometry) -> NavMesh {
    build_with(geometry, AgentShape::default(), BuildSettings::default())
}

pub fn path(mesh: &NavMesh, from: Vec3, to: Vec3) -> Path {
    mesh.find_path(from, to, &Filter::default()).unwrap()
}

pub const STEP: f32 = 1.0 / 60.0;

/// Moves every agent exactly as the crowd wants it to, which is what a body
/// that nothing stops would do, and carries it over links at once.
pub fn tick(crowd: &mut Crowd, surfaces: &[NavMesh]) {
    crowd.step(surfaces, STEP);
    let ids: Vec<u64> = crowd.ids().collect();
    for id in ids {
        let state = crowd.state(id).unwrap();
        let (mut position, mut velocity) = (state.position + state.wanted * STEP, state.wanted);
        if state.status == Status::OnLink
            && let Some(hop) = state.link
        {
            // A jump of 4 metres a second.
            let way = hop.to - state.position;
            let most = 4.0 * STEP;
            velocity = way * (4.0 / way.length().max(most * 4.0));
            position = if way.length() <= most {
                hop.to
            } else {
                state.position + way.normalize() * most
            };
        } else if let Some(mesh) = surfaces.first()
            && let Some(ground) = mesh.nearest(position, mesh.default_extent(), &Filter::default())
        {
            position.y = ground.position.y;
        }
        assert!(crowd.set_state(id, position, velocity));
    }
}

/// The smallest distance between the centres of any two agents, on the ground.
pub fn closest_pair(crowd: &Crowd) -> f32 {
    let positions: Vec<Vec3> = crowd
        .ids()
        .map(|id| crowd.state(id).unwrap().position)
        .collect();
    let mut closest = f32::MAX;
    for (i, a) in positions.iter().enumerate() {
        for b in &positions[i + 1..] {
            if (a.y - b.y).abs() < 1.0 {
                closest = closest.min(((a.x - b.x).powi(2) + (a.z - b.z).powi(2)).sqrt());
            }
        }
    }
    closest
}

pub fn status(crowd: &Crowd, id: u64) -> Status {
    crowd.state(id).unwrap().status
}
