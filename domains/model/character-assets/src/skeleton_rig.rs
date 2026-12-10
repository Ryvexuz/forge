//! 42-bone anatomical female skeleton (20-deg rest A-pose for clean arm/torso separation),
//! joint angular limits, inner skeletal colliders, strictly region-isolated skinning weights,
//! and calibrated 4-panel turnaround rig.

use std::f64::consts::PI;

use rigging_tools::{
    clamp_pose_to_limits, Bone, JointLimits, LocalPose, Quat, Skeleton, Vec3, WorldPose,
};
use scene::character::{
    AreaLightSpec, BonePoseTarget, BoneSpec, CameraSpec, ColliderPrimitive, HairDrapeMode,
    PanelSpec, PoseSpec, SkeletonAsset, StudioLightingSpec, TurnaroundRig,
};

#[derive(Debug, Clone, Copy)]
pub struct BoneIds {
    pub pelvis: usize,
    pub spine_01: usize,
    pub spine_02: usize,
    pub spine_03: usize,
    pub chest: usize,
    pub neck_01: usize,
    pub neck_02: usize,
    pub head: usize,
    pub jaw: usize,
    pub eye_l: usize,
    pub eye_r: usize,
    pub bust_l: usize,
    pub bust_r: usize,
    pub clavicle_l: usize,
    pub upper_arm_l: usize,
    pub forearm_l: usize,
    pub hand_l: usize,
    pub thumb_l: usize,
    pub index_l: usize,
    pub middle_l: usize,
    pub ring_l: usize,
    pub pinky_l: usize,
    pub clavicle_r: usize,
    pub upper_arm_r: usize,
    pub forearm_r: usize,
    pub hand_r: usize,
    pub thumb_r: usize,
    pub index_r: usize,
    pub middle_r: usize,
    pub ring_r: usize,
    pub pinky_r: usize,
    pub thigh_l: usize,
    pub shin_l: usize,
    pub foot_l: usize,
    pub toe_l: usize,
    pub thigh_r: usize,
    pub shin_r: usize,
    pub foot_r: usize,
    pub toe_r: usize,
    pub glute_l: usize,
    pub glute_r: usize,
    pub hair_crown: usize,
}

#[derive(Debug, Clone)]
pub struct AnatomicalRig {
    pub ids: BoneIds,
    pub skeleton: Skeleton,
    pub limits: Vec<JointLimits>,
    pub asset: SkeletonAsset,
    pub rest_world: Vec<WorldPose>,
}

struct BoneDef {
    name: &'static str,
    parent: Option<usize>,
    pos: [f64; 3],
    length: f64,
    swing: [f64; 2],
    twist: [f64; 2],
    hinge: Option<[f64; 3]>,
    twist_axis: [f64; 3],
    mass_kg: f64,
}

