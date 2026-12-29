//! A person made of boxes, taken apart into limbs for physics.

use animation_core::figure::Figure;
use animation_core::figure::flinch::Flinch;
use animation_core::figure::legs::Footwork;
use animation_core::figure::limbs::{Bend, LimbShape, Limbs, Placed};
use animation_core::math::{Quat, Transform, Vec3};
use animation_core::skeleton::Pose;
use scene::gltf::{GlbDocument, GlbMesh, GlbNode, GlbPlace, GlbPrimitive, GlbSkin, GlbVrmMetadata};

type At = [f64; 3];

/// Joints of the right half and the middle: name, what it hangs on, where it is, and the box
/// around its part of the body with half its sides. It looks along z, with its arms out.
const HALF: [(&str, &str, At, At, At); 16] = [
    (
        "hips",
        "",
        [0.0, 1.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.17, 0.1, 0.12],
    ),
    (
        "spine",
        "hips",
        [0.0, 1.1, 0.0],
        [0.0, 1.17, 0.0],
        [0.16, 0.07, 0.11],
    ),
    (
        "spine1",
        "spine",
        [0.0, 1.24, 0.0],
        [0.0, 1.3, 0.0],
        [0.17, 0.06, 0.12],
    ),
    (
        "chest",
        "spine1",
        [0.0, 1.36, 0.0],
        [0.0, 1.43, 0.0],
        [0.19, 0.09, 0.12],
    ),
    (
        "neck",
        "chest",
        [0.0, 1.52, 0.0],
        [0.0, 1.55, 0.0],
        [0.05, 0.04, 0.05],
    ),
    (
        "head",
        "neck",
        [0.0, 1.6, 0.0],
        [0.0, 1.71, 0.0],
        [0.08, 0.11, 0.1],
    ),
    (
        "clavicle",
        "chest",
        [0.04, 1.48, 0.0],
        [0.1, 1.48, 0.0],
        [0.06, 0.04, 0.05],
    ),
    (
        "upperarm",
        "clavicle",
        [0.17, 1.46, 0.0],
        [0.31, 1.46, 0.0],
        [0.14, 0.045, 0.045],
    ),
    (
        "forearm",
        "upperarm",
        [0.45, 1.46, 0.0],
        [0.575, 1.46, 0.0],
        [0.125, 0.04, 0.04],
    ),
    (
        "hand",
        "forearm",
        [0.7, 1.46, 0.0],
        [0.75, 1.46, 0.0],
        [0.05, 0.015, 0.045],
    ),
    (
        "finger",
        "hand",
        [0.8, 1.46, 0.0],
        [0.845, 1.46, 0.0],
        [0.045, 0.01, 0.01],
    ),
    (
        "thigh",
        "hips",
        [0.1, 0.95, 0.0],
        [0.1, 0.72, 0.0],
        [0.08, 0.23, 0.08],
    ),
    (
        "calf",
        "thigh",
        [0.1, 0.49, 0.0],
        [0.1, 0.28, 0.0],
        [0.055, 0.21, 0.06],
    ),
    (
        "foot",
        "calf",
        [0.1, 0.08, 0.0],
        [0.1, 0.04, 0.06],
        [0.045, 0.04, 0.12],
    ),
    (
        "toe",
        "foot",
        [0.1, 0.02, 0.18],
        [0.1, 0.02, 0.21],
        [0.04, 0.02, 0.03],
    ),
    (
        "eye",
        "head",
        [0.03, 1.72, 0.1],
        [0.03, 1.72, 0.1],
        [0.01, 0.01, 0.01],
    ),
];

struct Bone {
    name: String,
    parent: Option<usize>,
    at: At,
    middle: At,
    half: At,
}

