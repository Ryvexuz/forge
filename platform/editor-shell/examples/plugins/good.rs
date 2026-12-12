//! `good` C ABI plugin (`cdylib`): registers `test.good.mode`, paints a panel, sends 1 valid edit.
//! Does NOT import `editor_shell`; declares the C ABI directly from `include/broadsword_plugin.h`.

use core::ffi::c_void;

const BS_ABI_MAJOR: u32 = 1;
const BS_ABI_MINOR: u32 = 0;
const BS_OK: i32 = 0;
const BS_ERR_INVALID_ARG: i32 = -1;

#[repr(C)]
pub struct BsBuf {
    pub ptr: *mut u8,
    pub len: usize,
    pub cap: usize,
}

#[repr(C)]
pub struct BsHostV1 {
    pub abi_major: u32,
    pub abi_minor: u32,
    pub struct_size: u32,
    pub reserved: u32,
    pub ctx: *mut c_void,
    pub send: Option<extern "C" fn(ctx: *mut c_void, bytes: *const u8, len: usize) -> i32>,
    pub log: Option<extern "C" fn(ctx: *mut c_void, level: u32, msg: *const u8, len: usize)>,
}

#[repr(C)]
pub struct BsPluginV1 {
    pub abi_major: u32,
    pub abi_minor: u32,
    pub struct_size: u32,
    pub reserved: u32,
    pub ctx: *mut c_void,
    pub describe: Option<extern "C" fn(ctx: *mut c_void, out: *mut BsBuf) -> i32>,
    pub call: Option<
        extern "C" fn(ctx: *mut c_void, bytes: *const u8, len: usize, out: *mut BsBuf) -> i32,
    >,
    pub free_buf: Option<extern "C" fn(ctx: *mut c_void, buf: *mut BsBuf)>,
    pub shutdown: Option<extern "C" fn(ctx: *mut c_void)>,
}

struct PluginCtx {
    host_ctx: *mut c_void,
    send: Option<extern "C" fn(ctx: *mut c_void, bytes: *const u8, len: usize) -> i32>,
}

