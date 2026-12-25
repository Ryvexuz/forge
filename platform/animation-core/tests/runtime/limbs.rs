//! A person made of boxes, taken apart into limbs for physics.

use animation_core::figure::Figure;
use animation_core::figure::limbs::{Bend, LimbShape, Limbs, Placed};
use animation_core::math::{Quat, Transform, Vec3};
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

#[test]
fn nothing_without_a_surface_has_limbs() {
    let mut document = person(&bones(), 1.0);
    document.meshes[0].primitives[0].indices.clear();
    let figure = Figure::from_gltf(&document).unwrap().unwrap();
    assert!(figure.limbs(&document).unwrap().is_none());
}