/// Both halves. Joints off the middle are there twice.
fn bones() -> Vec<Bone> {
    let mut out: Vec<Bone> = Vec::new();
    for side in [1.0, -1.0] {
        for (name, parent, at, middle, half) in HALF {
            let twice = at[0] != 0.0;
            if !twice && side < 0.0 {
                continue;
            }
            let end = if side > 0.0 { "l" } else { "r" };
            let known = |name: &str| {
                let own = out
                    .iter()
                    .position(|bone| bone.name == format!("{name}_{end}"));
                own.or_else(|| out.iter().position(|bone| bone.name == name))
            };
            let turned = |[x, y, z]: At| [x * side, y, z];
            out.push(Bone {
                name: if twice {
                    format!("{name}_{end}")
                } else {
                    name.to_owned()
                },
                parent: known(parent),
                at: turned(at),
                middle: turned(middle),
                half,
            });
        }
    }
    out
}

fn rows(t: [f64; 3], size: f64) -> [[f64; 4]; 4] {
    [
        [size, 0.0, 0.0, t[0]],
        [0.0, size, 0.0, t[1]],
        [0.0, 0.0, size, t[2]],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

/// A file with these bones. All joints count in lengths of `size` metres, with the first one saying
/// so, and the surface in metres.
fn person(bones: &[Bone], size: f64) -> GlbDocument {
    let mut part = GlbPrimitive {
        positions: Vec::new(),
        normals: Vec::new(),
        texcoords: Vec::new(),
        texcoords_1: Vec::new(),
        colors: Vec::new(),
        tangents: Vec::new(),
        joints: Vec::new(),
        weights: Vec::new(),
        indices: Vec::new(),
        material: None,
        morph_targets: Vec::new(),
    };
    let plain = |name: &str| GlbNode {
        name: Some(name.to_owned()),
        parent: None,
        mesh: None,
        skin: None,
        morph_weights: None,
        simpler: Vec::new(),
        place: GlbPlace {
            translation: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
        },
        local_matrix: rows([0.0; 3], 1.0),
        world_matrix: rows([0.0; 3], 1.0),
    };
    let mut nodes = Vec::new();
    let mut inverse_bind = Vec::new();
    for (joint, bone) in bones.iter().enumerate() {
        let first = part.positions.len() as u32;
        for corner in 0..8 {
            let sign = |axis: usize| if corner >> axis & 1 == 1 { 1.0 } else { -1.0 };
            let at = [0, 1, 2].map(|k| (bone.middle[k] + bone.half[k] * sign(k)) as f32);
            part.positions.push(at);
            part.joints.push([joint as u16, 0, 0, 0]);
            part.weights.push([1.0, 0.0, 0.0, 0.0]);
        }
        // Two triangles on each side, whichever way round.
        for axis in 0..3 {
            let (u, v) = (1 << ((axis + 1) % 3), 1 << ((axis + 2) % 3));
            for side in [0, 1 << axis] {
                let corner = |bits: u32| first + side + bits;
                let (a, b, c, d) = (corner(0), corner(u), corner(u | v), corner(v));
                part.indices.extend([a, b, c, a, c, d]);
            }
        }
        let above = bone.parent.map_or([0.0; 3], |parent| bones[parent].at);
        let share = if bone.parent.is_some() { size } else { 1.0 };
        let mut node = plain(&bone.name);
        node.parent = bone.parent;
        node.place.translation = [0, 1, 2].map(|k| ((bone.at[k] - above[k]) / share) as f32);
        if bone.parent.is_none() {
            node.place.scale = [size as f32; 3];
        }
        node.world_matrix = rows(bone.at, size);
        nodes.push(node);
        inverse_bind.push(rows(bone.at.map(|v| -v / size), 1.0 / size));
    }
    let mut body = plain("body");
    (body.mesh, body.skin) = (Some(0), Some(0));
    nodes.push(body);
    GlbDocument {
        meshes: vec![GlbMesh {
            name: None,
            primitives: vec![part],
            morph_weights: Vec::new(),
        }],
        shown: vec![true; nodes.len()],
        nodes,
        materials: Vec::new(),
        textures: Vec::new(),
        samplers: Vec::new(),
        images: Vec::new(),
        skins: vec![GlbSkin {
            name: None,
            joints: (0..bones.len()).collect(),
            inverse_bind,
        }],
        animations: Vec::new(),
        vrm: None::<GlbVrmMetadata>,
    }
}

fn limbs(bones: &[Bone], size: f64) -> (Figure, Limbs) {
    let document = person(bones, size);
    let figure = Figure::from_gltf(&document).unwrap().unwrap();
    let limbs = figure.limbs(&document).unwrap().unwrap();
    (figure, limbs)
}

fn name<'a>(figure: &'a Figure, limbs: &Limbs, limb: usize) -> &'a str {
    &figure.skeleton.joints[limbs.all[limb].joint].name
}

