use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, OnceLock};

use crate::font::FontFace;
use crate::layout::{LayoutOptions, StyleSpan, TextLayout, layout_text};
use crate::shape::TextDirection;
use crate::wire::{decode_layout, encode_layout};

pub const TEXT_OK: i32 = 0;
pub const TEXT_ERR_NULL_PTR: i32 = -1;
pub const TEXT_ERR_INVALID_HANDLE: i32 = -2;
pub const TEXT_ERR_INVALID_ARG: i32 = -3;
pub const TEXT_ERR_INVALID_FONT: i32 = -4;
pub const TEXT_ERR_LAYOUT: i32 = -5;
pub const TEXT_ERR_BUFFER_TOO_SMALL: i32 = -6;
pub const TEXT_ERR_WIRE_FORMAT: i32 = -7;
pub const TEXT_ERR_PANIC: i32 = -99;

/// Opaque handle type exposed across the C ABI (never dereferenced directly; validated via table).
#[repr(C)]
pub struct TextContext {
    _private: [u8; 0],
}

/// C-ABI glyph payload.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextFfiGlyph {
    pub glyph_id: u16,
    pub _pad: u16,
    pub cluster: u32,
    pub x: f32,
    pub y: f32,
    pub advance_x: f32,
}

#[derive(Debug, Default)]
struct CtxInner {
    fonts: Vec<FontFace>,
    text: String,
    spans: Vec<StyleSpan>,
    layout: Option<TextLayout>,
}

struct HandleTable {
    next_id: usize,
    map: HashMap<usize, CtxInner>,
}

fn table() -> &'static Mutex<HandleTable> {
    static TABLE: OnceLock<Mutex<HandleTable>> = OnceLock::new();
    TABLE.get_or_init(|| {
        Mutex::new(HandleTable {
            next_id: 1,
            map: HashMap::new(),
        })
    })
}

fn handle_id(ctx: *const TextContext) -> Option<usize> {
    if ctx.is_null() {
        None
    } else {
        Some(ctx as usize)
    }
}

fn ffi_guard(f: impl FnOnce() -> i32) -> i32 {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(code) => code,
        Err(_) => TEXT_ERR_PANIC,
    }
}

/// Creates a new opaque `TextContext` handle. Returns null only on internal panic.
#[unsafe(no_mangle)]
pub extern "C" fn text_ctx_create() -> *mut TextContext {
    match catch_unwind(|| {
        let mut guard = table().lock().unwrap_or_else(|e| e.into_inner());
        let id = guard.next_id;
        guard.next_id = guard.next_id.wrapping_add(1).max(1);
        while guard.map.contains_key(&id) {
            guard.next_id = guard.next_id.wrapping_add(1).max(1);
        }
        guard.map.insert(id, CtxInner::default());
        id as *mut TextContext
    }) {
        Ok(ptr) => ptr,
        Err(_) => std::ptr::null_mut(),
    }
}

/// Destroys a `TextContext` handle. Rejects null and double-free cleanly with `TEXT_ERR_INVALID_HANDLE`.
#[unsafe(no_mangle)]
pub extern "C" fn text_ctx_destroy(ctx: *mut TextContext) -> i32 {
    ffi_guard(|| {
        let Some(id) = handle_id(ctx) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        let mut guard = table().lock().unwrap_or_else(|e| e.into_inner());
        if guard.map.remove(&id).is_some() {
            TEXT_OK
        } else {
            TEXT_ERR_INVALID_HANDLE
        }
    })
}

/// Loads font bytes into the context and writes the assigned `font_id` to `out_font_id`.
///
/// # Safety
/// `bytes` must point to `len` readable bytes; `out_font_id` must be non-null and writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn text_ctx_load_font(
    ctx: *mut TextContext,
    bytes: *const u8,
    len: usize,
    out_font_id: *mut u32,
) -> i32 {
    ffi_guard(|| {
        let Some(id) = handle_id(ctx) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        if bytes.is_null() || out_font_id.is_null() {
            return TEXT_ERR_NULL_PTR;
        }
        if len == 0 {
            return TEXT_ERR_INVALID_FONT;
        }
        // SAFETY: Caller guarantees `bytes` is valid for `len` bytes.
        let slice = unsafe { std::slice::from_raw_parts(bytes, len) };
        let font = match FontFace::from_bytes(slice.to_vec(), 0) {
            Ok(f) => f,
            Err(_) => return TEXT_ERR_INVALID_FONT,
        };

        let mut guard = table().lock().unwrap_or_else(|e| e.into_inner());
        let Some(inner) = guard.map.get_mut(&id) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        let font_id = inner.fonts.len() as u32;
        inner.fonts.push(font);
        // SAFETY: `out_font_id` checked non-null above.
        unsafe { *out_font_id = font_id };
        TEXT_OK
    })
}

