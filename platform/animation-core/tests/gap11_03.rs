use animation_core::AnimError;
use animation_core::clip::{
    CubicKey, InterpolationMode, SampledClip, SampledJointTrack, TrackKeys,
    sample_cubic_hermite_quat, sample_cubic_hermite_vec3,
};
use animation_core::gltf_import::{
    import_rigged_glb, import_rigged_glb_rich, import_rigged_gltf, import_rigged_gltf_rich,
    parse_glb,
};
use animation_core::ik::{FabrikConfig, solve_fabrik_ik};
use animation_core::math::{Mat4, Quat, Transform, Vec3};
use animation_core::skeleton::{Joint, Skeleton};

const GLB_MAGIC: u32 = 0x4654_6C67;
const GLB_CHUNK_JSON: u32 = 0x4E4F_534A;
const GLB_CHUNK_BIN: u32 = 0x004E_4942;

fn push_padded_chunk(out: &mut Vec<u8>, chunk_type: u32, payload: &[u8], pad_byte: u8) {
    let pad = (4 - (payload.len() % 4)) % 4;
    let chunk_len = (payload.len() + pad) as u32;
    out.extend_from_slice(&chunk_len.to_le_bytes());
    out.extend_from_slice(&chunk_type.to_le_bytes());
    out.extend_from_slice(payload);
    out.resize(out.len() + pad, pad_byte);
}

fn build_glb_from_chunks(chunks: &[(u32, &[u8], u8)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // length patched below
    for &(chunk_type, payload, pad_byte) in chunks {
        push_padded_chunk(&mut out, chunk_type, payload, pad_byte);
    }
    let total_len = out.len() as u32;
    out[8..12].copy_from_slice(&total_len.to_le_bytes());
    out
}

fn build_glb(json: &str, bin: &[u8]) -> Vec<u8> {
    if bin.is_empty() {
        build_glb_from_chunks(&[(GLB_CHUNK_JSON, json.as_bytes(), b' ')])
    } else {
        build_glb_from_chunks(&[
            (GLB_CHUNK_JSON, json.as_bytes(), b' '),
            (GLB_CHUNK_BIN, bin, 0u8),
        ])
    }
}

fn push_f32s(bin: &mut Vec<u8>, vals: &[f32]) -> (usize, usize) {
    let offset = bin.len();
    for &v in vals {
        bin.extend_from_slice(&v.to_le_bytes());
    }
    (offset, bin.len() - offset)
}

fn push_i8s(bin: &mut Vec<u8>, vals: &[i8]) -> (usize, usize) {
    let offset = bin.len();
    for &v in vals {
        bin.extend_from_slice(&v.to_le_bytes());
    }
    (offset, bin.len() - offset)
}

fn push_u8s(bin: &mut Vec<u8>, vals: &[u8]) -> (usize, usize) {
    let offset = bin.len();
    bin.extend_from_slice(vals);
    (offset, bin.len() - offset)
}

fn push_i16s(bin: &mut Vec<u8>, vals: &[i16]) -> (usize, usize) {
    let offset = bin.len();
    for &v in vals {
        bin.extend_from_slice(&v.to_le_bytes());
    }
    (offset, bin.len() - offset)
}

fn push_u16s(bin: &mut Vec<u8>, vals: &[u16]) -> (usize, usize) {
    let offset = bin.len();
    for &v in vals {
        bin.extend_from_slice(&v.to_le_bytes());
    }
    (offset, bin.len() - offset)
}

fn align4(bin: &mut Vec<u8>) {
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
}

fn mat4_identity_f32() -> [f32; 16] {
    [
        1.0, 0.0, 0.0, 0.0, // col 0
        0.0, 1.0, 0.0, 0.0, // col 1
        0.0, 0.0, 1.0, 0.0, // col 2
        0.0, 0.0, 0.0, 1.0, // col 3
    ]
}

fn mat4_translate_f32(x: f32, y: f32, z: f32) -> [f32; 16] {
    [
        1.0, 0.0, 0.0, 0.0, // col 0
        0.0, 1.0, 0.0, 0.0, // col 1
        0.0, 0.0, 1.0, 0.0, // col 2
        x, y, z, 1.0, // col 3
    ]
}

fn simple_two_joint_skeleton() -> Skeleton {
    Skeleton::new(vec![
        Joint {
            name: "root".into(),
            parent: None,
            rest: Transform::IDENTITY,
            inverse_bind: Mat4::IDENTITY,
        },
        Joint {
            name: "child".into(),
            parent: Some(0),
            rest: Transform {
                translation: Vec3::new(0.0, 1.0, 0.0),
                ..Transform::IDENTITY
            },
            inverse_bind: Mat4::from_trs(Vec3::new(0.0, -1.0, 0.0), Quat::IDENTITY, Vec3::ONE),
        },
    ])
    .unwrap()
}

fn build_rigged_fixture(interpolation: &str, extra_bin_pad: bool) -> (String, Vec<u8>) {
    let mut bin = Vec::new();
    let mut ibms = Vec::with_capacity(32);
    ibms.extend_from_slice(&mat4_identity_f32());
    ibms.extend_from_slice(&mat4_translate_f32(0.0, -1.0, 0.0));
    let (ibm_off, ibm_len) = push_f32s(&mut bin, &ibms);
    let (t_off, t_len) = push_f32s(&mut bin, &[0.0, 1.0, 2.0]);

    let (pos_vals, pos_count): (Vec<f32>, usize) = if interpolation == "CUBICSPLINE" {
        (
            vec![
                0.0, 0.0, 0.0, // k0 in
                0.0, 0.0, 0.0, // k0 val
                0.5, 1.0, -0.5, // k0 out
                0.5, -1.0, 0.5, // k1 in
                1.0, 2.0, -1.0, // k1 val
                -0.25, 0.75, 0.25, // k1 out
                0.0, 0.0, 0.0, // k2 in
                2.0, 0.5, 1.5, // k2 val
                0.0, 0.0, 0.0, // k2 out
            ],
            9,
        )
    } else {
        (
            vec![
                0.0, 0.0, 0.0, // k0
                1.0, 2.0, -1.0, // k1
                2.0, 0.5, 1.5, // k2
            ],
            3,
        )
    };
    let (pos_off, pos_len) = push_f32s(&mut bin, &pos_vals);

    let q0 = Quat::IDENTITY;
    let q1 = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), std::f64::consts::FRAC_PI_2);
    let q2 = Quat::from_axis_angle(Vec3::new(1.0, 0.0, 0.0), std::f64::consts::FRAC_PI_2);
    let (rot_vals, rot_count): (Vec<f32>, usize) = if interpolation == "CUBICSPLINE" {
        (
            vec![
                0.0,
                0.0,
                0.0,
                0.0, // k0 in
                q0.x as f32,
                q0.y as f32,
                q0.z as f32,
                q0.w as f32, // k0 val
                0.1,
                0.2,
                0.0,
                -0.1, // k0 out
                -0.1,
                0.15,
                0.05,
                0.0, // k1 in
                q1.x as f32,
                q1.y as f32,
                q1.z as f32,
                q1.w as f32, // k1 val
                0.2,
                -0.1,
                0.1,
                0.05, // k1 out
                0.0,
                0.0,
                0.0,
                0.0, // k2 in
                q2.x as f32,
                q2.y as f32,
                q2.z as f32,
                q2.w as f32, // k2 val
                0.0,
                0.0,
                0.0,
                0.0, // k2 out
            ],
            9,
        )
    } else {
        (
            vec![
                q0.x as f32,
                q0.y as f32,
                q0.z as f32,
                q0.w as f32, // k0
                q1.x as f32,
                q1.y as f32,
                q1.z as f32,
                q1.w as f32, // k1
                q2.x as f32,
                q2.y as f32,
                q2.z as f32,
                q2.w as f32, // k2
            ],
            3,
        )
    };
    let (rot_off, rot_len) = push_f32s(&mut bin, &rot_vals);

    if extra_bin_pad {
        // Deliberately make BIN length non-multiple of 4 to test GLB zero padding.
        bin.push(0xAA);
    }

    let json = format!(
        r#"{{
  "asset": {{ "version": "2.0" }},
  "buffers": [{{ "byteLength": {buf_len} }}],
  "bufferViews": [
    {{ "buffer": 0, "byteOffset": {ibm_off}, "byteLength": {ibm_len} }},
    {{ "buffer": 0, "byteOffset": {t_off}, "byteLength": {t_len} }},
    {{ "buffer": 0, "byteOffset": {pos_off}, "byteLength": {pos_len} }},
    {{ "buffer": 0, "byteOffset": {rot_off}, "byteLength": {rot_len} }}
  ],
  "accessors": [
    {{ "bufferView": 0, "componentType": 5126, "count": 2, "type": "MAT4" }},
    {{ "bufferView": 1, "componentType": 5126, "count": 3, "type": "SCALAR" }},
    {{ "bufferView": 2, "componentType": 5126, "count": {pos_count}, "type": "VEC3" }},
    {{ "bufferView": 3, "componentType": 5126, "count": {rot_count}, "type": "VEC4" }}
  ],
  "nodes": [
    {{ "name": "root", "translation": [0.0, 0.0, 0.0], "children": [1] }},
    {{ "name": "child", "translation": [0.0, 1.0, 0.0] }}
  ],
  "skins": [{{ "joints": [0, 1], "inverseBindMatrices": 0 }}],
  "animations": [{{
    "name": "action",
    "samplers": [
      {{ "input": 1, "output": 2, "interpolation": "{interpolation}" }},
      {{ "input": 1, "output": 3, "interpolation": "{interpolation}" }}
    ],
    "channels": [
      {{ "sampler": 0, "target": {{ "node": 0, "path": "translation" }} }},
      {{ "sampler": 1, "target": {{ "node": 1, "path": "rotation" }} }}
    ]
  }}]
}}"#,
        buf_len = bin.len()
    );
    (json, bin)
}