pub fn build_anatomical_rig() -> AnatomicalRig {
    // Rest pose arms are in a ~18.5 deg A-pose from slender 0.156 m shoulders:
    // upper_arm: world (0.156, 1.380, 0.0) -> elbow (0.242, 1.124, 0.0)
    // forearm:   elbow -> wrist (0.319, 0.895, 0.0) -> hand/fingers (~0.346, 0.76, 0.0)
    // This clears hips > 12 cm in rest and keeps all fingers strictly inside Panel 0 & Panel 2.
    let defs = vec![
        // 0: pelvis (y = 0.92 m)
        BoneDef {
            name: "pelvis",
            parent: None,
            pos: [0.0, 0.92, 0.0],
            length: 0.12,
            swing: [PI, PI],
            twist: [-PI, PI],
            hinge: None,
            twist_axis: [0.0, 1.0, 0.0],
            mass_kg: 11.5,
        },
        // 1: spine_01 (y = 1.01)
        BoneDef {
            name: "spine_01",
            parent: Some(0),
            pos: [0.0, 0.09, -0.01],
            length: 0.10,
            swing: [0.35, 0.35],
            twist: [-0.30, 0.30],
            hinge: None,
            twist_axis: [0.0, 1.0, 0.0],
            mass_kg: 5.5,
        },
        // 2: spine_02 (y = 1.11, waist)
        BoneDef {
            name: "spine_02",
            parent: Some(1),
            pos: [0.0, 0.10, 0.005],
            length: 0.11,
            swing: [0.35, 0.35],
            twist: [-0.35, 0.35],
            hinge: None,
            twist_axis: [0.0, 1.0, 0.0],
            mass_kg: 4.5,
        },
        // 3: spine_03 (y = 1.22, lower thorax)
        BoneDef {
            name: "spine_03",
            parent: Some(2),
            pos: [0.0, 0.11, -0.005],
            length: 0.13,
            swing: [0.30, 0.30],
            twist: [-0.30, 0.30],
            hinge: None,
            twist_axis: [0.0, 1.0, 0.0],
            mass_kg: 6.0,
        },
        // 4: chest (y = 1.35, upper thorax)
        BoneDef {
            name: "chest",
            parent: Some(3),
            pos: [0.0, 0.13, -0.005],
            length: 0.11,
            swing: [0.30, 0.30],
            twist: [-0.30, 0.30],
            hinge: None,
            twist_axis: [0.0, 1.0, 0.0],
            mass_kg: 7.0,
        },
        // 5: neck_01 (y = 1.45)
        BoneDef {
            name: "neck_01",
            parent: Some(4),
            pos: [0.0, 0.10, 0.005],
            length: 0.055,
            swing: [0.40, 0.35],
            twist: [-0.45, 0.45],
            hinge: None,
            twist_axis: [0.0, 1.0, 0.0],
            mass_kg: 1.0,
        },
        // 6: neck_02 (y = 1.50)
        BoneDef {
            name: "neck_02",
            parent: Some(5),
            pos: [0.0, 0.05, 0.005],
            length: 0.05,
            swing: [0.40, 0.35],
            twist: [-0.50, 0.50],
            hinge: None,
            twist_axis: [0.0, 1.0, 0.0],
            mass_kg: 0.8,
        },
        // 7: head (y = 1.55)
        BoneDef {
            name: "head",
            parent: Some(6),
            pos: [0.0, 0.05, 0.005],
            length: 0.16,
            swing: [0.60, 0.50],
            twist: [-0.85, 0.85],
            hinge: None,
            twist_axis: [0.0, 1.0, 0.0],
            mass_kg: 4.2,
        },
        // 8: jaw
        BoneDef {
            name: "jaw",
            parent: Some(7),
            pos: [0.0, -0.02, 0.025],
            length: 0.07,
            swing: [0.45, 0.10],
            twist: [-0.05, 0.05],
            hinge: Some([1.0, 0.0, 0.0]),
            twist_axis: [0.0, 0.0, 1.0],
            mass_kg: 0.3,
        },
        // 9: eye_l (+X character left)
        BoneDef {
            name: "eye_l",
            parent: Some(7),
            pos: [0.0325, 0.055, 0.080],
            length: 0.024,
            swing: [0.45, 0.45],
            twist: [-0.05, 0.05],
            hinge: None,
            twist_axis: [0.0, 0.0, 1.0],
            mass_kg: 0.03,
        },
        // 10: eye_r (-X character right)
        BoneDef {
            name: "eye_r",
            parent: Some(7),
            pos: [-0.0325, 0.055, 0.080],
            length: 0.024,
            swing: [0.45, 0.45],
            twist: [-0.05, 0.05],
            hinge: None,
            twist_axis: [0.0, 0.0, 1.0],
            mass_kg: 0.03,
        },
        // 11: bust_l
        BoneDef {
            name: "bust_l",
            parent: Some(4),
            pos: [0.088, -0.085, 0.085],
            length: 0.11,
            swing: [0.25, 0.25],
            twist: [-0.15, 0.15],
            hinge: None,
            twist_axis: [0.0, 0.0, 1.0],
            mass_kg: 1.6,
        },
        // 12: bust_r
        BoneDef {
            name: "bust_r",
            parent: Some(4),
            pos: [-0.088, -0.085, 0.085],
            length: 0.11,
            swing: [0.25, 0.25],
            twist: [-0.15, 0.15],
            hinge: None,
            twist_axis: [0.0, 0.0, 1.0],
            mass_kg: 1.6,
        },
        // 13: clavicle_l
        BoneDef {
            name: "clavicle_l",
            parent: Some(4),
            pos: [0.025, 0.055, 0.015],
            length: 0.131,
            swing: [0.35, 0.35],
            twist: [-0.25, 0.25],
            hinge: None,
            twist_axis: [1.0, 0.0, 0.0],
            mass_kg: 0.8,
        },
        // 14: upper_arm_l (world [0.156, 1.380, 0.0], angled 18.5 deg outward in A-pose)
        BoneDef {
            name: "upper_arm_l",
            parent: Some(13),
            pos: [0.131, -0.025, -0.015],
            length: 0.270,
            swing: [2.20, 2.20],
            twist: [-1.40, 1.40],
            hinge: None,
            twist_axis: [0.3173, -0.9483, 0.0],
            mass_kg: 1.7,
        },
        // 15: forearm_l (elbow at ~ [0.242, 1.124, 0.0])
        BoneDef {
            name: "forearm_l",
            parent: Some(14),
            pos: [0.086, -0.256, 0.0],
            length: 0.242,
            swing: [0.0, 0.0],
            twist: [-2.55, 0.05],
            hinge: Some([0.9483, 0.3173, 0.0]),
            twist_axis: [0.3173, -0.9483, 0.0],
            mass_kg: 1.1,
        },
        // 16: hand_l (wrist at ~ [0.319, 0.895, 0.0])
        BoneDef {
            name: "hand_l",
            parent: Some(15),
            pos: [0.077, -0.229, 0.0],
            length: 0.085,
            swing: [1.20, 0.70],
            twist: [-1.20, 1.20],
            hinge: None,
            twist_axis: [0.3173, -0.9483, 0.0],
            mass_kg: 0.4,
        },
        // 17..21: left fingers
        BoneDef {
            name: "thumb_l",
            parent: Some(16),
            pos: [0.008, -0.025, 0.028],
            length: 0.055,
            swing: [0.90, 0.90],
            twist: [-0.40, 0.40],
            hinge: None,
            twist_axis: [0.25, -0.97, 0.0],
            mass_kg: 0.04,
        },
        BoneDef {
            name: "index_l",
            parent: Some(16),
            pos: [0.025, -0.078, 0.020],
            length: 0.072,
            swing: [0.0, 0.0],
            twist: [-0.20, 1.65],
            hinge: Some([0.0, 0.0, 1.0]),
            twist_axis: [0.25, -0.97, 0.0],
            mass_kg: 0.03,
        },
        BoneDef {
            name: "middle_l",
            parent: Some(16),
            pos: [0.025, -0.081, 0.004],
            length: 0.078,
            swing: [0.0, 0.0],
            twist: [-0.20, 1.65],
            hinge: Some([0.0, 0.0, 1.0]),
            twist_axis: [0.25, -0.97, 0.0],
            mass_kg: 0.03,
        },
        BoneDef {
            name: "ring_l",
            parent: Some(16),
            pos: [0.024, -0.078, -0.012],
            length: 0.072,
            swing: [0.0, 0.0],
            twist: [-0.20, 1.65],
            hinge: Some([0.0, 0.0, 1.0]),
            twist_axis: [0.25, -0.97, 0.0],
            mass_kg: 0.025,
        },
        BoneDef {
            name: "pinky_l",
            parent: Some(16),
            pos: [0.022, -0.072, -0.026],
            length: 0.058,
            swing: [0.0, 0.0],
            twist: [-0.20, 1.65],
            hinge: Some([0.0, 0.0, 1.0]),
            twist_axis: [0.25, -0.97, 0.0],
            mass_kg: 0.02,
        },
        // 22: clavicle_r
        BoneDef {
            name: "clavicle_r",
            parent: Some(4),
            pos: [-0.025, 0.055, 0.015],
            length: 0.131,
            swing: [0.35, 0.35],
            twist: [-0.25, 0.25],
            hinge: None,
            twist_axis: [-1.0, 0.0, 0.0],
            mass_kg: 0.8,
        },
        // 23: upper_arm_r (angled -18.5 deg outward in A-pose)
        BoneDef {
            name: "upper_arm_r",
            parent: Some(22),
            pos: [-0.131, -0.025, -0.015],
            length: 0.270,
            swing: [2.20, 2.20],
            twist: [-1.40, 1.40],
            hinge: None,
            twist_axis: [-0.3173, -0.9483, 0.0],
            mass_kg: 1.7,
        },
        // 24: forearm_r
        BoneDef {
            name: "forearm_r",
            parent: Some(23),
            pos: [-0.086, -0.256, 0.0],
            length: 0.242,
            swing: [0.0, 0.0],
            twist: [-2.55, 0.05],
            hinge: Some([0.9483, -0.3173, 0.0]),
            twist_axis: [-0.3173, -0.9483, 0.0],
            mass_kg: 1.1,
        },
        // 25: hand_r
        BoneDef {
            name: "hand_r",
            parent: Some(24),
            pos: [-0.077, -0.229, 0.0],
            length: 0.085,
            swing: [1.20, 0.70],
            twist: [-1.20, 1.20],
            hinge: None,
            twist_axis: [-0.3173, -0.9483, 0.0],
            mass_kg: 0.4,
        },
        // 26..30: right fingers
        BoneDef {
            name: "thumb_r",
            parent: Some(25),
            pos: [-0.008, -0.025, 0.028],
            length: 0.055,
            swing: [0.90, 0.90],
            twist: [-0.40, 0.40],
            hinge: None,
            twist_axis: [-0.25, -0.97, 0.0],
            mass_kg: 0.04,
        },
        BoneDef {
            name: "index_r",
            parent: Some(25),
            pos: [-0.025, -0.078, 0.020],
            length: 0.072,
            swing: [0.0, 0.0],
            twist: [-1.65, 0.20],
            hinge: Some([0.0, 0.0, 1.0]),
            twist_axis: [-0.25, -0.97, 0.0],
            mass_kg: 0.03,
        },
        BoneDef {
            name: "middle_r",
            parent: Some(25),
            pos: [-0.025, -0.081, 0.004],
            length: 0.078,
            swing: [0.0, 0.0],
            twist: [-1.65, 0.20],
            hinge: Some([0.0, 0.0, 1.0]),
            twist_axis: [-0.25, -0.97, 0.0],
            mass_kg: 0.03,
        },
        BoneDef {
            name: "ring_r",
            parent: Some(25),
            pos: [-0.024, -0.078, -0.012],
            length: 0.072,
            swing: [0.0, 0.0],
            twist: [-1.65, 0.20],
            hinge: Some([0.0, 0.0, 1.0]),
            twist_axis: [-0.25, -0.97, 0.0],
            mass_kg: 0.025,
        },
        BoneDef {
            name: "pinky_r",
            parent: Some(25),
            pos: [-0.022, -0.072, -0.026],
            length: 0.058,
            swing: [0.0, 0.0],
            twist: [-1.65, 0.20],
            hinge: Some([0.0, 0.0, 1.0]),
            twist_axis: [-0.25, -0.97, 0.0],
            mass_kg: 0.02,
        },
        // 31: thigh_l (y = 0.88)
        BoneDef {
            name: "thigh_l",
            parent: Some(0),
            pos: [0.098, -0.04, 0.0],
            length: 0.42,
            swing: [1.65, 1.25],
            twist: [-0.80, 0.80],
            hinge: None,
            twist_axis: [0.0, -1.0, 0.0],
            mass_kg: 7.2,
        },
        // 32: shin_l (y = 0.46)
        BoneDef {
            name: "shin_l",
            parent: Some(31),
            pos: [0.0, -0.42, 0.0],
            length: 0.39,
            swing: [0.0, 0.0],
            twist: [-0.05, 2.45],
            hinge: Some([1.0, 0.0, 0.0]),
            twist_axis: [0.0, -1.0, 0.0],
            mass_kg: 3.3,
        },
        // 33: foot_l (y = 0.07)
        BoneDef {
            name: "foot_l",
            parent: Some(32),
            pos: [0.0, -0.39, 0.0],
            length: 0.13,
            swing: [0.85, 0.45],
            twist: [-0.35, 0.35],
            hinge: None,
            twist_axis: [0.0, 0.0, 1.0],
            mass_kg: 0.8,
        },
        // 34: toe_l
        BoneDef {
            name: "toe_l",
            parent: Some(33),
            pos: [0.0, -0.05, 0.12],
            length: 0.05,
            swing: [0.0, 0.0],
            twist: [-0.70, 0.70],
            hinge: Some([1.0, 0.0, 0.0]),
            twist_axis: [0.0, 0.0, 1.0],
            mass_kg: 0.15,
        },
        // 35: thigh_r
        BoneDef {
            name: "thigh_r",
            parent: Some(0),
            pos: [-0.098, -0.04, 0.0],
            length: 0.42,
            swing: [1.65, 1.25],
            twist: [-0.80, 0.80],
            hinge: None,
            twist_axis: [0.0, -1.0, 0.0],
            mass_kg: 7.2,
        },
        // 36: shin_r
        BoneDef {
            name: "shin_r",
            parent: Some(35),
            pos: [0.0, -0.42, 0.0],
            length: 0.39,
            swing: [0.0, 0.0],
            twist: [-0.05, 2.45],
            hinge: Some([1.0, 0.0, 0.0]),
            twist_axis: [0.0, -1.0, 0.0],
            mass_kg: 3.3,
        },
        // 37: foot_r
        BoneDef {
            name: "foot_r",
            parent: Some(36),
            pos: [0.0, -0.39, 0.0],
            length: 0.13,
            swing: [0.85, 0.45],
            twist: [-0.35, 0.35],
            hinge: None,
            twist_axis: [0.0, 0.0, 1.0],
            mass_kg: 0.8,
        },
        // 38: toe_r
        BoneDef {
            name: "toe_r",
            parent: Some(37),
            pos: [0.0, -0.05, 0.12],
            length: 0.05,
            swing: [0.0, 0.0],
            twist: [-0.70, 0.70],
            hinge: Some([1.0, 0.0, 0.0]),
            twist_axis: [0.0, 0.0, 1.0],
            mass_kg: 0.15,
        },
        // 39: glute_l
        BoneDef {
            name: "glute_l",
            parent: Some(0),
            pos: [0.088, -0.045, -0.075],
            length: 0.095,
            swing: [0.22, 0.22],
            twist: [-0.12, 0.12],
            hinge: None,
            twist_axis: [0.0, 0.0, -1.0],
            mass_kg: 1.8,
        },
        // 40: glute_r
        BoneDef {
            name: "glute_r",
            parent: Some(0),
            pos: [-0.088, -0.045, -0.075],
            length: 0.095,
            swing: [0.22, 0.22],
            twist: [-0.12, 0.12],
            hinge: None,
            twist_axis: [0.0, 0.0, -1.0],
            mass_kg: 1.8,
        },
        // 41: hair_crown
        BoneDef {
            name: "hair_crown",
            parent: Some(7),
            pos: [0.0, 0.145, -0.015],
            length: 0.11,
            swing: [0.25, 0.25],
            twist: [-0.15, 0.15],
            hinge: None,
            twist_axis: [0.0, 1.0, 0.0],
            mass_kg: 0.35,
        },
    ];

    assert_eq!(defs.len(), 42);

    let mut rig_bones = Vec::with_capacity(defs.len());
    let mut limits = Vec::with_capacity(defs.len());
    let mut asset_bones = Vec::with_capacity(defs.len());

    for d in &defs {
        rig_bones.push(Bone {
            name: d.name.to_owned(),
            parent: d.parent,
            rest_local_pos: Vec3::new(d.pos[0], d.pos[1], d.pos[2]),
            rest_local_rot: Quat::IDENTITY,
            length: d.length,
        });
        let lim = JointLimits::from_spec(
            d.swing,
            d.twist,
            d.hinge,
            Vec3::new(d.twist_axis[0], d.twist_axis[1], d.twist_axis[2]),
        )
        .expect("valid anatomical joint limit");
        limits.push(lim);
        asset_bones.push(BoneSpec {
            name: d.name.to_owned(),
            parent: d.parent,
            rest_local_pos: d.pos,
            rest_local_rot: [0.0, 0.0, 0.0, 1.0],
            length: d.length,
            swing_limit_rad: d.swing,
            twist_limit_rad: d.twist,
            hinge_axis: d.hinge,
            mass_kg: d.mass_kg,
        });
    }

    let skeleton = Skeleton {
        rest_height: 1.72,
        bones: rig_bones,
    };
    let rest_world = skeleton
        .eval_world_poses(&skeleton.rest_local_poses())
        .expect("valid rest world poses");

    let ids = BoneIds {
        pelvis: 0,
        spine_01: 1,
        spine_02: 2,
        spine_03: 3,
        chest: 4,
        neck_01: 5,
        neck_02: 6,
        head: 7,
        jaw: 8,
        eye_l: 9,
        eye_r: 10,
        bust_l: 11,
        bust_r: 12,
        clavicle_l: 13,
        upper_arm_l: 14,
        forearm_l: 15,
        hand_l: 16,
        thumb_l: 17,
        index_l: 18,
        middle_l: 19,
        ring_l: 20,
        pinky_l: 21,
        clavicle_r: 22,
        upper_arm_r: 23,
        forearm_r: 24,
        hand_r: 25,
        thumb_r: 26,
        index_r: 27,
        middle_r: 28,
        ring_r: 29,
        pinky_r: 30,
        thigh_l: 31,
        shin_l: 32,
        foot_l: 33,
        toe_l: 34,
        thigh_r: 35,
        shin_r: 36,
        foot_r: 37,
        toe_r: 38,
        glute_l: 39,
        glute_r: 40,
        hair_crown: 41,
    };

    AnatomicalRig {
        ids,
        skeleton,
        limits,
        asset: SkeletonAsset { bones: asset_bones },
        rest_world,
    }
}