/// Sets UTF-8 text on the context and clears any stale layout.
///
/// # Safety
/// If `len > 0`, `utf8` must point to `len` readable UTF-8 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn text_ctx_set_text(
    ctx: *mut TextContext,
    utf8: *const u8,
    len: usize,
) -> i32 {
    ffi_guard(|| {
        let Some(id) = handle_id(ctx) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        let text = if len == 0 {
            String::new()
        } else {
            if utf8.is_null() {
                return TEXT_ERR_NULL_PTR;
            }
            // SAFETY: Caller guarantees `utf8` is valid for `len` bytes.
            let slice = unsafe { std::slice::from_raw_parts(utf8, len) };
            match std::str::from_utf8(slice) {
                Ok(s) => s.to_string(),
                Err(_) => return TEXT_ERR_INVALID_ARG,
            }
        };

        let mut guard = table().lock().unwrap_or_else(|e| e.into_inner());
        let Some(inner) = guard.map.get_mut(&id) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        inner.text = text;
        inner.spans.clear();
        inner.layout = None;
        TEXT_OK
    })
}

/// Clears all rich-text spans on the context.
#[unsafe(no_mangle)]
pub extern "C" fn text_ctx_clear_spans(ctx: *mut TextContext) -> i32 {
    ffi_guard(|| {
        let Some(id) = handle_id(ctx) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        let mut guard = table().lock().unwrap_or_else(|e| e.into_inner());
        let Some(inner) = guard.map.get_mut(&id) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        inner.spans.clear();
        inner.layout = None;
        TEXT_OK
    })
}

/// Appends a rich-text style span (`font_id == u32::MAX` selects automatic fallback).
#[unsafe(no_mangle)]
pub extern "C" fn text_ctx_add_span(
    ctx: *mut TextContext,
    start: u32,
    end: u32,
    font_id: u32,
    size_px: f32,
    weight: u16,
    italic: u8,
    rgba: u32,
) -> i32 {
    ffi_guard(|| {
        let Some(id) = handle_id(ctx) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        if !size_px.is_finite() || size_px <= 0.0 {
            return TEXT_ERR_INVALID_ARG;
        }
        let mut guard = table().lock().unwrap_or_else(|e| e.into_inner());
        let Some(inner) = guard.map.get_mut(&id) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        let start_u = start as usize;
        let end_u = end as usize;
        if start_u > end_u
            || end_u > inner.text.len()
            || !inner.text.is_char_boundary(start_u)
            || !inner.text.is_char_boundary(end_u)
        {
            return TEXT_ERR_INVALID_ARG;
        }
        let color = [
            ((rgba >> 24) & 0xFF) as u8,
            ((rgba >> 16) & 0xFF) as u8,
            ((rgba >> 8) & 0xFF) as u8,
            (rgba & 0xFF) as u8,
        ];
        inner.spans.push(StyleSpan {
            byte_start: start as usize,
            byte_end: end as usize,
            font_id: if font_id == u32::MAX {
                None
            } else {
                Some(font_id as usize)
            },
            font_size_px: size_px,
            weight,
            italic: italic != 0,
            color,
        });
        inner.layout = None;
        TEXT_OK
    })
}