fn eval_hermite_basis(u: f64, dt: f64) -> (f64, f64, f64, f64) {
    let u2 = u * u;
    let u3 = u2 * u;
    let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
    let h10 = dt * (u3 - 2.0 * u2 + u);
    let h01 = -2.0 * u3 + 3.0 * u2;
    let h11 = dt * (u3 - u2);
    (h00, h10, h01, h11)
}

fn assert_vec3_close(actual: Vec3, expected: Vec3, tol: f64, ctx: &str) {
    let err = actual.distance(expected);
    assert!(
        err <= tol,
        "{ctx}: expected {expected:?}, got {actual:?} (err={err} > {tol})"
    );
}

fn assert_quat_close(actual: Quat, expected: Quat, tol: f64, ctx: &str) {
    let d_pos = ((actual.x - expected.x).powi(2)
        + (actual.y - expected.y).powi(2)
        + (actual.z - expected.z).powi(2)
        + (actual.w - expected.w).powi(2))
    .sqrt();
    let d_neg = ((actual.x + expected.x).powi(2)
        + (actual.y + expected.y).powi(2)
        + (actual.z + expected.z).powi(2)
        + (actual.w + expected.w).powi(2))
    .sqrt();
    let err = d_pos.min(d_neg);
    assert!(
        err <= tol,
        "{ctx}: expected {expected:?}, got {actual:?} (err={err} > {tol})"
    );
}