pub fn build_colliders(rig: &AnatomicalRig) -> Vec<ColliderPrimitive> {
    let b = rig.ids;
    // Strictly inner skeletal colliders only (>= 2 cm inside skin surface).
    // Soft-tissue bust_l/r and glute_l/r ellipsoids are omitted so they never blast
    // tetrahedral soft-tissue vertices outward.
    vec![
        ColliderPrimitive::Ellipsoid {
            bone: b.pelvis,
            center: [0.0, -0.04, 0.0],
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            radii: [0.125, 0.095, 0.078],
        },
        ColliderPrimitive::Capsule {
            bone: b.spine_01,
            a: [0.0, -0.02, 0.0],
            b: [0.0, 0.16, 0.0],
            radius_a: 0.088,
            radius_b: 0.085,
        },
        ColliderPrimitive::Ellipsoid {
            bone: b.chest,
            center: [0.0, -0.03, 0.0],
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            radii: [0.115, 0.100, 0.075],
        },
        ColliderPrimitive::Capsule {
            bone: b.neck_01,
            a: [0.0, -0.02, 0.0],
            b: [0.0, 0.10, 0.0],
            radius_a: 0.040,
            radius_b: 0.038,
        },
        ColliderPrimitive::Ellipsoid {
            bone: b.head,
            center: [0.0, 0.060, 0.008],
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            radii: [0.068, 0.098, 0.084],
        },
        ColliderPrimitive::Capsule {
            bone: b.clavicle_l,
            a: [0.0, 0.0, 0.0],
            b: [0.126, -0.025, -0.015],
            radius_a: 0.040,
            radius_b: 0.036,
        },
        ColliderPrimitive::Capsule {
            bone: b.clavicle_r,
            a: [0.0, 0.0, 0.0],
            b: [-0.126, -0.025, -0.015],
            radius_a: 0.040,
            radius_b: 0.036,
        },
        ColliderPrimitive::Capsule {
            bone: b.upper_arm_l,
            a: [0.0, -0.02, 0.0],
            b: [0.082, -0.246, 0.0],
            radius_a: 0.035,
            radius_b: 0.028,
        },
        ColliderPrimitive::Capsule {
            bone: b.forearm_l,
            a: [0.0, -0.01, 0.0],
            b: [0.074, -0.219, 0.0],
            radius_a: 0.028,
            radius_b: 0.019,
        },
        ColliderPrimitive::Capsule {
            bone: b.hand_l,
            a: [0.0, -0.01, 0.0],
            b: [0.020, -0.075, 0.0],
            radius_a: 0.019,
            radius_b: 0.016,
        },
        ColliderPrimitive::Capsule {
            bone: b.upper_arm_r,
            a: [0.0, -0.02, 0.0],
            b: [-0.082, -0.246, 0.0],
            radius_a: 0.035,
            radius_b: 0.028,
        },
        ColliderPrimitive::Capsule {
            bone: b.forearm_r,
            a: [0.0, -0.01, 0.0],
            b: [-0.074, -0.219, 0.0],
            radius_a: 0.028,
            radius_b: 0.019,
        },
        ColliderPrimitive::Capsule {
            bone: b.hand_r,
            a: [0.0, -0.01, 0.0],
            b: [-0.020, -0.075, 0.0],
            radius_a: 0.019,
            radius_b: 0.016,
        },
        ColliderPrimitive::Capsule {
            bone: b.thigh_l,
            a: [0.0, -0.02, 0.0],
            b: [0.0, -0.40, 0.0],
            radius_a: 0.075,
            radius_b: 0.045,
        },
        ColliderPrimitive::Capsule {
            bone: b.shin_l,
            a: [0.0, -0.02, 0.0],
            b: [0.0, -0.37, 0.0],
            radius_a: 0.045,
            radius_b: 0.028,
        },
        ColliderPrimitive::Capsule {
            bone: b.thigh_r,
            a: [0.0, -0.02, 0.0],
            b: [0.0, -0.40, 0.0],
            radius_a: 0.075,
            radius_b: 0.045,
        },
        ColliderPrimitive::Capsule {
            bone: b.shin_r,
            a: [0.0, -0.02, 0.0],
            b: [0.0, -0.37, 0.0],
            radius_a: 0.045,
            radius_b: 0.028,
        },
    ]
}

