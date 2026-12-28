use scene::gltf::{import_gltf, GltfError};
use scene::hierarchy::HierarchyError;
use scene::math::{Quat, Vec3};
use scene::scene::Scene;
use scene::transform::Transform;
use std::path::Path;

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/gltf/{name}"));
    std::fs::read(path).unwrap()
}

fn hierarchy_text() -> String {
    String::from_utf8(fixture("hierarchy.gltf")).unwrap()
}

fn edit(text: &str, from: &str, to: &str) -> String {
    let edited = text.replacen(from, to, 1);
    assert_ne!(text, edited, "edit must change {from:?}");
    edited
}

fn import(text: &str, bin_uri: &str, bin: &[u8]) -> Result<Scene, GltfError> {
    import_gltf(text.as_bytes(), bin_uri, bin)
}

fn refuses(text: &str, bin: &[u8], expected: GltfError) {
    assert_eq!(import(text, "hierarchy.bin", bin).unwrap_err(), expected);
}

fn bad_accessor(accessor: usize, reason: &'static str) -> GltfError {
    GltfError::BadAccessor { accessor, reason }
}

fn hierarchy_bytes() -> Vec<u8> {
    let mut bytes = Vec::new();
    for n in [-0.5_f32, 0.0, 0.25, 0.5, 0.0, 0.25, 0.0, 1.0, -0.75] {
        bytes.extend(n.to_le_bytes());
    }
    for n in [1_u16, 2, 0] {
        bytes.extend(n.to_le_bytes());
    }
    bytes.extend([0, 0]);
    bytes
}

fn instances_bytes() -> Vec<u8> {
    let mut bytes = Vec::new();
    for n in [
        0.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 0.0,
    ] {
        bytes.extend(n.to_le_bytes());
    }
    for n in [0_u32, 1, 2, 0, 2, 3] {
        bytes.extend(n.to_le_bytes());
    }
    bytes
}

fn instances_text() -> String {
    let mut text = String::from(
        "{\n  \"asset\": {\"version\": \"2.0\", \"generator\": \"broadsword forge fixture\"},\n  \"scene\": 0,\n",
    );
    let roots = (0..100)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    text.push_str(&format!(
        "  \"scenes\": [{{\"nodes\": [{roots}]}}],\n  \"nodes\": [\n"
    ));
    for k in 0..100 {
        text.push_str(&format!(
            "    {{\"name\": \"i{:02}\", \"mesh\": 0, \"translation\": [{}.0, 0.0, {}.0]}}{}\n",
            k,
            2 * (k % 10),
            2 * (k / 10),
            if k < 99 { "," } else { "" }
        ));
    }
    text.push_str(
        r#"  ],
  "meshes": [
    {"name": "quad", "primitives": [{"attributes": {"POSITION": 0}, "indices": 1, "mode": 4}]}
  ],
  "accessors": [
    {"bufferView": 0, "byteOffset": 0, "componentType": 5126, "count": 4, "type": "VEC3", "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 0.0]},
    {"bufferView": 1, "byteOffset": 0, "componentType": 5125, "count": 6, "type": "SCALAR"}
  ],
  "bufferViews": [
    {"buffer": 0, "byteOffset": 0, "byteLength": 48, "target": 34962},
    {"buffer": 0, "byteOffset": 48, "byteLength": 24, "target": 34963}
  ],
  "buffers": [
    {"uri": "instances.bin", "byteLength": 72}
  ]
}
"#,
    );
    text
}

fn assert_positions(actual: &[[f32; 3]], expected: &[[f32; 3]]) {
    assert_eq!(
        actual
            .iter()
            .map(|p| p.map(f32::to_bits))
            .collect::<Vec<_>>(),
        expected
            .iter()
            .map(|p| p.map(f32::to_bits))
            .collect::<Vec<_>>()
    );
}