#[test]
fn glb_round_trip_matches_gltf_and_rich_fixture() {
    let (json, bin) = build_rigged_fixture("LINEAR", true);
    assert!(
        !json.len().is_multiple_of(4) || !bin.len().is_multiple_of(4),
        "fixture must exercise 4-byte padding"
    );
    let glb = build_glb(&json, &bin);

    // Classic importer parity.
    let from_gltf = import_rigged_gltf(&json, &bin).unwrap();
    let from_glb = import_rigged_glb(&glb).unwrap();
    assert_eq!(from_glb, from_gltf);
    assert_eq!(from_glb.skeleton.joints.len(), 2);
    assert_eq!(from_glb.skin_count, 1);
    assert_eq!(from_glb.clips.len(), 1);
    assert_eq!(from_glb.clips[0].name, "action");

    // Rich importer parity.
    let rich_gltf = import_rigged_gltf_rich(&json, &bin).unwrap();
    let rich_glb = import_rigged_glb_rich(&glb).unwrap();
    assert_eq!(rich_glb, rich_gltf);
    assert_eq!(rich_glb.joint_nodes, vec![0, 1]);
    assert_eq!(
        rich_glb.inverse_bind[1],
        Mat4::from_trs(Vec3::new(0.0, -1.0, 0.0), Quat::IDENTITY, Vec3::ONE)
    );
    assert_eq!(rich_glb.clips.len(), 1);
    assert_eq!(
        rich_glb.clips[0].sample(&rich_glb.skeleton, 0.5, false),
        rich_gltf.clips[0].sample(&rich_gltf.skeleton, 0.5, false)
    );

    // Existing rigged_biped.gltf fixture loads cleanly through rich importer and matches classic.
    let biped_gltf = include_str!("fixtures/rigged_biped.gltf");
    let biped_classic = import_rigged_gltf(biped_gltf, &[]).unwrap();
    let biped_rich = import_rigged_gltf_rich(biped_gltf, &[]).unwrap();
    assert_eq!(biped_rich.skeleton, biped_classic.skeleton);
    assert_eq!(
        biped_rich.inverse_bind.len(),
        biped_classic.skeleton.joints.len()
    );
    for (i, joint) in biped_classic.skeleton.joints.iter().enumerate() {
        assert_eq!(biped_rich.inverse_bind[i], joint.inverse_bind);
    }
    assert_eq!(biped_rich.clips.len(), biped_classic.clips.len());
    for (rc, cc) in biped_rich.clips.iter().zip(&biped_classic.clips) {
        assert_eq!(rc.name, cc.name);
        assert!((rc.duration - cc.duration).abs() < 1e-12);
        for t in [0.0, 0.25, 0.5, rc.duration] {
            let rp = rc.sample(&biped_rich.skeleton, t, true);
            let cp = cc.sample(&biped_classic.skeleton, t, true);
            for (rl, cl) in rp.locals.iter().zip(&cp.locals) {
                assert_vec3_close(rl.translation, cl.translation, 1e-12, "biped translation");
                assert_quat_close(rl.rotation, cl.rotation, 1e-12, "biped rotation");
                assert_vec3_close(rl.scale, cl.scale, 1e-12, "biped scale");
            }
        }
    }
}

#[test]
fn glb_validation_errors_and_unknown_chunk_skip() {
    let (json, bin) = build_rigged_fixture("LINEAR", false);
    let valid = build_glb(&json, &bin);

    // Invalid magic.
    let mut bad_magic = valid.clone();
    bad_magic[0..4].copy_from_slice(b"NOPE");
    assert!(matches!(
        parse_glb(&bad_magic),
        Err(AnimError::MalformedFormat(_))
    ));
    assert!(matches!(
        import_rigged_glb(&bad_magic),
        Err(AnimError::MalformedFormat(_))
    ));

    // Unsupported versions (1 and 3).
    for ver in [1u32, 3u32] {
        let mut bad_ver = valid.clone();
        bad_ver[4..8].copy_from_slice(&ver.to_le_bytes());
        assert_eq!(parse_glb(&bad_ver), Err(AnimError::UnsupportedVersion(ver)));
        assert_eq!(
            import_rigged_glb_rich(&bad_ver),
            Err(AnimError::UnsupportedVersion(ver))
        );
    }

    // Truncated header (< 12 bytes).
    assert!(matches!(
        parse_glb(&valid[..11]),
        Err(AnimError::MalformedFormat(_))
    ));

    // Header length mismatch (declared larger and declared smaller).
    let mut too_long = valid.clone();
    too_long[8..12].copy_from_slice(&((valid.len() as u32) + 4).to_le_bytes());
    assert!(matches!(
        parse_glb(&too_long),
        Err(AnimError::MalformedFormat(_))
    ));

    let mut too_short = valid.clone();
    too_short[8..12].copy_from_slice(&((valid.len() as u32) - 4).to_le_bytes());
    assert!(matches!(
        parse_glb(&too_short),
        Err(AnimError::MalformedFormat(_))
    ));

    // Header length smaller than 12.
    let mut tiny_len = Vec::new();
    tiny_len.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    tiny_len.extend_from_slice(&2u32.to_le_bytes());
    tiny_len.extend_from_slice(&8u32.to_le_bytes());
    assert!(matches!(
        parse_glb(&tiny_len),
        Err(AnimError::MalformedFormat(_))
    ));

    // Missing JSON chunk (header-only valid length 12).
    let mut header_only = Vec::new();
    header_only.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    header_only.extend_from_slice(&2u32.to_le_bytes());
    header_only.extend_from_slice(&12u32.to_le_bytes());
    assert!(matches!(
        parse_glb(&header_only),
        Err(AnimError::MalformedFormat(_))
    ));

    // Empty / whitespace-only JSON chunk.
    let empty_json = build_glb_from_chunks(&[(GLB_CHUNK_JSON, b"    ", b' ')]);
    assert!(matches!(
        parse_glb(&empty_json),
        Err(AnimError::MalformedFormat(_))
    ));

    // Truncated chunk header (4 trailing bytes after JSON chunk).
    let mut trunc_chunk_hdr = build_glb(&json, &[]);
    trunc_chunk_hdr.extend_from_slice(&[0u8; 4]);
    let new_len = trunc_chunk_hdr.len() as u32;
    trunc_chunk_hdr[8..12].copy_from_slice(&new_len.to_le_bytes());
    assert!(matches!(
        parse_glb(&trunc_chunk_hdr),
        Err(AnimError::MalformedFormat(_))
    ));

    // Truncated chunk payload (chunk declares more bytes than container holds).
    let mut trunc_payload = Vec::new();
    trunc_payload.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    trunc_payload.extend_from_slice(&2u32.to_le_bytes());
    trunc_payload.extend_from_slice(&24u32.to_le_bytes());
    trunc_payload.extend_from_slice(&8u32.to_le_bytes()); // claims 8 bytes
    trunc_payload.extend_from_slice(&GLB_CHUNK_JSON.to_le_bytes());
    trunc_payload.extend_from_slice(b"{}  "); // only 4 bytes present
    assert!(matches!(
        parse_glb(&trunc_payload),
        Err(AnimError::MalformedFormat(_))
    ));

    // Unaligned chunk length (not divisible by 4).
    let mut unaligned = Vec::new();
    unaligned.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    unaligned.extend_from_slice(&2u32.to_le_bytes());
    unaligned.extend_from_slice(&22u32.to_le_bytes());
    unaligned.extend_from_slice(&2u32.to_le_bytes()); // unaligned!
    unaligned.extend_from_slice(&GLB_CHUNK_JSON.to_le_bytes());
    unaligned.extend_from_slice(b"{}");
    assert!(matches!(
        parse_glb(&unaligned),
        Err(AnimError::MalformedFormat(_))
    ));

    // Wrong first chunk type (BIN before JSON).
    let bin_first = build_glb_from_chunks(&[
        (GLB_CHUNK_BIN, &bin, 0u8),
        (GLB_CHUNK_JSON, json.as_bytes(), b' '),
    ]);
    assert!(matches!(
        parse_glb(&bin_first),
        Err(AnimError::MalformedFormat(_))
    ));

    // Duplicate JSON chunk and duplicate BIN chunk.
    let dup_json = build_glb_from_chunks(&[
        (GLB_CHUNK_JSON, json.as_bytes(), b' '),
        (GLB_CHUNK_JSON, json.as_bytes(), b' '),
    ]);
    assert!(matches!(
        parse_glb(&dup_json),
        Err(AnimError::MalformedFormat(_))
    ));

    let dup_bin = build_glb_from_chunks(&[
        (GLB_CHUNK_JSON, json.as_bytes(), b' '),
        (GLB_CHUNK_BIN, &bin, 0u8),
        (GLB_CHUNK_BIN, &bin, 0u8),
    ]);
    assert!(matches!(
        parse_glb(&dup_bin),
        Err(AnimError::MalformedFormat(_))
    ));

    // Unknown chunk type (aligned and bounds-checked) is skipped safely.
    let with_unknown = build_glb_from_chunks(&[
        (GLB_CHUNK_JSON, json.as_bytes(), b' '),
        (0x5453_4554, b"custom_data!", 0u8), // "TEST", 12 bytes
        (GLB_CHUNK_BIN, &bin, 0u8),
        (0x4154_454D, b"meta", 0u8), // "META", 4 bytes
    ]);
    let loaded = import_rigged_glb_rich(&with_unknown).unwrap();
    let expected = import_rigged_gltf_rich(&json, &bin).unwrap();
    assert_eq!(loaded, expected);
}

