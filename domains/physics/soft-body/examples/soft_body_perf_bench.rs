//! Release performance benchmark for `domains/physics/soft-body`.
//!
//! Covers the primary user-facing CPU entry points:
//! 1. `sb_tissue_450v_1200tets_50steps`: SoftTissueMesh XPBD + bone colliders + self-contact
//! 2. `sb_cloth_30x30_30steps`: ClothMesh XPBD + TriColliderMesh collision
//! 3. `sb_shape_match_2000p_200steps`: ShapeMatchBody rigid + linear step

use rigid_body::{Quat, Vec3};
use scene::character::{AtlasRegionId, ColliderPrimitive, PhysicsRole, SubMesh};
use soft_body::cloth::ClothMesh;
use soft_body::collision::TriColliderMesh;
use soft_body::shape_matching::{Mode, ShapeMatchBody};
use soft_body::tissue::SoftTissueMesh;
use soft_body::SoftBodyConfig;
use std::hint::black_box;
use std::time::Instant;

fn make_tissue_block(nx: usize, ny: usize, nz: usize) -> (SubMesh, Vec<Vec3>) {
    let mut positions = Vec::with_capacity((nx + 1) * (ny + 1) * (nz + 1));
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut tangents = Vec::new();
    let mut pin_weights = Vec::new();
    let mut skinned = Vec::new();
    let dx = 0.02_f32;
    for k in 0..=nz {
        for j in 0..=ny {
            for i in 0..=nx {
                let x = i as f32 * dx;
                let y = 1.0 + j as f32 * dx;
                let z = k as f32 * dx;
                positions.push([x, y, z]);
                normals.push([0.0, 1.0, 0.0]);
                uvs.push([0.0, 0.0]);
                tangents.push([1.0, 0.0, 0.0, 1.0]);
                let pin = if j == ny {
                    1.0
                } else if j == ny - 1 {
                    0.35
                } else {
                    0.0
                };
                pin_weights.push(pin);
                skinned.push(Vec3::new(f64::from(x), f64::from(y), f64::from(z)));
            }
        }
    }
    let idx = |i: usize, j: usize, k: usize| -> u32 {
        (i + (nx + 1) * (j + (ny + 1) * k)) as u32
    };
    let mut tet_elements = Vec::with_capacity(nx * ny * nz * 5);
    let mut indices = Vec::new();
    for k in 0..nz {
        for j in 0..ny {
            for i in 0..nx {
                let v000 = idx(i, j, k);
                let v100 = idx(i + 1, j, k);
                let v010 = idx(i, j + 1, k);
                let v110 = idx(i + 1, j + 1, k);
                let v001 = idx(i, j, k + 1);
                let v101 = idx(i + 1, j, k + 1);
                let v011 = idx(i, j + 1, k + 1);
                let v111 = idx(i + 1, j + 1, k + 1);
                tet_elements.push([v000, v100, v110, v111]);
                tet_elements.push([v000, v110, v010, v111]);
                tet_elements.push([v000, v010, v011, v111]);
                tet_elements.push([v000, v011, v001, v111]);
                tet_elements.push([v000, v001, v101, v111]);
                tet_elements.push([v000, v101, v100, v111]);
                if j == 0 {
                    indices.push([v000, v100, v101]);
                    indices.push([v000, v101, v001]);
                }
            }
        }
    }
    let n = positions.len();
    let sub = SubMesh {
        name: "tissue_bench".to_string(),
        material_id: 0,
        atlas_region: AtlasRegionId::BodySkin,
        physics_role: PhysicsRole::SoftTissue,
        layer_id: 0,
        sss_group_id: 0,
        positions,
        normals,
        uvs,
        tangents,
        indices,
        skin_indices: vec![[0, 0, 0, 0]; n],
        skin_weights: vec![[1.0, 0.0, 0.0, 0.0]; n],
        pin_weights,
        seam_edges: Vec::new(),
        tet_elements,
    };
    (sub, skinned)
}

