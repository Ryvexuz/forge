//! Figures read from glTF files, and clips that go from one to another.

use std::collections::BTreeMap;

use animation_core::AnimError;
use animation_core::clip::TrackKeys;
use animation_core::figure::Figure;
use animation_core::math::{Quat, Vec3};
use scene::gltf::{GlbDocument, import_gltf_file};

use crate::support::translation;

/// A glTF text file. `numbers` become accessors in their order, of the given type.
fn gltf(nodes: &str, rest: &str, numbers: &[(&str, &[f32])]) -> GlbDocument {
    let (mut views, mut accessors, mut data) = (Vec::new(), Vec::new(), Vec::new());
    for (i, (kind, values)) in numbers.iter().enumerate() {
        let lanes = match *kind {
            "SCALAR" => 1,
            "VEC3" => 3,
            "VEC4" => 4,
            "MAT4" => 16,
            _ => panic!("{kind}"),
        };
        views.push(format!(
            r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#,
            data.len(),
            values.len() * 4
        ));
        accessors.push(format!(
            r#"{{"bufferView":{i},"componentType":5126,"count":{},"type":"{kind}"}}"#,
            values.len() / lanes
        ));
        data.extend(values.iter().flat_map(|v| v.to_le_bytes()));
    }
    let text = format!(
        r#"{{"asset":{{"version":"2.0"}},"extensionsUsed":["KHR_materials_emissive_strength"],
            "buffers":[{{"uri":"all.bin","byteLength":{}}}],"bufferViews":[{}],"accessors":[{}],
            "nodes":[{nodes}]{rest}}}"#,
        data.len(),
        views.join(","),
        accessors.join(",")
    );
    import_gltf_file(text.as_bytes(), |_| Ok(data.clone())).unwrap()
}

fn figure(document: &GlbDocument) -> Figure {
    Figure::from_gltf(document).unwrap().unwrap()
}

/// Where joints are in the model at a time of a clip.
fn at(figure: &Figure, clip: usize, time: f64, joint: &str) -> Vec3 {
    let pose = figure.clips[clip].sample(&figure.skeleton, time, false);
    let world = figure.skeleton.compute_world_transforms(&pose).unwrap();
    let joint = figure.skeleton.joint_index(joint).unwrap();
    figure.above(joint).mul_mat(world[joint]).translation()
}

fn near(a: Vec3, b: [f64; 3], most: f64) {
    let off = (a - Vec3::new(b[0], b[1], b[2])).length();
    assert!(off <= most, "{a:?} is {off} from {b:?}");
}

const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;