#[test]
fn step_interpolation_holds_previous_keyframe_and_clamps() {
    let skeleton = simple_two_joint_skeleton();
    let p0 = Vec3::new(0.0, 1.0, 2.0);
    let p1 = Vec3::new(5.0, -3.0, 4.0);
    let p2 = Vec3::new(-2.0, 8.0, 1.0);
    let r0 = Quat::IDENTITY;
    let r1 = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), 1.1);
    let r2 = Quat::from_axis_angle(Vec3::new(1.0, 0.0, 0.0), -0.9);
    let s0 = Vec3::new(1.0, 1.0, 1.0);
    let s1 = Vec3::new(2.0, 0.5, 1.5);
    let s2 = Vec3::new(0.25, 3.0, 0.75);

    let clip = SampledClip {
        name: "step_test".into(),
        duration: 2.0,
        tracks: vec![SampledJointTrack {
            joint_name: "root".into(),
            translation: Some(TrackKeys::Step(vec![(0.0, p0), (1.0, p1), (2.0, p2)])),
            rotation: Some(TrackKeys::Step(vec![(0.0, r0), (1.0, r1), (2.0, r2)])),
            scale: Some(TrackKeys::Step(vec![(0.0, s0), (1.0, s1), (2.0, s2)])),
        }],
        recording: None,
    };
    assert_eq!(
        clip.tracks[0].translation.as_ref().unwrap().mode(),
        InterpolationMode::Step
    );

    let cases = [
        (-1.0, p0, r0, s0),
        (0.0, p0, r0, s0),
        (0.25, p0, r0, s0),
        (0.5, p0, r0, s0),
        (0.9999, p0, r0, s0),
        (1.0, p1, r1, s1),
        (1.5, p1, r1, s1),
        (1.9999, p1, r1, s1),
        (2.0, p2, r2, s2),
        (3.5, p2, r2, s2),
    ];
    for (t, exp_p, exp_r, exp_s) in cases {
        let pose = clip.sample(&skeleton, t, false);
        assert_eq!(pose.locals[0].translation, exp_p, "step pos at t={t}");
        assert_quat_close(pose.locals[0].rotation, exp_r, 1e-12, "step rot");
        assert_eq!(pose.locals[0].scale, exp_s, "step scale at t={t}");
    }

    // Looping wraps into [0, duration).
    let wrapped = clip.sample(&skeleton, 2.5, true);
    assert_eq!(wrapped.locals[0].translation, p0);
    let wrapped_mid = clip.sample(&skeleton, 3.5, true);
    assert_eq!(wrapped_mid.locals[0].translation, p1);

    // glTF/GLB STEP import preserves Step mode and exact midpoint hold.
    let (json, bin) = build_rigged_fixture("STEP", false);
    let glb = build_glb(&json, &bin);
    let imported = import_rigged_glb_rich(&glb).unwrap();
    assert_eq!(
        imported.clips[0].tracks[0]
            .translation
            .as_ref()
            .unwrap()
            .mode(),
        InterpolationMode::Step
    );
    let mid0 = imported.clips[0].sample(&imported.skeleton, 0.5, false);
    assert_vec3_close(
        mid0.locals[0].translation,
        Vec3::new(0.0, 0.0, 0.0),
        1e-6,
        "glb step t=0.5",
    );
    assert_quat_close(
        mid0.locals[1].rotation,
        Quat::IDENTITY,
        1e-6,
        "glb step rot t=0.5",
    );
    let mid1 = imported.clips[0].sample(&imported.skeleton, 1.5, false);
    assert_vec3_close(
        mid1.locals[0].translation,
        Vec3::new(1.0, 2.0, -1.0),
        1e-6,
        "glb step t=1.5",
    );
    assert_quat_close(
        mid1.locals[1].rotation,
        Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), std::f64::consts::FRAC_PI_2),
        1e-6,
        "glb step rot t=1.5",
    );
}

