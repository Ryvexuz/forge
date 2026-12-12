use std::path::Path;

use text::ffi::{
    TEXT_ERR_BUFFER_TOO_SMALL, TEXT_ERR_INVALID_ARG, TEXT_ERR_INVALID_FONT,
    TEXT_ERR_INVALID_HANDLE, TEXT_ERR_NULL_PTR, TEXT_OK, TextFfiGlyph, text_ctx_add_span,
    text_ctx_clear_spans, text_ctx_create, text_ctx_destroy, text_ctx_layout, text_ctx_load_font,
    text_ctx_run_count, text_ctx_run_glyphs, text_ctx_run_info, text_ctx_serialize_wire,
    text_ctx_set_text, text_wire_roundtrip,
};
use text::wire::decode_layout;

#[test]
fn abi_handles_reject_null() {
    assert_eq!(text_ctx_destroy(std::ptr::null_mut()), TEXT_ERR_INVALID_HANDLE);
    assert_eq!(text_ctx_layout(std::ptr::null_mut(), 100.0), TEXT_ERR_INVALID_HANDLE);
    assert_eq!(text_ctx_clear_spans(std::ptr::null_mut()), TEXT_ERR_INVALID_HANDLE);
    assert_eq!(
        text_ctx_add_span(std::ptr::null_mut(), 0, 1, 0, 16.0, 400, 0, 0xFF),
        TEXT_ERR_INVALID_HANDLE
    );

    let mut out_u32 = 0u32;
    let mut out_usize = 0usize;
    // SAFETY: Testing explicit null-handle error handling in the C-ABI entrypoints.
    unsafe {
        assert_eq!(
            text_ctx_load_font(std::ptr::null_mut(), std::ptr::null(), 0, &mut out_u32),
            TEXT_ERR_INVALID_HANDLE
        );
        assert_eq!(
            text_ctx_set_text(std::ptr::null_mut(), std::ptr::null(), 0),
            TEXT_ERR_INVALID_HANDLE
        );
        assert_eq!(
            text_ctx_run_count(std::ptr::null(), &mut out_u32),
            TEXT_ERR_INVALID_HANDLE
        );
        assert_eq!(
            text_ctx_serialize_wire(std::ptr::null(), std::ptr::null_mut(), 0, &mut out_usize),
            TEXT_ERR_INVALID_HANDLE
        );
    }

    let ctx = text_ctx_create();
    assert!(!ctx.is_null());
    // SAFETY: `ctx` is a live context handle and pointers are either valid byte slices or intentionally null for negative tests.
    unsafe {
        assert_eq!(
            text_ctx_load_font(ctx, std::ptr::null(), 10, &mut out_u32),
            TEXT_ERR_NULL_PTR
        );
        assert_eq!(
            text_ctx_load_font(ctx, b"bad".as_ptr(), 3, &mut out_u32),
            TEXT_ERR_INVALID_FONT
        );
        assert_eq!(
            text_ctx_run_count(ctx, std::ptr::null_mut()),
            TEXT_ERR_NULL_PTR
        );
    }

    assert_eq!(text_ctx_destroy(ctx), TEXT_OK);
    // Double-free rejected cleanly without crashing.
    assert_eq!(text_ctx_destroy(ctx), TEXT_ERR_INVALID_HANDLE);
    assert_eq!(text_ctx_layout(ctx, 100.0), TEXT_ERR_INVALID_HANDLE);
}

#[test]
fn abi_full_layout_and_wire_roundtrip() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let font_bytes = std::fs::read(manifest.join("tests/fonts/latin_regular.ttf")).unwrap();
    let ctx = text_ctx_create();
    assert!(!ctx.is_null());

    let mut fid = 99u32;
    // SAFETY: `ctx` is valid and `font_bytes`/`text` point to initialized byte slices for the duration of each FFI call.
    unsafe {
        assert_eq!(
            text_ctx_load_font(ctx, font_bytes.as_ptr(), font_bytes.len(), &mut fid),
            TEXT_OK
        );
        assert_eq!(fid, 0);

        let text = b"office waffle";
        assert_eq!(text_ctx_set_text(ctx, text.as_ptr(), text.len()), TEXT_OK);
        assert_eq!(
            text_ctx_add_span(ctx, 0, 6, 0, 24.0, 400, 0, 0x112233FF),
            TEXT_OK
        );
        assert_eq!(
            text_ctx_add_span(ctx, 0, 999, 0, 24.0, 400, 0, 0xFF),
            TEXT_ERR_INVALID_ARG
        );
        assert_eq!(text_ctx_layout(ctx, 500.0), TEXT_OK);

        let mut runs = 0u32;
        assert_eq!(text_ctx_run_count(ctx, &mut runs), TEXT_OK);
        assert_eq!(runs, 2);

        let (mut rfid, mut gcnt, mut dir, mut rgba) = (0, 0, 0, 0);
        assert_eq!(
            text_ctx_run_info(ctx, 0, &mut rfid, &mut gcnt, &mut dir, &mut rgba),
            TEXT_OK
        );
        assert_eq!(rfid, 0);
        assert_eq!(gcnt, 4); // "office" -> o, ffi, c, e
        assert_eq!(rgba, 0x112233FF);

        let mut glyphs = vec![
            TextFfiGlyph {
                glyph_id: 0,
                _pad: 0,
                cluster: 0,
                x: 0.0,
                y: 0.0,
                advance_x: 0.0,
            };
            gcnt as usize
        ];
        let mut written = 0u32;
        assert_eq!(
            text_ctx_run_glyphs(ctx, 0, glyphs.as_mut_ptr(), gcnt, &mut written),
            TEXT_OK
        );
        assert_eq!(written, 4);

        let mut needed = 0usize;
        assert_eq!(
            text_ctx_serialize_wire(ctx, std::ptr::null_mut(), 0, &mut needed),
            TEXT_ERR_BUFFER_TOO_SMALL
        );
        let mut wire = vec![0u8; needed];
        let mut out_len = 0usize;
        assert_eq!(
            text_ctx_serialize_wire(ctx, wire.as_mut_ptr(), wire.len(), &mut out_len),
            TEXT_OK
        );

        let mut rt = vec![0u8; needed + 32];
        let mut rt_len = 0usize;
        assert_eq!(
            text_wire_roundtrip(wire.as_ptr(), out_len, rt.as_mut_ptr(), rt.len(), &mut rt_len),
            TEXT_OK
        );
        rt.truncate(rt_len);
        assert_eq!(wire, rt);
        let decoded = decode_layout(std::str::from_utf8(&rt).unwrap()).unwrap();
        assert_eq!(decoded.lines[0].runs.len(), 2);
    }

    assert_eq!(text_ctx_destroy(ctx), TEXT_OK);
}
