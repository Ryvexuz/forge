//! `bad_bytes` C ABI plugin (`cdylib`): returns malformed protocol bytes from `call`.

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

fn push_str(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn write_raw(vec: Vec<u8>, out: *mut BsBuf) {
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

extern "C" fn plugin_describe(_ctx: *mut c_void, out: *mut BsBuf) -> i32 {
    let mut p = Vec::new();
    push_str(&mut p, "test.bad_bytes.mode");
    push_str(&mut p, "Bad Bytes");
    push_str(&mut p, "test.bad_bytes");
    p.extend_from_slice(&1u32.to_le_bytes());
    push_str(&mut p, "test.bad_bytes.panel");
    p.extend_from_slice(&0u32.to_le_bytes());
    let mut msg = Vec::with_capacity(6 + p.len());
    msg.push(1);
    msg.push(3);
    msg.extend_from_slice(&(p.len() as u32).to_le_bytes());
    msg.extend_from_slice(&p);
    write_raw(msg, out);
    0
}

extern "C" fn plugin_call(
    _ctx: *mut c_void,
    _bytes: *const u8,
    _len: usize,
    out: *mut BsBuf,
) -> i32 {
    // Truncated / bad version / garbage protocol bytes.
    write_raw(vec![99, 250, 0xFF, 0xFF, 0x00, 0x00, 1, 2], out);
    0
}

extern "C" fn plugin_free_buf(_ctx: *mut c_void, buf: *mut BsBuf) {
    // SAFETY: Frees buffer allocated in `write_raw`.
    unsafe {
        if !buf.is_null() && !(*buf).ptr.is_null() {
            let slice = core::slice::from_raw_parts_mut((*buf).ptr, (*buf).cap);
            drop(Box::from_raw(slice as *mut [u8]));
            (*buf).ptr = core::ptr::null_mut();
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
    // SAFETY: Caller passes valid `out` pointer.
    unsafe {
        *out = BsPluginV1 {
            abi_major: 1,
            abi_minor: 0,
            struct_size: core::mem::size_of::<BsPluginV1>() as u32,
            reserved: 0,
            ctx: core::ptr::null_mut(),
            describe: Some(plugin_describe),
            call: Some(plugin_call),
            free_buf: Some(plugin_free_buf),
            shutdown: None,
        };
    }
    0
}