fn minimal(node: &str) -> String {
    format!(r#"{{"asset":{{"version":"2.0"}},"scenes":[{{"nodes":[0]}}],"nodes":[{node}]}}"#)
}

fn matrix_doc(a: [f32; 16]) -> String {
    let values = a.map(|v| v.to_string()).join(",");
    minimal(&format!(r#"{{"matrix":[{values}]}}"#))
}

#[test]
fn gltf_fixtures_match_their_tables() {
    let h = hierarchy_bytes();
    let i = instances_bytes();
    assert_eq!(h.len(), 44);
    assert_eq!(i.len(), 72);
    assert_eq!(h, fixture("hierarchy.bin"));
    assert_eq!(i, fixture("instances.bin"));
    assert_eq!(instances_text().as_bytes(), fixture("instances.gltf"));
}

#[test]
fn gltf_import_hierarchy_fixture() {
    let scene = import(
        &hierarchy_text(),
        "hierarchy.bin",
        &fixture("hierarchy.bin"),
    )
    .unwrap();
    let nodes = &scene.hierarchy.nodes;
    assert_eq!(nodes.len(), 3);
    assert_eq!(
        nodes.iter().map(|n| n.parent).collect::<Vec<_>>(),
        [None, Some(0), Some(0)]
    );
    assert_eq!(
        nodes.iter().map(|n| n.mesh).collect::<Vec<_>>(),
        [None, Some(0), Some(0)]
    );
    let tables = [
        ([1.0, 2.0, 3.0], [0.5, 0.5, 0.5, 0.5], [2.0, 2.0, 2.0]),
        ([-1.5, 0.0, 0.0], [0.5, -0.5, 0.5, 0.5], [1.0, 0.5, 0.25]),
        ([1.5, 0.0, 0.0], [-0.5, 0.5, 0.5, 0.5], [0.5, 0.5, 0.5]),
    ];
    for (node, (t, q, s)) in nodes.iter().zip(tables) {
        assert_eq!(
            node.transform,
            Transform {
                translation: Vec3::new(t[0], t[1], t[2]),
                rotation: Quat::new(q[0], q[1], q[2], q[3]).unwrap(),
                scale: Vec3::new(s[0], s[1], s[2]),
            }
        );
    }
    assert_eq!(scene.meshes.len(), 1);
    assert_positions(
        &scene.meshes[0].positions,
        &[[-0.5, 0.0, 0.25], [0.5, 0.0, 0.25], [0.0, 1.0, -0.75]],
    );
    assert_eq!(scene.meshes[0].indices, [1, 2, 0]);
    assert!(scene.instances.matrices().is_empty());
    assert!(scene.layers.is_empty());
    assert!(scene.hierarchy.world_matrices().is_ok());
}

#[test]
fn gltf_import_instances_fixture() {
    let scene = import_gltf(
        &fixture("instances.gltf"),
        "instances.bin",
        &fixture("instances.bin"),
    )
    .unwrap();
    assert_eq!(scene.hierarchy.nodes.len(), 100);
    for (k, node) in scene.hierarchy.nodes.iter().enumerate() {
        assert_eq!(node.parent, None);
        assert_eq!(node.mesh, Some(0));
        assert_eq!(
            node.transform,
            Transform {
                translation: Vec3::new((2 * (k % 10)) as f32, 0.0, (2 * (k / 10)) as f32),
                rotation: Quat::IDENTITY,
                scale: Vec3::new(1.0, 1.0, 1.0),
            }
        );
    }
    assert_eq!(scene.meshes.len(), 1);
    assert_positions(
        &scene.meshes[0].positions,
        &[
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
        ],
    );
    assert_eq!(scene.meshes[0].indices, [0, 1, 2, 0, 2, 3]);
    assert!(scene.instances.matrices().is_empty());
    assert!(scene.layers.is_empty());
}

#[test]
fn gltf_matrix_decomposes_and_skew_is_refused() {
    let a = [
        0.0, 2.0, 0.0, 0.0, -3.0, 0.0, 0.0, 0.0, 0.0, 0.0, 4.0, 0.0, 1.0, 2.0, 3.0, 1.0,
    ];
    let scene = import(&matrix_doc(a), "m.bin", &[]).unwrap();
    let t = scene.hierarchy.nodes[0].transform;
    assert_eq!(t.translation, Vec3::new(1.0, 2.0, 3.0));
    assert_eq!(t.scale, Vec3::new(2.0, 3.0, 4.0));
    let m = t.to_matrix().unwrap();
    for (r, row) in m.m.iter().enumerate() {
        for (c, value) in row.iter().enumerate() {
            assert!((f64::from(*value) - f64::from(a[c * 4 + r])).abs() <= 1e-6);
        }
    }
    let identity = [
        1.0, 0.0, 0.0, 0.0, // column x
        0.0, 1.0, 0.0, 0.0, // column y
        0.0, 0.0, 1.0, 0.0, // column z
        0.0, 0.0, 0.0, 1.0, // translation
    ];
    for (slot, value) in [(4, 1.0), (0, -1.0), (3, 0.5), (0, 0.0)] {
        let mut a = identity;
        a[slot] = value;
        assert_eq!(
            import(&matrix_doc(a), "m.bin", &[]).unwrap_err(),
            GltfError::Skew { node: 0 }
        );
    }
    let text = edit(
        &matrix_doc(identity),
        r#""matrix":["#,
        r#""translation":[0,0,0],"matrix":["#,
    );
    assert_eq!(
        import(&text, "m.bin", &[]).unwrap_err(),
        GltfError::Invalid("nodes[0].matrix with TRS".into())
    );
    // Independent f64 references: diagonal matrices remain exact at both f32 extremes.
    for s in [f32::from_bits(1), f32::MIN_POSITIVE, f32::MAX] {
        let mut a = identity;
        for k in [0, 5, 10] {
            a[k] = s;
        }
        let scene = import(&matrix_doc(a), "m.bin", &[]).unwrap();
        let t = scene.hierarchy.nodes[0].transform;
        assert_eq!(t.scale, Vec3::new(s, s, s));
        let m = t.to_matrix().unwrap();
        for (r, row) in m.m.iter().enumerate() {
            for (c, value) in row.iter().enumerate() {
                assert_eq!(f64::from(*value), f64::from(a[c * 4 + r]));
            }
        }
    }
    // Exercise each largest-component branch and near-cancelling column dot products.
    for signs in [[1.0, -1.0, -1.0], [-1.0, 1.0, -1.0], [-1.0, -1.0, 1.0]] {
        let mut a = identity;
        for (k, sign) in [0, 5, 10].into_iter().zip(signs) {
            a[k] = sign;
        }
        let scene = import(&matrix_doc(a), "m.bin", &[]).unwrap();
        let m = scene.hierarchy.nodes[0].transform.to_matrix().unwrap();
        for (r, row) in m.m.iter().enumerate() {
            for (c, value) in row.iter().enumerate() {
                assert_eq!(*value, a[c * 4 + r]);
            }
        }
    }
    let mut a = identity;
    let u = std::f32::consts::FRAC_1_SQRT_2;
    a[0] = u;
    a[1] = u;
    a[4] = -u;
    a[5] = u;
    let scene = import(&matrix_doc(a), "m.bin", &[]).unwrap();
    let m = scene.hierarchy.nodes[0].transform.to_matrix().unwrap();
    for (r, row) in m.m.iter().enumerate() {
        for (c, value) in row.iter().enumerate() {
            assert!((f64::from(*value) - f64::from(a[c * 4 + r])).abs() <= 1e-6);
        }
    }
    a[0] = f32::MAX;
    a[1] = f32::MAX;
    a[4] = -f32::MAX;
    a[5] = f32::MAX;
    assert_eq!(
        import(&matrix_doc(a), "m.bin", &[]).unwrap_err(),
        GltfError::Invalid("nodes[0].matrix".into())
    );
}

#[test]
fn gltf_refuses_unsupported_features() {
    let text = hierarchy_text();
    let bin = fixture("hierarchy.bin");
    for key in [
        "animations",
        "skins",
        "cameras",
        "materials",
        "extensionsUsed",
    ] {
        let edited = edit(
            &text,
            "\"scene\": 0,",
            &format!("\"scene\": 0,\n  \"{key}\": [],"),
        );
        refuses(&edited, &bin, GltfError::Unsupported(key.into()));
    }
    for (from, to, path) in [
        (
            r#"{"name": "left", "#,
            r#"{"name": "left", "camera": 0, "#,
            "nodes[1].camera",
        ),
        (
            r#""mode": 4}"#,
            r#""mode": 4, "material": 0}"#,
            "meshes[0].primitives[0].material",
        ),
        (
            r#""mode": 4"#,
            r#""mode": 1"#,
            "meshes[0].primitives[0].mode=1",
        ),
        (
            r#"{"POSITION": 0}"#,
            r#"{"POSITION": 0, "NORMAL": 0}"#,
            "meshes[0].primitives[0].attributes.NORMAL",
        ),
        (
            r#""type": "VEC3", "#,
            r#""type": "VEC3", "sparse": {}, "#,
            "accessors[0].sparse",
        ),
        (
            r#""mode": 4}]"#,
            r#""mode": 4}, {"attributes": {"POSITION": 0}, "indices": 1}]"#,
            "meshes[0].primitives.len=2",
        ),
        (
            r#"[{"nodes": [0]}]"#,
            r#"[{"nodes": [0]}, {"nodes": [0]}]"#,
            "scenes.len=2",
        ),
        (
            r#""byteLength": 36, "#,
            r#""byteLength": 36, "byteStride": 24, "#,
            "bufferViews[0].byteStride=24",
        ),
        (
            r#""count": 3, "type": "SCALAR""#,
            r#""count": 3, "type": "SCALAR", "normalized": true"#,
            "accessors[1].normalized=true",
        ),
        (
            r#""indices": 1, "#,
            "",
            "meshes[0].primitives[0] without indices",
        ),
        (
            r#"{"bufferView": 0, "byteOffset": 0, "componentType": 5126"#,
            r#"{"byteOffset": 0, "componentType": 5126"#,
            "accessors[0] without bufferView",
        ),
        (
            r#"{"uri": "hierarchy.bin", "#,
            "{",
            "buffers[0] without uri",
        ),
        (
            r#"{"uri": "hierarchy.bin", "byteLength": 44}"#,
            r#"{"uri": "hierarchy.bin", "byteLength": 44}, {"uri": "hierarchy.bin", "byteLength": 44}"#,
            "buffers.len=2",
        ),
        (
            r#""version": "2.0""#,
            r#""version": "1.0""#,
            "asset.version=1.0",
        ),
    ] {
        refuses(
            &edit(&text, from, to),
            &bin,
            GltfError::Unsupported(path.into()),
        );
    }
}

#[test]
fn gltf_refuses_bad_buffer_uris_and_lengths() {
    let text = hierarchy_text();
    let bin = fixture("hierarchy.bin");
    for uri in [
        "data:application/octet-stream;base64,AAAA",
        "../hierarchy.bin",
        "sub/hierarchy.bin",
        "C:hierarchy.bin",
        "hierarchy%2Ebin",
        "other.bin",
        r"sub\hierarchy.bin",
        "a\r.bin",
        "a\n.bin",
    ] {
        let escaped = uri
            .replace('\\', "\\\\")
            .replace('\r', "\\r")
            .replace('\n', "\\n");
        refuses(
            &edit(&text, "hierarchy.bin", &escaped),
            &bin,
            GltfError::BufferUri(uri.into()),
        );
    }
    for uri in [
        "../hierarchy.bin",
        "",
        ".hidden.bin",
        "no.bin/",
        "C:x.bin",
        "a\\b.bin",
        "a%.bin",
        "a\r.bin",
        "a\n.bin",
        "\u{e9}.bin",
        "wrong.BIN",
        "a..bin",
    ] {
        assert_eq!(
            import(&text, uri, &bin).unwrap_err(),
            GltfError::BufferUri(uri.into())
        );
    }
    let too_long = format!("{}.bin", "a".repeat(252));
    assert_eq!(
        import(&text, &too_long, &bin).unwrap_err(),
        GltfError::BufferUri(too_long)
    );
    refuses(
        &text,
        &bin[..43],
        GltfError::BinLength {
            declared: 44,
            actual: 43,
        },
    );
    let mut longer = bin;
    longer.extend([0; 4]);
    refuses(
        &text,
        &longer,
        GltfError::BinLength {
            declared: 44,
            actual: 48,
        },
    );
    assert_eq!(
        import(&minimal("{}"), "m.bin", &[0; 4]).unwrap_err(),
        GltfError::BinLength {
            declared: 0,
            actual: 4,
        }
    );
    let uri = format!("{}.bin", "a".repeat(251));
    assert!(import(&edit(&text, "hierarchy.bin", &uri), &uri, &longer[..44]).is_ok());
}

#[test]
fn gltf_refuses_out_of_range_accessors() {
    let text = hierarchy_text();
    let bin = fixture("hierarchy.bin");
    for count in ["4", "4294967295"] {
        let edited = edit(
            &text,
            r#""count": 3, "type": "VEC3""#,
            &format!(r#""count": {count}, "type": "VEC3""#),
        );
        refuses(&edited, &bin, GltfError::OutOfRange("accessors[0]".into()));
    }
    let edited = edit(
        &text,
        r#""count": 3, "type": "VEC3""#,
        r#""count": 9007199254740993, "type": "VEC3""#,
    );
    refuses(
        &edited,
        &bin,
        GltfError::Invalid("accessors[0].count".into()),
    );
    for (from, to, expected) in [
        (
            r#""byteOffset": 0, "componentType": 5126"#,
            r#""byteOffset": 4, "componentType": 5126"#,
            GltfError::OutOfRange("accessors[0]".into()),
        ),
        (
            r#""byteOffset": 36, "byteLength": 6"#,
            r#""byteOffset": 40, "byteLength": 6"#,
            GltfError::OutOfRange("bufferViews[1]".into()),
        ),
        (
            r#""byteOffset": 36, "byteLength": 6"#,
            r#""byteOffset": 37, "byteLength": 6"#,
            bad_accessor(1, "misaligned"),
        ),
        (
            r#""count": 3, "type": "SCALAR""#,
            r#""count": 2, "type": "SCALAR""#,
            bad_accessor(1, "index count not a multiple of 3"),
        ),
        (
            r#""componentType": 5123"#,
            r#""componentType": 5126"#,
            bad_accessor(
                1,
                "index accessor must be SCALAR UNSIGNED_BYTE, UNSIGNED_SHORT or UNSIGNED_INT",
            ),
        ),
        (
            r#""componentType": 5126"#,
            r#""componentType": 5123"#,
            bad_accessor(0, "position accessor must be VEC3 FLOAT"),
        ),
        (
            r#""count": 3, "type": "VEC3""#,
            r#""count": 0, "type": "VEC3""#,
            bad_accessor(0, "count is zero"),
        ),
        (
            r#""POSITION": 0"#,
            r#""POSITION": 2"#,
            GltfError::BadIndex {
                kind: "accessor",
                index: 2,
            },
        ),
        (
            r#""bufferView": 0"#,
            r#""bufferView": 2"#,
            GltfError::BadIndex {
                kind: "bufferView",
                index: 2,
            },
        ),
        (
            r#""buffer": 0"#,
            r#""buffer": 1"#,
            GltfError::BadIndex {
                kind: "buffer",
                index: 1,
            },
        ),
    ] {
        refuses(&edit(&text, from, to), &bin, expected);
    }
    let mut invalid_index = bin.clone();
    invalid_index[36] = 3;
    refuses(
        &text,
        &invalid_index,
        bad_accessor(1, "index >= vertex count"),
    );
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut invalid_position = bin.clone();
        invalid_position[..4].copy_from_slice(&value.to_le_bytes());
        refuses(
            &text,
            &invalid_position,
            bad_accessor(0, "non-finite position"),
        );
    }
    // UNSIGNED_BYTE has the same widened values, with a shorter accessor span.
    let edited = edit(
        &text,
        r#""componentType": 5123"#,
        r#""componentType": 5121"#,
    );
    let mut bytes = bin;
    bytes[36..39].copy_from_slice(&[1, 2, 0]);
    assert_eq!(
        import(&edited, "hierarchy.bin", &bytes).unwrap().meshes[0].indices,
        [1, 2, 0]
    );
    for value in [f32::from_bits(1), f32::MAX, -0.0] {
        bytes[..4].copy_from_slice(&value.to_le_bytes());
        let scene = import(&edited, "hierarchy.bin", &bytes).unwrap();
        assert_eq!(scene.meshes[0].positions[0][0].to_bits(), value.to_bits());
    }
    let text = edit(
        &text,
        r#""byteLength": 36, "#,
        r#""byteLength": 36, "byteStride": 12, "#,
    );
    assert!(import(&text, "hierarchy.bin", &fixture("hierarchy.bin")).is_ok());
    let mut bytes = fixture("instances.bin");
    bytes[48..52].copy_from_slice(&65536_u32.to_le_bytes());
    assert_eq!(
        import_gltf(&fixture("instances.gltf"), "instances.bin", &bytes).unwrap_err(),
        bad_accessor(1, "index >= vertex count")
    );
}

#[test]
fn gltf_refuses_malformed_structure() {
    assert_eq!(
        import_gltf(&[0xff], "m.bin", &[]).unwrap_err(),
        GltfError::Utf8
    );
    let json_error = scene::json::read("{").unwrap_err();
    assert_eq!(
        import("{", "m.bin", &[]).unwrap_err(),
        GltfError::Json(json_error)
    );
    assert_eq!(
        import("[]", "m.bin", &[]).unwrap_err(),
        GltfError::Invalid("document".into())
    );
    let text = hierarchy_text();
    let bin = fixture("hierarchy.bin");
    for (from, to, expected) in [
        (
            "  \"asset\": {\"version\": \"2.0\", \"generator\": \"broadsword forge fixture\"},\n",
            "",
            GltfError::Invalid("asset".into()),
        ),
        (
            r#""scene": 0,"#,
            "\"scene\": 0,\n  \"scene\": 0,",
            GltfError::Invalid("scene duplicate".into()),
        ),
        (
            r#""name": "left", "mesh": 0"#,
            r#""name": "left", "mesh": 0.5"#,
            GltfError::Invalid("nodes[1].mesh".into()),
        ),
        (
            r#""name": "left", "mesh": 0"#,
            r#""name": "left", "mesh": 1"#,
            GltfError::BadIndex {
                kind: "mesh",
                index: 1,
            },
        ),
        (
            r#""children": [1, 2]"#,
            r#""children": [1, 9]"#,
            GltfError::BadIndex {
                kind: "node",
                index: 9,
            },
        ),
        (
            r#""children": [1, 2]"#,
            r#""children": [1, 2, 2]"#,
            GltfError::Invalid("nodes[2] has two parents".into()),
        ),
        (
            r#""children": [1, 2]"#,
            r#""children": [1]"#,
            GltfError::Invalid("nodes[2] is a root not in the scene".into()),
        ),
        (
            r#""rotation": [0.5, 0.5, 0.5, 0.5]"#,
            r#""rotation": [0.0, 0.0, 0.0, 0.0]"#,
            GltfError::Invalid("nodes[0].rotation".into()),
        ),
        (
            r#""translation": [1.0, 2.0, 3.0]"#,
            r#""translation": [1.0, 2.0]"#,
            GltfError::Invalid("nodes[0].translation".into()),
        ),
        (
            r#""translation": [1.0, 2.0, 3.0]"#,
            r#""translation": [1e39, 2.0, 3.0]"#,
            GltfError::Invalid("nodes[0].translation".into()),
        ),
        (
            r#""scene": 0"#,
            r#""scene": 1"#,
            GltfError::BadIndex {
                kind: "scene",
                index: 1,
            },
        ),
        (
            r#"[{"nodes": [0]}]"#,
            r#"[{"nodes": [0, 1]}]"#,
            GltfError::Invalid("scenes[0].nodes[1] has a parent".into()),
        ),
    ] {
        refuses(&edit(&text, from, to), &bin, expected);
    }
    let cycle = edit(&text, r#""children": [1, 2], "#, "");
    let cycle = edit(
        &cycle,
        r#"{"name": "left", "#,
        r#"{"name": "left", "children": [2], "#,
    );
    let cycle = edit(
        &cycle,
        r#"{"name": "right", "#,
        r#"{"name": "right", "children": [1], "#,
    );
    refuses(&cycle, &bin, GltfError::Hierarchy(HierarchyError::Cycle));
    for value in ["-1", "0.5", "4294967296", "1e300", "null", "true", "\"0\""] {
        let edited = edit(
            &text,
            r#""count": 3, "type": "VEC3""#,
            &format!(r#""count": {value}, "type": "VEC3""#),
        );
        refuses(
            &edited,
            &bin,
            GltfError::Invalid("accessors[0].count".into()),
        );
    }
    for (from, to, path) in [
        (
            r#""version": "2.0""#,
            r#""version": "2.0", "version": "2.0""#,
            "asset.version duplicate",
        ),
        (
            r#""mesh": 0"#,
            r#""mesh": 0, "mesh": 0"#,
            "nodes[1].mesh duplicate",
        ),
        (
            r#""POSITION": 0"#,
            r#""POSITION": 0, "POSITION": 0"#,
            "meshes[0].primitives[0].attributes.POSITION duplicate",
        ),
        (
            r#""count": 3"#,
            r#""count": 3, "count": 3"#,
            "accessors[0].count duplicate",
        ),
        (r#""name": "root""#, r#""name": 0"#, "nodes[0].name"),
        (
            r#""target": 34962"#,
            r#""target": 0"#,
            "bufferViews[0].target",
        ),
    ] {
        refuses(
            &edit(&text, from, to),
            &bin,
            GltfError::Invalid(path.into()),
        );
    }
}

#[test]
fn adversarial_glb_and_oversized_counts_fail_before_allocation() {
    // Raw GLB header with huge claimed total/chunk lengths cannot trigger binary chunk pre-allocation.
    let mut fake_glb = Vec::new();
    fake_glb.extend_from_slice(b"glTF");
    fake_glb.extend_from_slice(&2_u32.to_le_bytes());
    fake_glb.extend_from_slice(&u32::MAX.to_le_bytes());
    fake_glb.extend_from_slice(&(u32::MAX - 20).to_le_bytes());
    fake_glb.extend_from_slice(b"JSON");
    assert!(matches!(
        import_gltf(&fake_glb, "mesh.bin", &[]),
        Err(GltfError::Json(_) | GltfError::Utf8)
    ));

    let text = hierarchy_text();
    let bin = hierarchy_bytes();

    // Claimed buffer length exceeding actual `bin.len()` fails immediately with `BinLength`.
    let huge_buf = edit(
        &text,
        &format!(r#""byteLength": {}"#, bin.len()),
        r#""byteLength": 4294967295"#,
    );
    refuses(
        &huge_buf,
        &bin,
        GltfError::BinLength {
            declared: 4_294_967_295,
            actual: bin.len(),
        },
    );

    // Oversized `bufferViews[0].byteOffset + byteLength` fails with `OutOfRange`.
    let oob_view = edit(
        &text,
        r#""byteOffset": 0, "byteLength": 36"#,
        r#""byteOffset": 4294967290, "byteLength": 16"#,
    );
    refuses(&oob_view, &bin, GltfError::OutOfRange("bufferViews[0]".into()));

    // Oversized `accessors[0].count` (4B vertices) rejected by checked byte-range math before `Vec::with_capacity`.
    let huge_acc = edit(&text, r#""count": 3, "type": "VEC3""#, r#""count": 4294967295, "type": "VEC3""#);
    refuses(&huge_acc, &bin, GltfError::OutOfRange("accessors[0]".into()));

    // `import_glb` rejects oversized GLB chunk/total lengths before any allocation.
    assert!(matches!(
        scene::gltf::import_glb(&fake_glb),
        Err(GltfError::OutOfRange(_))
    ));
}

#[test]
fn import_glb_parses_interleaved_attributes_textures_materials_and_vrm_bones() {
    let mut bin = Vec::new();
    // 3 vertices: pos (3*f32) + normal (3*f32) + uv (2*f32) = stride 32 bytes (96 bytes total)
    let verts = [
        ([0.0_f32, 0.0, 0.0], [0.0_f32, 0.0, 1.0], [0.0_f32, 0.0]),
        ([1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0]),
        ([0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0]),
    ];
    for (p, n, uv) in verts {
        for f in p {
            bin.extend(f.to_le_bytes());
        }
        for f in n {
            bin.extend(f.to_le_bytes());
        }
        for f in uv {
            bin.extend(f.to_le_bytes());
        }
    }
    for idx in [0_u16, 1, 2] {
        bin.extend(idx.to_le_bytes());
    }
    let img_offset = bin.len();
    let img_bytes = b"\x89PNG\r\n\x1a\nMOCK";
    bin.extend_from_slice(img_bytes);
    while bin.len() % 4 != 0 {
        bin.push(0);
    }

    let json = format!(
        r#"{{
  "asset": {{ "version": "2.0" }},
  "bufferViews": [
    {{ "buffer": 0, "byteOffset": 0, "byteLength": 96, "byteStride": 32 }},
    {{ "buffer": 0, "byteOffset": 96, "byteLength": 6 }},
    {{ "buffer": 0, "byteOffset": {img_offset}, "byteLength": {} }}
  ],
  "accessors": [
    {{ "bufferView": 0, "byteOffset": 0, "componentType": 5126, "count": 3, "type": "VEC3" }},
    {{ "bufferView": 0, "byteOffset": 12, "componentType": 5126, "count": 3, "type": "VEC3" }},
    {{ "bufferView": 0, "byteOffset": 24, "componentType": 5126, "count": 3, "type": "VEC2" }},
    {{ "bufferView": 1, "byteOffset": 0, "componentType": 5123, "count": 3, "type": "SCALAR" }}
  ],
  "images": [{{ "mimeType": "image/png", "bufferView": 2 }}],
  "textures": [{{ "source": 0 }}],
  "materials": [{{
    "name": "HairCard",
    "pbrMetallicRoughness": {{ "baseColorTexture": {{ "index": 0 }}, "metallicFactor": 0.0, "roughnessFactor": 0.45 }},
    "alphaMode": "MASK",
    "alphaCutoff": 0.4,
    "doubleSided": true
  }}],
  "meshes": [{{
    "name": "Head",
    "primitives": [{{
      "attributes": {{ "POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2 }},
      "indices": 3,
      "material": 0
    }}]
  }}],
  "nodes": [
    {{ "name": "Root", "translation": [0, 1, 0], "children": [1] }},
    {{ "name": "Child", "mesh": 0, "translation": [2, 0, 0] }}
  ],
  "extensions": {{
    "VRM": {{
      "exporterVersion": "VRoidStudio",
      "meta": {{ "title": "Sample", "licenseName": "CC0" }},
      "humanoid": {{ "humanBones": [{{ "bone": "hips", "node": 0 }}] }}
    }}
  }}
}}"#,
        img_bytes.len()
    );
    let mut json_bytes = json.into_bytes();
    while json_bytes.len() % 4 != 0 {
        json_bytes.push(b' ');
    }
    let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut glb = Vec::with_capacity(total_len);
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2_u32.to_le_bytes());
    glb.extend_from_slice(&(total_len as u32).to_le_bytes());
    glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x4E4F_534A_u32.to_le_bytes());
    glb.extend_from_slice(&json_bytes);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x004E_4942_u32.to_le_bytes());
    glb.extend_from_slice(&bin);

    let doc = scene::gltf::import_glb(&glb).expect("import_glb");
    assert_eq!(doc.meshes.len(), 1);
    assert_eq!(doc.meshes[0].primitives[0].positions.len(), 3);
    assert_eq!(doc.meshes[0].primitives[0].texcoords, vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]);
    assert_eq!(doc.materials[0].alpha_mode, scene::gltf::GlbAlphaMode::Mask);
    assert!((doc.materials[0].alpha_cutoff - 0.4).abs() < 1e-6);
    assert!(doc.materials[0].double_sided);
    assert_eq!(**doc.images[0].data.read().unwrap(), *img_bytes);
    assert_eq!(doc.nodes[1].world_matrix[0][3], 2.0);
    assert_eq!(doc.nodes[1].world_matrix[1][3], 1.0);
    let vrm = doc.vrm.expect("vrm metadata");
    assert_eq!(vrm.title.as_deref(), Some("Sample"));
    assert_eq!(vrm.humanoid_bones.get("hips"), Some(&0));
}

/// A text glTF that keeps its data in two other files and uses the parts of the format that
/// `import_glb_parses_interleaved_attributes_textures_materials_and_vrm_bones` does not.
const LAMP: &str = r#"{
  "asset": { "version": "2.0" },
  "extensionsUsed": ["KHR_texture_transform"],
  "buffers": [
    { "uri": "first%20part.bin", "byteLength": 76 },
    { "uri": "second.bin", "byteLength": 128 }
  ],
  "bufferViews": [
    { "buffer": 0, "byteOffset": 0, "byteLength": 48 },
    { "buffer": 0, "byteOffset": 48, "byteLength": 12 },
    { "buffer": 0, "byteOffset": 60, "byteLength": 4 },
    { "buffer": 0, "byteOffset": 64, "byteLength": 12 },
    { "buffer": 1, "byteOffset": 0, "byteLength": 128 }
  ],
  "accessors": [
    { "bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3" },
    { "bufferView": 1, "componentType": 5121, "normalized": true, "count": 4, "type": "VEC3" },
    { "componentType": 5126, "count": 4, "type": "VEC3",
      "sparse": { "count": 1, "indices": { "bufferView": 2, "componentType": 5121 }, "values": { "bufferView": 3 } } },
    { "bufferView": 4, "componentType": 5126, "count": 2, "type": "MAT4" },
    { "componentType": 5126, "count": 4, "type": "VEC2" }
  ],
  "images": [{ "uri": "data:image/png;base64,AQID" }, { "uri": "glow.png" }],
  "samplers": [{ "wrapS": 33071, "wrapT": 33648, "magFilter": 9728, "minFilter": 9985 }, { "minFilter": 9729 }],
  "textures": [{ "source": 0, "sampler": 0 }, { "source": 1, "sampler": 1 }, { "source": 1 }],
  "materials": [{
    "pbrMetallicRoughness": { "baseColorTexture": { "index": 0, "texCoord": 0, "extensions": {
      "KHR_texture_transform": { "offset": [0.25, 0.5], "rotation": 1.5, "scale": [2, 3], "texCoord": 1 } } } },
    "extensions": {
      "KHR_materials_emissive_strength": { "emissiveStrength": 4 },
      "KHR_materials_ior": { "ior": 1.4 },
      "KHR_materials_clearcoat": { "clearcoatFactor": 0.5, "clearcoatNormalTexture": { "index": 2, "scale": 0.7 } },
      "KHR_materials_sheen": { "sheenColorFactor": [0.1, 0.2, 0.3], "sheenRoughnessFactor": 0.6 },
      "KHR_materials_specular": { "specularColorFactor": [1, 0.5, 0], "specularTexture": { "index": 1 } },
      "KHR_materials_transmission": { "transmissionFactor": 0.9 },
      "KHR_materials_diffuse_transmission": { "diffuseTransmissionFactor": 0.4,
        "diffuseTransmissionColorFactor": [0.6, 1, 0.2], "diffuseTransmissionColorTexture": { "index": 1 } },
      "KHR_materials_volume": { "thicknessFactor": 0.2, "attenuationColor": [0.5, 0.6, 0.7] },
      "KHR_materials_anisotropy": { "anisotropyStrength": 0.8, "anisotropyRotation": 0.3 },
      "KHR_materials_iridescence": { "iridescenceFactor": 1, "iridescenceThicknessMaximum": 550 }
    }
  }, { "extensions": { "KHR_materials_unlit": {} } }],
  "meshes": [{
    "weights": [0.25],
    "primitives": [{ "mode": 5, "material": 0,
      "attributes": { "POSITION": 0, "COLOR_0": 1, "TEXCOORD_0": 4, "TEXCOORD_1": 4 },
      "targets": [{ "POSITION": 2 }] }]
  }],
  "skins": [{ "joints": [2, 1], "inverseBindMatrices": 3 }, { "joints": [1] }],
  "nodes": [
    { "mesh": 0, "skin": 0, "weights": [1] },
    { "translation": [1, 0, 0] },
    { "children": [1] },
    { "name": "elsewhere" }
  ],
  "scene": 1,
  "scenes": [{ "nodes": [3] }, { "nodes": [0, 2] }]
}"#;

fn lamp_files(name: &str) -> Result<Vec<u8>, String> {
    let floats = |values: &[f32]| -> Vec<u8> { values.iter().flat_map(|v| v.to_le_bytes()).collect() };
    match name {
        "first part.bin" => {
            let mut out = floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0]);
            out.extend([255, 0, 0, 0, 255, 0, 0, 0, 255, 51, 51, 51]);
            out.extend([2, 0, 0, 0]);
            out.extend(floats(&[0.0, 0.0, 5.0]));
            Ok(out)
        }
        // Two matrices by column: a move along x by 7, and one along z by 9.
        "second.bin" => {
            let mut matrices = [0.0; 32];
            for i in [0, 5, 10, 15, 16, 21, 26, 31] {
                matrices[i] = 1.0;
            }
            (matrices[12], matrices[30]) = (7.0, 9.0);
            Ok(floats(&matrices))
        }
        "glow.png" => Ok(vec![9]),
        _ => Err("does not exist".into()),
    }
}

#[test]
fn simpler_nodes_take_the_place_of_those_they_stand_for() {
    let text = r#"{ "asset": { "version": "2.0" }, "scenes": [{ "nodes": [0, 5, 6] }], "nodes": [
        { "children": [1], "extensions": { "MSFT_lod": { "ids": [2, 4] } } },
        {}, { "children": [3] }, {}, {},
        { "extensions": { "MSFT_lod": { "ids": [7] } } },
        {}, {} ] }"#;
    let read = |text: &str| {
        scene::gltf::import_gltf_file(text.as_bytes(), |_| Err::<Vec<u8>, _>("none".into()))
    };
    let doc = read(text).unwrap();
    assert_eq!(doc.nodes[0].simpler, [2, 4]);
    let which = |shown: &[bool]| -> Vec<usize> { (0..8).filter(|&i| shown[i]).collect() };
    assert_eq!(which(&doc.shown), [0, 1, 5, 6]);
    // What has fewer versions keeps its last, and what has none stays.
    let versions: Vec<_> = doc.simpler().iter().map(|shown| which(shown)).collect();
    assert_eq!(versions, [vec![2, 3, 6, 7], vec![4, 6, 7]]);

    assert!(read(&edit(text, r#""ids": [7]"#, r#""ids": []"#)).is_ok());
    let missing = GltfError::BadIndex {
        kind: "node",
        index: 8,
    };
    assert_eq!(read(&edit(text, "[7]", "[8]")).unwrap_err(), missing);
    let odd = GltfError::Invalid("nodes[5].extensions.MSFT_lod.ids".into());
    assert_eq!(read(&edit(text, "[7]", r#"["7"]"#)).unwrap_err(), odd);
}

#[test]
fn textures_prefer_their_ktx2_picture() {
    let ktx2 = r#""extensions": { "KHR_texture_basisu": { "source": 1 } }"#;
    for (texture, source) in [
        (format!(r#"{{ "source": 0, {ktx2} }}"#), Some(1)),
        (format!("{{ {ktx2} }}"), Some(1)),
        (r#"{ "source": 0, "extensions": { "KHR_texture_basisu": {} } }"#.to_owned(), Some(0)),
        (r#"{ "extensions": {} }"#.to_owned(), None),
    ] {
        let text = LAMP.replacen(r#"{ "source": 0, "sampler": 0 }"#, &texture, 1);
        let doc = scene::gltf::import_gltf_file(text.as_bytes(), lamp_files).expect("text glTF");
        assert_eq!(doc.textures, [source, Some(1), Some(1)]);
    }
    let text = LAMP.replacen(r#"{ "source": 0, "sampler": 0 }"#, &format!("{{ {} }}", ktx2.replace('1', "2")), 1);
    assert!(scene::gltf::import_gltf_file(text.as_bytes(), lamp_files).is_err(), "there is no such picture");
}

#[test]
fn text_gltf_reads_its_other_files_and_extensions() {
    let doc = scene::gltf::import_gltf_file(LAMP.as_bytes(), lamp_files).expect("text glTF");
    assert_eq!(**doc.images[0].data.read().unwrap(), [1, 2, 3]);
    assert_eq!(**doc.images[1].data.read().unwrap(), [9]);

    let primitive = &doc.meshes[0].primitives[0];
    // Both triangles of the strip wind the same way.
    assert_eq!(primitive.indices, [0, 1, 2, 2, 1, 3]);
    assert_eq!(primitive.colors[0], [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(primitive.colors[3], [0.2, 0.2, 0.2, 1.0]);
    assert_eq!(primitive.texcoords_1.len(), 4);
    let zero = [0.0; 3];
    assert_eq!(primitive.morph_targets[0].positions, [zero, zero, [0.0, 0.0, 5.0], zero]);
    assert!(primitive.morph_targets[0].normals.is_empty());
    assert_eq!(doc.meshes[0].morph_weights, [0.25]);
    assert_eq!(doc.nodes[0].morph_weights.as_deref(), Some(&[1.0][..]));

    use scene::gltf::{GlbSampler, GlbWrap};
    assert_eq!(
        doc.samplers,
        [
            GlbSampler {
                wrap: [GlbWrap::Clamp, GlbWrap::Mirror],
                nearest_mag: true,
                nearest_mip: true,
                ..GlbSampler::default()
            },
            GlbSampler { no_mips: true, ..GlbSampler::default() },
            GlbSampler::default(),
        ]
    );

    assert_eq!(doc.skins[0].joints, [2, 1]);
    assert_eq!(doc.skins[0].inverse_bind[0][0][3], 7.0);
    assert_eq!(doc.skins[0].inverse_bind[1][2][3], 9.0);
    assert_eq!(doc.skins[1].inverse_bind[0][0], [1.0, 0.0, 0.0, 0.0]);
    assert_eq!(doc.shown, [true, true, true, false]);

    let m = &doc.materials[0];
    let base = m.base_color_texture.unwrap();
    assert_eq!((base.index, base.tex_coord), (0, 1));
    assert_eq!(base.transform.offset, [0.25, 0.5]);
    assert_eq!(base.transform.scale, [2.0, 3.0]);
    assert_eq!(base.transform.rotation, 1.5);
    assert_eq!((m.emissive_strength, m.ior), (4.0, 1.4));
    let coat = m.clearcoat.unwrap();
    assert_eq!((coat.factor, coat.roughness, coat.normal_scale), (0.5, 0.0, 0.7));
    assert_eq!(coat.normal_texture.unwrap().index, 2);
    let sheen = m.sheen.unwrap();
    assert_eq!((sheen.color, sheen.roughness), ([0.1, 0.2, 0.3], 0.6));
    let specular = m.specular.unwrap();
    assert_eq!((specular.factor, specular.color), (1.0, [1.0, 0.5, 0.0]));
    assert_eq!(specular.texture.unwrap().index, 1);
    assert_eq!(m.transmission.unwrap().factor, 0.9);
    let leaf = m.diffuse_transmission.unwrap();
    assert_eq!((leaf.factor, leaf.color), (0.4, [0.6, 1.0, 0.2]));
    assert!(leaf.texture.is_none() && leaf.color_texture.unwrap().index == 1);
    let volume = m.volume.unwrap();
    assert_eq!((volume.thickness, volume.attenuation_color), (0.2, [0.5, 0.6, 0.7]));
    assert!(volume.attenuation_distance.is_infinite());
    let grain = m.anisotropy.unwrap();
    assert_eq!((grain.strength, grain.rotation), (0.8, 0.3));
    let film = m.iridescence.unwrap();
    assert_eq!((film.factor, film.ior, film.thickness), (1.0, 1.3, [100.0, 550.0]));
    assert!(!m.unlit && doc.materials[1].unlit);
}

#[test]
fn text_gltf_names_what_it_cannot_read() {
    let import = |text: &str| scene::gltf::import_gltf_file(text.as_bytes(), lamp_files);
    let missing = LAMP.replace("glow.png", "gone.png");
    assert_eq!(
        import(&missing),
        Err(GltfError::Resource { uri: "gone.png".into(), reason: "does not exist".into() })
    );
    let long = LAMP.replace("\"byteLength\": 76", "\"byteLength\": 80");
    assert_eq!(import(&long), Err(GltfError::BinLength { declared: 80, actual: 76 }));
    // One past the end of its own buffer, though not past the end of all of them.
    let across = LAMP.replace("\"byteOffset\": 64, \"byteLength\": 12", "\"byteOffset\": 64, \"byteLength\": 13");
    assert_eq!(import(&across), Err(GltfError::OutOfRange("bufferViews[3]".into())));
    let packed = LAMP.replace("extensionsUsed", "extensionsRequired")
        .replace("[\"KHR_texture_transform\"]", "[\"KHR_draco_mesh_compression\"]");
    assert_eq!(import(&packed), Err(GltfError::Unsupported("KHR_draco_mesh_compression".into())));
    let huge = LAMP.replace("\"count\": 4, \"type\": \"VEC2\"", "\"count\": 4000000000, \"type\": \"VEC2\"");
    assert!(matches!(import(&huge), Err(GltfError::BadAccessor { accessor: 4, .. })));
    let sparse = LAMP.replace("\"count\": 4, \"type\": \"VEC3\",\n", "\"count\": 2, \"type\": \"VEC3\",\n");
    assert!(matches!(import(&sparse), Err(GltfError::BadAccessor { accessor: 2, .. })));
    let bone = LAMP.replace("\"joints\": [2, 1]", "\"joints\": [2, 11]");
    assert_eq!(import(&bone), Err(GltfError::BadIndex { kind: "node", index: 11 }));
}

#[test]
fn packed_views_are_what_they_were_before() {
    let text = String::from_utf8(fixture("meshopt/MeshoptCubeTest.gltf")).unwrap();
    let import = |text: &str, spare: bool| {
        scene::gltf::import_gltf_file(text.as_bytes(), |name: &str| match name {
            "MeshoptCubeTestFallback.bin" if !spare => Err("nobody needs it".into()),
            _ if name.ends_with(".png") => Ok(name.as_bytes().to_vec()),
            _ => Ok(fixture(&format!("meshopt/{name}"))),
        })
        .map(|mut doc| {
            // The way triangles are packed may name another of the three corners first.
            for part in doc.meshes.iter_mut().flat_map(|m| &mut m.primitives) {
                for corners in part.indices.as_chunks_mut::<3>().0 {
                    let least = (0..3).min_by_key(|k| corners[*k]).unwrap();
                    corners.rotate_left(least);
                }
            }
            doc
        })
    };
    // Who does not know the extension gets the same numbers from the other file.
    let plain = import(&text.replace("KHR_meshopt_compression", "NOT_KNOWN"), true).expect("the plain form");
    let vertices = plain.meshes.iter().flat_map(|m| &m.primitives).map(|p| p.positions.len());
    assert!(vertices.sum::<usize>() > 500);
    let named = r#""uri": "MeshoptCubeTestFallback.bin","#;
    assert!(text.contains(named));
    let alone = text.replace(named, "");
    let untold = edit(&alone, r#""fallback": true"#, r#""other": 1"#);
    for text in [&text, &alone, &untold, &text.replace("KHR_meshopt", "EXT_meshopt")] {
        assert_eq!(import(text, false).as_ref(), Ok(&plain));
    }
    let missing = untold.replace("KHR_meshopt_compression", "NOT_KNOWN");
    assert!(matches!(import(&missing, false), Err(GltfError::OutOfRange(_))));

    let first = text.find(r#""mode": "ATTRIBUTES""#).unwrap();
    let (before, after) = text.split_at(first);
    let broken = |from: &str, to: &str| {
        let at = before.rfind(from).unwrap();
        import(&format!("{}{to}{}{after}", &before[..at], &before[at + from.len()..]), false)
    };
    for (from, to) in [
        (r#""count": 24"#, r#""count": 25"#),
        (r#""byteStride": 20"#, r#""byteStride": 10"#),
        (r#""byteLength": 158"#, r#""byteLength": 90"#),
        (r#""byteLength": 158"#, r#""byteLength": 0"#),
    ] {
        assert!(matches!(broken(from, to), Err(GltfError::Invalid(_))), "{to}");
    }
    assert!(matches!(
        broken(r#""byteLength": 158"#, r#""byteLength": 99999"#),
        Err(GltfError::OutOfRange(_))
    ));
    for (from, to) in [("ATTRIBUTES", "TRIANGLES"), ("ATTRIBUTES", "WHATEVER")] {
        let text = format!("{before}{}", after.replacen(from, to, 1));
        assert!(matches!(import(&text, false), Err(GltfError::Invalid(_))), "{to}");
    }
}