fn push_str(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn wrap_msg(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + payload.len());
    out.push(1);
    out.push(tag);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn write_buf(vec: Vec<u8>, out: *mut BsBuf) {
    let mut boxed = vec.into_boxed_slice();
    let len = boxed.len();
    let ptr = boxed.as_mut_ptr();
    core::mem::forget(boxed);
    // SAFETY: Caller passes non-null `out` (`BsBuf`) to receive owned heap allocation freed via `plugin_free_buf`.
    unsafe {
        (*out).ptr = ptr;
        (*out).len = len;
        (*out).cap = len;
    }
}

extern "C" fn plugin_describe(_ctx: *mut c_void, out: *mut BsBuf) -> i32 {
    if out.is_null() {
        return BS_ERR_INVALID_ARG;
    }
    let mut p = Vec::new();
    push_str(&mut p, "test.good.mode");
    push_str(&mut p, "Good Plugin");
    push_str(&mut p, "test.good");
    p.extend_from_slice(&1u32.to_le_bytes());
    push_str(&mut p, "test.good.panel");
    p.extend_from_slice(&1u32.to_le_bytes());
    push_str(&mut p, "test.good.tool");
    write_buf(wrap_msg(3, &p), out);
    BS_OK
}

extern "C" fn plugin_call(
    ctx: *mut c_void,
    bytes: *const u8,
    len: usize,
    out: *mut BsBuf,
) -> i32 {
    if ctx.is_null() || out.is_null() || (bytes.is_null() && len > 0) {
        return BS_ERR_INVALID_ARG;
    }
    // SAFETY: `ctx` points to `PluginCtx` allocated in `bs_plugin_entry` and freed in `plugin_shutdown`.
    let pctx = unsafe { &*(ctx as *const PluginCtx) };
    let slice = if len == 0 {
        &[]
    } else {
        // SAFETY: `bytes` is checked non-null above and valid for `len` bytes during synchronous `call`.
        unsafe { core::slice::from_raw_parts(bytes, len) }
    };
    let call_kind = if slice.len() > 6 { slice[6] } else { 3 };
    let (x, y, w, h) = if slice.len() >= 31 {
        let x = i32::from_le_bytes([slice[15], slice[16], slice[17], slice[18]]);
        let y = i32::from_le_bytes([slice[19], slice[20], slice[21], slice[22]]);
        let w = i32::from_le_bytes([slice[23], slice[24], slice[25], slice[26]]);
        let h = i32::from_le_bytes([slice[27], slice[28], slice[29], slice[30]]);
        (x, y, w, h)
    } else {
        (0, 0, 200, 120)
    };

    if call_kind == 4 {
        if let Some(send_fn) = pctx.send {
            let mut ep = Vec::new();
            ep.push(5); // Output::ApplyEdits
            ep.extend_from_slice(&1u32.to_le_bytes());
            ep.push(1); // SetProperty
            ep.extend_from_slice(&1u64.to_le_bytes());
            push_str(&mut ep, "prop_1");
            ep.push(2); // CoreValue::Int
            ep.extend_from_slice(&777i64.to_le_bytes());
            let msg = wrap_msg(2, &ep);
            send_fn(pctx.host_ctx, msg.as_ptr(), msg.len());
        }
        let mut st = Vec::new();
        st.push(2); // Output::State
        let body = b"edited";
        st.extend_from_slice(&(body.len() as u32).to_le_bytes());
        st.extend_from_slice(body);
        write_buf(wrap_msg(2, &st), out);
        return BS_OK;
    }

    let mut dp = Vec::new();
    dp.push(1); // Output::Draw
    dp.extend_from_slice(&2u32.to_le_bytes()); // 2 draw commands
    dp.push(1); // Rect
    dp.extend_from_slice(&(x + 4).to_le_bytes());
    dp.extend_from_slice(&(y + 4).to_le_bytes());
    dp.extend_from_slice(&(w - 8).max(8).to_le_bytes());
    dp.extend_from_slice(&(h - 8).max(8).to_le_bytes());
    dp.extend_from_slice(&0x2a6f_4effu32.to_le_bytes());

    dp.push(3); // Glyphs
    dp.extend_from_slice(&(x + 12).to_le_bytes());
    dp.extend_from_slice(&(y + 12).to_le_bytes());
    dp.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
    let text = b"GOOD_PLUGIN";
    dp.extend_from_slice(&(text.len() as u32).to_le_bytes());
    dp.extend_from_slice(text);

    write_buf(wrap_msg(2, &dp), out);
    BS_OK
}

extern "C" fn plugin_free_buf(_ctx: *mut c_void, buf: *mut BsBuf) {
    if buf.is_null() {
        return;
    }
    // SAFETY: `buf` was populated by `write_buf` from a `Box<[u8]>`.
    unsafe {
        if !(*buf).ptr.is_null() {
            let slice = core::slice::from_raw_parts_mut((*buf).ptr, (*buf).cap);
            drop(Box::from_raw(slice as *mut [u8]));
            (*buf).ptr = core::ptr::null_mut();
            (*buf).len = 0;
            (*buf).cap = 0;
        }
    }
}

extern "C" fn plugin_shutdown(ctx: *mut c_void) {
    if !ctx.is_null() {
        // SAFETY: `ctx` was created via `Box::into_raw` in `bs_plugin_entry`.
        unsafe {
            drop(Box::from_raw(ctx as *mut PluginCtx));
        }
    }
}

/// # Safety
/// `host` and `out` must be valid pointers per `include/broadsword_plugin.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bs_plugin_entry(host: *const BsHostV1, out: *mut BsPluginV1) -> i32 {
    if host.is_null() || out.is_null() {
        return BS_ERR_INVALID_ARG;
    }
    // SAFETY: Host guarantees `host` and `out` point to valid initialized structs.
    unsafe {
        let pctx = Box::into_raw(Box::new(PluginCtx {
            host_ctx: (*host).ctx,
            send: (*host).send,
        }));
        *out = BsPluginV1 {
            abi_major: BS_ABI_MAJOR,
            abi_minor: BS_ABI_MINOR,
            struct_size: core::mem::size_of::<BsPluginV1>() as u32,
            reserved: 0,
            ctx: pctx as *mut c_void,
            describe: Some(plugin_describe),
            call: Some(plugin_call),
            free_buf: Some(plugin_free_buf),
            shutdown: Some(plugin_shutdown),
        };
    }
    BS_OK
}
