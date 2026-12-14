use core::ffi::c_void;

#[repr(C)]
pub struct PluginVTable {
    pub abi_version: u32,
    pub init: extern "C" fn(state_ptr: *const u8, state_len: usize) -> *mut c_void,
    pub shutdown: extern "C" fn(ctx: *mut c_void),
    pub save_state: extern "C" fn(ctx: *mut c_void, out_len: *mut usize) -> *mut u8,
    pub free_buf: extern "C" fn(ptr: *mut u8, len: usize),
    pub invoke: extern "C" fn(ctx: *mut c_void, arg: i32) -> i32,
}

struct State {
    acc: i32,
}

extern "C" fn init(state_ptr: *const u8, state_len: usize) -> *mut c_void {
    if cfg!(reject_init) {
        return core::ptr::null_mut();
    }
    let acc = if !state_ptr.is_null() && state_len == 4 {
        let bytes = unsafe { core::slice::from_raw_parts(state_ptr, 4) };
        i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
    } else {
        10
    };
    Box::into_raw(Box::new(State { acc })) as *mut c_void
}

extern "C" fn shutdown(ctx: *mut c_void) {
    if !ctx.is_null() {
        unsafe {
            drop(Box::from_raw(ctx as *mut State));
        }
    }
}

extern "C" fn save_state(ctx: *mut c_void, out_len: *mut usize) -> *mut u8 {
    if cfg!(missing_state) {
        // SAFETY: The host supplies writable storage for the returned length.
        unsafe { *out_len = 4 };
        return core::ptr::null_mut();
    }
    let st = unsafe { &*(ctx as *const State) };
    let mut buf = st.acc.to_le_bytes().to_vec().into_boxed_slice();
    let ptr = buf.as_mut_ptr();
    let len = buf.len();
    core::mem::forget(buf);
    unsafe {
        *out_len = len;
    }
    ptr
}

extern "C" fn free_buf(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        unsafe {
            drop(Box::from_raw(core::ptr::slice_from_raw_parts_mut(ptr, len)));
        }
    }
}

extern "C" fn invoke(ctx: *mut c_void, arg: i32) -> i32 {
    let st = unsafe { &mut *(ctx as *mut State) };
    st.acc += arg;
    st.acc
}

static VTABLE: PluginVTable = PluginVTable {
    abi_version: 1,
    init,
    shutdown,
    save_state,
    free_buf,
    invoke,
};

#[no_mangle]
pub extern "C" fn broadsword_plugin_vtable() -> *const PluginVTable {
    &VTABLE
}