fn find(figure: &Figure, limbs: &Limbs, wanted: &str) -> usize {
    let mut all = 0..limbs.all.len();
    all.find(|limb| name(figure, limbs, *limb) == wanted)
        .unwrap_or_else(|| panic!("no limb {wanted}"))
}

/// Where the end of a limb goes when its hinge turns, as a direction.
fn bent(bend: Bend, limb: Vec3) -> Vec3 {
    let Bend::Hinge { axis, limits } = bend else {
        panic!("{bend:?} is no hinge");
    };
    assert!(limits[0] > -0.3 && limits[1] > 1.8, "{limits:?}");
    Quat::from_axis_angle(axis, 1.0).rotate_vec3(limb)
}

#[test]
fn a_person_has_the_limbs_that_one_would_draw() {
    let (figure, limbs) = limbs(&bones(), 1.0);
    let names: Vec<&str> = (0..limbs.all.len())
        .map(|limb| name(&figure, &limbs, limb))
        .collect();
    println!("{names:?}");
    // Fingers, toes, eyes, the neck and collar bones are part of what they hang on.
    for wanted in ["hips", "head"] {
        assert!(names.contains(&wanted));
    }
    for side in ["l", "r"] {
        for wanted in ["upperarm", "forearm", "hand", "thigh", "calf", "foot"] {
            assert!(names.contains(&format!("{wanted}_{side}").as_str()));
        }
    }
    assert!((14..=17).contains(&names.len()), "{names:?}");
    let share = |name: &str| limbs.all[find(&figure, &limbs, name)].share;
    let all: f64 = limbs.all.iter().map(|limb| limb.share).sum();
    assert!((all - 1.0).abs() < 1e-9);
    assert!(share("thigh_l") > 2.0 * share("calf_l"));
    assert!((share("calf_l") - share("calf_r")).abs() < 1e-3);

    let parent = |name: &str| {
        let limb = limbs.all[find(&figure, &limbs, name)].parent.unwrap();
        self::name(&figure, &limbs, limb)
    };
    assert_eq!(parent("calf_l"), "thigh_l");
    assert_eq!(parent("thigh_r"), "hips");
    assert_ne!(parent("upperarm_l"), "clavicle_l");
    // The thigh stands, 46 cm long and 16 wide.
    let thigh = find(&figure, &limbs, "thigh_l");
    let LimbShape::Capsule { radius, half } = limbs.all[thigh].shape else {
        panic!("{:?}", limbs.all[thigh].shape);
    };
    assert!((half - 0.23).abs() < 0.01, "{half}");
    assert!((0.08..0.1).contains(&radius), "{radius}");
    let (turn, middle) = limbs.rest[thigh];
    assert!(turn.rotate_vec3(Vec3::Y).y.abs() > 0.999);
    assert!((middle - Vec3::new(0.1, 0.72, 0.0)).length() < 0.01);
}