fn quat_to_arr(q: Quat) -> [f64; 4] {
    let n = q.try_normalize(1e-12).unwrap_or(Quat::IDENTITY);
    [n.x, n.y, n.z, n.w]
}

fn make_pose_spec(
    rig: &AnatomicalRig,
    name: &str,
    root_yaw_deg: f64,
    overrides: &[(usize, Quat)],
) -> PoseSpec {
    let mut locals: Vec<LocalPose> = rig.skeleton.rest_local_poses();
    for &(bi, rot) in overrides {
        locals[bi].rot = rot.try_normalize(1e-12).unwrap_or(Quat::IDENTITY);
    }
    let report = clamp_pose_to_limits(&rig.skeleton, &rig.limits, &mut locals)
        .expect("pose limit check");
    debug_assert!(report.max_violation_after_rad <= 1e-8);

    let mut bone_targets = Vec::new();
    for (bi, lp) in locals.iter().enumerate() {
        if bi == 0 {
            continue;
        }
        if lp.rot.angular_distance(Quat::IDENTITY) > 1e-6 {
            bone_targets.push(BonePoseTarget {
                bone_index: bi,
                local_rot: quat_to_arr(lp.rot),
                local_pos_offset: [0.0, 0.0, 0.0],
            });
        }
    }
    let root_rot = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), root_yaw_deg.to_radians());
    PoseSpec {
        name: name.to_owned(),
        root_pos: [0.0, 0.0, 0.0],
        root_rot: quat_to_arr(root_rot),
        bone_targets,
    }
}

