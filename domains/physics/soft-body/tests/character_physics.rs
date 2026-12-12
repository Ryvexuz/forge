use std::f64::consts::PI;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use rigid_body::{Quat, Vec3};
use scene::character::{
    AreaLightSpec, AtlasLayout, AtlasRegionId, BonePoseTarget, BoneSpec, CameraSpec,
    CharacterBundle, ColliderPrimitive, HairDrapeMode, HairStrand, HairStrandSet, MaterialKind,
    MaterialSpec, PanelSpec, PhysicsRole, PoseSpec, SkeletonAsset, StudioLightingSpec, SubMesh,
    TurnaroundRig, BSCHAR_SCHEMA,
};
use soft_body::collision::{TriColliderMesh, measure_mesh_penetration};
use soft_body::math::{quat_from_axis_angle, quat_from_xyzw, quat_to_xyzw, v3_from_f32};
use soft_body::multibody::compute_max_joint_limit_violation;
use soft_body::{SoftBodyConfig, simulate_bundle};

#[allow(clippy::too_many_arguments)]
fn closed_cylinder_submesh(
    name: &str,
    y_min: f32,
    y_max: f32,
    rx: f32,
    rz: f32,
    nu: usize,
    nv: usize,
    bone_idx: u16,
    role: PhysicsRole,
    layer_id: u8,
    pin_val: f32,
) -> SubMesh {
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut tangents = Vec::new();
    let mut indices = Vec::new();

    // Bottom cap center (0), Top cap center (1)
    positions.push([0.0, y_min, 0.0]);
    normals.push([0.0, -1.0, 0.0]);
    uvs.push([0.5, 0.0]);
    tangents.push([1.0, 0.0, 0.0, 1.0]);

    positions.push([0.0, y_max, 0.0]);
    normals.push([0.0, 1.0, 0.0]);
    uvs.push([0.5, 1.0]);
    tangents.push([1.0, 0.0, 0.0, 1.0]);

    let ring_start = 2usize;
    for iv in 0..=nv {
        let fv = iv as f32 / nv as f32;
        let y = y_min + fv * (y_max - y_min);
        // Subtle hourglass waist pinch around mid-torso
        let waist = if y > 1.05 && y < 1.45 {
            1.0 - 0.16 * (-((y - 1.18) / 0.10).powi(2)).exp()
        } else {
            1.0
        };
        for iu in 0..nu {
            let theta = 2.0 * std::f32::consts::PI * (iu as f32 / nu as f32);
            let x = rx * waist * theta.cos();
            let z = rz * waist * theta.sin();
            let nx = theta.cos() / rx;
            let nz = theta.sin() / rz;
            let nl = (nx * nx + nz * nz).sqrt().max(1e-6);
            positions.push([x, y, z]);
            normals.push([nx / nl, 0.0, nz / nl]);
            uvs.push([
                AtlasLayout::BODY_FRONT_TORSO.u_min
                    + (iu as f32 / nu as f32) * (AtlasLayout::BODY_FRONT_TORSO.u_max - AtlasLayout::BODY_FRONT_TORSO.u_min),
                AtlasLayout::BODY_FRONT_TORSO.v_min
                    + fv * (AtlasLayout::BODY_FRONT_TORSO.v_max - AtlasLayout::BODY_FRONT_TORSO.v_min),
            ]);
            tangents.push([-theta.sin(), 0.0, theta.cos(), 1.0]);
        }
    }

    for iv in 0..nv {
        for iu in 0..nu {
            let iu_next = (iu + 1) % nu;
            let a = (ring_start + iv * nu + iu) as u32;
            let b = (ring_start + iv * nu + iu_next) as u32;
            let c = (ring_start + (iv + 1) * nu + iu_next) as u32;
            let d = (ring_start + (iv + 1) * nu + iu) as u32;
            // Outward CCW winding (verified: for x=cos t, z=sin t, dtheta points in -sin t, 0, cos t;
            // dy points +Y; (b-a) x (d-a) points OUTWARD only if order is (a, d, c), (a, c, b))
            indices.push([a, d, c]);
            indices.push([a, c, b]);
        }
    }

    // Bottom cap (outward -Y)
    for iu in 0..nu {
        let iu_next = (iu + 1) % nu;
        let a = (ring_start + iu) as u32;
        let b = (ring_start + iu_next) as u32;
        indices.push([0, a, b]);
    }
    // Top cap (outward +Y)
    let top_ring = ring_start + nv * nu;
    for iu in 0..nu {
        let iu_next = (iu + 1) % nu;
        let a = (top_ring + iu) as u32;
        let b = (top_ring + iu_next) as u32;
        indices.push([1, b, a]);
    }

    let v_count = positions.len();
    SubMesh {
        name: name.to_string(),
        material_id: 0,
        atlas_region: AtlasRegionId::BodySkin,
        physics_role: role,
        layer_id,
        sss_group_id: 1,
        positions,
        normals,
        uvs,
        tangents,
        indices,
        skin_indices: vec![[bone_idx, 0, 0, 0]; v_count],
        skin_weights: vec![[1.0, 0.0, 0.0, 0.0]; v_count],
        pin_weights: vec![pin_val; v_count],
        seam_edges: Vec::new(),
        tet_elements: Vec::new(),
    }
}

fn closed_ellipsoid_submesh(
    name: &str,
    center: [f32; 3],
    radii: [f32; 3],
    nu: usize,
    nv: usize,
    bone_idx: u16,
    role: PhysicsRole,
) -> SubMesh {
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut tangents = Vec::new();
    let mut indices = Vec::new();

    // South pole (0), North pole (1)
    positions.push([center[0], center[1] - radii[1], center[2]]);
    normals.push([0.0, -1.0, 0.0]);
    uvs.push([0.35, 0.05]);
    tangents.push([1.0, 0.0, 0.0, 1.0]);

    positions.push([center[0], center[1] + radii[1], center[2]]);
    normals.push([0.0, 1.0, 0.0]);
    uvs.push([0.35, 0.75]);
    tangents.push([1.0, 0.0, 0.0, 1.0]);

    let ring_start = 2usize;
    for iv in 1..nv {
        let phi = std::f32::consts::PI * (iv as f32 / nv as f32) - std::f32::consts::FRAC_PI_2;
        let cp = phi.cos();
        let sp = phi.sin();
        for iu in 0..nu {
            let theta = 2.0 * std::f32::consts::PI * (iu as f32 / nu as f32);
            let ct = theta.cos();
            let st = theta.sin();
            let px = center[0] + radii[0] * cp * ct;
            let py = center[1] + radii[1] * sp;
            let pz = center[2] + radii[2] * cp * st;
            let nx = cp * ct / radii[0];
            let ny = sp / radii[1];
            let nz = cp * st / radii[2];
            let nl = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
            positions.push([px, py, pz]);
            normals.push([nx / nl, ny / nl, nz / nl]);
            uvs.push([0.1 + 0.5 * (iu as f32 / nu as f32), 0.1 + 0.6 * (iv as f32 / nv as f32)]);
            tangents.push([-st, 0.0, ct, 1.0]);
        }
    }

    for iv in 0..(nv - 2) {
        for iu in 0..nu {
            let iu_next = (iu + 1) % nu;
            let a = (ring_start + iv * nu + iu) as u32;
            let b = (ring_start + iv * nu + iu_next) as u32;
            let c = (ring_start + (iv + 1) * nu + iu_next) as u32;
            let d = (ring_start + (iv + 1) * nu + iu) as u32;
            indices.push([a, d, c]);
            indices.push([a, c, b]);
        }
    }
    for iu in 0..nu {
        let iu_next = (iu + 1) % nu;
        indices.push([0, (ring_start + iu) as u32, (ring_start + iu_next) as u32]);
        let top_ring = ring_start + (nv - 2) * nu;
        indices.push([1, (top_ring + iu_next) as u32, (top_ring + iu) as u32]);
    }

    let v_count = positions.len();
    SubMesh {
        name: name.to_string(),
        material_id: 0,
        atlas_region: AtlasRegionId::HeadFace,
        physics_role: role,
        layer_id: 0,
        sss_group_id: 1,
        positions,
        normals,
        uvs,
        tangents,
        indices,
        skin_indices: vec![[bone_idx, 0, 0, 0]; v_count],
        skin_weights: vec![[1.0, 0.0, 0.0, 0.0]; v_count],
        pin_weights: vec![1.0; v_count],
        seam_edges: Vec::new(),
        tet_elements: Vec::new(),
    }
}