#[test]
fn cubicspline_hermite_matches_closed_form_and_tangent_continuity() {
    let v0 = Vec3::new(1.0, -2.0, 0.5);
    let m0_out = Vec3::new(0.75, 1.5, -0.5);
    let v1 = Vec3::new(4.0, 3.0, -1.5);
    let m1_in = Vec3::new(-1.0, 0.25, 2.0);
    let m1_out = m1_in; // C1 continuous interior key
    let v2 = Vec3::new(-2.0, 1.0, 2.5);
    let m2_in = Vec3::new(0.5, -1.0, 0.0);

    let vec_keys = vec![
        (
            0.5,
            CubicKey {
                in_tangent: Vec3::ZERO,
                value: v0,
                out_tangent: m0_out,
            },
        ),
        (
            2.5,
            CubicKey {
                in_tangent: m1_in,
                value: v1,
                out_tangent: m1_out,
            },
        ),
        (
            4.0,
            CubicKey {
                in_tangent: m2_in,
                value: v2,
                out_tangent: Vec3::ZERO,
            },
        ),
    ];

    // Exact closed-form polynomial check on [0.5, 2.5] (dt = 2.0).
    let dt = 2.0;
    for u in [0.0, 0.25, 0.5, 0.75, 1.0] {
        let t = 0.5 + u * dt;
        let (h00, h10, h01, h11) = eval_hermite_basis(u, dt);
        let expected = v0 * h00 + m0_out * h10 + v1 * h01 + m1_in * h11;
        let actual = sample_cubic_hermite_vec3(&vec_keys, t);
        assert_vec3_close(actual, expected, 1e-12, &format!("vec3 hermite u={u}"));
    }

    // Clamping outside key range.
    assert_eq!(sample_cubic_hermite_vec3(&vec_keys, -1.0), v0);
    assert_eq!(sample_cubic_hermite_vec3(&vec_keys, 10.0), v2);

    // Derivative continuity at interior keyframe t_k = 2.5 (2nd-order one-sided FD).
    let h = 1e-4;
    let p_m2 = sample_cubic_hermite_vec3(&vec_keys, 2.5 - 2.0 * h);
    let p_m1 = sample_cubic_hermite_vec3(&vec_keys, 2.5 - h);
    let p_mid = sample_cubic_hermite_vec3(&vec_keys, 2.5);
    let p_p1 = sample_cubic_hermite_vec3(&vec_keys, 2.5 + h);
    let p_p2 = sample_cubic_hermite_vec3(&vec_keys, 2.5 + 2.0 * h);
    let d_left = (p_mid * 3.0 - p_m1 * 4.0 + p_m2) * (1.0 / (2.0 * h));
    let d_right = (p_mid * -3.0 + p_p1 * 4.0 - p_p2) * (1.0 / (2.0 * h));
    assert_vec3_close(d_left, m1_in, 1e-6, "left derivative at t_k");
    assert_vec3_close(d_right, m1_out, 1e-6, "right derivative at t_k");
    assert_vec3_close(d_left, d_right, 1e-6, "C1 continuity at t_k");

    // Quaternion Hermite check against normalized component-wise closed-form polynomial.
    let q0 = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), 0.2);
    let q0_out = Quat::new(0.15, 0.4, -0.1, 0.05);
    let q1 = Quat::from_axis_angle(Vec3::new(0.2, 0.8, 0.5).normalize(), 1.3);
    let q1_in = Quat::new(-0.2, 0.1, 0.3, -0.15);
    let quat_keys = vec![
        (
            0.0,
            CubicKey {
                in_tangent: Quat::new(0.0, 0.0, 0.0, 0.0),
                value: q0,
                out_tangent: q0_out,
            },
        ),
        (
            2.0,
            CubicKey {
                in_tangent: q1_in,
                value: q1,
                out_tangent: Quat::new(0.0, 0.0, 0.0, 0.0),
            },
        ),
    ];
    for u in [0.0, 0.25, 0.5, 0.75, 1.0] {
        let t = u * 2.0;
        let (h00, h10, h01, h11) = eval_hermite_basis(u, 2.0);
        let raw = Quat::new(
            h00 * q0.x + h10 * q0_out.x + h01 * q1.x + h11 * q1_in.x,
            h00 * q0.y + h10 * q0_out.y + h01 * q1.y + h11 * q1_in.y,
            h00 * q0.z + h10 * q0_out.z + h01 * q1.z + h11 * q1_in.z,
            h00 * q0.w + h10 * q0_out.w + h01 * q1.w + h11 * q1_in.w,
        );
        let expected = raw.normalized();
        let actual = sample_cubic_hermite_quat(&quat_keys, t);
        assert!(
            (actual.length() - 1.0).abs() < 1e-12,
            "quat hermite not unit length at u={u}: {}",
            actual.length()
        );
        assert_quat_close(actual, expected, 1e-12, &format!("quat hermite u={u}"));
    }

    // Degenerate zero-crossing quaternion spline falls back cleanly to v0.normalized().
    let degen_keys = vec![
        (
            0.0,
            CubicKey {
                in_tangent: Quat::new(0.0, 0.0, 0.0, 0.0),
                value: q0,
                out_tangent: Quat::new(0.0, 0.0, 0.0, 0.0),
            },
        ),
        (
            1.0,
            CubicKey {
                in_tangent: Quat::new(0.0, 0.0, 0.0, 0.0),
                value: q0.negated(),
                out_tangent: Quat::new(0.0, 0.0, 0.0, 0.0),
            },
        ),
    ];
    let fallback = sample_cubic_hermite_quat(&degen_keys, 0.5);
    assert!(fallback.is_finite());
    assert!((fallback.length() - 1.0).abs() < 1e-12);
    assert_quat_close(fallback, q0.normalized(), 1e-12, "degen quat fallback");

    // SampledClip end-to-end via glTF/GLB CUBICSPLINE import.
    let (json, bin) = build_rigged_fixture("CUBICSPLINE", false);
    let glb = build_glb(&json, &bin);
    let imported = import_rigged_glb_rich(&glb).unwrap();
    let t0_track = imported.clips[0].tracks[0].translation.as_ref().unwrap();
    assert_eq!(t0_track.mode(), InterpolationMode::CubicSpline);
    assert_eq!(t0_track.len(), 3);
    if let TrackKeys::CubicSpline(keys) = t0_track {
        assert_vec3_close(
            keys[0].1.out_tangent,
            Vec3::new(0.5, 1.0, -0.5),
            1e-6,
            "k0 out",
        );
        assert_vec3_close(
            keys[1].1.in_tangent,
            Vec3::new(0.5, -1.0, 0.5),
            1e-6,
            "k1 in",
        );
        assert_vec3_close(keys[1].1.value, Vec3::new(1.0, 2.0, -1.0), 1e-6, "k1 val");
    } else {
        panic!("expected TrackKeys::CubicSpline");
    }
    let pose = imported.clips[0].sample(&imported.skeleton, 0.5, false);
    let (h00, h10, h01, h11) = eval_hermite_basis(0.5, 1.0);
    let expected_pos = Vec3::new(0.0, 0.0, 0.0) * h00
        + Vec3::new(0.5, 1.0, -0.5) * h10
        + Vec3::new(1.0, 2.0, -1.0) * h01
        + Vec3::new(0.5, -1.0, 0.5) * h11;
    assert_vec3_close(
        pose.locals[0].translation,
        expected_pos,
        1e-6,
        "glb cubic pose",
    );
    assert!((pose.locals[1].rotation.length() - 1.0).abs() < 1e-12);
}

