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

extern "C" fn init(_: *const u8, _: usize) -> *mut c_void {
    core::ptr::null_mut()
}
extern "C" fn shutdown(_: *mut c_void) {}
extern "C" fn save_state(_: *mut c_void, _: *mut usize) -> *mut u8 {
    core::ptr::null_mut()
}
extern "C" fn free_buf(_: *mut u8, _: usize) {}
extern "C" fn invoke(_: *mut c_void, _: i32) -> i32 {
    -1
}

static VTABLE: PluginVTable = PluginVTable {
    abi_version: 99,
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