fn bust_soft_tissue_submesh(bone_idx: u16) -> SubMesh {
    // Two soft-tissue breast lobes with back wall pinned to ribcage, dynamic front/bottom nodes,
    // and tetrahedral volume elements.
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut tangents = Vec::new();
    let mut pin_weights = Vec::new();
    let mut indices = Vec::new();
    let mut tet_elements = Vec::new();

    for side in [-1.0_f32, 1.0_f32] {
        let cx = side * 0.068;
        let cy = 1.33_f32;
        let r = 0.050_f32;
        let depth = 0.064_f32;
        let base_v = positions.len() as u32;

        let torso_z = |x: f32, y: f32| -> f32 {
            let waist = 1.0 - 0.16 * (-((y - 1.18) / 0.10).powi(2)).exp();
            let rx = 0.14 * waist;
            let rz = 0.11 * waist;
            let ratio = (x / rx).clamp(-0.95, 0.95);
            rz * (1.0 - ratio * ratio).sqrt()
        };

        let cz_center = torso_z(cx, cy);

        // 0: interior ribcage tet anchor (pinned, not part of surface triangles)
        positions.push([cx, cy, cz_center - 0.008]);
        normals.push([0.0, 0.0, 1.0]);
        uvs.push([0.26 + side * 0.08, 0.35]);
        tangents.push([1.0, 0.0, 0.0, 1.0]);
        pin_weights.push(1.0);

        // 1..=8: perimeter ring flush on torso surface (pinned)
        let n_ring = 8usize;
        for k in 0..n_ring {
            let ang = 2.0 * std::f32::consts::PI * (k as f32 / n_ring as f32);
            let px = cx + r * ang.cos();
            let py = cy + r * ang.sin();
            let pz = torso_z(px, py) + 0.001;
            positions.push([px, py, pz]);
            normals.push([ang.cos() * 0.5, ang.sin() * 0.5, 0.7]);
            uvs.push([0.26 + side * 0.08 + 0.03 * ang.cos(), 0.35 + 0.03 * ang.sin()]);
            tangents.push([1.0, 0.0, 0.0, 1.0]);
            pin_weights.push(1.0);
        }

        // 9..=16: mid dome ring (soft dynamic, low pin)
        for k in 0..n_ring {
            let ang = 2.0 * std::f32::consts::PI * (k as f32 / n_ring as f32);
            let px = cx + 0.58 * r * ang.cos();
            let py = cy + 0.58 * r * ang.sin();
            let pz = cz_center + 0.65 * depth;
            positions.push([px, py, pz]);
            normals.push([0.4 * ang.cos(), 0.4 * ang.sin(), 0.85]);
            uvs.push([0.26 + side * 0.08 + 0.02 * ang.cos(), 0.35 + 0.02 * ang.sin()]);
            tangents.push([1.0, 0.0, 0.0, 1.0]);
            pin_weights.push(0.15);
        }

        // 17: front apex (free dynamic)
        positions.push([cx, cy, cz_center + depth]);
        normals.push([0.0, 0.0, 1.0]);
        uvs.push([0.26 + side * 0.08, 0.35]);
        tangents.push([1.0, 0.0, 0.0, 1.0]);
        pin_weights.push(0.05);

        // Outward-facing surface triangles + interior tet elements
        for k in 0..n_ring {
            let kn = (k + 1) % n_ring;
            let b0 = base_v + 1 + k as u32;
            let b1 = base_v + 1 + kn as u32;
            let m0 = base_v + 9 + k as u32;
            let m1 = base_v + 9 + kn as u32;
            let apex = base_v + 17;
            let back = base_v;
            // Side wall (ring b -> mid m)
            indices.push([b0, b1, m1]);
            indices.push([b0, m1, m0]);
            // Front cap (mid m -> apex)
            indices.push([m0, m1, apex]);

            // Tetrahedral volume elements filling the breast volume
            tet_elements.push([back, b0, b1, m0]);
            tet_elements.push([back, b1, m1, m0]);
            tet_elements.push([back, m0, m1, apex]);
        }
    }

    let v_count = positions.len();
    SubMesh {
        name: "bust_soft".to_string(),
        material_id: 0,
        atlas_region: AtlasRegionId::BodySkin,
        physics_role: PhysicsRole::SoftTissue,
        layer_id: 0,
        sss_group_id: 1,
        positions,
        normals,
        uvs,
        tangents,
        indices,
        skin_indices: vec![[bone_idx, 0, 0, 0]; v_count],
        skin_weights: vec![[1.0, 0.0, 0.0, 0.0]; v_count],
        pin_weights,
        seam_edges: Vec::new(),
        tet_elements,
    }
}

#[allow(clippy::too_many_arguments)]
fn open_garment_tube(
    name: &str,
    y_min: f32,
    y_max: f32,
    radial_offset: f32,
    nu: usize,
    nv: usize,
    bone_idx: u16,
    role: PhysicsRole,
    layer_id: u8,
    top_pin: f32,
    bot_pin: f32,
) -> SubMesh {
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut tangents = Vec::new();
    let mut pin_weights = Vec::new();
    let mut indices = Vec::new();
    let mut seam_edges = Vec::new();

    let rx = 0.14 + radial_offset;
    let rz = 0.11 + radial_offset;

    for iv in 0..=nv {
        let fv = iv as f32 / nv as f32;
        let y = y_min + fv * (y_max - y_min);
        let waist = if y > 1.05 && y < 1.45 {
            1.0 - 0.16 * (-((y - 1.18) / 0.10).powi(2)).exp()
        } else {
            1.0
        };
        let pin = if iv == nv {
            top_pin
        } else if iv == 0 {
            bot_pin
        } else {
            0.0
        };

        for iu in 0..nu {
            let theta = 2.0 * std::f32::consts::PI * (iu as f32 / nu as f32);
            let x = rx * waist * theta.cos();
            let mut z = rz * waist * theta.sin();
            // Push front bust zone outward cleanly so initial camisole sits outside soft tissue
            if role == PhysicsRole::ClothTop && z > 0.03 && y > 1.24 && y < 1.42 {
                let lobe = (-((x.abs() - 0.068) / 0.065).powi(2)).exp()
                    * (-((y - 1.33) / 0.065).powi(2)).exp();
                z += 0.065 * lobe;
            }
            let nx = theta.cos();
            let nz = theta.sin();
            positions.push([x, y, z]);
            normals.push([nx, 0.0, nz]);
            uvs.push([
                0.08 + 0.84 * (iu as f32 / nu as f32),
                0.08 + 0.84 * fv,
            ]);
            tangents.push([-nz, 0.0, nx, 1.0]);
            pin_weights.push(pin);
        }
    }

    for iv in 0..nv {
        for iu in 0..nu {
            let iu_next = (iu + 1) % nu;
            let a = (iv * nu + iu) as u32;
            let b = (iv * nu + iu_next) as u32;
            let c = ((iv + 1) * nu + iu_next) as u32;
            let d = ((iv + 1) * nu + iu) as u32;
            indices.push([a, d, c]);
            indices.push([a, c, b]);
        }
        // Vertical princess / rise seam along iu = 0 and iu = nu/2
        seam_edges.push([(iv * nu) as u32, ((iv + 1) * nu) as u32]);
        seam_edges.push([
            (iv * nu + nu / 2) as u32,
            ((iv + 1) * nu + nu / 2) as u32,
        ]);
    }

    let v_count = positions.len();
    SubMesh {
        name: name.to_string(),
        material_id: 1,
        atlas_region: if layer_id == 1 {
            AtlasRegionId::Leggings
        } else {
            AtlasRegionId::CamisoleTop
        },
        physics_role: role,
        layer_id,
        sss_group_id: 0,
        positions,
        normals,
        uvs,
        tangents,
        indices,
        skin_indices: vec![[bone_idx, 0, 0, 0]; v_count],
        skin_weights: vec![[1.0, 0.0, 0.0, 0.0]; v_count],
        pin_weights,
        seam_edges,
        tet_elements: Vec::new(),
    }
}

