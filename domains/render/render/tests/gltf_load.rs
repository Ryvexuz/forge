//! The glTF loader reads a hand-written triangle and refuses bad files by name.

use render::{GltfError, Mat4, Vec3, load_gltf};
use std::fs;

fn fixture() -> Vec<u8> {
    fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/triangle.gltf"
    ))
    .expect("triangle.gltf")
}

#[test]
fn gltf_reads_the_triangle_fixture() {
    let prims = load_gltf(&fixture()).expect("the fixture loads");
    assert_eq!(prims.len(), 1, "one primitive");
    let p = &prims[0];
    assert_eq!(p.name, "tri");
    assert_eq!(p.mesh.triangles, vec![[0, 1, 2]]);
    assert_eq!(p.mesh.positions.len(), 3);
    assert_eq!(p.mesh.normals.len(), 3);
    let origin = p.model.transform_point3(p.mesh.positions[0]);
    assert!(
        (origin.x - 1.0).abs() < 1.0e-5
            && (origin.y - 2.0).abs() < 1.0e-5
            && origin.z.abs() < 1.0e-5,
        "{origin:?}"
    );
    let corner = p.model.transform_point3(p.mesh.positions[1]);
    assert!(
        (corner.x - 2.0).abs() < 1.0e-5 && (corner.y - 2.0).abs() < 1.0e-5,
        "{corner:?}"
    );
    assert!((p.material.base_color[0] - 0.8).abs() < 1.0e-6);
    assert!((p.material.base_color[1] - 0.1).abs() < 1.0e-6);
    assert!((p.material.metallic - 0.25).abs() < 1.0e-6);
    assert!((p.material.roughness - 0.5).abs() < 1.0e-6);
    let n = p.mesh.normals[0];
    assert!((n.z - 1.0).abs() < 1.0e-5, "normal {n:?}");
}

#[test]
fn gltf_reads_a_base_color_texture() {
    // 2×2 PNG: left column red, right column blue. Built by hand as a data URI so the loader, not
    // this test, decodes it.
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEUlEQVR4nGP4z8AAQv8ZYAwAQ84H+VjtZqAAAAAASUVORK5CYII=";
    let json = format!(
        r#"{{
        "asset": {{"version": "2.0"}},
        "scene": 0,
        "scenes": [{{"nodes": [0]}}],
        "nodes": [{{"mesh": 0}}],
        "meshes": [{{"primitives": [{{
            "attributes": {{"POSITION": 0, "TEXCOORD_0": 1}},
            "indices": 2,
            "material": 0
        }}]}}],
        "materials": [{{"pbrMetallicRoughness": {{
            "baseColorFactor": [1, 1, 1, 1],
            "metallicFactor": 0,
            "roughnessFactor": 1,
            "baseColorTexture": {{"index": 0}}
        }}}}],
        "textures": [{{"source": 0}}],
        "images": [{{"mimeType": "image/png", "bufferView": 3}}],
        "accessors": [
            {{"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3", "min": [-1, -1, 0], "max": [1, 1, 0]}},
            {{"bufferView": 1, "componentType": 5126, "count": 4, "type": "VEC2"}},
            {{"bufferView": 2, "componentType": 5123, "count": 6, "type": "SCALAR"}}
        ],
        "bufferViews": [
            {{"buffer": 0, "byteOffset": 0, "byteLength": 48}},
            {{"buffer": 0, "byteOffset": 48, "byteLength": 32}},
            {{"buffer": 0, "byteOffset": 80, "byteLength": 12}},
            {{"buffer": 1, "byteOffset": 0, "byteLength": 74}}
        ],
        "buffers": [
            {{"byteLength": 92, "uri": "data:application/octet-stream;base64,{geom}"}},
            {{"byteLength": 74, "uri": "data:image/png;base64,{png}"}}
        ]
    }}"#,
        geom = geom_b64(),
        png = png
    );
    let prims = load_gltf(json.as_bytes()).expect("textured quad");
    let tex = prims[0].material.base_color_tex.as_ref().expect("texture");
    assert_eq!((tex.width, tex.height), (2, 2));
    assert_eq!(&tex.rgba[0..4], &[255, 0, 0, 255], "top-left texel");
    assert_eq!(&tex.rgba[4..8], &[0, 0, 255, 255], "top-right texel");
}

#[test]
fn gltf_rejects_bad_files_by_name() {
    let version = r#"{"asset":{"version":"1.0"}}"#;
    let err = load_gltf(version.as_bytes()).unwrap_err();
    assert!(
        matches!(err, GltfError::Parse(_) | GltfError::BadData(_)),
        "{err}"
    );
    assert!(err.to_string().contains("glTF"), "{err}");

    let short = r#"{
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}],
        "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"}],
        "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 36}],
        "buffers": [{"byteLength": 4, "uri": "data:application/octet-stream;base64,AAAAAA=="}]
    }"#;
    let err = load_gltf(short.as_bytes()).unwrap_err();
    assert!(err.to_string().contains("glTF"), "{err}");

    let overrun = r#"{
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0, 0, 0], "max": [1, 1, 0]},
            {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"}
        ],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": 36},
            {"buffer": 0, "byteOffset": 36, "byteLength": 6}
        ],
        "buffers": [{"byteLength": 42, "uri": "data:application/octet-stream;base64,AAAAAAAAAAAAAAAAAACAPwAAAAAAAAAAAAAAAAAAgD8AAAAAAAABAGMA"}]
    }"#;
    let err = load_gltf(overrun.as_bytes()).unwrap_err();
    match err {
        GltfError::BadData(msg) => assert!(
            msg.contains("out of range") || msg.contains("index"),
            "{msg}"
        ),
        other => panic!("expected a bad-data error for the out-of-range index, got {other}"),
    }
}