fn run_tissue() -> (f64, f64) {
    let (sub, skinned) = make_tissue_block(8, 5, 5);
    let mut tissue = SoftTissueMesh::from_submesh(0, &sub, &skinned);
    let cfg = SoftBodyConfig::default();
    let colliders = vec![
        ColliderPrimitive::Capsule {
            bone: 0,
            a: [0.02, 0.96, 0.05],
            b: [0.14, 0.96, 0.05],
            radius_a: 0.035,
            radius_b: 0.035,
        },
        ColliderPrimitive::Ellipsoid {
            bone: 0,
            center: [0.08, 0.92, 0.05],
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            radii: [0.09, 0.05, 0.06],
        },
        ColliderPrimitive::Capsule {
            bone: 0,
            a: [0.08, 0.95, -0.04],
            b: [0.08, 1.12, -0.04],
            radius_a: 0.03,
            radius_b: 0.03,
        },
    ];
    let bone_poses = vec![(Vec3::ZERO, Quat::IDENTITY)];
    let gravity = Vec3::new(0.0, -9.81, 0.0);
    let t0 = Instant::now();
    for _ in 0..80 {
        tissue.substep(0.002, gravity, &cfg, &colliders, &bone_poses);
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let check = tissue.positions.iter().map(|p| p.x + p.y + p.z).sum::<f64>();
    black_box(check);
    (ms, check)
}

fn run_cloth() -> (f64, f64) {
    let nx = 28usize;
    let ny = 28usize;
    let mut positions = Vec::with_capacity((nx + 1) * (ny + 1));
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut tangents = Vec::new();
    let mut pin_weights = Vec::new();
    let mut skinned = Vec::new();
    let h = 0.015_f32;
    for j in 0..=ny {
        for i in 0..=nx {
            let x = (i as f32 - nx as f32 * 0.5) * h;
            let y = 0.30_f32;
            let z = (j as f32 - ny as f32 * 0.5) * h;
            positions.push([x, y, z]);
            normals.push([0.0, 1.0, 0.0]);
            uvs.push([0.0, 0.0]);
            tangents.push([1.0, 0.0, 0.0, 1.0]);
            pin_weights.push(if j == 0 && (i == 0 || i == nx) { 1.0 } else { 0.0 });
            skinned.push(Vec3::new(f64::from(x), f64::from(y), f64::from(z)));
        }
    }
    let mut indices = Vec::with_capacity(nx * ny * 2);
    for j in 0..ny {
        for i in 0..nx {
            let a = (j * (nx + 1) + i) as u32;
            let b = a + 1;
            let c = a + (nx + 1) as u32 + 1;
            let d = a + (nx + 1) as u32;
            indices.push([a, b, c]);
            indices.push([a, c, d]);
        }
    }
    let n = positions.len();
    let sub = SubMesh {
        name: "cloth_bench".to_string(),
        material_id: 0,
        atlas_region: AtlasRegionId::BodySkin,
        physics_role: PhysicsRole::ClothTop,
        layer_id: 1,
        sss_group_id: 0,
        positions,
        normals,
        uvs,
        tangents,
        indices,
        skin_indices: vec![[0, 0, 0, 0]; n],
        skin_weights: vec![[1.0, 0.0, 0.0, 0.0]; n],
        pin_weights,
        seam_edges: Vec::new(),
        tet_elements: Vec::new(),
    };
    let mut cloth = ClothMesh::from_submesh(0, &sub, &skinned);

    // Sphere collider beneath cloth
    let nu = 24usize;
    let nv = 14usize;
    let mut s_verts = Vec::new();
    let mut s_tris = Vec::new();
    let r = 0.14_f64;
    let cy = 0.14_f64;
    s_verts.push(Vec3::new(0.0, cy - r, 0.0));
    s_verts.push(Vec3::new(0.0, cy + r, 0.0));
    for iv in 1..nv {
        let phi = std::f64::consts::PI * (iv as f64 / nv as f64) - std::f64::consts::FRAC_PI_2;
        for iu in 0..nu {
            let th = 2.0 * std::f64::consts::PI * (iu as f64 / nu as f64);
            s_verts.push(Vec3::new(r * phi.cos() * th.cos(), cy + r * phi.sin(), r * phi.cos() * th.sin()));
        }
    }
    for iv in 0..(nv - 2) {
        for iu in 0..nu {
            let inx = (iu + 1) % nu;
            let a = (2 + iv * nu + iu) as u32;
            let b = (2 + iv * nu + inx) as u32;
            let c = (2 + (iv + 1) * nu + inx) as u32;
            let d = (2 + (iv + 1) * nu + iu) as u32;
            s_tris.push([a, d, c]);
            s_tris.push([a, c, b]);
        }
    }
    let collider = TriColliderMesh::from_parts([(s_verts.as_slice(), s_tris.as_slice())], 0.02);
    let cfg = SoftBodyConfig::default();
    let gravity = Vec3::new(0.0, -9.81, 0.0);
    let t0 = Instant::now();
    for _ in 0..25 {
        cloth.substep(0.002, gravity, &cfg, &collider, None, false);
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let check = cloth.positions.iter().map(|p| p.x + p.y + p.z).sum::<f64>();
    black_box(check);
    (ms, check)
}

fn run_shape_match() -> (f64, f64) {
    let n = 2000usize;
    let mut rest = Vec::with_capacity(n);
    let mut masses = Vec::with_capacity(n);
    for i in 0..n {
        let a = (i % 20) as f64 * 0.05;
        let b = ((i / 20) % 10) as f64 * 0.05;
        let c = (i / 200) as f64 * 0.05;
        rest.push([a, b, c]);
        masses.push(1.0 + 0.1 * (i % 5) as f64);
    }
    let body = ShapeMatchBody::new(rest.clone(), masses).expect("body");
    let mut pos: Vec<[f64; 3]> = rest
        .iter()
        .map(|p| [p[0] * 1.05 + 0.02 * p[1], p[1] * 0.96 - 0.01 * p[2], p[2] * 1.02])
        .collect();
    let mut vel = vec![[0.0; 3]; n];
    let t0 = Instant::now();
    for step in 0..200 {
        let mode = if step % 2 == 0 {
            Mode::Rigid
        } else {
            Mode::Linear { beta: 0.4 }
        };
        body.step(&mut pos, &mut vel, 0.005, 0.5, [0.0, -9.81, 0.0], mode)
            .expect("step");
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let check = pos.iter().map(|p| p[0] + p[1] + p[2]).sum::<f64>();
    black_box(check);
    (ms, check)
}

type CaseFn = fn() -> (f64, f64);

fn main() {
    let cases: [(&str, CaseFn); 3] = [
        ("sb_tissue_324v_1350tets_80steps", run_tissue),
        ("sb_cloth_28x28_25steps", run_cloth),
        ("sb_shape_match_2000p_200steps", run_shape_match),
    ];
    for (name, f) in cases {
        let (ms, check) = f();
        println!("{name}: {ms:.3} ms (check={check:.9e})");
    }
}