/// As in the bipeds of 3ds Max and Mixamo: collar bones have a good part of the surface, more on one
/// side than on the other, and may hang on the neck.
#[test]
fn both_arms_hang_on_the_chest_whatever_the_shoulders_hang_on() {
    for on in ["chest", "neck"] {
        let mut bones = bones();
        let on = bones.iter().position(|bone| bone.name == on);
        for (end, half) in [("clavicle_l", 0.09), ("clavicle_r", 0.07)] {
            let bone = bones.iter_mut().find(|bone| bone.name == end).unwrap();
            (bone.parent, bone.half[0]) = (on, half);
        }
        for bone in bones.iter_mut().filter(|bone| bone.name == "neck") {
            bone.half[1] = 0.09;
        }
        let (figure, limbs) = limbs(&bones, 1.0);
        for arm in ["upperarm_l", "upperarm_r"] {
            let limb = &limbs.all[find(&figure, &limbs, arm)];
            assert_eq!(name(&figure, &limbs, limb.parent.unwrap()), "chest");
            assert!(matches!(limb.bend, Bend::Cone { .. }), "{:?}", limb.bend);
        }
        let head = &limbs.all[find(&figure, &limbs, "head")];
        // A neck without arms can be a limb.
        let above = name(&figure, &limbs, head.parent.unwrap());
        assert_eq!(above, ["chest", "neck"][usize::from(on == Some(3))]);
        let chest = find(&figure, &limbs, "chest");
        assert_eq!(limbs.guard.trunk(&limbs), Some(chest));
    }
}

/// `Bip01` above `Bip01 Pelvis`, which has all of the surface.
#[test]
fn a_joint_above_the_hips_lies_where_they_lie() {
    let mut bones = bones();
    for bone in &mut bones {
        bone.parent = bone.parent.map_or(Some(0), |parent| Some(parent + 1));
    }
    let empty = Bone {
        name: "root".to_owned(),
        parent: None,
        at: bones[0].at,
        middle: bones[0].at,
        half: [0.0; 3],
    };
    bones.insert(0, empty);
    let (figure, limbs) = limbs(&bones, 1.0);
    assert_eq!(name(&figure, &limbs, 0), "hips");
    let fall = (
        Quat::from_axis_angle(Vec3::X, 1.4),
        Vec3::new(0.5, -0.8, 0.3),
    );
    let fallen: Vec<Placed> = (limbs.rest.iter())
        .map(|(turn, at)| (fall.0 * *turn, fall.0.rotate_vec3(*at) + fall.1))
        .collect();
    let mut pose = figure.skeleton.rest_pose();
    limbs.pose(&figure, &fallen, &mut pose).unwrap();
    let worlds = figure.skeleton.compute_world_transforms(&pose).unwrap();
    for (joint, world) in figure.skeleton.joints.iter().zip(&worlds) {
        let bone = bones.iter().find(|bone| bone.name == joint.name).unwrap();
        let to = fall.0.rotate_vec3(Vec3::from_array(bone.at)) + fall.1;
        let off = (world.translation() - to).length();
        assert!(off < 1e-6, "{} is off by {off}", bone.name);
    }
}

#[test]
fn knees_and_elbows_bend_the_right_way() {
    for front in [1.0, -1.0] {
        // Turned round about the vertical.
        let mut bones = bones();
        for bone in &mut bones {
            for v in [&mut bone.at, &mut bone.middle] {
                (v[0], v[2]) = (v[0] * front, v[2] * front);
            }
        }
        for named in [true, false] {
            if !named {
                for (i, bone) in bones.iter_mut().enumerate() {
                    bone.name = format!("bone{i}");
                }
            }
            let (_, limbs) = limbs(&bones, 1.0);
            assert!(limbs.front.z * front > 0.99, "{:?}", limbs.front);
            let mut hinges = 0;
            for limb in &limbs.all {
                let at = [limb.at.x * front, limb.at.y, limb.at.z];
                let near = |bone: &&(&str, &str, At, At, At)| {
                    (0..3).all(|k| (bone.2[k] - at[k]).abs() < 1e-6)
                };
                // The other half is the same.
                let Some((bone, ..)) = HALF.iter().find(near) else {
                    continue;
                };
                match *bone {
                    "calf" => {
                        let foot = bent(limb.bend, -Vec3::Y);
                        assert!(foot.z * front < -0.8, "{foot:?}");
                        hinges += 1;
                    }
                    "forearm" => {
                        let hand = bent(limb.bend, Vec3::X * front);
                        assert!(hand.z * front > 0.8, "{hand:?}");
                        hinges += 1;
                    }
                    _ => assert!(matches!(limb.bend, Bend::Cone { .. }), "{bone}"),
                }
            }
            assert_eq!(hinges, 2);
        }
    }
}