#[test]
fn gltf_refuses_an_external_image_path() {
    let json = r#"{
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "material": 0}]}],
        "materials": [{"pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}}],
        "textures": [{"source": 0}],
        "images": [{"uri": "missing.png"}],
        "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0, 0, 0], "max": [1, 1, 0]}],
        "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 36}],
        "buffers": [{"byteLength": 36, "uri": "data:application/octet-stream;base64,AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}]
    }"#;
    let err = load_gltf(json.as_bytes()).unwrap_err();
    assert!(
        err.to_string().contains("external image"),
        "external image paths must stay refused, got {err}"
    );
}

#[test]
fn gltf_rejects_a_non_triangle_primitive() {
    // Same bytes as the fixture, but mode 1 is LINES.
    let mut text = String::from_utf8(fixture()).unwrap();
    text = text.replace("\"material\": 0", "\"material\": 0, \"mode\": 1");
    let err = load_gltf(text.as_bytes()).unwrap_err();
    match err {
        GltfError::Unsupported(msg) => assert!(msg.contains("TRIANGLES"), "{msg}"),
        other => panic!("expected unsupported, got {other}"),
    }
}

#[test]
fn a_y_rotation_matches_the_renderers_matrix() {
    // 90 degrees about +Y: quaternion (0, sin(π/4), 0, cos(π/4)). +X turns toward -Z.
    let s = (std::f32::consts::FRAC_PI_4).sin();
    let c = (std::f32::consts::FRAC_PI_4).cos();
    let json = format!(
        r#"{{
        "asset": {{"version": "2.0"}},
        "scene": 0,
        "scenes": [{{"nodes": [0]}}],
        "nodes": [{{"rotation": [0, {s}, 0, {c}], "mesh": 0}}],
        "meshes": [{{"primitives": [{{"attributes": {{"POSITION": 0}}}}]}}],
        "accessors": [{{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0, 0, 0], "max": [1, 1, 0]}}],
        "bufferViews": [{{"buffer": 0, "byteOffset": 0, "byteLength": 36}}],
        "buffers": [{{"byteLength": 36, "uri": "data:application/octet-stream;base64,AAAAAAAAAAAAAAAAAACAPwAAAAAAAAAAAAAAAAAAgD8AAAAA"}}]
    }}"#
    );
    let prims = load_gltf(json.as_bytes()).unwrap();
    let rotated = prims[0].model.transform_point3(Vec3::new(1.0, 0.0, 0.0));
    let expect =
        Mat4::rotation_y(std::f32::consts::FRAC_PI_2).transform_point3(Vec3::new(1.0, 0.0, 0.0));
    let d = (rotated - expect).length();
    assert!(d < 1.0e-5, "gltf {rotated:?} vs Mat4 {expect:?}");
}

fn geom_b64() -> String {
    // 4 positions, 4 uvs, 6 indices. Positions form a quad in z = 0. UVs cover the image.
    // Computed to match the accessors in gltf_reads_a_base_color_texture.
    use std::io::Write;
    let mut buf = Vec::new();
    for (x, y, _z) in [
        (-1.0f32, -1.0f32, 0.0f32),
        (1.0, -1.0, 0.0),
        (1.0, 1.0, 0.0),
        (-1.0, 1.0, 0.0),
    ] {
        buf.write_all(&x.to_le_bytes()).unwrap();
        buf.write_all(&y.to_le_bytes()).unwrap();
        buf.write_all(&0.0f32.to_le_bytes()).unwrap();
    }
    for (u, v) in [(0.0f32, 1.0f32), (1.0, 1.0), (1.0, 0.0), (0.0, 0.0)] {
        buf.write_all(&u.to_le_bytes()).unwrap();
        buf.write_all(&v.to_le_bytes()).unwrap();
    }
    for i in [0u16, 1, 2, 0, 2, 3] {
        buf.write_all(&i.to_le_bytes()).unwrap();
    }
    assert_eq!(buf.len(), 48 + 32 + 12);
    base64_encode(&buf)
}

fn base64_encode(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | data[i + 2] as u32;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(T[((n >> 6) & 63) as usize] as char);
        out.push(T[(n & 63) as usize] as char);
        i += 3;
    }
    if i < data.len() {
        let n = (data[i] as u32) << 16
            | if i + 1 < data.len() {
                (data[i + 1] as u32) << 8
            } else {
                0
            };
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        if i + 1 < data.len() {
            out.push(T[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        out.push('=');
    }
    out
}