fn shoulder_straps_submesh(bone_idx: u16) -> SubMesh {
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut tangents = Vec::new();
    let mut pin_weights = Vec::new();
    let mut indices = Vec::new();
    let mut seam_edges = Vec::new();

    for side in [-1.0_f32, 1.0_f32] {
        let base = positions.len() as u32;
        let x0 = side * 0.075;
        let n_seg = 8usize;
        for iseg in 0..=n_seg {
            let t = iseg as f32 / n_seg as f32;
            let ang = t * std::f32::consts::PI;
            let y = 1.41 + 0.114 * ang.sin().max(0.0).powf(0.45);
            let z = 0.112 * ang.cos();
            let pin = if iseg == 0 || iseg == n_seg { 0.8 } else { 0.05 };
            for edge_x in [-0.003_f32, 0.003_f32] {
                positions.push([x0 + edge_x, y, z]);
                normals.push([0.0, ang.sin().max(0.2), ang.cos()]);
                uvs.push([0.1 + 0.8 * t, if edge_x < 0.0 { 0.72 } else { 0.78 }]);
                tangents.push([1.0, 0.0, 0.0, 1.0]);
                pin_weights.push(pin);
            }
        }
        for iseg in 0..n_seg {
            let a = base + (iseg * 2) as u32;
            let b = a + 1;
            let c = a + 3;
            let d = a + 2;
            indices.push([a, b, c]);
            indices.push([a, c, d]);
            seam_edges.push([a, d]);
            seam_edges.push([b, c]);
        }
    }

    let v_count = positions.len();
    SubMesh {
        name: "spaghetti_straps".to_string(),
        material_id: 1,
        atlas_region: AtlasRegionId::CamisoleTop,
        physics_role: PhysicsRole::ClothStrap,
        layer_id: 2,
        sss_group_id: 0,
        positions,
        normals,
        uvs,
        tangents,
        indices,
        skin_indices: vec![[bone_idx, 0, 0, 0]; v_count],
        skin_weights: vec![[1.0, 0.0, 0.0, 0.0]; v_count],
        pin_weights,
        seam_edges,
        tet_elements: Vec::new(),
    }
}