#[test]
fn a_pose_goes_to_limbs_and_back() {
    for size in [1.0, 0.01] {
        let (figure, limbs) = limbs(&bones(), size);
        let mut pose = figure.skeleton.rest_pose();
        assert_eq!(limbs.placed(&figure, &pose).unwrap().len(), limbs.all.len());
        let same = |a: &[Placed], b: &[Placed]| {
            for (a, b) in a.iter().zip(b) {
                assert!((a.1 - b.1).length() < 1e-6, "{a:?} {b:?}");
                assert!(a.0.angle_between(b.0) < 1e-6, "{a:?} {b:?}");
            }
        };
        same(&limbs.placed(&figure, &pose).unwrap(), &limbs.rest);
        for (i, limb) in limbs.all.iter().enumerate() {
            let local: &mut Transform = &mut pose.locals[limb.joint];
            let axis = Vec3::new(0.3, 1.0, i as f64 - 4.0).normalize();
            let turn = Quat::from_axis_angle(axis, 0.2 + 0.05 * i as f64);
            local.rotation = (local.rotation * turn).normalized();
        }
        pose.locals[0].translation += Vec3::new(1.0, -0.4, 2.0);
        let shapes = limbs.placed(&figure, &pose).unwrap();
        let mut back = figure.skeleton.rest_pose();
        limbs.pose(&figure, &shapes, &mut back).unwrap();
        same(&limbs.placed(&figure, &back).unwrap(), &shapes);
        for (a, b) in pose.locals.iter().zip(&back.locals) {
            assert!((a.translation - b.translation).length() < 1e-6);
            assert!(a.rotation.angle_between(b.rotation) < 1e-6);
        }
    }
}

/// Where the end of a limb is that is away from its joint.
fn tip(limbs: &Limbs, shapes: &[Placed], limb: usize) -> Vec3 {
    let (turn, middle) = shapes[limb];
    let LimbShape::Capsule { half, .. } = limbs.all[limb].shape else {
        return middle;
    };
    let ends = [half, -half].map(|y| middle + turn.rotate_vec3(Vec3::Y * y));
    // The model stands or holds its arms out, so this is the lower or the outer one.
    let out = |at: Vec3| at.x.abs() * 4.0 - at.y;
    if out(ends[0]) > out(ends[1]) {
        ends[0]
    } else {
        ends[1]
    }
}