#[test]
fn cubicspline_rejects_mismatched_count_and_unknown_interpolation() {
    let (base_json, bin) = build_rigged_fixture("CUBICSPLINE", false);
    for bad_count in [3usize, 6, 8, 10] {
        let bad_json = base_json.replacen(
            r#""count": 9, "type": "VEC3""#,
            &format!(r#""count": {bad_count}, "type": "VEC3""#),
            1,
        );
        let err = import_rigged_gltf_rich(&bad_json, &bin).unwrap_err();
        assert!(
            matches!(err, AnimError::MalformedFormat(_)),
            "expected MalformedFormat for count={bad_count}, got {err:?}"
        );
        let bad_glb = build_glb(&bad_json, &bin);
        let err_glb = import_rigged_glb_rich(&bad_glb).unwrap_err();
        assert!(
            matches!(err_glb, AnimError::MalformedFormat(_)),
            "expected MalformedFormat for GLB count={bad_count}, got {err_glb:?}"
        );
    }

    let (lin_json, lin_bin) = build_rigged_fixture("LINEAR", false);
    let bad_interp = lin_json.replace("\"LINEAR\"", "\"CATMULLROM\"");
    assert!(matches!(
        import_rigged_gltf_rich(&bad_interp, &lin_bin),
        Err(AnimError::MalformedFormat(_))
    ));
}

#[test]
fn normalized_integer_accessors_decode_accurately() {
    let mut bin = Vec::new();
    let (ibm_off, ibm_len) = push_f32s(&mut bin, &mat4_identity_f32());
    let (t_off, t_len) = push_f32s(&mut bin, &[0.0, 1.0]);

    // 5120: i8 normalized (-128 clamps to -1.0, 0 -> 0.0, 127 -> 1.0, -64 -> -64/127).
    let (i8_off, i8_len) = push_i8s(&mut bin, &[-128, 0, 127, -64, 64, 0]);
    align4(&mut bin);

    // 5121: u8 normalized (0 -> 0.0, 128 -> 128/255, 255 -> 1.0).
    let (u8_off, u8_len) = push_u8s(&mut bin, &[0, 128, 255, 64, 191, 255]);
    align4(&mut bin);

    // 5122: i16 normalized (-32768 clamps to -1.0, 0 -> 0.0, 32767 -> 1.0, 16384 -> 16384/32767).
    let (i16_off, i16_len) = push_i16s(&mut bin, &[-32768, 0, 32767, 16384, -16384, 0]);
    align4(&mut bin);

    // 5123: u16 normalized (0 -> 0.0, 32768 -> 32768/65535, 65535 -> 1.0).
    let (u16_off, u16_len) = push_u16s(&mut bin, &[0, 32768, 65535, 16384, 49152, 65535]);
    align4(&mut bin);

    // 5122: i16 normalized VEC4 rotation (90 deg around Y -> [0, sin(45), 0, cos(45)]).
    let s45 = (std::f64::consts::FRAC_PI_4.sin() * 32767.0).round() as i16;
    let c45 = (std::f64::consts::FRAC_PI_4.cos() * 32767.0).round() as i16;
    let (rot_off, rot_len) = push_i16s(&mut bin, &[0, 0, 0, 32767, 0, s45, 0, c45]);
    align4(&mut bin);

    let json = format!(
        r#"{{
  "asset": {{ "version": "2.0" }},
  "buffers": [{{ "byteLength": {buf_len} }}],
  "bufferViews": [
    {{ "buffer": 0, "byteOffset": {ibm_off}, "byteLength": {ibm_len} }},
    {{ "buffer": 0, "byteOffset": {t_off}, "byteLength": {t_len} }},
    {{ "buffer": 0, "byteOffset": {i8_off}, "byteLength": {i8_len} }},
    {{ "buffer": 0, "byteOffset": {u8_off}, "byteLength": {u8_len} }},
    {{ "buffer": 0, "byteOffset": {i16_off}, "byteLength": {i16_len} }},
    {{ "buffer": 0, "byteOffset": {u16_off}, "byteLength": {u16_len} }},
    {{ "buffer": 0, "byteOffset": {rot_off}, "byteLength": {rot_len} }}
  ],
  "accessors": [
    {{ "bufferView": 0, "componentType": 5126, "count": 1, "type": "MAT4" }},
    {{ "bufferView": 1, "componentType": 5126, "count": 2, "type": "SCALAR" }},
    {{ "bufferView": 2, "componentType": 5120, "normalized": true, "count": 2, "type": "VEC3" }},
    {{ "bufferView": 3, "componentType": 5121, "normalized": true, "count": 2, "type": "VEC3" }},
    {{ "bufferView": 4, "componentType": 5122, "normalized": true, "count": 2, "type": "VEC3" }},
    {{ "bufferView": 5, "componentType": 5123, "normalized": true, "count": 2, "type": "VEC3" }},
    {{ "bufferView": 6, "componentType": 5122, "normalized": true, "count": 2, "type": "VEC4" }}
  ],
  "nodes": [{{ "name": "root" }}],
  "skins": [{{ "joints": [0], "inverseBindMatrices": 0 }}],
  "animations": [
    {{
      "name": "byte_clip",
      "samplers": [
        {{ "input": 1, "output": 2, "interpolation": "LINEAR" }},
        {{ "input": 1, "output": 3, "interpolation": "LINEAR" }},
        {{ "input": 1, "output": 6, "interpolation": "LINEAR" }}
      ],
      "channels": [
        {{ "sampler": 0, "target": {{ "node": 0, "path": "translation" }} }},
        {{ "sampler": 1, "target": {{ "node": 0, "path": "scale" }} }},
        {{ "sampler": 2, "target": {{ "node": 0, "path": "rotation" }} }}
      ]
    }},
    {{
      "name": "short_clip",
      "samplers": [
        {{ "input": 1, "output": 4, "interpolation": "LINEAR" }},
        {{ "input": 1, "output": 5, "interpolation": "LINEAR" }}
      ],
      "channels": [
        {{ "sampler": 0, "target": {{ "node": 0, "path": "translation" }} }},
        {{ "sampler": 1, "target": {{ "node": 0, "path": "scale" }} }}
      ]
    }}
  ]
}}"#,
        buf_len = bin.len()
    );

    let from_gltf = import_rigged_gltf_rich(&json, &bin).unwrap();
    let glb = build_glb(&json, &bin);
    let from_glb = import_rigged_glb_rich(&glb).unwrap();
    assert_eq!(from_glb, from_gltf);

    // i8 normalized checks (5120).
    let byte_clip = &from_gltf.clips[0];
    let p0 = byte_clip.sample(&from_gltf.skeleton, 0.0, false);
    let p1 = byte_clip.sample(&from_gltf.skeleton, 1.0, false);
    assert_vec3_close(
        p0.locals[0].translation,
        Vec3::new(-1.0, 0.0, 1.0),
        1e-6,
        "i8 k0",
    );
    assert_vec3_close(
        p1.locals[0].translation,
        Vec3::new(-64.0 / 127.0, 64.0 / 127.0, 0.0),
        1e-6,
        "i8 k1",
    );

    // u8 normalized checks (5121).
    assert_vec3_close(
        p0.locals[0].scale,
        Vec3::new(0.0, 128.0 / 255.0, 1.0),
        1e-6,
        "u8 k0",
    );
    assert_vec3_close(
        p1.locals[0].scale,
        Vec3::new(64.0 / 255.0, 191.0 / 255.0, 1.0),
        1e-6,
        "u8 k1",
    );

    // i16 normalized quaternion checks (5122).
    assert_quat_close(p0.locals[0].rotation, Quat::IDENTITY, 1e-4, "i16 quat k0");
    assert_quat_close(
        p1.locals[0].rotation,
        Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), std::f64::consts::FRAC_PI_2),
        1e-4,
        "i16 quat k1",
    );

    // i16 normalized checks (5122).
    let short_clip = &from_gltf.clips[1];
    let s0 = short_clip.sample(&from_gltf.skeleton, 0.0, false);
    let s1 = short_clip.sample(&from_gltf.skeleton, 1.0, false);
    assert_vec3_close(
        s0.locals[0].translation,
        Vec3::new(-1.0, 0.0, 1.0),
        1e-6,
        "i16 k0",
    );
    assert_vec3_close(
        s1.locals[0].translation,
        Vec3::new(16384.0 / 32767.0, -16384.0 / 32767.0, 0.0),
        1e-6,
        "i16 k1",
    );

    // u16 normalized checks (5123).
    assert_vec3_close(
        s0.locals[0].scale,
        Vec3::new(0.0, 32768.0 / 65535.0, 1.0),
        1e-6,
        "u16 k0",
    );
    assert_vec3_close(
        s1.locals[0].scale,
        Vec3::new(16384.0 / 65535.0, 49152.0 / 65535.0, 1.0),
        1e-6,
        "u16 k1",
    );
}