fn build_test_character_bundle() -> CharacterBundle {
    let skeleton = SkeletonAsset {
        bones: vec![
            BoneSpec {
                name: "pelvis".into(),
                parent: None,
                rest_local_pos: [0.0, 0.95, 0.0],
                rest_local_rot: [0.0, 0.0, 0.0, 1.0],
                length: 0.16,
                swing_limit_rad: [0.4, 0.4],
                twist_limit_rad: [-0.3, 0.3],
                hinge_axis: None,
                mass_kg: 12.0,
            },
            BoneSpec {
                name: "spine".into(),
                parent: Some(0),
                rest_local_pos: [0.0, 0.16, 0.0],
                rest_local_rot: [0.0, 0.0, 0.0, 1.0],
                length: 0.22,
                swing_limit_rad: [0.5, 0.5],
                twist_limit_rad: [-0.4, 0.4],
                hinge_axis: None,
                mass_kg: 8.0,
            },
            BoneSpec {
                name: "chest".into(),
                parent: Some(1),
                rest_local_pos: [0.0, 0.22, 0.0],
                rest_local_rot: [0.0, 0.0, 0.0, 1.0],
                length: 0.20,
                swing_limit_rad: [0.45, 0.45],
                twist_limit_rad: [-0.4, 0.4],
                hinge_axis: None,
                mass_kg: 10.0,
            },
            BoneSpec {
                name: "head".into(),
                parent: Some(2),
                rest_local_pos: [0.0, 0.20, 0.0],
                rest_local_rot: [0.0, 0.0, 0.0, 1.0],
                length: 0.22,
                swing_limit_rad: [0.6, 0.6],
                twist_limit_rad: [-0.85, 0.85],
                hinge_axis: Some([0.0, 1.0, 0.0]),
                mass_kg: 4.5,
            },
            BoneSpec {
                name: "upper_arm_l".into(),
                parent: Some(2),
                rest_local_pos: [-0.18, 0.14, 0.0],
                rest_local_rot: [0.0, 0.0, 0.0, 1.0],
                length: 0.28,
                swing_limit_rad: [1.2, 1.2],
                twist_limit_rad: [-1.0, 1.0],
                hinge_axis: None,
                mass_kg: 2.2,
            },
            BoneSpec {
                name: "forearm_l".into(),
                parent: Some(4),
                rest_local_pos: [0.0, -0.28, 0.0],
                rest_local_rot: [0.0, 0.0, 0.0, 1.0],
                length: 0.25,
                swing_limit_rad: [0.0, 0.0],
                twist_limit_rad: [-0.02, 2.2],
                hinge_axis: Some([1.0, 0.0, 0.0]),
                mass_kg: 1.4,
            },
            BoneSpec {
                name: "upper_arm_r".into(),
                parent: Some(2),
                rest_local_pos: [0.18, 0.14, 0.0],
                rest_local_rot: [0.0, 0.0, 0.0, 1.0],
                length: 0.28,
                swing_limit_rad: [1.2, 1.2],
                twist_limit_rad: [-1.0, 1.0],
                hinge_axis: None,
                mass_kg: 2.2,
            },
            BoneSpec {
                name: "forearm_r".into(),
                parent: Some(6),
                rest_local_pos: [0.0, -0.28, 0.0],
                rest_local_rot: [0.0, 0.0, 0.0, 1.0],
                length: 0.25,
                swing_limit_rad: [0.0, 0.0],
                twist_limit_rad: [-0.02, 2.2],
                hinge_axis: Some([1.0, 0.0, 0.0]),
                mass_kg: 1.4,
            },
        ],
    };

    let colliders = vec![
        ColliderPrimitive::Ellipsoid {
            bone: 2,
            center: [0.0, 0.0, 0.0],
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            radii: [0.130, 0.18, 0.082],
        },
        ColliderPrimitive::Capsule {
            bone: 3,
            a: [0.0, 0.0, 0.0],
            b: [0.0, 0.18, 0.0],
            radius_a: 0.075,
            radius_b: 0.085,
        },
    ];

    let materials = vec![
        MaterialSpec {
            name: "skin".into(),
            kind: MaterialKind::SkinSss,
            base_color_linear: [0.74, 0.50, 0.40],
            roughness: 0.42,
            metallic: 0.0,
            ior: 1.40,
            transmission: 0.0,
            sss_radius_m: [0.012, 0.004, 0.002],
            sss_weight: 0.85,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.1,
            coat_roughness: 0.3,
            anisotropy: 0.0,
            albedo_tex: None,
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
        MaterialSpec {
            name: "fabric".into(),
            kind: MaterialKind::Cloth,
            base_color_linear: [0.80, 0.79, 0.80],
            roughness: 0.75,
            metallic: 0.0,
            ior: 1.5,
            transmission: 0.0,
            sss_radius_m: [0.0, 0.0, 0.0],
            sss_weight: 0.0,
            sheen: 0.4,
            sheen_roughness: 0.6,
            coat_weight: 0.0,
            coat_roughness: 0.1,
            anisotropy: 0.0,
            albedo_tex: None,
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
        MaterialSpec {
            name: "hair".into(),
            kind: MaterialKind::Hair,
            base_color_linear: [0.62, 0.48, 0.35],
            roughness: 0.35,
            metallic: 0.0,
            ior: 1.55,
            transmission: 0.0,
            sss_radius_m: [0.0, 0.0, 0.0],
            sss_weight: 0.0,
            sheen: 0.0,
            sheen_roughness: 0.5,
            coat_weight: 0.0,
            coat_roughness: 0.1,
            anisotropy: 0.7,
            albedo_tex: None,
            normal_tex: None,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
        },
    ];

    let submeshes = vec![
        closed_cylinder_submesh(
            "torso_skin",
            0.90,
            1.51,
            0.14,
            0.11,
            20,
            10,
            2,
            PhysicsRole::RigidCollider,
            0,
            1.0,
        ),
        closed_ellipsoid_submesh(
            "head_skin",
            [0.0, 1.62, 0.0],
            [0.085, 0.11, 0.095],
            16,
            10,
            3,
            PhysicsRole::RigidCollider,
        ),
        bust_soft_tissue_submesh(2),
        open_garment_tube(
            "leggings",
            0.92,
            1.16,
            0.004,
            20,
            6,
            0,
            PhysicsRole::ClothLeggings,
            1,
            0.25,
            0.25,
        ),
        open_garment_tube(
            "camisole",
            1.10,
            1.41,
            0.009,
            20,
            6,
            2,
            PhysicsRole::ClothTop,
            2,
            0.15,
            0.0,
        ),
        shoulder_straps_submesh(2),
    ];

    // Hair strands: 4 crown braid strands + 12 cascading wavy strands
    let mut strands = Vec::new();
    for b in 0..4 {
        let ang = -0.5 + 0.33 * (b as f32);
        let pts: Vec<[f32; 3]> = (0..5)
            .map(|k| {
                let a = ang + 0.12 * (k as f32);
                [0.088 * a.sin(), 1.63 - 0.01 * (k as f32), -0.098 * a.cos()]
            })
            .collect();
        let n = pts.len();
        strands.push(HairStrand {
            points: pts,
            radii: vec![0.0015; n],
            uvs: vec![[0.5, 0.5]; n],
            pin_weights: vec![1.0; n],
            braid_group: Some(1),
            melanin: 0.14,
            pheomelanin: 0.28,
            roughness: 0.32,
            material_id: 2,
        });
    }

    for i in 0..12 {
        let side_ang = -1.3 + 2.6 * (i as f32 / 11.0);
        let x0 = 0.088 * side_ang.sin();
        let z0 = -0.096 * side_ang.cos();
        let y0 = 1.64_f32;
        let mut pts = Vec::new();
        let mut pins = Vec::new();
        let m = 8usize;
        for k in 0..m {
            let t = k as f32 / (m - 1) as f32;
            let wave = 0.008 * (t * 8.0).sin();
            let rad_out = 1.0 + 0.7 * t;
            pts.push([
                x0 * rad_out + wave,
                y0 - 0.34 * t,
                z0 * rad_out - 0.03 * t,
            ]);
            pins.push(if k == 0 { 1.0 } else { 0.0 });
        }
        strands.push(HairStrand {
            points: pts,
            radii: vec![0.0012; m],
            uvs: vec![[0.5, 0.5]; m],
            pin_weights: pins,
            braid_group: None,
            melanin: 0.14,
            pheomelanin: 0.28,
            roughness: 0.32,
            material_id: 2,
        });
    }

    let q_id = [0.0, 0.0, 0.0, 1.0];
    let rot_y = |deg: f64| -> [f64; 4] {
        quat_to_xyzw(quat_from_axis_angle(Vec3::Y, deg * PI / 180.0))
    };
    let rot_z = |deg: f64| -> [f64; 4] {
        quat_to_xyzw(quat_from_axis_angle(Vec3::Z, deg * PI / 180.0))
    };

    let panels = vec![
        PanelSpec {
            panel_index: 0,
            viewport_px: [0, 0, 8192, 18432],
            camera: CameraSpec {
                eye: [0.0, 0.95, 5.2],
                target: [0.0, 0.95, 0.0],
                up: [0.0, 1.0, 0.0],
                fov_y_deg: 18.0,
                near: 0.1,
                far: 20.0,
            },
            pose: PoseSpec {
                name: "front".into(),
                root_pos: [0.0, 0.0, 0.0],
                root_rot: q_id,
                bone_targets: vec![
                    BonePoseTarget {
                        bone_index: 4,
                        local_rot: rot_z(-25.0),
                        local_pos_offset: [0.0; 3],
                    },
                    BonePoseTarget {
                        bone_index: 6,
                        local_rot: rot_z(25.0),
                        local_pos_offset: [0.0; 3],
                    },
                ],
            },
            light_scale: [1.0, 1.0, 1.0],
            hair_drape_target: HairDrapeMode::ForwardOverClavicles,
        },
        PanelSpec {
            panel_index: 1,
            viewport_px: [8192, 0, 8192, 18432],
            camera: CameraSpec {
                eye: [0.0, 0.95, 5.2],
                target: [0.0, 0.95, 0.0],
                up: [0.0, 1.0, 0.0],
                fov_y_deg: 18.0,
                near: 0.1,
                far: 20.0,
            },
            pose: PoseSpec {
                name: "left_profile".into(),
                root_pos: [0.0, 0.0, 0.0],
                root_rot: rot_y(-90.0),
                bone_targets: vec![],
            },
            light_scale: [1.0, 1.0, 1.0],
            hair_drape_target: HairDrapeMode::LeftProfileSweep,
        },
        PanelSpec {
            panel_index: 2,
            viewport_px: [16384, 0, 8192, 18432],
            camera: CameraSpec {
                eye: [0.0, 0.95, 5.2],
                target: [0.0, 0.95, 0.0],
                up: [0.0, 1.0, 0.0],
                fov_y_deg: 18.0,
                near: 0.1,
                far: 20.0,
            },
            pose: PoseSpec {
                name: "back".into(),
                root_pos: [0.0, 0.0, 0.0],
                root_rot: rot_y(180.0),
                bone_targets: vec![
                    BonePoseTarget {
                        bone_index: 4,
                        local_rot: rot_z(-25.0),
                        local_pos_offset: [0.0; 3],
                    },
                    BonePoseTarget {
                        bone_index: 6,
                        local_rot: rot_z(25.0),
                        local_pos_offset: [0.0; 3],
                    },
                ],
            },
            light_scale: [1.0, 1.0, 1.0],
            hair_drape_target: HairDrapeMode::BehindShoulders,
        },
        PanelSpec {
            panel_index: 3,
            viewport_px: [24576, 0, 8192, 18432],
            camera: CameraSpec {
                eye: [0.0, 0.95, 5.2],
                target: [0.0, 0.95, 0.0],
                up: [0.0, 1.0, 0.0],
                fov_y_deg: 18.0,
                near: 0.1,
                far: 20.0,
            },
            pose: PoseSpec {
                name: "three_quarter".into(),
                root_pos: [0.0, 0.0, 0.0],
                root_rot: rot_y(-38.0),
                bone_targets: vec![BonePoseTarget {
                    bone_index: 3,
                    local_rot: rot_y(-12.0),
                    local_pos_offset: [0.0; 3],
                }],
            },
            light_scale: [1.0, 1.0, 1.0],
            hair_drape_target: HairDrapeMode::ThreeQuarterSweep,
        },
    ];

    CharacterBundle {
        schema_version: BSCHAR_SCHEMA,
        name: "test_character".into(),
        skeleton,
        colliders,
        submeshes,
        hair: HairStrandSet { strands },
        materials,
        textures: Vec::new(),
        turnaround: TurnaroundRig {
            panels,
            lighting: StudioLightingSpec {
                area_lights: vec![AreaLightSpec {
                    name: "key".into(),
                    center: [-1.5, 2.1, 2.4],
                    u_axis: [1.0, 0.0, 0.0],
                    v_axis: [0.0, 1.0, 0.0],
                    half_extents: [0.9, 1.2],
                    color_linear: [1.0, 0.98, 0.96],
                    intensity: 3.0,
                }],
                ..StudioLightingSpec::default()
            },
        },
        settled_panels: Vec::new(),
    }
}

#[test]
fn turnaround_zero_interpenetration_joint_limits_energy_and_determinism() {
    let mut bundle_a = build_test_character_bundle();
    let mut bundle_b = bundle_a.clone();
    let cfg = SoftBodyConfig {
        steps: 90,
        dt: 1.0 / 60.0,
        ..SoftBodyConfig::default()
    };

    let report_a = simulate_bundle(&mut bundle_a, &cfg).expect("simulate_bundle A failed");
    let report_b = simulate_bundle(&mut bundle_b, &cfg).expect("simulate_bundle B failed");

    // Bit-identical deterministic replay
    assert_eq!(report_a.deterministic_hash, report_b.deterministic_hash);
    assert_eq!(bundle_a.to_bytes().unwrap(), bundle_b.to_bytes().unwrap());

    assert_eq!(bundle_a.settled_panels.len(), 4);
    assert_eq!(report_a.max_cloth_skin_penetration_m, 0.0);
    assert_eq!(report_a.max_hair_skin_penetration_m, 0.0);
    assert_eq!(report_a.max_cloth_layer_inversion_m, 0.0);
    assert!(
        report_a.max_joint_limit_violation_rad <= 1e-6,
        "joint limit violation {} > 1e-6",
        report_a.max_joint_limit_violation_rad
    );
    assert!(
        report_a.max_vertex_speed < 1e-3,
        "max_vertex_speed {} >= 1e-3",
        report_a.max_vertex_speed
    );
    assert!(report_a.kinetic_energy_initial > 0.0);
    assert!(
        report_a.kinetic_energy_final < report_a.kinetic_energy_initial,
        "KE did not decay: init={} final={}",
        report_a.kinetic_energy_initial,
        report_a.kinetic_energy_final
    );

    // Independent verification against deformed triangles & bone poses in settled_panels
    for snap in &bundle_a.settled_panels {
        let bone_poses: Vec<(Vec3, Quat)> = snap
            .bone_world_poses
            .iter()
            .map(|&(p, r)| (Vec3::new(p[0], p[1], p[2]), quat_from_xyzw(r)))
            .collect();
        let viol = compute_max_joint_limit_violation(&bundle_a.skeleton, &bone_poses);
        assert!(viol <= 1e-6, "panel {} joint viol {viol}", snap.panel_index);

        let skin_parts: Vec<(Vec<Vec3>, &[[u32; 3]])> = bundle_a
            .submeshes
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                matches!(
                    s.physics_role,
                    PhysicsRole::RigidCollider | PhysicsRole::SoftTissue
                )
            })
            .map(|(si, s)| {
                let pts: Vec<Vec3> = snap.submesh_positions[si]
                    .iter()
                    .map(|&p| v3_from_f32(p))
                    .collect();
                (pts, s.indices.as_slice())
            })
            .collect();
        let skin_refs: Vec<(&[Vec3], &[[u32; 3]])> = skin_parts
            .iter()
            .map(|(p, t)| (p.as_slice(), *t))
            .collect();
        let skin_mesh = TriColliderMesh::from_parts(skin_refs, 0.02);

        for (si, sub) in bundle_a.submeshes.iter().enumerate() {
            // Tangents orthonormal and finite
            for (vi, &t) in snap.submesh_tangents[si].iter().enumerate() {
                assert!(t.iter().all(|v| v.is_finite()));
                assert!((t[3].abs() - 1.0).abs() < 1e-5);
                let n = v3_from_f32(snap.submesh_normals[si][vi]);
                let tv = Vec3::new(f64::from(t[0]), f64::from(t[1]), f64::from(t[2]));
                assert!((tv.norm() - 1.0).abs() < 1e-4);
                assert!(n.dot(tv).abs() < 1e-3);
            }

            if matches!(
                sub.physics_role,
                PhysicsRole::ClothTop | PhysicsRole::ClothStrap | PhysicsRole::ClothLeggings
            ) {
                let pts: Vec<Vec3> = snap.submesh_positions[si]
                    .iter()
                    .map(|&p| v3_from_f32(p))
                    .collect();
                let mut edges = Vec::new();
                for &[a, b, c] in &sub.indices {
                    edges.push([a, b]);
                    edges.push([b, c]);
                    edges.push([c, a]);
                }
                let pen = measure_mesh_penetration(
                    &pts,
                    &sub.pin_weights,
                    &edges,
                    &skin_mesh,
                    false,
                    0.05,
                );
                assert_eq!(pen, 0.0, "panel {} submesh {} pen={pen}", snap.panel_index, sub.name);
            }
        }
    }
}

