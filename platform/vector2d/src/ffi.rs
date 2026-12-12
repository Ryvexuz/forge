//! C-ABI entrypoint for rendering `schema=1` display-list scenes.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::slice;

use crate::render::render;
use crate::scene::parse_scene;

pub const V2D_OK: i32 = 0;
pub const V2D_ERR_NULL: i32 = 1;
pub const V2D_ERR_BUFFER_TOO_SMALL: i32 = 2;
pub const V2D_ERR_INVALID_SCENE: i32 = 3;
pub const V2D_ERR_INVALID_DIMS: i32 = 4;
pub const V2D_ERR_UTF8: i32 = 5;
pub const V2D_ERR_INTERNAL: i32 = 6;

/// Renders UTF-8 display-list text (`scene_text_ptr`, `scene_text_len`) into `width x height`
/// premultiplied RGBA8 bytes written into `(out_rgba_ptr, out_len)`.
///
/// # Safety
/// - `scene_text_ptr` must be non-null and valid for `scene_text_len` readable bytes.
/// - `out_rgba_ptr` must be non-null and valid for `out_len` writable bytes (`>= width * height * 4`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn v2d_render(
    scene_text_ptr: *const u8,
    scene_text_len: usize,
    width: u32,
    height: u32,
    out_rgba_ptr: *mut u8,
    out_len: usize,
) -> i32 {
    if scene_text_ptr.is_null() || out_rgba_ptr.is_null() {
        return V2D_ERR_NULL;
    }
    if width == 0 || height == 0 {
        return V2D_ERR_INVALID_DIMS;
    }
    let Some(needed) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
    else {
        return V2D_ERR_INVALID_DIMS;
    };
    if out_len < needed {
        return V2D_ERR_BUFFER_TOO_SMALL;
    }

    // SAFETY: Non-null checks above; caller guarantees readable/writable spans for the call duration.
    let scene_bytes = unsafe { slice::from_raw_parts(scene_text_ptr, scene_text_len) };
    // SAFETY: out_rgba_ptr is non-null and out_len >= needed was verified above.
    let out_buf = unsafe { slice::from_raw_parts_mut(out_rgba_ptr, needed) };

    let res = catch_unwind(AssertUnwindSafe(|| -> i32 {
        let Ok(scene_str) = std::str::from_utf8(scene_bytes) else {
            return V2D_ERR_UTF8;
        };
        let Ok(scene) = parse_scene(scene_str) else {
            return V2D_ERR_INVALID_SCENE;
        };
        let Ok(img) = render(&scene, width, height) else {
            return V2D_ERR_INVALID_SCENE;
        };
        if img.data.len() != needed {
            return V2D_ERR_INTERNAL;
        }
        out_buf.copy_from_slice(&img.data);
        V2D_OK
    }));

    res.unwrap_or(V2D_ERR_INTERNAL)
}