#[test]
fn somebody_who_is_hit_gives_way_and_comes_back() {
    let (figure, limbs) = limbs(&bones(), 1.0);
    let rest = figure.skeleton.rest_pose();
    let shapes = limbs.placed(&figure, &rest).unwrap();
    let limb = |name: &str| find(&figure, &limbs, name);
    // Runs until it is over and returns how far each limb got at most, with the steps it took.
    let hit = |at: Vec3, push: Vec3, stiff: f64| {
        let mut flinch = Flinch::new(&limbs);
        assert!(flinch.is_over());
        flinch.blow(&limbs, &shapes, at, push, stiff);
        let mut most = vec![Vec3::ZERO; limbs.all.len()];
        let mut steps = 0;
        while !flinch.is_over() {
            flinch.step(1.0 / 60.0);
            let mut pose = rest.clone();
            flinch.bend(&limbs, &figure, &mut pose, 1.0).unwrap();
            let now = limbs.placed(&figure, &pose).unwrap();
            for (index, most) in most.iter_mut().enumerate() {
                let way = tip(&limbs, &now, index) - tip(&limbs, &shapes, index);
                if way.length() > most.length() {
                    *most = way;
                }
            }
            steps += 1;
            assert!(steps < 200);
        }
        (most, steps)
    };
    // A blow from the front on the chest, which would throw a whole body at 1 m/s.
    let chest = Vec3::new(0.05, 1.42, 0.12);
    let (loose, long) = hit(chest, -Vec3::Z, 0.0);
    let head = loose[limb("head")];
    assert!(head.z < -0.04 && head.x.abs() < 0.1, "{head:?}");
    for still in ["hips", "calf_l", "foot_r"] {
        assert!(loose[limb(still)].length() < 1e-9, "{still}");
    }
    let (stiff, short) = hit(chest, -Vec3::Z, 1.0);
    assert!(stiff[limb("head")].length() < 0.7 * head.length());
    assert!(short < long && long < 150, "{short} {long}");

    // On the left hand, the arm goes along, more than the body and the other arm does.
    let (arm, _) = hit(Vec3::new(0.76, 1.46, 0.0), -Vec3::Z * 0.2, 0.3);
    let [hand, body, other] = ["hand_l", "head", "hand_r"].map(|name| arm[limb(name)]);
    assert!(hand.z < -0.05, "{hand:?}");
    assert!(body.length() < 0.3 * hand.length(), "{body:?} {hand:?}");
    assert!(other.length() < 0.6 * hand.length(), "{other:?} {hand:?}");

    // One on the hips from behind leaves the head behind.
    let (hips, _) = hit(Vec3::new(0.0, 1.0, -0.12), Vec3::Z, 0.0);
    assert!(hips[limb("head")].z < -0.03, "{:?}", hips[limb("head")]);
}

#[test]
fn no_blow_bends_a_knee_or_an_elbow_the_wrong_way() {
    let (figure, limbs) = limbs(&bones(), 1.0);
    let shapes = limbs.rest.clone();
    for (name, at, limits) in [
        ("calf_l", [0.1, 0.2, 0.0], [-0.06, 0.8]),
        ("forearm_r", [-0.6, 1.46, 0.0], [-0.06, 0.8]),
    ] {
        let limb = find(&figure, &limbs, name);
        let mut most = [0.0_f64; 2];
        for push in [Vec3::Z, -Vec3::Z] {
            let mut flinch = Flinch::new(&limbs);
            let at = Vec3::new(at[0], at[1], at[2]);
            flinch.blow(&limbs, &shapes, at, push * 3.0, 0.0);
            for _ in 0..90 {
                flinch.step(1.0 / 60.0);
                let mut pose = figure.skeleton.rest_pose();
                flinch.bend(&limbs, &figure, &mut pose, 0.5).unwrap();
                let shapes = limbs.placed(&figure, &pose).unwrap();
                let (_, angle) = limbs.hinge(limb, &shapes).unwrap();
                most = [most[0].min(angle), most[1].max(angle)];
            }
        }
        assert!(
            most[0] >= limits[0] && most[1] < limits[1],
            "{name} {most:?}"
        );
        assert!(most[1] > 0.2, "{name} {most:?}");
    }
    assert_eq!(limbs.hinge(find(&figure, &limbs, "head"), &shapes), None);
}