#[test]
fn a_file_without_a_skin_has_a_skeleton_of_what_moves() {
    // A mill stands on a hill; its wheel turns, and so does the sail on the wheel.
    let mut document = gltf(
        r#"{"name":"hill","translation":[0,5,0],"children":[1,3]},
           {"name":"wheel","translation":[0,2,0],"children":[2]},
           {"name":"sail","translation":[1,0,0],"mesh":0},
           {"name":"rock","mesh":0}"#,
        r#","meshes":[{"primitives":[{"attributes":{"POSITION":2}}]}],
            "animations":[{"name":"turn","samplers":[{"input":0,"output":1}],
            "channels":[{"sampler":0,"target":{"node":1,"path":"rotation"}},
                        {"sampler":0,"target":{"path":"pointer","extensions":{}}}]}]"#,
        &[
            ("SCALAR", &[0.0, 1.0]),
            ("VEC4", &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, HALF, HALF]),
            ("VEC3", &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
        ],
    );
    document.skin_moving_parts();
    // The sail hangs on its node. The rock keeps its mesh without joints, so the sail has a copy.
    let sail = &document.nodes[2];
    assert_eq!((sail.mesh, sail.skin), (Some(1), Some(0)));
    assert_eq!(
        document.meshes[1].primitives[0].weights[2],
        [1.0, 0.0, 0.0, 0.0]
    );
    assert_eq!(
        (document.nodes[3].mesh, document.nodes[3].skin),
        (Some(0), None)
    );
    assert!(document.meshes[0].primitives[0].joints.is_empty());

    let mill = figure(&document);
    let names: Vec<_> = (mill.skeleton.joints.iter())
        .map(|j| j.name.as_str())
        .collect();
    assert_eq!(names, ["wheel", "sail"]);
    near(at(&mill, 0, 0.0, "sail"), [1.0, 7.0, 0.0], 1e-6);
    near(at(&mill, 0, 1.0, "sail"), [0.0, 8.0, 0.0], 1e-6);
    // The matrix for the skin puts the mesh where the node is.
    let pose = mill.clips[0].sample(&mill.skeleton, 1.0, false);
    let skins = mill.skin_matrices(&pose).unwrap();
    assert_eq!(skins.len(), 1);
    near(
        skins[0].transform_point(Vec3::new(1.0, 0.0, 0.0)),
        [0.0, 9.0, 0.0],
        1e-6,
    );

    let still = gltf(r#"{"name":"rock"}"#, "", &[("SCALAR", &[0.0])]);
    assert!(Figure::from_gltf(&still).unwrap().is_none());
}

#[test]
fn several_skins_share_one_skeleton_in_any_order_of_joints() {
    // The children come first in the file, two joints have the same name, and between the hips and
    // the foot is a node that no skin names.
    let document = gltf(
        r#"{"name":"bone","translation":[0,-1,0]},
           {"name":"between","translation":[0,-1,0],"children":[0]},
           {"name":"bone","translation":[0,3,0],"children":[1]},
           {"name":"armature","scale":[2,2,2],"children":[2]}"#,
        r#","skins":[{"joints":[0,2]},{"joints":[2],"inverseBindMatrices":0}]"#,
        &[(
            "MAT4",
            &[
                1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, -6.0, 0.0, 1.0,
            ],
        )],
    );
    let figure = figure(&document);
    let joints = &figure.skeleton.joints;
    let names: Vec<_> = joints.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(names, ["bone", "between", "bone (2)"]);
    assert_eq!(joints[2].parent, Some(1));
    let skins = figure.skin_matrices(&figure.skeleton.rest_pose()).unwrap();
    let points: Vec<Vec3> = skins.iter().map(|m| m.translation()).collect();
    // Foot and hips of the first skin, then the hips of the second.
    near(points[0], [0.0, 2.0, 0.0], 1e-9);
    near(points[1], [0.0, 6.0, 0.0], 1e-9);
    near(points[2], [0.0, -6.0, 0.0], 1e-9);
}

#[test]
fn keys_keep_their_kind() {
    let document = gltf(
        r#"{"name":"a"}"#,
        r#","animations":[{"samplers":[
              {"input":0,"output":1,"interpolation":"STEP"},
              {"input":0,"output":2,"interpolation":"CUBICSPLINE"}],
            "channels":[{"sampler":0,"target":{"node":0,"path":"scale"}},
                        {"sampler":1,"target":{"node":0,"path":"translation"}}]}]"#,
        &[
            ("SCALAR", &[0.0, 2.0]),
            ("VEC3", &[1.0, 1.0, 1.0, 2.0, 2.0, 2.0]),
            (
                "VEC3",
                &[
                    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, //
                    1.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0,
                ],
            ),
        ],
    );
    let figure = figure(&document);
    let clip = &figure.clips[0];
    assert_eq!((clip.name.as_str(), clip.duration), ("clip 0", 2.0));
    let track = &clip.tracks[0];
    assert!(matches!(&track.scale, Some(TrackKeys::Step(keys)) if keys.len() == 2));
    assert!(matches!(&track.translation, Some(TrackKeys::CubicSpline(keys)) if keys.len() == 2));
    // A straight line at one metre per second.
    near(at(&figure, 0, 0.5, "a"), [0.5, 0.0, 0.0], 1e-6);
}

