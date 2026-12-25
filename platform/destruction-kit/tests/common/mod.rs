//! Models with known volumes, and checks on what cutting makes of them.
#![allow(dead_code)]

use destruction_kit::{Fractured, Mesh};
use foundation::vec::Vec3;
use std::collections::BTreeMap;

pub fn v(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3::new(x, y, z)
}

pub fn moved(mut mesh: Mesh, by: Vec3) -> Mesh {
    for p in &mut mesh.positions {
        *p = v(p.x + by.x, p.y + by.y, p.z + by.z);
    }
    mesh
}

pub fn join(a: Mesh, b: &Mesh) -> Mesh {
    let mut out = a;
    let base = out.positions.len() as u32;
    out.positions.extend_from_slice(&b.positions);
    out.normals.extend_from_slice(&b.normals);
    out.uvs.extend_from_slice(&b.uvs);
    out.triangles
        .extend(b.triangles.iter().map(|t| t.map(|i| i + base)));
    out
}

pub fn inside_out(mut mesh: Mesh) -> Mesh {
    for t in &mut mesh.triangles {
        t.swap(1, 2);
    }
    for n in &mut mesh.normals {
        *n = v(-n.x, -n.y, -n.z);
    }
    mesh
}

/// A box with a box-shaped hollow inside: 2³ − 1³ = 7.
pub fn hollow_box() -> Mesh {
    join(
        Mesh::cuboid(v(2.0, 2.0, 2.0)),
        &inside_out(Mesh::cuboid(v(1.0, 1.0, 1.0))),
    )
}

/// An L in the x-y plane, one metre thick: 3 × 1 + 1 × 2 = 5.
pub fn ell() -> Mesh {
    let outline = [
        [0.0, 0.0],
        [3.0, 0.0],
        [3.0, 1.0],
        [1.0, 1.0],
        [1.0, 3.0],
        [0.0, 3.0],
    ];
    prism(&outline, &[[0, 1, 2], [0, 2, 3], [0, 3, 5], [3, 4, 5]], 1.0)
}

/// An outline extruded along z, with its caps given as triangles.
pub fn prism(outline: &[[f32; 2]], caps: &[[u32; 3]], depth: f32) -> Mesh {
    let n = outline.len() as u32;
    let mut mesh = Mesh::default();
    for z in [0.0, depth] {
        mesh.positions
            .extend(outline.iter().map(|p| v(p[0], p[1], z)));
    }
    for &[a, b, c] in caps {
        mesh.triangles.push([a, c, b]);
        mesh.triangles.push([a + n, b + n, c + n]);
    }
    for i in 0..n {
        let j = (i + 1) % n;
        mesh.triangles.push([i, j, j + n]);
        mesh.triangles.push([i, j + n, i + n]);
    }
    mesh
}

/// A sphere of latitude and longitude bands, with smooth normals.
pub fn sphere(radius: f32, bands: u32, around: u32) -> Mesh {
    let mut mesh = Mesh::default();
    let mut push = |x: f32, y: f32, z: f32, u: f32, t: f32| {
        mesh.positions.push(v(x * radius, y * radius, z * radius));
        mesh.normals.push(v(x, y, z));
        mesh.uvs.push([u, t]);
    };
    for i in 0..=bands {
        let lat = std::f32::consts::PI * (i as f32 / bands as f32 - 0.5);
        for j in 0..=around {
            let lon = std::f32::consts::TAU * (j % around) as f32 / around as f32;
            let (x, z) = (lat.cos() * lon.sin(), lat.cos() * lon.cos());
            let y = lat.sin();
            // The poles and the seam are one point each.
            let (x, y, z) = if i == 0 {
                (0.0, -1.0, 0.0)
            } else if i == bands {
                (0.0, 1.0, 0.0)
            } else {
                (x, y, z)
            };
            push(x, y, z, j as f32 / around as f32, i as f32 / bands as f32);
        }
    }
    for i in 0..bands {
        for j in 0..around {
            let a = i * (around + 1) + j;
            let (b, c, d) = (a + 1, a + around + 2, a + around + 1);
            if i > 0 {
                mesh.triangles.push([a, b, c]);
            }
            if i + 1 < bands {
                mesh.triangles.push([a, c, d]);
            }
        }
    }
    mesh
}

pub fn volume(mesh: &Mesh) -> f64 {
    let at = |i: u32| {
        let p = mesh.positions[i as usize];
        [f64::from(p.x), f64::from(p.y), f64::from(p.z)]
    };
    mesh.triangles
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(at);
            a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
                + a[2] * (b[0] * c[1] - b[1] * c[0])
        })
        .sum::<f64>()
        / 6.0
}

pub fn area(mesh: &Mesh, triangle: usize) -> f64 {
    let [a, b, c] = mesh.triangles[triangle].map(|i| mesh.positions[i as usize]);
    let e = v(b.x - a.x, b.y - a.y, b.z - a.z);
    let f = v(c.x - a.x, c.y - a.y, c.z - a.z);
    let n = v(
        e.y * f.z - e.z * f.y,
        e.z * f.x - e.x * f.z,
        e.x * f.y - e.y * f.x,
    );
    0.5 * f64::from(n.x * n.x + n.y * n.y + n.z * n.z).sqrt()
}

/// How much surface carries each material.
pub fn areas(mesh: &Mesh) -> BTreeMap<u32, f64> {
    let mut areas = BTreeMap::new();
    for t in 0..mesh.triangles.len() {
        let slot = mesh.materials.get(t).copied().unwrap_or(0);
        *areas.entry(slot).or_insert(0.0) += area(mesh, t);
    }
    areas
}

/// Every edge between two points is walked once each way.
pub fn watertight(mesh: &Mesh) -> bool {
    let key = |i: u32| {
        let p = mesh.positions[i as usize];
        [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()]
    };
    let mut edges: BTreeMap<([u32; 3], [u32; 3]), i32> = BTreeMap::new();
    for t in &mesh.triangles {
        for i in 0..3 {
            let (a, b) = (key(t[i]), key(t[(i + 1) % 3]));
            if a == b {
                continue;
            }
            let way = if a < b { 1 } else { -1 };
            *edges.entry((a.min(b), a.max(b))).or_default() += way;
        }
    }
    edges.values().all(|&n| n == 0)
}

/// The pieces of one level and those above it that stop there add up to the
/// whole, and each is closed.
pub fn check_levels(shape: &Fractured) {
    let whole = volume(&shape.pieces[0].mesh);
    for (i, piece) in shape.pieces.iter().enumerate() {
        assert!(watertight(&piece.mesh), "piece {i} is not closed");
        for hull in &piece.hulls {
            assert!(
                game_physics::Shape::ConvexHull(hull.clone()).is_usable(),
                "piece {i} has a hull physics will not take: {hull:?}"
            );
        }
        if !piece.children.is_empty() {
            let parts: f64 = piece
                .children
                .iter()
                .map(|&c| volume(&shape.pieces[c].mesh))
                .sum();
            let own = volume(&piece.mesh);
            assert!(
                (parts - own).abs() < 1e-5 * whole,
                "piece {i}: {parts} from parts, {own} itself"
            );
        }
    }
    let leaves: f64 = shape.leaves().map(|i| volume(&shape.pieces[i].mesh)).sum();
    assert!(
        (leaves - whole).abs() < 1e-5 * whole,
        "{leaves} from leaves, {whole} whole"
    );
}
