//! Counts the work of scripts where the interpreter stops for it: at every function call and loop
//! pass.
//!
//! Most of the time there is nothing to do but to add one. The way through the binding costs many
//! times as much as that, so it is only taken when a limit may be near. Both ways count the same.

use std::cell::Cell;
use std::ffi::c_int;
use std::rc::Rc;
use std::sync::OnceLock;

use mlua::{Lua, ffi};

use crate::shared::Shared;

/// The interpreter that ran last, by the place of its callbacks, and what counts its work.
#[derive(Clone, Copy)]
struct Running {
    callbacks: *mut ffi::lua_Callbacks,
    shared: *const Shared,
}

const NOBODY: Running = Running {
    callbacks: std::ptr::null_mut(),
    shared: std::ptr::null(),
};

thread_local! {
    static RUNNING: Cell<Running> = const { Cell::new(NOBODY) };
}

/// How the binding calls what [`Lua::set_interrupt`] was given. It is the same for all interpreters.
static BINDING: OnceLock<ffi::lua_InterruptFunction> = OnceLock::new();

/// Has `shared` count and limit the work of an interpreter.
pub(crate) fn watch(lua: &Lua, shared: &Rc<Shared>) {
    // SAFETY: This only asks for the place of the callbacks, which are a part of the interpreter.
    let callbacks = lua.exec_raw_lua(|raw| unsafe { ffi::lua_callbacks(raw.state()) });
    let watch = shared.clone();
    lua.set_interrupt(move |lua| {
        RUNNING.set(Running {
            callbacks,
            shared: Rc::as_ptr(&watch),
        });
        watch.safepoint(lua)
    });
    // It may be where another interpreter was that is gone.
    RUNNING.set(NOBODY);
    // SAFETY: `callbacks` belongs to `lua`, which is still there, and nothing of it runs now.
    let slot = unsafe { &mut (*callbacks).interrupt };
    if let Some(binding) = *slot
        && std::ptr::fn_addr_eq(*BINDING.get_or_init(|| binding), binding)
    {
        *slot = Some(count);
    }
}

/// Counts one unit of work if no limit is near, and else leaves everything to the binding.
unsafe extern "C-unwind" fn count(state: *mut ffi::lua_State, gc: c_int) {
    if gc < 0 {
        let running = RUNNING.get();
        // SAFETY: The interpreter calls this with a state of its own. Its callbacks and its count
        // of bytes can be read at any time.
        let (callbacks, bytes) =
            unsafe { (ffi::lua_callbacks(state), ffi::lua_totalbytes(state, -1)) };
        if running.callbacks == callbacks {
            // SAFETY: The interpreter that runs here holds on to what counts its work: `watch` gave
            // the `Rc` to it. `RUNNING` was set by this very interpreter, because every new one
            // forgets what was there.
            let shared = unsafe { &*running.shared };
            if shared.is_free(1, bytes) {
                shared.work.update(|work| work + 1);
                return;
            }
        }
    }
    if let Some(binding) = BINDING.get() {
        // SAFETY: This is what the interpreter would have called, with the same arguments. What it
        // raises goes through here, where nothing has to be dropped.
        unsafe { binding(state, gc) };
    }
}