/// Legs, a spine and an arm that a clip lifts by a quarter turn, while the hips go ahead by a metre
/// and the root by two. Sizes are multiplied by `size`; the arm hangs down by `down` degrees. With
/// `z_up` the joints count height along z, in centimetres, and the node above them makes up for it.
fn person(names: [&str; 6], size: f32, down: f32, z_up: bool) -> GlbDocument {
    let [root, hips, foot, chest, arm, hand] = names;
    let unit = if z_up { 100.0 * size } else { size };
    let v = |x: f32, y: f32, z: f32| {
        let [x, y, z] = [x, y, z].map(|v| v * unit);
        if z_up { [x, -z, y] } else { [x, y, z] }
    };
    // About the axis from back to front.
    let q = |degrees: f32| {
        let (sin, cos) = (degrees.to_radians() / 2.0).sin_cos();
        if z_up {
            [0.0, -sin, 0.0, cos]
        } else {
            [0.0, 0.0, sin, cos]
        }
    };
    let armature = if z_up {
        format!(
            r#""rotation":[{},0,0,{HALF}],"scale":[0.01,0.01,0.01],"#,
            -HALF
        )
    } else {
        String::new()
    };
    let nodes = format!(
        r#"{{"name":"{root}","children":[1]}},
           {{"name":"{hips}","translation":{:?},"children":[2,3]}},
           {{"name":"{foot}","translation":{:?}}},
           {{"name":"{chest}","translation":{:?},"children":[4]}},
           {{"name":"{arm}","translation":{:?},"rotation":{:?},"children":[5]}},
           {{"name":"{hand}","translation":{:?}}},
           {{"name":"armature",{armature}"children":[0]}}"#,
        v(0.0, 1.0, 0.0),
        v(0.0, -0.95, 0.0),
        v(0.0, 0.5, 0.0),
        v(0.2, 0.0, 0.0),
        q(-down),
        v(0.6, 0.0, 0.0),
    );
    let turns = [q(-down), q(90.0 - down)].concat();
    let hips = [v(0.0, 1.0, 0.0), v(0.0, 1.0, 1.0)].concat();
    let root = [v(0.0, 0.0, 0.0), v(0.0, 0.0, 2.0)].concat();
    gltf(
        &nodes,
        r#","skins":[{"joints":[0,1,2,3,4,5]}],
            "animations":[{"name":"lift","samplers":[
              {"input":0,"output":1},{"input":0,"output":2},{"input":0,"output":3}],
            "channels":[{"sampler":0,"target":{"node":4,"path":"rotation"}},
                        {"sampler":1,"target":{"node":1,"path":"translation"}},
                        {"sampler":2,"target":{"node":0,"path":"translation"}}]}]"#,
        &[
            ("SCALAR", &[0.0, 1.0]),
            ("VEC4", &turns),
            ("VEC3", &hips),
            ("VEC3", &root),
        ],
    )
}

const OURS: [&str; 6] = ["Root", "Hips", "Foot", "Chest", "Arm", "Hand"];

#[test]
fn a_clip_goes_to_a_figure_of_another_size_unit_and_stance() {
    let names = [
        "mixamorig:Root",
        "mixamorig:Hips",
        "mixamorig:Foot",
        "mixamorig:Chest",
        "mixamorig:Arm",
        "mixamorig:Hand",
    ];
    let source = figure(&person(names, 1.0, 0.0, true));
    near(at(&source, 0, 1.0, names[1]), [0.0, 1.0, 3.0], 1e-5);
    near(at(&source, 0, 1.0, names[5]), [0.2, 2.1, 3.0], 1e-5);

    // Twice as tall, with its arms at 45 degrees.
    let names = ["root", "hips", "foot", "chest", "arm", "hand"];
    let tall = figure(&person(names, 2.0, 45.0, false));
    let clip = tall
        .adopt(&source.clips[0], &source, &BTreeMap::new())
        .unwrap();
    let mut with = tall.clone();
    with.clips = vec![clip];
    // It begins like the other, with the arm held out.
    near(at(&with, 0, 0.0, "hand"), [1.6, 3.0, 0.0], 1e-3);
    near(at(&with, 0, 0.0, "foot"), [0.0, 0.1, 0.0], 1e-3);
    // Everything goes twice as far, and the arm points up.
    near(at(&with, 0, 1.0, "root"), [0.0, 0.0, 4.0], 1e-3);
    near(at(&with, 0, 1.0, "hips"), [0.0, 2.0, 6.0], 1e-3);
    near(at(&with, 0, 1.0, "hand"), [0.4, 4.2, 6.0], 1e-3);
    near(at(&with, 0, 0.5, "hips"), [0.0, 2.0, 3.0], 1e-3);
}

#[test]
fn a_clip_fits_the_same_skeleton_as_it_is() {
    let one = figure(&person(OURS, 1.0, 0.0, false));
    let clip = one.adopt(&one.clips[0], &one, &BTreeMap::new()).unwrap();
    assert_eq!(clip, one.clips[0]);
}

