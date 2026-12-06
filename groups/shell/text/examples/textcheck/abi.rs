use text::ffi::{
    TEXT_ERR_BUFFER_TOO_SMALL, TEXT_ERR_INVALID_HANDLE, TEXT_OK, TextContext, TextFfiGlyph,
    text_ctx_create, text_ctx_destroy, text_ctx_layout, text_ctx_load_font, text_ctx_run_count,
    text_ctx_run_glyphs, text_ctx_run_info, text_ctx_serialize_wire, text_ctx_set_text,
    text_wire_roundtrip,
};
use text::wire::decode_layout;

use super::paths::resolve_input_path;

pub fn run(args: &[String]) -> u8 {
    if args != ["--roundtrip"] {
        eprintln!("usage: textcheck abi --roundtrip");
        return 2;
    }

    // 1. Verify null and double-free handle rejection via C ABI.
    let null_destroy = text_ctx_destroy(std::ptr::null_mut());
    let null_layout = text_ctx_layout(std::ptr::null_mut(), 0.0);
    let temp = text_ctx_create();
    let d1 = text_ctx_destroy(temp);
    let d2 = text_ctx_destroy(temp); // double-free must be rejected cleanly
    let null_rejected = null_destroy == TEXT_ERR_INVALID_HANDLE
        && null_layout == TEXT_ERR_INVALID_HANDLE
        && d1 == TEXT_OK
        && d2 == TEXT_ERR_INVALID_HANDLE;
    if !null_rejected {
        eprintln!("null/double-free handle rejection failed");
        return 1;
    }

    let fonts_dir = resolve_input_path("tests/fonts");
    let mixed_path = resolve_input_path("tests/fixtures/mixed_paragraph.txt");
    let Ok(mixed_raw) = std::fs::read_to_string(&mixed_path) else {
        eprintln!("missing {}", mixed_path.display());
        return 2;
    };
    let text_bytes = mixed_raw.trim().as_bytes();

    let ctx: *mut TextContext = text_ctx_create();
    if ctx.is_null() {
        eprintln!("text_ctx_create returned null");
        return 1;
    }

    for fname in [
        "latin_regular.ttf",
        "latin_bold.ttf",
        "arabic.ttf",
        "hebrew.ttf",
        "devanagari.ttf",
    ] {
        let path = fonts_dir.join(fname);
        let Ok(bytes) = std::fs::read(&path) else {
            eprintln!("missing font {}", path.display());
            let _ = text_ctx_destroy(ctx);
            return 2;
        };
        let mut fid = 0u32;
        // SAFETY: `bytes` and `&mut fid` are valid for the duration of this call.
        let rc = unsafe { text_ctx_load_font(ctx, bytes.as_ptr(), bytes.len(), &mut fid) };
        if rc != TEXT_OK {
            eprintln!("text_ctx_load_font failed: {rc}");
            let _ = text_ctx_destroy(ctx);
            return 1;
        }
    }

    // SAFETY: `text_bytes` is valid UTF-8 for `text_bytes.len()` bytes.
    let rc_text = unsafe { text_ctx_set_text(ctx, text_bytes.as_ptr(), text_bytes.len()) };
    if rc_text != TEXT_OK {
        eprintln!("text_ctx_set_text failed: {rc_text}");
        let _ = text_ctx_destroy(ctx);
        return 1;
    }

    if text_ctx_layout(ctx, 640.0) != TEXT_OK {
        eprintln!("text_ctx_layout failed");
        let _ = text_ctx_destroy(ctx);
        return 1;
    }

    let mut run_count = 0u32;
    // SAFETY: `&mut run_count` is non-null and writable.
    if unsafe { text_ctx_run_count(ctx, &mut run_count) } != TEXT_OK {
        eprintln!("text_ctx_run_count failed");
        let _ = text_ctx_destroy(ctx);
        return 1;
    }

    let mut abi_glyphs: Vec<Vec<TextFfiGlyph>> = Vec::with_capacity(run_count as usize);
    let mut total_glyphs = 0usize;
    for r in 0..run_count {
        let (mut fid, mut gcount, mut dir, mut rgba) = (0u32, 0u32, 0u8, 0u32);
        // SAFETY: all output pointers are valid stack locals.
        let rc_info = unsafe {
            text_ctx_run_info(ctx, r, &mut fid, &mut gcount, &mut dir, &mut rgba)
        };
        if rc_info != TEXT_OK {
            eprintln!("text_ctx_run_info failed");
            let _ = text_ctx_destroy(ctx);
            return 1;
        }
        let mut buf = vec![
            TextFfiGlyph {
                glyph_id: 0,
                _pad: 0,
                cluster: 0,
                x: 0.0,
                y: 0.0,
                advance_x: 0.0,
            };
            gcount as usize
        ];
        let mut written = 0u32;
        // SAFETY: `buf` has capacity `gcount` and `&mut written` is valid.
        let rc_g = unsafe {
            text_ctx_run_glyphs(ctx, r, buf.as_mut_ptr(), gcount, &mut written)
        };
        if rc_g != TEXT_OK || written != gcount {
            eprintln!("text_ctx_run_glyphs failed");
            let _ = text_ctx_destroy(ctx);
            return 1;
        }
        total_glyphs += buf.len();
        abi_glyphs.push(buf);
    }

    // Serialize wire via C ABI two-step size probe + read.
    let mut needed = 0usize;
    // SAFETY: `&mut needed` is valid; null buffer probes required length.
    let rc_probe = unsafe { text_ctx_serialize_wire(ctx, std::ptr::null_mut(), 0, &mut needed) };
    if rc_probe != TEXT_ERR_BUFFER_TOO_SMALL || needed == 0 {
        eprintln!("wire probe failed: rc={rc_probe} needed={needed}");
        let _ = text_ctx_destroy(ctx);
        return 1;
    }

    let mut wire_buf = vec![0u8; needed];
    let mut written_len = 0usize;
    // SAFETY: `wire_buf` has `needed` writable bytes.
    let rc_ser = unsafe {
        text_ctx_serialize_wire(ctx, wire_buf.as_mut_ptr(), wire_buf.len(), &mut written_len)
    };
    if rc_ser != TEXT_OK || written_len != needed {
        eprintln!("text_ctx_serialize_wire failed: {rc_ser}");
        let _ = text_ctx_destroy(ctx);
        return 1;
    }

    // Roundtrip wire through C ABI.
    let mut rt_buf = vec![0u8; needed + 64];
    let mut rt_len = 0usize;
    // SAFETY: both input and output slices are valid for their lengths.
    let rc_rt = unsafe {
        text_wire_roundtrip(
            wire_buf.as_ptr(),
            wire_buf.len(),
            rt_buf.as_mut_ptr(),
            rt_buf.len(),
            &mut rt_len,
        )
    };
    if rc_rt != TEXT_OK {
        eprintln!("text_wire_roundtrip failed: {rc_rt}");
        let _ = text_ctx_destroy(ctx);
        return 1;
    }
    rt_buf.truncate(rt_len);

    let _ = text_ctx_destroy(ctx);

    let bytes_identical = wire_buf == rt_buf;
    let Ok(rt_str) = std::str::from_utf8(&rt_buf) else {
        eprintln!("roundtrip output not UTF-8");
        return 1;
    };
    let Ok(decoded) = decode_layout(rt_str) else {
        eprintln!("roundtrip decode failed");
        return 1;
    };
    let decoded_runs: Vec<_> = decoded.lines.iter().flat_map(|l| l.runs.iter()).collect();
    let mut glyphs_identical = decoded_runs.len() == abi_glyphs.len();
    if glyphs_identical {
        for (dr, ar) in decoded_runs.iter().zip(abi_glyphs.iter()) {
            if dr.glyphs.len() != ar.len() {
                glyphs_identical = false;
                break;
            }
            for (dg, ag) in dr.glyphs.iter().zip(ar.iter()) {
                if dg.glyph_id != ag.glyph_id
                    || dg.cluster != ag.cluster
                    || dg.x != ag.x
                    || dg.y != ag.y
                    || dg.advance_x != ag.advance_x
                {
                    glyphs_identical = false;
                    break;
                }
            }
        }
    }

    let ok = bytes_identical && glyphs_identical && run_count >= 3 && total_glyphs >= 40;
    println!(
        "abi version=1 glyph_runs={run_count} glyphs={total_glyphs} serialized_bytes={needed} roundtrip={} null_handle=rejected",
        if bytes_identical && glyphs_identical {
            "identical"
        } else {
            "mismatch"
        }
    );
    if ok { 0 } else { 1 }
}