#[test]
fn joint_limits_enforce_hinge_and_cone_against_excessive_targets() {
    let mut bundle = build_test_character_bundle();
    // Drive forearm_l (hinge [1,0,0], twist [-0.02, 2.2]) past -0.9 rad hyperextension
    // and upper_arm_r (swing [1.2, 1.2]) past 1.8 rad!
    bundle.turnaround.panels.truncate(1);
    bundle.turnaround.panels[0].pose.bone_targets = vec![
        BonePoseTarget {
            bone_index: 5,
            local_rot: quat_to_xyzw(quat_from_axis_angle(Vec3::X, -0.9)),
            local_pos_offset: [0.0; 3],
        },
        BonePoseTarget {
            bone_index: 6,
            local_rot: quat_to_xyzw(quat_from_axis_angle(Vec3::Z, 1.8)),
            local_pos_offset: [0.0; 3],
        },
    ];
    let cfg = SoftBodyConfig {
        steps: 60,
        ..SoftBodyConfig::default()
    };
    let report = simulate_bundle(&mut bundle, &cfg).unwrap();
    assert!(
        report.max_joint_limit_violation_rad <= 1e-6,
        "exceeded joint limit: {}",
        report.max_joint_limit_violation_rad
    );
}

#[test]
fn gravity_and_stiffness_ablation_produce_measurable_physical_differences() {
    let base = build_test_character_bundle();

    // 1. Gravity ON vs Gravity OFF
    let mut b_grav = base.clone();
    b_grav.turnaround.panels.truncate(1);
    let mut b_zerog = b_grav.clone();

    let cfg_grav = SoftBodyConfig {
        steps: 90,
        gravity: [0.0, -9.81, 0.0],
        ..SoftBodyConfig::default()
    };
    let cfg_zerog = SoftBodyConfig {
        steps: 90,
        gravity: [0.0, 0.0, 0.0],
        ..SoftBodyConfig::default()
    };

    simulate_bundle(&mut b_grav, &cfg_grav).unwrap();
    simulate_bundle(&mut b_zerog, &cfg_zerog).unwrap();

    // Soft-tissue bust apex (submesh 2, free front vertices) should sag downward (-Y) under gravity
    let bust_grav_y: f64 = b_grav.settled_panels[0].submesh_positions[2]
        .iter()
        .enumerate()
        .filter(|(vi, _)| base.submeshes[2].pin_weights[*vi] < 0.2)
        .map(|(_, p)| f64::from(p[1]))
        .sum();
    let bust_zerog_y: f64 = b_zerog.settled_panels[0].submesh_positions[2]
        .iter()
        .enumerate()
        .filter(|(vi, _)| base.submeshes[2].pin_weights[*vi] < 0.2)
        .map(|(_, p)| f64::from(p[1]))
        .sum();
    assert!(
        bust_grav_y < bust_zerog_y - 1e-3,
        "soft tissue did not sag under gravity: grav_y_sum={bust_grav_y}, zerog_y_sum={bust_zerog_y}"
    );

    // Hair free tips (strand 4..15, last point) should droop lower under gravity than zero-g
    let hair_grav_y: f64 = b_grav.settled_panels[0].strand_points[4..]
        .iter()
        .map(|s| f64::from(s.last().unwrap()[1]))
        .sum();
    let hair_zerog_y: f64 = b_zerog.settled_panels[0].strand_points[4..]
        .iter()
        .map(|s| f64::from(s.last().unwrap()[1]))
        .sum();
    assert!(
        hair_grav_y < hair_zerog_y - 1e-3,
        "hair did not sag under gravity: grav={hair_grav_y} zerog={hair_zerog_y}"
    );

    // 2. Stiff vs soft compliance ablation
    let mut b_stiff = base.clone();
    b_stiff.turnaround.panels.truncate(1);
    let mut b_soft = b_stiff.clone();

    let cfg_stiff = SoftBodyConfig {
        steps: 90,
        tissue_stretch_compliance: 1e-6,
        tissue_volume_compliance: 1e-7,
        cloth_stretch_compliance: 1e-7,
        ..SoftBodyConfig::default()
    };
    let cfg_soft = SoftBodyConfig {
        steps: 90,
        tissue_stretch_compliance: 5e-3,
        tissue_volume_compliance: 5e-4,
        cloth_stretch_compliance: 2e-3,
        ..SoftBodyConfig::default()
    };
    simulate_bundle(&mut b_stiff, &cfg_stiff).unwrap();
    simulate_bundle(&mut b_soft, &cfg_soft).unwrap();

    let bust_stiff_y: f64 = b_stiff.settled_panels[0].submesh_positions[2]
        .iter()
        .enumerate()
        .filter(|(vi, _)| base.submeshes[2].pin_weights[*vi] < 0.2)
        .map(|(_, p)| f64::from(p[1]))
        .sum();
    let bust_soft_y: f64 = b_soft.settled_panels[0].submesh_positions[2]
        .iter()
        .enumerate()
        .filter(|(vi, _)| base.submeshes[2].pin_weights[*vi] < 0.2)
        .map(|(_, p)| f64::from(p[1]))
        .sum();
    assert!(
        bust_soft_y < bust_stiff_y - 5e-4,
        "softer tissue did not sag more than stiffer tissue: soft={bust_soft_y} stiff={bust_stiff_y}"
    );
}