#[test]
fn packed_clips_go_to_other_figures_too() {
    let mut raw = figure(&person(OURS, 1.0, 0.0, false));
    let times = || (0..=300).map(|i| f64::from(i) / 30.0);
    let mut long = raw.clips[0].clone();
    long.duration = 10.0;
    long.tracks = OURS[1..]
        .iter()
        .map(|joint| translation(joint, &[]))
        .collect();
    for (own, track) in long.tracks.iter_mut().enumerate() {
        let joint = raw.skeleton.joint_index(OURS[own + 1]).unwrap();
        let rest = raw.skeleton.joints[joint].rest.translation;
        let turn = |time: f64| {
            let angle = 0.5 * (time * (1.0 + 0.3 * own as f64)).sin();
            (time, Quat::from_axis_angle(Vec3::Z, angle))
        };
        track.translation = Some(TrackKeys::Linear(times().map(|t| (t, rest)).collect()));
        track.rotation = Some(TrackKeys::Linear(times().map(turn).collect()));
    }
    raw.clips = vec![long];
    let mut small = raw.clone();
    small.pack().unwrap();
    assert!(small.clips[0].tracks.is_empty());

    let same = figure(&person(OURS, 1.0, 0.0, false));
    let names = ["root", "hips", "foot", "chest", "arm", "hand"];
    let tall = figure(&person(names, 2.0, 45.0, false));
    for (other, joints, most) in [(&same, OURS, 0.0002), (&tall, names, 0.0006)] {
        let [a, b] = [&raw, &small].map(|from| {
            let clip = other.adopt(&from.clips[0], from, &BTreeMap::new()).unwrap();
            let mut with = other.clone();
            with.clips = vec![clip];
            with
        });
        // The one with the same joints shares what is packed.
        assert_eq!(b.clips[0].recording.is_some(), joints == OURS);
        for i in 0..100 {
            let time = f64::from(i) * 0.0987;
            for joint in joints {
                let (a, b) = (at(&a, 0, time, joint), at(&b, 0, time, joint));
                near(b, a.to_array(), most);
            }
        }
    }
}

#[test]
fn joints_with_other_names_are_paired_by_hand() {
    let source = figure(&person(["r", "p", "f", "c", "a", "h"], 1.0, 0.0, false));
    let target = figure(&person(OURS, 1.0, 0.0, false));
    let refused = |joints: &BTreeMap<String, String>, wanted: &str| {
        let error = target.adopt(&source.clips[0], &source, joints).unwrap_err();
        let AnimError::InvalidInput(message) = error else {
            panic!("{error:?}");
        };
        assert!(message.contains(wanted), "{message}");
    };
    refused(&BTreeMap::new(), "no joint has the same name");
    refused(&BTreeMap::from([("a".into(), "Tail".into())]), "`Tail`");
    let names = ["r", "p", "f", "c", "a", "h"].into_iter().zip(OURS);
    let joints = names.map(|(a, b)| (a.to_owned(), b.to_owned())).collect();
    let clip = target.adopt(&source.clips[0], &source, &joints).unwrap();
    let mut with = target.clone();
    with.clips = vec![clip];
    for joint in OURS {
        let place = at(&target, 0, 0.7, joint).to_array();
        near(at(&with, 0, 0.7, joint), place, 2e-3);
    }
}

