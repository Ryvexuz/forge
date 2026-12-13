use rigging_tools::{
    RigProject, SkinWeightTable, WalkClip, default_biped_mesh_vertices, default_biped_skeleton,
};

fn input() -> String {
    let skeleton = default_biped_skeleton();
    let vertices = default_biped_mesh_vertices(&skeleton);
    RigProject {
        weights: SkinWeightTable::bind_by_distance(&skeleton, &vertices, 100).unwrap(),
        skeleton,
        clip: WalkClip::authored_biped_walk(1.),
    }
    .to_canonical_string()
}

fn reject(old: &str, new: &str) {
    let src = input();
    assert!(src.contains(old));
    assert!(RigProject::from_canonical_string(&src).is_ok());
    assert!(
        RigProject::from_canonical_string(&src.replacen(old, new, 1)).is_err(),
        "accepted {new}"
    );
}

#[test]
fn bad_bone_count() {
    reject("BONES 14", "BONES 15");
}

#[test]
fn bad_vertex_count() {
    reject("VERTICES 28", "VERTICES 27");
}

#[test]
fn bad_key_count() {
    reject(" 65\nKEY ", " 62\nKEY ");
}

#[test]
fn wrong_weight_vertex() {
    reject("W 1 4 ", "W 0 4 ");
}

#[test]
fn invalid_negative_parent() {
    reject("BONE pelvis -1 ", "BONE pelvis -2 ");
}

#[test]
fn broken_parent_chain() {
    let mut rig = RigProject::from_canonical_string(&input()).unwrap();
    rig.skeleton.bones[0].parent = Some(1);
    rig.skeleton.bones[1].parent = Some(500);
    assert!(rig.skeleton.validate(256).is_err());
    assert!(RigProject::from_canonical_string(&rig.to_canonical_string()).is_err());
}

#[test]
fn unknown_influence_bone() {
    let mut rig = RigProject::from_canonical_string(&input()).unwrap();
    rig.weights.influences[0][0].bone = 1000;
    assert!(RigProject::from_canonical_string(&rig.to_canonical_string()).is_err());
}

#[test]
fn oversized_count() {
    reject("W 0 4 ", &format!("W 0 {} ", usize::MAX));
}

#[test]
fn duplicate_weight_bone() {
    let mut rig = RigProject::from_canonical_string(&input()).unwrap();
    let row = &mut rig.weights.influences[0];
    row[1].bone = row[0].bone;
    assert!(RigProject::from_canonical_string(&rig.to_canonical_string()).is_err());
}

#[test]
fn invalid_clip_times() {
    let mut rig = RigProject::from_canonical_string(&input()).unwrap();
    rig.clip.keys.swap(4, 5);
    assert!(RigProject::from_canonical_string(&rig.to_canonical_string()).is_err());
    rig.clip.keys.truncate(1);
    assert!(RigProject::from_canonical_string(&rig.to_canonical_string()).is_err());
}