#[test]
fn fabrik_ik_converges_preserves_lengths_and_validates() {
    let tolerance = 1e-5;
    let chains: Vec<Vec<Vec3>> = vec![
        // 2-joint chain
        vec![Vec3::new(0.2, 0.0, -0.1), Vec3::new(0.2, 1.5, -0.1)],
        // 4-joint chain with non-uniform lengths
        vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, 1.8, 0.0),
            Vec3::new(0.0, 2.3, 0.0),
        ],
        // 6-joint chain with non-uniform lengths
        vec![
            Vec3::new(-0.5, 0.1, 0.2),
            Vec3::new(-0.5, 0.8, 0.2),
            Vec3::new(-0.5, 1.4, 0.2),
            Vec3::new(-0.5, 2.2, 0.2),
            Vec3::new(-0.5, 2.7, 0.2),
            Vec3::new(-0.5, 3.6, 0.2),
        ],
    ];

    for joints in &chains {
        let root = joints[0];
        let orig_lens: Vec<f64> = joints.windows(2).map(|w| (w[1] - w[0]).length()).collect();
        let total_len: f64 = orig_lens.iter().sum();

        // Reachable targets (note: a 2-joint rigid bone can only reach its exact radius sphere).
        let targets = if joints.len() == 2 {
            vec![root + Vec3::new(1.0, 1.0, 0.5).normalize() * (total_len * 0.999999)]
        } else {
            vec![
                root + Vec3::new(0.6, 0.5, 0.3).normalize() * (0.65 * total_len),
                root + Vec3::new(-0.4, 0.8, -0.2).normalize() * (0.35 * total_len),
                root + Vec3::new(0.2, 0.95, -0.1).normalize() * (0.9 * total_len),
            ]
        };

        for target in targets {
            let cfg = FabrikConfig {
                tolerance,
                max_iterations: 128,
                pole_hint: None,
            };
            let sol = solve_fabrik_ik(joints, target, cfg).unwrap();
            assert!(sol.reachable);
            assert!(
                sol.converged,
                "chain len {} failed to converge: err={}",
                joints.len(),
                sol.end_error
            );
            assert!(sol.end_error <= tolerance);
            assert_eq!(sol.positions.len(), joints.len());
            assert_vec3_close(sol.positions[0], root, 1e-12, "root pinned");
            for (i, &orig) in orig_lens.iter().enumerate() {
                let len = (sol.positions[i + 1] - sol.positions[i]).length();
                assert!(
                    (len - orig).abs() < 1e-9,
                    "chain len {} segment {i}: expected {orig}, got {len}",
                    joints.len()
                );
            }
        }

        // Unreachable target straight-line clamping.
        let far_dir = Vec3::new(0.5, 0.7, -0.5).normalize();
        let far_target = root + far_dir * (total_len * 1.5);
        let far_sol = solve_fabrik_ik(joints, far_target, FabrikConfig::default()).unwrap();
        assert!(!far_sol.reachable);
        assert!(!far_sol.converged);
        assert_eq!(far_sol.iterations, 0);
        assert_vec3_close(far_sol.positions[0], root, 1e-12, "far root pinned");
        let mut cum = 0.0;
        for (i, &orig) in orig_lens.iter().enumerate() {
            cum += orig;
            let len = (far_sol.positions[i + 1] - far_sol.positions[i]).length();
            assert!((len - orig).abs() < 1e-9, "far segment {i} length drift");
            assert_vec3_close(
                far_sol.positions[i + 1],
                root + far_dir * cum,
                1e-9,
                "far joint collinear",
            );
        }
        assert!((far_sol.end_error - (total_len * 0.5)).abs() < 1e-9);
    }

    // Optional pole_hint starting from a straight/collinear chain bends toward pole side.
    let straight = vec![
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.0, 2.0, 0.0),
        Vec3::new(0.0, 3.0, 0.0),
    ];
    let target = Vec3::new(0.0, 1.8, 0.0);
    for hint in [
        Vec3::new(0.0, 0.0, 1.0),
        Vec3::new(0.0, 0.0, -1.0),
        Vec3::new(1.0, 0.0, 0.0),
    ] {
        let sol = solve_fabrik_ik(
            &straight,
            target,
            FabrikConfig {
                tolerance: 1e-5,
                max_iterations: 64,
                pole_hint: Some(hint),
            },
        )
        .unwrap();
        assert!(sol.reachable && sol.converged);
        assert!(sol.end_error <= 1e-5);
        for i in 0..3 {
            let len = (sol.positions[i + 1] - sol.positions[i]).length();
            assert!((len - 1.0).abs() < 1e-9, "pole segment {i} length drift");
        }
        let mid_offset = sol.positions[1] - straight[0];
        let mid_offset_2 = sol.positions[2] - straight[0];
        assert!(
            mid_offset.dot(hint) > 1e-3 && mid_offset_2.dot(hint) > 1e-3,
            "chain did not bend toward pole_hint {hint:?}: {:?}",
            sol.positions
        );
    }

    // Invalid input rejection.
    let ok_chain = [Vec3::ZERO, Vec3::new(0.0, 1.0, 0.0)];
    let ok_cfg = FabrikConfig::default();
    assert!(matches!(
        solve_fabrik_ik(&[], Vec3::Y, ok_cfg),
        Err(AnimError::InvalidInput(_))
    ));
    assert!(matches!(
        solve_fabrik_ik(&[Vec3::ZERO], Vec3::Y, ok_cfg),
        Err(AnimError::InvalidInput(_))
    ));
    assert!(matches!(
        solve_fabrik_ik(
            &[Vec3::ZERO, Vec3::new(f64::NAN, 1.0, 0.0)],
            Vec3::Y,
            ok_cfg
        ),
        Err(AnimError::NonFinite(_))
    ));
    assert!(matches!(
        solve_fabrik_ik(&ok_chain, Vec3::new(0.0, f64::INFINITY, 0.0), ok_cfg),
        Err(AnimError::NonFinite(_))
    ));
    assert!(matches!(
        solve_fabrik_ik(
            &ok_chain,
            Vec3::new(0.0, 0.5, 0.0),
            FabrikConfig {
                pole_hint: Some(Vec3::new(0.0, 0.0, f64::NEG_INFINITY)),
                ..ok_cfg
            }
        ),
        Err(AnimError::NonFinite(_))
    ));
    assert!(matches!(
        solve_fabrik_ik(&[Vec3::ZERO, Vec3::ZERO], Vec3::Y, ok_cfg),
        Err(AnimError::InvalidInput(_))
    ));
    assert!(matches!(
        solve_fabrik_ik(
            &ok_chain,
            Vec3::new(0.0, 0.5, 0.0),
            FabrikConfig {
                tolerance: 0.0,
                ..ok_cfg
            }
        ),
        Err(AnimError::InvalidInput(_))
    ));
    assert!(matches!(
        solve_fabrik_ik(
            &ok_chain,
            Vec3::new(0.0, 0.5, 0.0),
            FabrikConfig {
                tolerance: -1e-4,
                ..ok_cfg
            }
        ),
        Err(AnimError::InvalidInput(_))
    ));
    assert!(matches!(
        solve_fabrik_ik(
            &ok_chain,
            Vec3::new(0.0, 0.5, 0.0),
            FabrikConfig {
                tolerance: f64::NAN,
                ..ok_cfg
            }
        ),
        Err(AnimError::NonFinite(_))
    ));
    assert!(matches!(
        solve_fabrik_ik(
            &ok_chain,
            Vec3::new(0.0, 0.5, 0.0),
            FabrikConfig {
                max_iterations: 0,
                ..ok_cfg
            }
        ),
        Err(AnimError::InvalidInput(_))
    ));
}