/// Bones named `bones`, and two meshes on them: a face that hangs on the second bone, with the
/// shapes `a` and `b`, and teeth beside it that only have `b`. In the clip the face goes to half of
/// the first shape in a second and to all of the second.
fn face(bones: [&str; 2], [a, b]: [&str; 2]) -> GlbDocument {
    let mut document = gltf(
        &format!(
            r#"{{"name":"{}","translation":[0,1,0],"children":[1]}},
               {{"name":"{}","translation":[0,0.5,0]}},
               {{"name":"face","mesh":0,"skin":0,"weights":[0.0,0.25]}},
               {{"name":"teeth","mesh":1}}"#,
            bones[0], bones[1]
        ),
        &format!(
            r#","skins":[{{"joints":[0,1]}}],
            "meshes":[{{"extras":{{"targetNames":["{a}","{b}"]}},"primitives":[
                {{"attributes":{{"POSITION":2}},"targets":[{{"POSITION":3}},{{"POSITION":3}}]}}]}},
                {{"extras":{{"targetNames":["{b}"]}},"primitives":[
                {{"attributes":{{"POSITION":2}},"targets":[{{"POSITION":3}}]}}]}}],
            "animations":[{{"name":"laugh",
                "samplers":[{{"input":0,"output":1}},
                    {{"input":0,"output":4,"interpolation":"CUBICSPLINE"}}],
                "channels":[{{"sampler":0,"target":{{"node":2,"path":"weights"}}}},
                    {{"sampler":1,"target":{{"node":3,"path":"weights"}}}}]}}]"#
        ),
        &[
            ("SCALAR", &[0.0, 1.0]),
            ("SCALAR", &[0.0, 0.0, 0.5, 1.0]),
            ("VEC3", &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            ("VEC3", &[0.0, 0.0, 0.0, 0.0, 0.1, 0.0, 0.0, 0.0, 0.0]),
            ("SCALAR", &[0.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
        ],
    );
    // All that moves hangs on the second bone, and the rest on the first.
    let skin = &mut document.meshes[0].primitives[0];
    skin.joints = vec![[0; 4], [1, 0, 0, 0], [0; 4]];
    skin.weights = vec![[1.0, 0.0, 0.0, 0.0]; 3];
    document
}

fn weights(figure: &Figure, clip: usize, time: f64) -> Vec<f32> {
    let pose = figure.clips[clip].sample(&figure.skeleton, time, false);
    figure.shape_weights(&pose)
}

#[test]
fn faces_change_their_shape() {
    let document = face(["body", "head"], ["blink", "smile"]);
    let laughing = figure(&document);
    let slots: Vec<_> = document.morph_slots().collect();
    assert_eq!(slots, [(2, 0, 0.0), (2, 1, 0.25), (3, 0, 0.0)]);
    let shapes: Vec<&str> = laughing.shapes().collect();
    assert_eq!(shapes, ["blink", "smile", "smile"]);
    let rest = laughing.skeleton.rest_pose();
    assert_eq!(laughing.shape_weights(&rest), [0.0, 0.25, 0.0]);
    assert_eq!(weights(&laughing, 0, 0.5), [0.25, 0.5, 0.5]);
    assert_eq!(weights(&laughing, 0, 1.0), [0.5, 1.0, 1.0]);

    // They hang on what holds them, so that a mask for the head has them.
    let joints = &laughing.skeleton.joints;
    let above = |name: &str| {
        let joint = laughing.skeleton.joint_index(name).unwrap();
        joints[joint].parent.map(|p| joints[p].name.as_str())
    };
    assert_eq!(above("shape blink"), Some("head"));
    assert_eq!(above("shape smile"), Some("head"));
    assert_eq!(above("shape smile (2)"), None, "nothing holds the teeth");
    // Joints of the skin are where they are without shapes.
    assert_eq!(laughing.skin_matrices(&rest).unwrap().len(), 2);
}

#[test]
fn a_face_is_taken_over_with_and_without_a_body() {
    let source = figure(&face(
        ["mixamorig:Body", "mixamorig:Head"],
        ["Blink", "Smile"],
    ));
    let take = |target: &Figure| {
        let clip = target.adopt(&source.clips[0], &source, &BTreeMap::new());
        let mut with = target.clone();
        with.clips = vec![clip.unwrap()];
        weights(&with, 0, 1.0)
    };
    // The names of the joints and the order of the shapes differ.
    let target = figure(&face(["body", "head"], ["smile", "blink"]));
    assert_eq!(take(&target), [1.0, 0.5, 0.5]);
    // Another skeleton altogether.
    let target = figure(&face(["trunk", "skull"], ["blink", "smile"]));
    assert_eq!(take(&target), [0.5, 1.0, 1.0]);
    // Nothing in common.
    let target = figure(&face(["trunk", "skull"], ["frown", "wink"]));
    let clip = target.adopt(&source.clips[0], &source, &BTreeMap::new());
    assert!(clip.is_err());
}

#[test]
fn a_model_of_which_only_the_shape_changes_is_a_figure() {
    let document = gltf(
        r#"{"name":"drop","mesh":0}"#,
        r#","meshes":[{"primitives":[{"attributes":{"POSITION":0},"targets":[{"POSITION":0}]}]}]"#,
        &[("VEC3", &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0])],
    );
    let drop = figure(&document);
    assert_eq!(drop.shapes().collect::<Vec<_>>(), ["shape 0"]);
    assert_eq!(drop.shape_weights(&drop.skeleton.rest_pose()), [0.0]);
}