#[test]
fn hands_reach_for_the_ground_and_the_head_leans_away() {
    let (figure, limbs) = limbs(&bones(), 1.0);
    let trunk = limbs.guard.trunk(&limbs).unwrap();
    let now = &limbs.rest;
    // In front of the chest, a little below, and to the side: whichever way it falls.
    for (x, y, z) in [(0.0, -0.3, 0.9), (0.0, -0.3, -0.9), (0.9, -0.5, 0.2)] {
        let way = Vec3::new(x, y, z).try_normalize(1e-9).unwrap();
        let place = now[trunk].1 + way;
        let turns = limbs.guard.turns(&limbs, now, (place, way), 1.0);
        let turn = |limb: usize| turns.iter().find(|turn| turn.limb == limb).unwrap();
        // What a limb is turned by, seen from what it hangs on, which rests.
        let by = |limb: usize| {
            let [above, own] = turn(limb).pose;
            let parent = limbs.all[limb].parent.unwrap();
            now[parent].0 * above.conjugate() * own * now[limb].0.conjugate()
        };
        for side in ["l", "r"] {
            let [upper, lower] = ["upperarm", "forearm"]
                .map(|part| find(&figure, &limbs, &format!("{part}_{side}")));
            let (shoulder, elbow) = (limbs.all[upper].at, limbs.all[lower].at);
            let hand = tip(&limbs, now, lower);
            // The elbow is ready to give way, and does not bend backward.
            let Bend::Hinge { axis, limits } = limbs.all[lower].bend else {
                panic!("no elbow");
            };
            let bent = by(lower);
            let angle = 2.0 * Vec3::new(bent.x, bent.y, bent.z).dot(axis).atan2(bent.w);
            assert!(
                angle > limits[0] + 0.2 && angle < limits[1],
                "{angle} {limits:?}"
            );
            let hand =
                shoulder + by(upper).rotate_vec3(elbow + bent.rotate_vec3(hand - elbow) - shoulder);
            let to = |from: Vec3| (hand - from).try_normalize(1e-9).unwrap();
            assert!(
                to(shoulder).dot(way) > 0.95,
                "{side} {:?} {way:?}",
                to(shoulder)
            );
        }
        let head = find(&figure, &limbs, "head");
        let leans = by(head).rotate_vec3(Vec3::Y).dot(way);
        assert!(leans < Vec3::Y.dot(way) - 0.2, "{leans}");
    }
}

#[test]
fn arms_go_out_for_whoever_leans() {
    let (figure, limbs) = limbs(&bones(), 1.0);
    let place = |pose: &Pose, name: &str| {
        let joint = figure.skeleton.joint_index(name).unwrap();
        figure.skeleton.compute_world_transforms(pose).unwrap()[joint].translation()
    };
    // With the arms down.
    let mut down = figure.skeleton.rest_pose();
    for (side, turn) in [("l", -1.4), ("r", 1.4)] {
        let joint = figure
            .skeleton
            .joint_index(&format!("upperarm_{side}"))
            .unwrap();
        let sign = place(&down, &format!("upperarm_{side}")).x.signum();
        let turn = if sign > 0.0 {
            -f64::abs(turn)
        } else {
            f64::abs(turn)
        };
        let local = &mut down.locals[joint];
        local.rotation = (Quat::from_axis_angle(Vec3::Z, turn) * local.rotation).normalized();
    }
    let arm = |pose: &Pose, side: &str| {
        let [shoulder, elbow] =
            ["upperarm", "forearm"].map(|n| place(pose, &format!("{n}_{side}")));
        (elbow - shoulder).try_normalize(1e-9).unwrap()
    };
    for lean in [Vec3::Z * 0.4, Vec3::Z * -0.4, Vec3::X * 0.4] {
        let mut pose = down.clone();
        limbs
            .guard
            .throw_out(&limbs, &figure, &mut pose, lean)
            .unwrap();
        for side in ["l", "r"] {
            let (was, now) = (arm(&down, side), arm(&pose, side));
            assert!(was.y < -0.9 && now.y > was.y + 0.25, "{was:?} {now:?}");
            assert!(
                now.dot(lean) < was.dot(lean) + 1e-9 || lean.x != 0.0,
                "{now:?}"
            );
        }
        assert_eq!(place(&pose, "foot_l"), place(&down, "foot_l"));
    }
    let mut pose = down.clone();
    limbs
        .guard
        .throw_out(&limbs, &figure, &mut pose, Vec3::ZERO)
        .unwrap();
    assert_eq!(pose, down);
}