#[test]
fn hair_drape_modes_and_braid_anchor_behave_distinctly() {
    let mut base = build_test_character_bundle();
    // Compare ForwardOverClavicles vs BehindShoulders with identical identity pose
    base.turnaround.panels.truncate(2);
    base.turnaround.panels[1].panel_index = 1;
    base.turnaround.panels[1].pose = base.turnaround.panels[0].pose.clone();
    base.turnaround.panels[0].hair_drape_target = HairDrapeMode::ForwardOverClavicles;
    base.turnaround.panels[1].hair_drape_target = HairDrapeMode::BehindShoulders;

    let cfg = SoftBodyConfig {
        steps: 80,
        ..SoftBodyConfig::default()
    };
    simulate_bundle(&mut base, &cfg).unwrap();

    // Crown braid (strands 0..4) stays pinned identically at occiput
    for bi in 0..4 {
        assert_eq!(
            base.settled_panels[0].strand_points[bi],
            base.settled_panels[1].strand_points[bi]
        );
    }

    // Side/temple strands (strands 4..16) route further +Z under ForwardOverClavicles than BehindShoulders
    let z_fwd: f64 = base.settled_panels[0].strand_points[4..]
        .iter()
        .map(|s| f64::from(s.last().unwrap()[2]))
        .sum();
    let z_back: f64 = base.settled_panels[1].strand_points[4..]
        .iter()
        .map(|s| f64::from(s.last().unwrap()[2]))
        .sum();
    assert!(
        z_fwd > z_back + 0.01,
        "ForwardOverClavicles z_sum={z_fwd} should be > BehindShoulders z_sum={z_back}"
    );
}