#[test]
fn sampled_clip_linear_handles_non_finite_times() {
    let skeleton = simple_two_joint_skeleton();
    let p0 = Vec3::new(0.0, 1.0, 2.0);
    let p1 = Vec3::new(3.0, -1.0, 4.0);
    let p2 = Vec3::new(-2.0, 5.0, 0.5);
    let r0 = Quat::IDENTITY;
    let r1 = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), 0.8);
    let r2 = Quat::from_axis_angle(Vec3::new(1.0, 0.0, 0.0), -0.6);
    let s0 = Vec3::new(1.0, 1.0, 1.0);
    let s1 = Vec3::new(1.5, 0.5, 2.0);
    let s2 = Vec3::new(0.75, 1.25, 1.0);

    let clip = SampledClip {
        name: "linear_non_finite".into(),
        duration: 2.0,
        tracks: vec![SampledJointTrack {
            joint_name: "root".into(),
            translation: Some(TrackKeys::Linear(vec![(0.0, p0), (1.0, p1), (2.0, p2)])),
            rotation: Some(TrackKeys::Linear(vec![(0.0, r0), (1.0, r1), (2.0, r2)])),
            scale: Some(TrackKeys::Linear(vec![(0.0, s0), (1.0, s1), (2.0, s2)])),
        }],
        recording: None,
    };

    for (time, looping) in [
        (f64::NAN, false),
        (f64::NAN, true),
        (f64::INFINITY, true),
        (f64::NEG_INFINITY, true),
        (f64::INFINITY, false),
        (f64::NEG_INFINITY, false),
    ] {
        let pose = clip.sample(&skeleton, time, looping);
        let root = pose.locals[0];
        assert!(
            root.translation.is_finite(),
            "non-finite translation for time={time}, looping={looping}"
        );
        assert!(
            root.rotation.is_finite() && (root.rotation.length() - 1.0).abs() < 1e-12,
            "invalid rotation for time={time}, looping={looping}"
        );
        assert!(
            root.scale.is_finite(),
            "non-finite scale for time={time}, looping={looping}"
        );
    }

    // NaN and ±Inf (when looping) normalize to t = 0.0.
    for (time, looping) in [
        (f64::NAN, false),
        (f64::NAN, true),
        (f64::INFINITY, true),
        (f64::NEG_INFINITY, true),
    ] {
        let pose = clip.sample(&skeleton, time, looping);
        assert_eq!(pose.locals[0].translation, p0);
        assert_quat_close(pose.locals[0].rotation, r0, 1e-12, "non-finite rot");
        assert_eq!(pose.locals[0].scale, s0);
    }
}