pub fn build_turnaround_rig(rig: &AnatomicalRig) -> TurnaroundRig {
    let b = rig.ids;
    let x_ax = Vec3::new(1.0, 0.0, 0.0);
    let y_ax = Vec3::new(0.0, 1.0, 0.0);
    let z_ax = Vec3::new(0.0, 0.0, 1.0);

    // Rest arms are in ~18.5 deg A-pose!
    // Panel 0 (Front ~17 deg A-pose + relaxed vertical wrist dangle keeping fingers inside Panel 0):
    let pose_0 = make_pose_spec(
        rig,
        "panel0_front_a_pose",
        0.0,
        &[
            (b.upper_arm_l, Quat::from_axis_angle(z_ax, -1.5_f64.to_radians())),
            (b.upper_arm_r, Quat::from_axis_angle(z_ax, 1.5_f64.to_radians())),
            (b.forearm_l, Quat::from_axis_angle(x_ax, -5.0_f64.to_radians())),
            (b.forearm_r, Quat::from_axis_angle(x_ax, -5.0_f64.to_radians())),
            (b.hand_l, Quat::from_axis_angle(z_ax, -10.0_f64.to_radians())),
            (b.hand_r, Quat::from_axis_angle(z_ax, 10.0_f64.to_radians())),
            (b.index_l, Quat::from_axis_angle(z_ax, 15.0_f64.to_radians())),
            (b.middle_l, Quat::from_axis_angle(z_ax, 22.0_f64.to_radians())),
            (b.ring_l, Quat::from_axis_angle(z_ax, 27.0_f64.to_radians())),
            (b.pinky_l, Quat::from_axis_angle(z_ax, 30.0_f64.to_radians())),
            (b.index_r, Quat::from_axis_angle(z_ax, -15.0_f64.to_radians())),
            (b.middle_r, Quat::from_axis_angle(z_ax, -22.0_f64.to_radians())),
            (b.ring_r, Quat::from_axis_angle(z_ax, -27.0_f64.to_radians())),
            (b.pinky_r, Quat::from_axis_angle(z_ax, -30.0_f64.to_radians())),
        ],
    );

    // Panel 1: Left profile (-90 deg yaw facing viewer's left -X), arms brought down -14.5 deg alongside thigh
    let pose_1 = make_pose_spec(
        rig,
        "panel1_left_profile",
        -90.0,
        &[
            (
                b.upper_arm_l,
                Quat::from_axis_angle(z_ax, -14.5_f64.to_radians())
                    * Quat::from_axis_angle(x_ax, 3.0_f64.to_radians()),
            ),
            (
                b.upper_arm_r,
                Quat::from_axis_angle(z_ax, 14.5_f64.to_radians())
                    * Quat::from_axis_angle(x_ax, 3.0_f64.to_radians()),
            ),
            (b.forearm_l, Quat::from_axis_angle(x_ax, -10.0_f64.to_radians())),
            (b.forearm_r, Quat::from_axis_angle(x_ax, -10.0_f64.to_radians())),
            (b.index_l, Quat::from_axis_angle(z_ax, 16.0_f64.to_radians())),
            (b.middle_l, Quat::from_axis_angle(z_ax, 22.0_f64.to_radians())),
            (b.ring_l, Quat::from_axis_angle(z_ax, 26.0_f64.to_radians())),
            (b.pinky_l, Quat::from_axis_angle(z_ax, 28.0_f64.to_radians())),
        ],
    );

    // Panel 2: Back (180 deg yaw), symmetric ~17.5 deg A-pose keeping fingers well inside Panel 2
    let pose_2 = make_pose_spec(
        rig,
        "panel2_back",
        180.0,
        &[
            (b.upper_arm_l, Quat::from_axis_angle(z_ax, -1.0_f64.to_radians())),
            (b.upper_arm_r, Quat::from_axis_angle(z_ax, 1.0_f64.to_radians())),
            (b.forearm_l, Quat::from_axis_angle(x_ax, -6.0_f64.to_radians())),
            (b.forearm_r, Quat::from_axis_angle(x_ax, -6.0_f64.to_radians())),
            (b.hand_l, Quat::from_axis_angle(z_ax, -8.0_f64.to_radians())),
            (b.hand_r, Quat::from_axis_angle(z_ax, 8.0_f64.to_radians())),
            (b.index_l, Quat::from_axis_angle(z_ax, 12.0_f64.to_radians())),
            (b.middle_l, Quat::from_axis_angle(z_ax, 18.0_f64.to_radians())),
            (b.index_r, Quat::from_axis_angle(z_ax, -12.0_f64.to_radians())),
            (b.middle_r, Quat::from_axis_angle(z_ax, -18.0_f64.to_radians())),
        ],
    );

    // Panel 3: 3/4 Front-Left (-38 deg body yaw, extra -7 deg head yaw, ~18.5 deg arms)
    let pose_3 = make_pose_spec(
        rig,
        "panel3_three_quarter",
        -38.0,
        &[
            (b.neck_02, Quat::from_axis_angle(y_ax, -3.0_f64.to_radians())),
            (b.head, Quat::from_axis_angle(y_ax, -4.0_f64.to_radians())),
            (b.eye_l, Quat::from_axis_angle(y_ax, -3.5_f64.to_radians())),
            (b.eye_r, Quat::from_axis_angle(y_ax, -3.5_f64.to_radians())),
            (
                b.upper_arm_l,
                Quat::from_axis_angle(z_ax, 0.0_f64.to_radians())
                    * Quat::from_axis_angle(x_ax, 5.0_f64.to_radians()),
            ),
            (
                b.upper_arm_r,
                Quat::from_axis_angle(z_ax, 1.0_f64.to_radians())
                    * Quat::from_axis_angle(x_ax, 6.0_f64.to_radians()),
            ),
            (b.forearm_l, Quat::from_axis_angle(x_ax, -8.0_f64.to_radians())),
            (b.forearm_r, Quat::from_axis_angle(x_ax, -8.0_f64.to_radians())),
            (b.hand_l, Quat::from_axis_angle(z_ax, -6.0_f64.to_radians())),
            (b.hand_r, Quat::from_axis_angle(z_ax, 6.0_f64.to_radians())),
            (b.index_l, Quat::from_axis_angle(z_ax, 12.0_f64.to_radians())),
            (b.middle_l, Quat::from_axis_angle(z_ax, 18.0_f64.to_radians())),
            (b.index_r, Quat::from_axis_angle(z_ax, -12.0_f64.to_radians())),
            (b.middle_r, Quat::from_axis_angle(z_ax, -18.0_f64.to_radians())),
        ],
    );

    let panels = vec![
        PanelSpec {
            panel_index: 0,
            viewport_px: [0, 0, 8192, 18432],
            camera: CameraSpec {
                eye: [-0.042, 0.885, 6.08],
                target: [-0.042, 0.885, 0.0],
                up: [0.0, 1.0, 0.0],
                fov_y_deg: 17.6,
                near: 0.1,
                far: 20.0,
            },
            pose: pose_0,
            light_scale: [1.0, 1.0, 1.0],
            hair_drape_target: HairDrapeMode::ForwardOverClavicles,
        },
        PanelSpec {
            panel_index: 1,
            viewport_px: [8192, 0, 8192, 18432],
            camera: CameraSpec {
                eye: [-0.008, 0.885, 6.08],
                target: [-0.008, 0.885, 0.0],
                up: [0.0, 1.0, 0.0],
                fov_y_deg: 17.6,
                near: 0.1,
                far: 20.0,
            },
            pose: pose_1,
            light_scale: [1.0, 1.0, 1.0],
            hair_drape_target: HairDrapeMode::LeftProfileSweep,
        },
        PanelSpec {
            panel_index: 2,
            viewport_px: [16384, 0, 8192, 18432],
            camera: CameraSpec {
                eye: [0.000, 0.885, 6.08],
                target: [0.000, 0.885, 0.0],
                up: [0.0, 1.0, 0.0],
                fov_y_deg: 17.6,
                near: 0.1,
                far: 20.0,
            },
            pose: pose_2,
            light_scale: [1.0, 1.0, 1.0],
            hair_drape_target: HairDrapeMode::BehindShoulders,
        },
        PanelSpec {
            panel_index: 3,
            viewport_px: [24576, 0, 8192, 18432],
            camera: CameraSpec {
                eye: [0.036, 0.885, 6.08],
                target: [0.036, 0.885, 0.0],
                up: [0.0, 1.0, 0.0],
                fov_y_deg: 17.6,
                near: 0.1,
                far: 20.0,
            },
            pose: pose_3,
            light_scale: [1.0, 1.0, 1.0],
            hair_drape_target: HairDrapeMode::ThreeQuarterSweep,
        },
    ];

    let lighting = StudioLightingSpec {
        area_lights: vec![
            AreaLightSpec {
                name: "key_upper_left".to_owned(),
                center: [-1.25, 2.22, 2.25],
                u_axis: [0.85, 0.0, 0.526],
                v_axis: [-0.18, 0.94, 0.29],
                half_extents: [1.15, 1.35],
                color_linear: [1.0, 0.985, 0.960],
                intensity: 5.4,
            },
            AreaLightSpec {
                name: "fill_front_right".to_owned(),
                center: [1.85, 1.25, 2.40],
                u_axis: [0.79, 0.0, -0.61],
                v_axis: [0.0, 1.0, 0.0],
                half_extents: [1.50, 1.65],
                color_linear: [0.96, 0.97, 1.0],
                intensity: 1.8,
            },
            AreaLightSpec {
                name: "rim_overhead_rear".to_owned(),
                center: [0.15, 2.55, -1.65],
                u_axis: [1.0, 0.0, 0.0],
                v_axis: [0.0, 0.55, 0.835],
                half_extents: [1.35, 0.95],
                color_linear: [1.0, 0.99, 0.96],
                intensity: 3.4,
            },
        ],
        backdrop_top_srgb: [218, 220, 223],
        backdrop_mid_srgb: [218, 220, 223],
        backdrop_bot_srgb: [214, 216, 219],
        floor_bounce_linear: [0.68, 0.69, 0.70],
        exposure_ev: 0.05,
    };

    TurnaroundRig { panels, lighting }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkinRegionHint {
    BodySkin,
    HeadNeckCollar,
    LeftEye,
    RightEye,
    CamisoleTop,
    CamisoleStraps,
    Leggings,
}

fn shared_neck_weights(b: BoneIds, py: f64) -> ([u16; 4], [f32; 4]) {
    let t = ((py - 1.43) / 0.11).clamp(0.0, 1.0);
    let w_head = (t * t) as f32;
    let w_neck2 = (1.5 * t * (1.0 - t)) as f32;
    let w_neck1 = (1.5 * (1.0 - t) * t.sqrt()) as f32;
    let w_chest = ((1.0 - t) * (1.0 - t)) as f32;
    let sum = (w_head + w_neck2 + w_neck1 + w_chest).max(1e-6);
    (
        [
            b.head as u16,
            b.neck_02 as u16,
            b.neck_01 as u16,
            b.chest as u16,
        ],
        [
            w_head / sum,
            w_neck2 / sum,
            w_neck1 / sum,
            w_chest / sum,
        ],
    )
}

/// Strictly classifies abducted 18.5-deg A-pose arm/forearm/hand vertices vs torso/hips/legs.
pub fn is_body_arm_vertex(px: f64, py: f64) -> bool {
    py < 1.42 && px.abs() > 0.158 + (1.35 - py).max(0.0) * 0.13
}

pub fn compute_anatomical_skin_weights(
    rig: &AnatomicalRig,
    positions: &[[f32; 3]],
    region_hint: SkinRegionHint,
) -> (Vec<[u16; 4]>, Vec<[f32; 4]>) {
    let b = rig.ids;
    let rw = &rig.rest_world;

    let mut segs: Vec<([f64; 3], [f64; 3])> = Vec::with_capacity(rig.skeleton.bones.len());
    for (bi, bone) in rig.skeleton.bones.iter().enumerate() {
        let p0 = rw[bi].pos;
        let dir = if bi == b.clavicle_l {
            Vec3::new(1.0, -0.18, -0.11).try_normalize(1e-12).unwrap()
        } else if bi == b.clavicle_r {
            Vec3::new(-1.0, -0.18, -0.11).try_normalize(1e-12).unwrap()
        } else if bi == b.bust_l || bi == b.bust_r || bi == b.eye_l || bi == b.eye_r || bi == b.jaw {
            Vec3::new(0.0, 0.0, 1.0)
        } else if bi == b.glute_l || bi == b.glute_r {
            Vec3::new(0.0, 0.0, -1.0)
        } else if bi == b.upper_arm_l || bi == b.forearm_l || bi == b.hand_l {
            Vec3::new(0.3173, -0.9483, 0.0).try_normalize(1e-12).unwrap()
        } else if bi == b.upper_arm_r || bi == b.forearm_r || bi == b.hand_r {
            Vec3::new(-0.3173, -0.9483, 0.0).try_normalize(1e-12).unwrap()
        } else if bi >= b.thumb_l && bi <= b.pinky_l {
            Vec3::new(0.25, -0.97, 0.0).try_normalize(1e-12).unwrap()
        } else if bi >= b.thumb_r && bi <= b.pinky_r {
            Vec3::new(-0.25, -0.97, 0.0).try_normalize(1e-12).unwrap()
        } else if bi == b.thigh_l || bi == b.thigh_r || bi == b.shin_l || bi == b.shin_r {
            Vec3::new(0.0, -1.0, 0.0)
        } else if bi == b.foot_l || bi == b.foot_r || bi == b.toe_l || bi == b.toe_r {
            Vec3::new(0.0, -0.35, 0.936).try_normalize(1e-12).unwrap()
        } else {
            Vec3::new(0.0, 1.0, 0.0)
        };
        let p1 = p0 + dir * (bone.length * 0.85);
        segs.push(([p0.x, p0.y, p0.z], [p1.x, p1.y, p1.z]));
    }

    let mut out_idx = Vec::with_capacity(positions.len());
    let mut out_w = Vec::with_capacity(positions.len());

    for &pos in positions {
        let px = f64::from(pos[0]);
        let py = f64::from(pos[1]);
        let pz = f64::from(pos[2]);

        match region_hint {
            SkinRegionHint::HeadNeckCollar => {
                if py <= 1.54 {
                    let (idx, w) = shared_neck_weights(b, py);
                    out_idx.push(idx);
                    out_w.push(w);
                } else {
                    out_idx.push([b.head as u16, 0, 0, 0]);
                    out_w.push([1.0, 0.0, 0.0, 0.0]);
                }
                continue;
            }
            SkinRegionHint::LeftEye => {
                out_idx.push([b.eye_l as u16, 0, 0, 0]);
                out_w.push([1.0, 0.0, 0.0, 0.0]);
                continue;
            }
            SkinRegionHint::RightEye => {
                out_idx.push([b.eye_r as u16, 0, 0, 0]);
                out_w.push([1.0, 0.0, 0.0, 0.0]);
                continue;
            }
            SkinRegionHint::BodySkin if py >= 1.435 && px.abs() < 0.08 => {
                let (idx, w) = shared_neck_weights(b, py);
                out_idx.push(idx);
                out_w.push(w);
                continue;
            }
            _ => {}
        }

        let vertex_is_arm = region_hint == SkinRegionHint::BodySkin && is_body_arm_vertex(px, py);

        let mut scored: Vec<(usize, f64)> = Vec::with_capacity(16);
        for (bi, &(a, c)) in segs.iter().enumerate() {
            if bi == b.jaw || bi == b.eye_l || bi == b.eye_r || bi == b.hair_crown {
                continue;
            }

            let is_arm_bone =
                (bi >= b.upper_arm_l && bi <= b.pinky_l) || (bi >= b.upper_arm_r && bi <= b.pinky_r);
            let is_clav_bone = bi == b.clavicle_l || bi == b.clavicle_r;
            let is_leg_bone =
                (bi >= b.thigh_l && bi <= b.toe_l) || (bi >= b.thigh_r && bi <= b.toe_r);
            let is_spine_chest_bone = matches!(
                bi,
                0 | 1 | 2 | 3 | 4 | 11 | 12 | 39 | 40
            );

            match region_hint {
                SkinRegionHint::Leggings => {
                    if bi != b.pelvis
                        && bi != b.spine_01
                        && bi != b.spine_02
                        && !is_leg_bone
                        && bi != b.glute_l
                        && bi != b.glute_r
                    {
                        continue;
                    }
                }
                SkinRegionHint::CamisoleTop => {
                    if !is_spine_chest_bone {
                        continue;
                    }
                }
                SkinRegionHint::CamisoleStraps => {
                    if bi != b.chest && !is_clav_bone {
                        continue;
                    }
                }
                SkinRegionHint::BodySkin => {
                    if vertex_is_arm {
                        // Arm vertices below y=1.30 never take chest/spine/pelvis weights (prevents webbing!).
                        if py < 1.30 {
                            if !is_arm_bone {
                                continue;
                            }
                        } else if !is_arm_bone && !is_clav_bone && bi != b.chest {
                            continue;
                        }
                    } else if is_arm_bone || (py < 1.30 && is_clav_bone) {
                        continue;
                    }
                }
                _ => {}
            }

            let is_left_limb =
                (bi >= b.clavicle_l && bi <= b.pinky_l) || (bi >= b.thigh_l && bi <= b.toe_l);
            let is_right_limb =
                (bi >= b.clavicle_r && bi <= b.pinky_r) || (bi >= b.thigh_r && bi <= b.toe_r);
            if is_left_limb && px < -0.015 {
                continue;
            }
            if is_right_limb && px > 0.015 {
                continue;
            }
            if is_leg_bone && py > 0.94 {
                continue;
            }
            if bi == b.bust_l && (px < -0.01 || pz < 0.04 || py < 1.05 || py > 1.38) {
                continue;
            }
            if bi == b.bust_r && (px > 0.01 || pz < 0.04 || py < 1.05 || py > 1.38) {
                continue;
            }
            if (bi == b.glute_l || bi == b.glute_r) && (pz > -0.01 || py < 0.72 || py > 1.02) {
                continue;
            }

            let d2 = point_seg_dist_sq([px, py, pz], a, c);
            let falloff = if bi == b.bust_l || bi == b.bust_r {
                0.0028
            } else if (bi >= b.thumb_l && bi <= b.pinky_l) || (bi >= b.thumb_r && bi <= b.pinky_r) {
                0.0004
            } else {
                0.0045
            };
            let w = (-d2 / falloff).exp() + 1e-6 / (d2 + 1e-4);
            scored.push((bi, w));
        }

        if scored.is_empty() {
            scored.push((b.pelvis, 1.0));
        }
        scored.sort_by(|x, y| y.1.total_cmp(&x.1));
        scored.truncate(4);
        let sum: f64 = scored.iter().map(|s| s.1).sum();
        let mut idx_arr = [0_u16; 4];
        let mut w_arr = [0.0_f32; 4];
        let mut f32_sum = 0.0_f32;
        for (k, &(bi, w)) in scored.iter().enumerate() {
            idx_arr[k] = bi as u16;
            let wf = (w / sum) as f32;
            w_arr[k] = wf;
            f32_sum += wf;
        }
        if f32_sum > 0.0 {
            w_arr[0] += 1.0 - f32_sum;
        } else {
            w_arr[0] = 1.0;
        }
        out_idx.push(idx_arr);
        out_w.push(w_arr);
    }

    (out_idx, out_w)
}

fn point_seg_dist_sq(p: [f64; 3], a: [f64; 3], b: [f64; 3]) -> f64 {
    let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let ap = [p[0] - a[0], p[1] - a[1], p[2] - a[2]];
    let len2 = ab[0] * ab[0] + ab[1] * ab[1] + ab[2] * ab[2];
    let t = if len2 <= 1e-12 {
        0.0
    } else {
        ((ap[0] * ab[0] + ap[1] * ab[1] + ap[2] * ab[2]) / len2).clamp(0.0, 1.0)
    };
    let cx = a[0] + ab[0] * t - p[0];
    let cy = a[1] + ab[1] * t - p[1];
    let cz = a[2] + ab[2] * t - p[2];
    cx * cx + cy * cy + cz * cz
}
