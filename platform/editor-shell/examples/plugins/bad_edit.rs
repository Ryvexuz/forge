//! `bad_edit` C ABI plugin (`cdylib`): sends invalid edits (unknown id, NaN, wrong type, 9 valid + 1 invalid batch).

use core::ffi::c_void;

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

struct Ctx {
    host_ctx: *mut c_void,
    send: Option<extern "C" fn(ctx: *mut c_void, bytes: *const u8, len: usize) -> i32>,
}

fn push_str(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn wrap_msg(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut vec = Vec::with_capacity(6 + payload.len());
    vec.push(1);
    vec.push(tag);
    vec.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    vec.extend_from_slice(payload);
    vec
}

fn write_buf(vec: Vec<u8>, out: *mut BsBuf) {
    let mut boxed = vec.into_boxed_slice();
    let len = boxed.len();
    let ptr = boxed.as_mut_ptr();
    core::mem::forget(boxed);
    // SAFETY: Caller passes valid `out` buffer.
    unsafe {
        (*out).ptr = ptr;
        (*out).len = len;
        (*out).cap = len;
    }
}

fn push_set_int(buf: &mut Vec<u8>, obj_id: u64, key: &str, v: i64) {
    buf.push(1);
    buf.extend_from_slice(&obj_id.to_le_bytes());
    push_str(buf, key);
    buf.push(2);
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_set_float(buf: &mut Vec<u8>, obj_id: u64, key: &str, v: f64) {
    buf.push(1);
    buf.extend_from_slice(&obj_id.to_le_bytes());
    push_str(buf, key);
    buf.push(3);
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_set_bool(buf: &mut Vec<u8>, obj_id: u64, key: &str, v: bool) {
    buf.push(1);
    buf.extend_from_slice(&obj_id.to_le_bytes());
    push_str(buf, key);
    buf.push(1);
    buf.push(u8::from(v));
}

extern "C" fn plugin_describe(_ctx: *mut c_void, out: *mut BsBuf) -> i32 {
    let mut p = Vec::new();
    push_str(&mut p, "test.bad_edit.mode");
    push_str(&mut p, "Bad Edit");
    push_str(&mut p, "test.bad_edit");
    p.extend_from_slice(&1u32.to_le_bytes());
    push_str(&mut p, "test.bad_edit.panel");
    p.extend_from_slice(&0u32.to_le_bytes());
    write_buf(wrap_msg(3, &p), out);
    0
}

extern "C" fn plugin_call(
    ctx: *mut c_void,
    _bytes: *const u8,
    _len: usize,
    out: *mut BsBuf,
) -> i32 {
    // SAFETY: `ctx` points to `Ctx` allocated in `bs_plugin_entry`.
    let pctx = unsafe { &*(ctx as *const Ctx) };
    if let Some(send_fn) = pctx.send {
        // 1. Unknown object id
        let mut p1 = vec![5u8];
        p1.extend_from_slice(&1u32.to_le_bytes());
        push_set_int(&mut p1, 999_999, "prop_1", 10);
        let m1 = wrap_msg(2, &p1);
        send_fn(pctx.host_ctx, m1.as_ptr(), m1.len());

        // 2. NaN float
        let mut p2 = vec![5u8];
        p2.extend_from_slice(&1u32.to_le_bytes());
        push_set_float(&mut p2, 1, "prop_0", f64::NAN);
        let m2 = wrap_msg(2, &p2);
        send_fn(pctx.host_ctx, m2.as_ptr(), m2.len());

        // 3. Wrong type (Bool into Int property)
        let mut p3 = vec![5u8];
        p3.extend_from_slice(&1u32.to_le_bytes());
        push_set_bool(&mut p3, 1, "prop_1", true);
        let m3 = wrap_msg(2, &p3);
        send_fn(pctx.host_ctx, m3.as_ptr(), m3.len());

        // 4. Batch of 9 valid edits + 1 invalid edit (must apply 0 of 10)
        let mut p4 = vec![5u8];
        p4.extend_from_slice(&10u32.to_le_bytes());
        for i in 0..9i64 {
            push_set_int(&mut p4, 1, "prop_1", 100 + i);
        }
        push_set_float(&mut p4, 1, "prop_0", f64::NAN);
        let m4 = wrap_msg(2, &p4);
        send_fn(pctx.host_ctx, m4.as_ptr(), m4.len());
    }

    let mut dp = Vec::new();
    dp.push(1);
    dp.extend_from_slice(&1u32.to_le_bytes());
    dp.push(1);
    dp.extend_from_slice(&0i32.to_le_bytes());
    dp.extend_from_slice(&0i32.to_le_bytes());
    dp.extend_from_slice(&10i32.to_le_bytes());
    dp.extend_from_slice(&10i32.to_le_bytes());
    dp.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
    write_buf(wrap_msg(2, &dp), out);
    0
}

extern "C" fn plugin_free_buf(_ctx: *mut c_void, buf: *mut BsBuf) {
    // SAFETY: Frees buffer allocated in `write_buf`.
    unsafe {
        if !buf.is_null() && !(*buf).ptr.is_null() {
            let slice = core::slice::from_raw_parts_mut((*buf).ptr, (*buf).cap);
            drop(Box::from_raw(slice as *mut [u8]));
            (*buf).ptr = core::ptr::null_mut();
        }
    }
}

extern "C" fn plugin_shutdown(ctx: *mut c_void) {
    if !ctx.is_null() {
        // SAFETY: `ctx` was allocated with `Box::into_raw` in `bs_plugin_entry`.
        unsafe {
            drop(Box::from_raw(ctx as *mut Ctx));
        }
    }
}

/// # Safety
/// `host` and `out` must be valid pointers per `include/broadsword_plugin.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bs_plugin_entry(host: *const BsHostV1, out: *mut BsPluginV1) -> i32 {
    if host.is_null() || out.is_null() {
        return -1;
    }
    // SAFETY: Caller passes valid `host` and `out` pointers.
    unsafe {
        let pctx = Box::into_raw(Box::new(Ctx {
            host_ctx: (*host).ctx,
            send: (*host).send,
        }));
        *out = BsPluginV1 {
            abi_major: 1,
            abi_minor: 0,
            struct_size: core::mem::size_of::<BsPluginV1>() as u32,
            reserved: 0,
            ctx: pctx as *mut c_void,
            describe: Some(plugin_describe),
            call: Some(plugin_call),
            free_buf: Some(plugin_free_buf),
            shutdown: Some(plugin_shutdown),
        };
    }
    0
}