#[test]
fn soft_body_sim_cli_end_to_end_and_json_report() {
    let exe = env!("CARGO_BIN_EXE_soft_body_sim");
    let mut tmp = std::env::temp_dir();
    tmp.push(format!("soft_body_cli_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();

    let in_path: PathBuf = tmp.join("in.bschar");
    let out_path: PathBuf = tmp.join("out.bschar");
    let report_path: PathBuf = tmp.join("report.json");

    let mut bundle = build_test_character_bundle();
    bundle.turnaround.panels.truncate(2);
    bundle.save(&in_path).unwrap();

    let status = Command::new(exe)
        .args([
            "--in",
            in_path.to_str().unwrap(),
            "--out",
            out_path.to_str().unwrap(),
            "--steps",
            "60",
            "--dt",
            "0.0166666667",
            "--report",
            report_path.to_str().unwrap(),
        ])
        .status()
        .expect("failed to launch soft_body_sim");
    assert!(status.success(), "soft_body_sim exited with {status}");

    let settled = CharacterBundle::load(&out_path).unwrap();
    assert_eq!(settled.settled_panels.len(), 2);

    let json = fs::read_to_string(&report_path).unwrap();
    for key in [
        "\"max_cloth_skin_penetration_m\"",
        "\"max_hair_skin_penetration_m\"",
        "\"max_cloth_layer_inversion_m\"",
        "\"max_joint_limit_violation_rad\"",
        "\"max_vertex_speed\"",
        "\"kinetic_energy_initial\"",
        "\"kinetic_energy_final\"",
        "\"deterministic_hash\"",
        "\"per_panel\"",
    ] {
        assert!(json.contains(key), "JSON report missing {key}:\n{json}");
    }

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn soft_tissue_filters_overlapping_internal_colliders_and_preserves_positive_volume() {
    let mut bundle = build_test_character_bundle();
    bundle.turnaround.panels.truncate(1);
    // Inject internal bust-volume ellipsoids sitting inside the SoftTissue breast lobes
    for side in [-1.0_f64, 1.0_f64] {
        bundle.colliders.push(ColliderPrimitive::Ellipsoid {
            bone: 2,
            center: [side * 0.068, 0.0, 0.125],
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            radii: [0.055, 0.055, 0.055],
        });
    }

    let cfg = SoftBodyConfig::default();
    let report = simulate_bundle(&mut bundle, &cfg).unwrap();
    assert_eq!(report.max_cloth_skin_penetration_m, 0.0);
    assert_eq!(report.max_hair_skin_penetration_m, 0.0);
    assert_eq!(report.max_cloth_layer_inversion_m, 0.0);
    assert!(report.max_joint_limit_violation_rad <= 1e-6);
    assert!(
        report.max_vertex_speed < 1e-3,
        "max_vertex_speed {} >= 1e-3",
        report.max_vertex_speed
    );

    let tissue_idx = bundle
        .submeshes
        .iter()
        .position(|s| s.physics_role == PhysicsRole::SoftTissue)
        .expect("SoftTissue submesh");
    let rest_pos = &bundle.submeshes[tissue_idx].positions;
    let settled_pos = &bundle.settled_panels[0].submesh_positions[tissue_idx];
    let mut max_disp = 0.0_f64;
    for (r, s) in rest_pos.iter().zip(settled_pos.iter()) {
        let dx = f64::from(s[0] - r[0]);
        let dy = f64::from(r[1] - s[1]);
        let dz = f64::from(s[2] - r[2]);
        max_disp = max_disp.max((dx * dx + dy * dy + dz * dz).sqrt());
    }
    assert!(
        max_disp <= 0.0185,
        "SoftTissue blew out {max_disp} m against internal collider (expected <= 0.0185 m)"
    );

    let signed_vol = |pts: &[[f32; 3]], tet: [u32; 4]| -> f64 {
        let p = |k: usize| {
            let v = pts[tet[k] as usize];
            Vec3::new(f64::from(v[0]), f64::from(v[1]), f64::from(v[2]))
        };
        let p0 = p(0);
        (p(1) - p0).dot((p(2) - p0).cross(p(3) - p0)) / 6.0
    };
    for &tet in &bundle.submeshes[tissue_idx].tet_elements {
        let v_rest = signed_vol(rest_pos, tet);
        let v_set = signed_vol(settled_pos, tet);
        assert!(
            v_rest.signum() * v_set > 0.0,
            "inverted SoftTissue tet: rest_vol={v_rest} settled_vol={v_set}"
        );
    }
}

#[test]
fn correction_ablation_measures_pure_xpbd_vs_artificial_corrections() {
    use soft_body::CorrectionAblationConfig;

    let base = build_test_character_bundle();

    let run_mode = |label: &str, cfg: &SoftBodyConfig| -> soft_body::PhysicsReport {
        let mut b = base.clone();
        let r = simulate_bundle(&mut b, cfg).expect(label);
        eprintln!(
            "ABLATION [{label}]: cloth_pen={:.6e} m, hair_pen={:.6e} m, layer_inv={:.6e} m, \
             joint_viol={:.6e} rad, max_speed={:.6e} m/s, ke_init={:.6e} J, ke_final={:.6e} J",
            r.max_cloth_skin_penetration_m,
            r.max_hair_skin_penetration_m,
            r.max_cloth_layer_inversion_m,
            r.max_joint_limit_violation_rad,
            r.max_vertex_speed,
            r.kinetic_energy_initial,
            r.kinetic_energy_final,
        );
        r
    };

    // 1. Baseline: all three artificial corrections enabled
    let cfg_corrected = SoftBodyConfig {
        steps: 90,
        ..SoftBodyConfig::default()
    };
    let r_corr = run_mode("all_corrected", &cfg_corrected);

    // 2. Without (a) final-25% velocity damping ramp (0.0001)
    let cfg_no_ramp = SoftBodyConfig {
        steps: 90,
        correction_ablation: CorrectionAblationConfig {
            enable_final_damping_ramp: false,
            ..CorrectionAblationConfig::all_enabled()
        },
        ..SoftBodyConfig::default()
    };
    let r_no_ramp = run_mode("no_final_damping_ramp", &cfg_no_ramp);

    // 3. Without (b) 4.5 cm post-sim collision projection pass
    let cfg_no_proj = SoftBodyConfig {
        steps: 90,
        correction_ablation: CorrectionAblationConfig {
            enable_post_sim_projection: false,
            ..CorrectionAblationConfig::all_enabled()
        },
        ..SoftBodyConfig::default()
    };
    let r_no_proj = run_mode("no_post_sim_projection", &cfg_no_proj);

    // 4. Without (c) final-pass joint clamp
    let cfg_no_jclamp = SoftBodyConfig {
        steps: 90,
        correction_ablation: CorrectionAblationConfig {
            enable_final_joint_clamp: false,
            ..CorrectionAblationConfig::all_enabled()
        },
        ..SoftBodyConfig::default()
    };
    let r_no_jclamp = run_mode("no_final_joint_clamp", &cfg_no_jclamp);

    // 5. Pure constitutive XPBD (all 3 artificial corrections OFF, baseline substeps/iters)
    let cfg_pure = SoftBodyConfig {
        steps: 90,
        correction_ablation: CorrectionAblationConfig::pure_xpbd(),
        ..SoftBodyConfig::default()
    };
    let r_pure = run_mode("pure_xpbd_baseline_iters", &cfg_pure);

    // 6. Improved constitutive XPBD (all 3 artificial corrections OFF, higher substeps & XPBD iters)
    let cfg_pure_improved = SoftBodyConfig {
        steps: 90,
        substeps: 8,
        xpbd_constraint_iters: 6,
        joint_xpbd_iters: 16,
        velocity_damping: 0.45,
        correction_ablation: CorrectionAblationConfig::pure_xpbd(),
        ..SoftBodyConfig::default()
    };
    let r_pure_imp = run_mode("pure_xpbd_improved_substeps_iters", &cfg_pure_improved);

    // Transient active-drape probe (steps=12, mid-motion before equilibrium) to expose
    // instantaneous reliance on post-sim projection and final damping ramp.
    let cfg_trans_corr = SoftBodyConfig {
        steps: 12,
        ..SoftBodyConfig::default()
    };
    let cfg_trans_pure = SoftBodyConfig {
        steps: 12,
        correction_ablation: CorrectionAblationConfig::pure_xpbd(),
        ..SoftBodyConfig::default()
    };
    let cfg_trans_imp = SoftBodyConfig {
        steps: 12,
        substeps: 8,
        xpbd_constraint_iters: 6,
        joint_xpbd_iters: 16,
        correction_ablation: CorrectionAblationConfig::pure_xpbd(),
        ..SoftBodyConfig::default()
    };
    let _r_t_corr = run_mode("transient_12step_all_corrected", &cfg_trans_corr);
    let _r_t_pure = run_mode("transient_12step_pure_xpbd", &cfg_trans_pure);
    let _r_t_imp = run_mode("transient_12step_pure_xpbd_improved", &cfg_trans_imp);

    // Stress test joint limits WITHOUT final clamp (baseline 4 iters vs improved 16 iters)
    let run_excessive_joint = |label: &str, iters: usize, clamp: bool| -> f64 {
        let mut b = base.clone();
        b.turnaround.panels.truncate(1);
        b.turnaround.panels[0].pose.bone_targets = vec![
            BonePoseTarget {
                bone_index: 5,
                local_rot: quat_to_xyzw(quat_from_axis_angle(Vec3::X, -0.9)),
                local_pos_offset: [0.0; 3],
            },
            BonePoseTarget {
                bone_index: 6,
                local_rot: quat_to_xyzw(quat_from_axis_angle(Vec3::Z, 1.8)),
                local_pos_offset: [0.0; 3],
            },
        ];
        let c = SoftBodyConfig {
            steps: 60,
            joint_xpbd_iters: iters,
            correction_ablation: CorrectionAblationConfig {
                enable_final_joint_clamp: clamp,
                ..CorrectionAblationConfig::all_enabled()
            },
            ..SoftBodyConfig::default()
        };
        let rep = simulate_bundle(&mut b, &c).expect(label);
        eprintln!(
            "JOINT_STRESS [{label}]: joint_viol={:.6e} rad",
            rep.max_joint_limit_violation_rad
        );
        rep.max_joint_limit_violation_rad
    };
    let jv_clamp = run_excessive_joint("with_final_clamp_4it", 4, true);
    let jv_noclamp_4 = run_excessive_joint("no_final_clamp_4it", 4, false);
    let jv_noclamp_16 = run_excessive_joint("no_final_clamp_16it", 16, false);

    // Honest physical assertions:
    assert_eq!(r_corr.max_cloth_skin_penetration_m, 0.0);
    assert!(r_corr.max_vertex_speed < 1e-3);
    assert!(r_no_ramp.max_vertex_speed >= r_corr.max_vertex_speed);
    assert!(r_pure.kinetic_energy_final < r_pure.kinetic_energy_initial);
    // Improved pure XPBD reduces penetration and joint violation without artificial clamps
    assert!(
        r_pure_imp.max_cloth_skin_penetration_m <= r_pure.max_cloth_skin_penetration_m + 1e-6,
        "improved XPBD cloth pen {:.6e} > baseline pure XPBD {:.6e}",
        r_pure_imp.max_cloth_skin_penetration_m,
        r_pure.max_cloth_skin_penetration_m
    );
    assert!(
        r_pure_imp.max_joint_limit_violation_rad <= r_pure.max_joint_limit_violation_rad + 1e-9,
        "improved XPBD joint viol {:.6e} > baseline pure XPBD {:.6e}",
        r_pure_imp.max_joint_limit_violation_rad,
        r_pure.max_joint_limit_violation_rad
    );
    assert!(jv_clamp <= 1e-6);
    assert!(
        jv_noclamp_16 <= jv_noclamp_4 + 1e-9,
        "16 inertia-weighted XPBD iters ({jv_noclamp_16:.3e}) did not improve over 4 iters ({jv_noclamp_4:.3e})"
    );
    let _ = r_no_proj;
    let _ = r_no_jclamp;
}

#[test]
fn pure_xpbd_profile_runtime_and_accuracy_benchmark() {
    use std::time::Instant;

    let base = build_test_character_bundle();

    // 1. 4-panel turnaround (steps=90): default corrected vs pure-XPBD profile
    let cfg_def = SoftBodyConfig {
        steps: 90,
        ..SoftBodyConfig::default()
    };
    let cfg_xpbd = SoftBodyConfig {
        steps: 90,
        ..SoftBodyConfig::pure_xpbd_profile()
    };

    let t0 = Instant::now();
    let mut b_def = base.clone();
    let r_def = simulate_bundle(&mut b_def, &cfg_def).expect("default turnaround");
    let dt_def = t0.elapsed().as_secs_f64();

    let t1 = Instant::now();
    let mut b_xpbd = base.clone();
    let r_xpbd = simulate_bundle(&mut b_xpbd, &cfg_xpbd).expect("pure-XPBD turnaround");
    let dt_xpbd = t1.elapsed().as_secs_f64();

    // 2. Joint-limit hyperextension stress (1 panel, steps=60)
    let run_j = |c: &SoftBodyConfig| -> (f64, f64) {
        let mut b = base.clone();
        b.turnaround.panels.truncate(1);
        b.turnaround.panels[0].pose.bone_targets = vec![
            BonePoseTarget {
                bone_index: 5,
                local_rot: quat_to_xyzw(quat_from_axis_angle(Vec3::X, -0.9)),
                local_pos_offset: [0.0; 3],
            },
            BonePoseTarget {
                bone_index: 6,
                local_rot: quat_to_xyzw(quat_from_axis_angle(Vec3::Z, 1.8)),
                local_pos_offset: [0.0; 3],
            },
        ];
        let t = Instant::now();
        let rep = simulate_bundle(&mut b, c).expect("joint stress");
        (t.elapsed().as_secs_f64(), rep.max_joint_limit_violation_rad)
    };
    let (dt_j_def, jv_def) = run_j(&SoftBodyConfig { steps: 60, ..SoftBodyConfig::default() });
    let (dt_j_xpbd, jv_xpbd) = run_j(&SoftBodyConfig { steps: 60, ..SoftBodyConfig::pure_xpbd_profile() });

    // 3. Soft-tissue internal collider (1 panel, steps=120)
    let run_t = |c: &SoftBodyConfig| -> (f64, soft_body::PhysicsReport) {
        let mut b = base.clone();
        b.turnaround.panels.truncate(1);
        for side in [-1.0_f64, 1.0_f64] {
            b.colliders.push(ColliderPrimitive::Ellipsoid {
                bone: 2,
                center: [side * 0.068, 0.0, 0.125],
                axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                radii: [0.055, 0.055, 0.055],
            });
        }
        let t = Instant::now();
        let rep = simulate_bundle(&mut b, c).expect("soft tissue collider");
        (t.elapsed().as_secs_f64(), rep)
    };
    let (dt_t_def, r_t_def) = run_t(&SoftBodyConfig::default());
    let (dt_t_xpbd, r_t_xpbd) = run_t(&SoftBodyConfig::pure_xpbd_profile());

    eprintln!(
        "SOFT_BODY_BENCH TURNAROUND(90steps,4panels): default={dt_def:.3}s [cpen={:.2e} hpen={:.2e} linv={:.2e} jv={:.2e} vmax={:.2e}] | pure_xpbd={dt_xpbd:.3}s ({:.2}x) [cpen={:.2e} hpen={:.2e} linv={:.2e} jv={:.2e} vmax={:.2e}]",
        r_def.max_cloth_skin_penetration_m,
        r_def.max_hair_skin_penetration_m,
        r_def.max_cloth_layer_inversion_m,
        r_def.max_joint_limit_violation_rad,
        r_def.max_vertex_speed,
        dt_xpbd / dt_def.max(1e-6),
        r_xpbd.max_cloth_skin_penetration_m,
        r_xpbd.max_hair_skin_penetration_m,
        r_xpbd.max_cloth_layer_inversion_m,
        r_xpbd.max_joint_limit_violation_rad,
        r_xpbd.max_vertex_speed,
    );
    eprintln!(
        "SOFT_BODY_BENCH JOINT_STRESS(60steps,1panel): default={dt_j_def:.3}s jv={jv_def:.3e} | pure_xpbd={dt_j_xpbd:.3}s ({:.2}x) jv={jv_xpbd:.3e}",
        dt_j_xpbd / dt_j_def.max(1e-6)
    );
    eprintln!(
        "SOFT_BODY_BENCH SOFT_TISSUE(120steps,1panel): default={dt_t_def:.3}s [cpen={:.2e} vmax={:.2e}] | pure_xpbd={dt_t_xpbd:.3}s ({:.2}x) [cpen={:.2e} vmax={:.2e}]",
        r_t_def.max_cloth_skin_penetration_m,
        r_t_def.max_vertex_speed,
        dt_t_xpbd / dt_t_def.max(1e-6),
        r_t_xpbd.max_cloth_skin_penetration_m,
        r_t_xpbd.max_vertex_speed,
    );

    assert_eq!(r_xpbd.max_cloth_skin_penetration_m, 0.0);
    assert_eq!(r_xpbd.max_hair_skin_penetration_m, 0.0);
    assert_eq!(r_xpbd.max_cloth_layer_inversion_m, 0.0);
    assert!(r_xpbd.max_joint_limit_violation_rad <= 1e-6);
    assert!(r_xpbd.max_vertex_speed < 1e-3);
    assert!(r_xpbd.kinetic_energy_final < r_xpbd.kinetic_energy_initial);
    assert_eq!(r_t_xpbd.max_cloth_skin_penetration_m, 0.0);
    assert!(r_t_xpbd.max_vertex_speed < 1e-3);
}

#[test]
fn adversarial_nan_inf_zero_mass_and_bad_config_rejected() {
    use soft_body::multibody::ArticulatedSkeleton;
    use soft_body::{simulate_panel, SoftBodyError};

    let base = build_test_character_bundle();

    // 1. NaN dt / negative stiffness rejected by config.validate()
    let bad_cfg = SoftBodyConfig {
        dt: f64::NAN,
        ..SoftBodyConfig::default()
    };
    assert!(matches!(
        simulate_bundle(&mut base.clone(), &bad_cfg),
        Err(SoftBodyError::InvalidConfig(_))
    ));
    let neg_cfg = SoftBodyConfig {
        cloth_pin_stiffness: -1.0,
        ..SoftBodyConfig::default()
    };
    assert!(matches!(
        simulate_panel(&base, &base.turnaround.panels[0], &neg_cfg),
        Err(SoftBodyError::InvalidConfig(_))
    ));

    // 2. NaN / non-positive bone mass rejected by ArticulatedSkeleton::new (never silently clamped to 0.1)
    let mut nan_mass_skel = base.skeleton.clone();
    nan_mass_skel.bones[0].mass_kg = f64::NAN;
    assert!(matches!(
        ArticulatedSkeleton::new(&nan_mass_skel, &base.turnaround.panels[0].pose, Vec3::ZERO),
        Err(SoftBodyError::InvalidConfig(_))
    ));
    let mut zero_mass_skel = base.skeleton.clone();
    zero_mass_skel.bones[0].mass_kg = 0.0;
    assert!(matches!(
        ArticulatedSkeleton::new(&zero_mass_skel, &base.turnaround.panels[0].pose, Vec3::ZERO),
        Err(SoftBodyError::InvalidConfig(_))
    ));

    // 3. step_with_options rejects non-finite dt / kp
    let mut mb = ArticulatedSkeleton::new(
        &base.skeleton,
        &base.turnaround.panels[0].pose,
        Vec3::new(0.0, -9.81, 0.0),
    )
    .unwrap();
    assert!(matches!(
        mb.step_with_options(f64::NAN, 100.0, 20.0, 0.9, 4, true),
        Err(SoftBodyError::InvalidConfig(_))
    ));
    assert!(matches!(
        mb.step_with_options(0.0, 100.0, 20.0, 0.9, 4, true),
        Err(SoftBodyError::InvalidConfig(_))
    ));

    // 4. Direct simulate_panel rejects NaN submesh vertex positions (bundle validation enforced)
    let mut bad_bundle = base.clone();
    bad_bundle.submeshes[0].positions[0][0] = f32::NAN;
    assert!(simulate_panel(&bad_bundle, &bad_bundle.turnaround.panels[0], &SoftBodyConfig::default()).is_err());
}
