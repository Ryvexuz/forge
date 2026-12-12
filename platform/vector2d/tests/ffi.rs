use std::fs;
use std::path::Path;

use vector2d::ffi::{
    V2D_ERR_BUFFER_TOO_SMALL, V2D_ERR_INVALID_DIMS, V2D_ERR_INVALID_SCENE, V2D_ERR_NULL,
    V2D_ERR_UTF8, V2D_OK, v2d_render,
};
use vector2d::render::render;
use vector2d::scene::parse_scene;

#[test]
fn ffi_render_matches_rust_api() {
    let scene_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scene_v1.txt");
    let scene_text = fs::read_to_string(scene_path).unwrap().replace("\r\n", "\n");
    let parsed = parse_scene(&scene_text).unwrap();
    let expected = render(&parsed, 64, 64).unwrap();

    let mut out = vec![0_u8; 64 * 64 * 4];
    // SAFETY: valid scene bytes and output buffer of exact size 64*64*4.
    let rc = unsafe {
        v2d_render(
            scene_text.as_ptr(),
            scene_text.len(),
            64,
            64,
            out.as_mut_ptr(),
            out.len(),
        )
    };
    assert_eq!(rc, V2D_OK);
    assert_eq!(out, expected.data);

    // Null pointers
    assert_eq!(
        // SAFETY: Testing explicit null pointer validation in `v2d_render`.
        unsafe { v2d_render(std::ptr::null(), 0, 64, 64, out.as_mut_ptr(), out.len()) },
        V2D_ERR_NULL
    );
    assert_eq!(
        // SAFETY: Testing explicit null output buffer validation in `v2d_render`.
        unsafe { v2d_render(scene_text.as_ptr(), scene_text.len(), 64, 64, std::ptr::null_mut(), 0) },
        V2D_ERR_NULL
    );

    // Undersized buffer
    let mut small = [0_u8; 16];
    assert_eq!(
        // SAFETY: Valid input/output pointers with intentionally undersized `small` capacity.
        unsafe {
            v2d_render(
                scene_text.as_ptr(),
                scene_text.len(),
                64,
                64,
                small.as_mut_ptr(),
                small.len(),
            )
        },
        V2D_ERR_BUFFER_TOO_SMALL
    );

    // Zero dims
    assert_eq!(
        // SAFETY: Valid pointers with invalid `0x64` dimensions.
        unsafe {
            v2d_render(
                scene_text.as_ptr(),
                scene_text.len(),
                0,
                64,
                out.as_mut_ptr(),
                out.len(),
            )
        },
        V2D_ERR_INVALID_DIMS
    );

    // Invalid scene
    let bad = b"schema=99\n";
    assert_eq!(
        // SAFETY: Valid pointers with unsupported schema input.
        unsafe { v2d_render(bad.as_ptr(), bad.len(), 64, 64, out.as_mut_ptr(), out.len()) },
        V2D_ERR_INVALID_SCENE
    );

    // Invalid UTF-8
    let non_utf8 = [0xff_u8, 0xfe, 0xfd];
    assert_eq!(
        // SAFETY: Valid pointers with non-UTF-8 input bytes.
        unsafe {
            v2d_render(
                non_utf8.as_ptr(),
                non_utf8.len(),
                64,
                64,
                out.as_mut_ptr(),
                out.len(),
            )
        },
        V2D_ERR_UTF8
    );
}

#[test]
fn ffi_header_matches_exports() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let header = fs::read_to_string(manifest_dir.join("include/vector2d.h")).unwrap();
    let ffi_rs = fs::read_to_string(manifest_dir.join("src/ffi.rs")).unwrap();

    assert!(header.contains("int32_t v2d_render("));
    assert!(ffi_rs.contains("pub unsafe extern \"C\" fn v2d_render("));

    for sym in [
        "V2D_OK",
        "V2D_ERR_NULL",
        "V2D_ERR_BUFFER_TOO_SMALL",
        "V2D_ERR_INVALID_SCENE",
        "V2D_ERR_INVALID_DIMS",
        "V2D_ERR_UTF8",
        "V2D_ERR_INTERNAL",
        "scene_text_ptr",
        "scene_text_len",
        "width",
        "height",
        "out_rgba_ptr",
        "out_len",
    ] {
        assert!(header.contains(sym), "header missing '{sym}'");
        assert!(ffi_rs.contains(sym), "ffi.rs missing '{sym}'");
    }
}
