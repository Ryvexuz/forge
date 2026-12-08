use std::path::Path;

use text::error::TextError;
use text::ffi::{
    TEXT_ERR_INVALID_ARG, TEXT_ERR_WIRE_FORMAT, TEXT_OK, text_ctx_add_span, text_ctx_create,
    text_ctx_destroy, text_ctx_set_text, text_wire_roundtrip,
};
use text::font::FontFace;
use text::layout::{LayoutOptions, StyleSpan, layout_text};
use text::wire::decode_layout;

#[test]
fn decode_layout_rejects_huge_counts_without_panicking() {
    let huge_lines = "bwtext 1\nlayout 0 0 99999999999999999\n";
    let huge_runs = "bwtext 1\nlayout 0 0 1\nline 0 4 10 12 20 99999999999999999\n";
    let huge_glyphs =
        "bwtext 1\nlayout 0 0 1\nline 0 4 10 12 20 1\nrun 0 16 0 0 0 255 ltr Latin 99999999999999999\n";

    for payload in [huge_lines, huge_runs, huge_glyphs] {
        let res = decode_layout(payload);
        assert!(
            matches!(res, Err(TextError::WireFormat(_))),
            "expected WireFormat error for payload {payload:?}, got {res:?}"
        );

        let mut out = [0u8; 64];
        let mut out_len = 0usize;
        // SAFETY: valid input and output buffers for FFI wire roundtrip rejection check.
        let rc = unsafe {
            text_wire_roundtrip(
                payload.as_ptr(),
                payload.len(),
                out.as_mut_ptr(),
                out.len(),
                &mut out_len,
            )
        };
        assert_eq!(rc, TEXT_ERR_WIRE_FORMAT);
    }
}

#[test]
fn layout_text_rejects_mid_codepoint_span() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fonts = vec![
        FontFace::from_file(&manifest.join("tests/fonts/latin_regular.ttf")).unwrap(),
        FontFace::from_file(&manifest.join("tests/fonts/arabic.ttf")).unwrap(),
    ];

    // "سلام" is 8 UTF-8 bytes (four 2-byte Arabic codepoints).
    let arabic = "سلام";
    let res = layout_text(
        arabic,
        &[StyleSpan::new(1, 3, 20.0, [0, 0, 0, 255])],
        &fonts,
        &LayoutOptions::default(),
    );
    assert!(
        matches!(res, Err(TextError::InvalidArg(_))),
        "expected InvalidArg for mid-codepoint span on Arabic text, got {res:?}"
    );

    // Multi-line UTF-8 text where byte index 12 lands inside 'ש' on the second line.
    let multiline = "hello world\nשלום";
    assert!(!multiline.is_char_boundary(13));
    let res_multiline = layout_text(
        multiline,
        &[StyleSpan::new(0, 13, 20.0, [0, 0, 0, 255])],
        &fonts,
        &LayoutOptions::default(),
    );
    assert!(
        matches!(res_multiline, Err(TextError::InvalidArg(_))),
        "expected InvalidArg for mid-codepoint span on multiline text, got {res_multiline:?}"
    );
}

#[test]
fn ffi_add_span_rejects_mid_codepoint_indices() {
    let ctx = text_ctx_create();
    assert!(!ctx.is_null());

    let arabic = "سلام".as_bytes();
    // SAFETY: valid ctx handle and valid UTF-8 byte slice.
    let set_rc = unsafe { text_ctx_set_text(ctx, arabic.as_ptr(), arabic.len()) };
    assert_eq!(set_rc, TEXT_OK);

    // Byte indices 1 and 3 fall mid-codepoint inside 2-byte UTF-8 Arabic characters.
    assert_eq!(
        text_ctx_add_span(ctx, 1, 3, 0, 20.0, 400, 0, 0xFF),
        TEXT_ERR_INVALID_ARG
    );
    assert_eq!(
        text_ctx_add_span(ctx, 0, 1, 0, 20.0, 400, 0, 0xFF),
        TEXT_ERR_INVALID_ARG
    );
    assert_eq!(
        text_ctx_add_span(ctx, 1, 2, 0, 20.0, 400, 0, 0xFF),
        TEXT_ERR_INVALID_ARG
    );

    // Valid char-boundary span succeeds cleanly.
    assert_eq!(
        text_ctx_add_span(ctx, 0, 2, 0, 20.0, 400, 0, 0xFF),
        TEXT_OK
    );

    assert_eq!(text_ctx_destroy(ctx), TEXT_OK);
}