/// Runs shaping and layout (`max_width <= 0.0` means unconstrained single line).
#[unsafe(no_mangle)]
pub extern "C" fn text_ctx_layout(ctx: *mut TextContext, max_width: f32) -> i32 {
    ffi_guard(|| {
        let Some(id) = handle_id(ctx) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        if max_width.is_nan() {
            return TEXT_ERR_INVALID_ARG;
        }
        let mut guard = table().lock().unwrap_or_else(|e| e.into_inner());
        let Some(inner) = guard.map.get_mut(&id) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        let opts = LayoutOptions {
            max_width: if max_width <= 0.0 {
                f32::INFINITY
            } else {
                max_width
            },
            ..LayoutOptions::default()
        };
        match layout_text(&inner.text, &inner.spans, &inner.fonts, &opts) {
            Ok(laid) => {
                inner.layout = Some(laid);
                TEXT_OK
            }
            Err(_) => TEXT_ERR_LAYOUT,
        }
    })
}

/// Returns total glyph run count across all lines in the laid-out result.
///
/// # Safety
/// `out_count` must be non-null and writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn text_ctx_run_count(
    ctx: *const TextContext,
    out_count: *mut u32,
) -> i32 {
    ffi_guard(|| {
        let Some(id) = handle_id(ctx) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        if out_count.is_null() {
            return TEXT_ERR_NULL_PTR;
        }
        let guard = table().lock().unwrap_or_else(|e| e.into_inner());
        let Some(inner) = guard.map.get(&id) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        let Some(layout) = inner.layout.as_ref() else {
            return TEXT_ERR_LAYOUT;
        };
        let count: usize = layout.lines.iter().map(|l| l.runs.len()).sum();
        // SAFETY: `out_count` checked non-null above.
        unsafe { *out_count = count as u32 };
        TEXT_OK
    })
}

/// Reads metadata for flattened run `run_idx`.
///
/// # Safety
/// Any non-null output pointer must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn text_ctx_run_info(
    ctx: *const TextContext,
    run_idx: u32,
    out_font_id: *mut u32,
    out_glyph_count: *mut u32,
    out_dir: *mut u8,
    out_rgba: *mut u32,
) -> i32 {
    ffi_guard(|| {
        let Some(id) = handle_id(ctx) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        let guard = table().lock().unwrap_or_else(|e| e.into_inner());
        let Some(inner) = guard.map.get(&id) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        let Some(layout) = inner.layout.as_ref() else {
            return TEXT_ERR_LAYOUT;
        };
        let Some(run) = layout.lines.iter().flat_map(|l| l.runs.iter()).nth(run_idx as usize)
        else {
            return TEXT_ERR_INVALID_ARG;
        };

        // SAFETY: Each pointer is checked non-null before write.
        unsafe {
            if !out_font_id.is_null() {
                *out_font_id = run.font_id as u32;
            }
            if !out_glyph_count.is_null() {
                *out_glyph_count = run.glyphs.len() as u32;
            }
            if !out_dir.is_null() {
                *out_dir = match run.direction {
                    TextDirection::Ltr => 0,
                    TextDirection::Rtl => 1,
                };
            }
            if !out_rgba.is_null() {
                *out_rgba = ((run.color[0] as u32) << 24)
                    | ((run.color[1] as u32) << 16)
                    | ((run.color[2] as u32) << 8)
                    | (run.color[3] as u32);
            }
        }
        TEXT_OK
    })
}

/// Copies glyphs for flattened run `run_idx` into caller-provided `out_glyphs` buffer.
///
/// # Safety
/// `out_glyphs` must be writable for `cap` `TextFfiGlyph` elements; `out_written` must be non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn text_ctx_run_glyphs(
    ctx: *const TextContext,
    run_idx: u32,
    out_glyphs: *mut TextFfiGlyph,
    cap: u32,
    out_written: *mut u32,
) -> i32 {
    ffi_guard(|| {
        let Some(id) = handle_id(ctx) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        if out_written.is_null() {
            return TEXT_ERR_NULL_PTR;
        }
        let guard = table().lock().unwrap_or_else(|e| e.into_inner());
        let Some(inner) = guard.map.get(&id) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        let Some(layout) = inner.layout.as_ref() else {
            return TEXT_ERR_LAYOUT;
        };
        let Some(run) = layout.lines.iter().flat_map(|l| l.runs.iter()).nth(run_idx as usize)
        else {
            return TEXT_ERR_INVALID_ARG;
        };
        // SAFETY: `out_written` checked non-null.
        unsafe { *out_written = run.glyphs.len() as u32 };
        if (cap as usize) < run.glyphs.len() {
            return TEXT_ERR_BUFFER_TOO_SMALL;
        }
        if !run.glyphs.is_empty() && out_glyphs.is_null() {
            return TEXT_ERR_NULL_PTR;
        }
        if !run.glyphs.is_empty() {
            // SAFETY: `out_glyphs` non-null and `cap >= run.glyphs.len()`.
            let dst = unsafe { std::slice::from_raw_parts_mut(out_glyphs, run.glyphs.len()) };
            for (d, s) in dst.iter_mut().zip(run.glyphs.iter()) {
                *d = TextFfiGlyph {
                    glyph_id: s.glyph_id,
                    _pad: 0,
                    cluster: s.cluster,
                    x: s.x,
                    y: s.y,
                    advance_x: s.advance_x,
                };
            }
        }
        TEXT_OK
    })
}

