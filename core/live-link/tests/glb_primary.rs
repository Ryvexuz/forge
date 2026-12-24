//! A primary triangle decoder must never silently treat other bytes as geometry.
use live_link::{export_glb_bytes, import_glb_mesh_bytes};

fn triangle(change: impl FnOnce(&str) -> String) -> Vec<u8> {
    let bytes = export_glb_bytes(
        "tri",
        &[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
        &[[0., 0., 1.]; 3],
        &[[0.1, 0.4, 0.7]; 3],
        &[[0, 1, 2]],
    )
    .unwrap();
    let end = 20 + u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let mut json = change(std::str::from_utf8(&bytes[20..end]).unwrap()).into_bytes();
    json.resize(json.len().next_multiple_of(4), b' ');
    let mut out = bytes[..20].to_vec();
    out[12..16].copy_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend(json);
    out.extend(&bytes[end..]);
    let len = out.len() as u32;
    out[8..12].copy_from_slice(&len.to_le_bytes());
    out
}

fn reject(original: &str, replacement: &str, reason: &str) {
    let data = triangle(|s| {
        assert!(s.contains(original));
        s.replacen(original, replacement, 1)
    });
    match import_glb_mesh_bytes(&data) {
        Ok(_) => panic!("unexpectedly used {replacement} as embedded triangles"),
        Err(err) => assert!(err.contains(reason), "{err:?} did not mention {reason:?}"),
    }
}

#[test]
fn explicit_triangles_and_non_indexed_triangles_remain_supported() {
    for replacement in [r#""mode":4,"indices":3,"#, ""] {
        let bytes = triangle(|s| s.replace(r#""indices":3,"#, replacement));
        let mesh = import_glb_mesh_bytes(&bytes).unwrap();
        assert_eq!(mesh.name, "tri");
        assert_eq!(mesh.indices, [[0, 1, 2]]);
        assert_eq!(mesh.positions[2], [0., 1., 0.]);
    }
}

#[test]
fn a_non_triangle_mode_is_not_inferred_from_an_index_count() {
    for mode in ["0", "1", "2", "3", "5", "6", "-1", "4.5", "null"] {
        reject(
            r#""indices":3"#,
            &format!(r#""indices":3,"mode":{mode}"#),
            "mode",
        );
    }
}

#[test]
fn external_or_missing_buffer_cannot_alias_the_embedded_binary() {
    reject(r#""buffer":0"#, r#""buffer":1"#, "buffer");
    reject(
        r#""byteLength":120"#,
        r#""byteLength":120,"uri":"missing.bin""#,
        "external",
    );
    reject(r#""byteLength":120"#, r#""byteLength":121"#, "byteLength");
    reject(r#""byteLength":120"#, r#""byteLength":118"#, "bufferView");
}

#[test]
fn invalid_fields_do_not_fall_back_to_a_different_mesh() {
    reject(r#""indices":3"#, r#""indices":"3""#, "indices");
    reject(r#""NORMAL":1"#, r#""NORMAL":false"#, "NORMAL");
    reject(r#""COLOR_0":2"#, r#""COLOR_0":null"#, "COLOR_0");
    reject(r#""byteOffset":0"#, r#""byteOffset":-1"#, "byteOffset");
    reject(
        r#""bufferView":0"#,
        r#""bufferView":0,"sparse":{}"#,
        "sparse",
    );
    reject(
        r#""buffer":0"#,
        r#""buffer":0,"byteStride":4"#,
        "byteStride",
    );
    reject(
        r#""bufferView":2"#,
        r#""bufferView":2,"byteOffset":"0""#,
        "byteOffset",
    );
}

#[test]
fn accessor_span_includes_the_fourth_color_component() {
    let data = triangle(|s| {
        s.replace(
            r#""bufferView":2,"componentType":5126,"count":3,"type":"VEC3""#,
            r#""bufferView":2,"componentType":5126,"count":3,"type":"VEC4""#,
        )
        .replace(
            r#""byteOffset":72,"byteLength":36"#,
            r#""byteOffset":72,"byteLength":44"#,
        )
    });
    let err = import_glb_mesh_bytes(&data)
        .err()
        .expect("missing last alpha byte");
    assert!(err.contains("bufferView"), "{err}");
}

#[test]
fn a_declared_count_cannot_allocate_beyond_the_available_view() {
    reject(
        r#""count":3"#,
        r#""count":9223372036854775807"#,
        "bufferView",
    );
    reject(
        r#""byteOffset":0"#,
        r#""byteOffset":9223372036854775807"#,
        "bufferView",
    );
}

#[test]
fn coverage_describes_local_geometry_and_omitted_scene_data() {
    let bytes = triangle(|s| {
        s
        .replace(r#""mesh":0,"name":"tri""#,r#""mesh":0,"scale":[-1,1,1]},{"mesh":0,"translation":[2,0,1]},{"matrix":[1,0,0,0,0,-1,0,0,0,0,1,0,0,0,0,1]},{"rotation":[0,0,0,-1]"#)
        .replace(r#""scene":0"#, r#""extensionsUsed":["EXT_example"],"scene":0"#)
        .replace(r#""nodes":[0]"#,r#""nodes":[0,1,2,3]"#)
        .replace(r#""material":0}"#, r#""material":0},{"attributes":{"POSITION":0},"mode":0}"#)
    });
    let (mesh, report) = live_link::import_glb_mesh_with_report(&bytes).unwrap();
    assert_eq!(mesh, import_glb_mesh_bytes(&bytes).unwrap());
    assert_eq!(mesh.positions[1], [1., 0., 0.]);
    assert_eq!(report.nodes, 4);
    assert_eq!(report.primary_instances, 2);
    assert_eq!(report.transformed_nodes, 3);
    assert_eq!(report.mirrored_nodes, 2);
    assert_eq!(report.meshes, 1);
    assert_eq!(report.primitives, 2);
    assert_eq!(report.non_triangle_primitives, 1);
    assert_eq!(report.materials, 1);
    assert_eq!(report.extensions, 1);
    assert!(!report.computed_normals);
    assert!(!report.default_colors);
    assert!(report.omitted_attributes.is_empty());
}