#[test]
fn feet_go_where_a_step_puts_them() {
    // One is stretched by what is above its joints, and comes out the same.
    for size in [1.0, 0.01] {
        let (figure, limbs) = limbs(&bones(), size);
        let legs = limbs.legs.as_ref().unwrap();
        let build = legs.build(1.0);
        assert!((build.height - 1.0).abs() < 0.03, "{build:?}");
        assert!(build.leg > 0.75 && build.leg < build.height);
        assert!(build.foot > 0.05 && build.foot < 0.12);
        let rest = figure.skeleton.rest_pose();
        let old = legs.soles(&figure, &rest).unwrap();
        let hips = |pose: &Pose| figure.skeleton.compute_world_transforms(pose).unwrap()[0];
        for (a, b, up, lean) in [
            ([0.0, 0.0], [0.0, 0.3], 0.1, [0.0, 0.0]),
            ([0.0, -0.3], [0.05, 0.55], 0.0, [0.0, 0.4]),
            ([-0.4, 0.1], [0.1, 0.0], 0.05, [-0.3, 0.1]),
        ] {
            let wanted = [
                old[0] + Vec3::new(a[0], 0.0, a[1]),
                old[1] + Vec3::new(b[0], 0.0, b[1]),
            ];
            let mut work = Footwork {
                soles: wanted.map(|at| Vec3::new(at.x, 0.0, at.z)),
                lean: Vec3::new(lean[0], 0.0, lean[1]),
                part: 1.0,
            };
            work.soles[1].y = up;
            let mut pose = rest.clone();
            legs.stand(&figure, &mut pose, &work).unwrap();
            let new = legs.soles(&figure, &pose).unwrap();
            for (leg, (new, wanted)) in new.iter().zip(wanted).enumerate() {
                let wanted = wanted + Vec3::Y * work.soles[leg].y;
                assert!((*new - wanted).length() < 2e-3, "{leg}: {new:?} {wanted:?}");
            }
            // Hips only go down, and the soles stay as flat as they were.
            let sinks = hips(&rest).translation().y - hips(&pose).translation().y;
            assert!((-1e-9..0.35).contains(&sinks), "{sinks}");
            for name in ["foot_l", "foot_r"] {
                let joint = figure.skeleton.joint_index(name).unwrap();
                let turn = |pose: &Pose| {
                    let world = figure.skeleton.compute_world_transforms(pose).unwrap();
                    world[joint].to_rotation_quat()
                };
                assert!(turn(&rest).angle_between(turn(&pose)) < 1e-4);
            }
            // With nothing of it to be seen nothing changes.
            work.part = 0.0;
            let mut pose = rest.clone();
            legs.stand(&figure, &mut pose, &work).unwrap();
            assert_eq!(pose, rest);
        }
    }
}

#[test]
fn the_limb_next_to_a_place_is_found() {
    let (figure, limbs) = limbs(&bones(), 1.0);
    for (at, wanted) in [
        ([0.1, 0.3, 0.3], "calf_l"),
        ([0.0, 1.95, 0.0], "head"),
        ([-0.58, 1.6, 0.0], "forearm_r"),
        ([-0.1, 0.05, 0.05], "foot_r"),
    ] {
        let limb = limbs.nearest(&limbs.rest, Vec3::new(at[0], at[1], at[2]));
        assert_eq!(name(&figure, &limbs, limb), wanted);
    }
}

#[test]
fn nothing_without_a_surface_has_limbs() {
    let mut document = person(&bones(), 1.0);
    document.meshes[0].primitives[0].indices.clear();
    let figure = Figure::from_gltf(&document).unwrap().unwrap();
    assert!(figure.limbs(&document).unwrap().is_none());
}