/// Serializes the laid-out result to `bwtext 1` wire format into caller buffer `out_buf`.
/// If `out_buf` is null or `cap` is too small, sets `*out_len` to required byte length and returns `TEXT_ERR_BUFFER_TOO_SMALL`.
///
/// # Safety
/// `out_len` must be non-null; if `out_buf` is non-null, it must be writable for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn text_ctx_serialize_wire(
    ctx: *const TextContext,
    out_buf: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i32 {
    ffi_guard(|| {
        let Some(id) = handle_id(ctx) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        if out_len.is_null() {
            return TEXT_ERR_NULL_PTR;
        }
        let guard = table().lock().unwrap_or_else(|e| e.into_inner());
        let Some(inner) = guard.map.get(&id) else {
            return TEXT_ERR_INVALID_HANDLE;
        };
        let Some(layout) = inner.layout.as_ref() else {
            return TEXT_ERR_LAYOUT;
        };
        let Ok(encoded) = encode_layout(layout) else {
            return TEXT_ERR_WIRE_FORMAT;
        };
        let bytes = encoded.as_bytes();
        // SAFETY: `out_len` checked non-null.
        unsafe { *out_len = bytes.len() };
        if out_buf.is_null() || cap < bytes.len() {
            return TEXT_ERR_BUFFER_TOO_SMALL;
        }
        // SAFETY: `out_buf` non-null and `cap >= bytes.len()`.
        let dst = unsafe { std::slice::from_raw_parts_mut(out_buf, bytes.len()) };
        dst.copy_from_slice(bytes);
        TEXT_OK
    })
}

/// Parses `bwtext 1` bytes and re-encodes them into `out_buf` via the C ABI.
///
/// # Safety
/// `wire_utf8` must be readable for `wire_len` bytes; `out_len` must be non-null; `out_buf` if non-null must be writable for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn text_wire_roundtrip(
    wire_utf8: *const u8,
    wire_len: usize,
    out_buf: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i32 {
    ffi_guard(|| {
        if wire_utf8.is_null() || out_len.is_null() {
            return TEXT_ERR_NULL_PTR;
        }
        // SAFETY: `wire_utf8` checked non-null, valid for `wire_len`.
        let slice = unsafe { std::slice::from_raw_parts(wire_utf8, wire_len) };
        let Ok(wire_str) = std::str::from_utf8(slice) else {
            return TEXT_ERR_WIRE_FORMAT;
        };
        let Ok(decoded) = decode_layout(wire_str) else {
            return TEXT_ERR_WIRE_FORMAT;
        };
        let Ok(reencoded) = encode_layout(&decoded) else {
            return TEXT_ERR_WIRE_FORMAT;
        };
        let bytes = reencoded.as_bytes();
        // SAFETY: `out_len` checked non-null.
        unsafe { *out_len = bytes.len() };
        if out_buf.is_null() || cap < bytes.len() {
            return TEXT_ERR_BUFFER_TOO_SMALL;
        }
        // SAFETY: `out_buf` non-null and `cap >= bytes.len()`.
        let dst = unsafe { std::slice::from_raw_parts_mut(out_buf, bytes.len()) };
        dst.copy_from_slice(bytes);
        TEXT_OK
    })
}
