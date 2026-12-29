//! The functions of libraries that scripts call in every step.
//!
//! As with the fields of an [`entity`](crate::entity), the interpreter calls the ones here directly.
//! They do what goes well without the binding. Everything else, such as wrong arguments, they hand
//! on to the function that the binding made, which says what is wrong.

use std::ffi::{c_int, c_void};
use std::rc::Rc;

use mlua::ffi::{self, lua_State};
use mlua::{Function, Lua};

use crate::entity::{FIRST, free, push, text};
use crate::shared::Shared;

/// A function that does by itself what is usual. `usual` finds what is shared in the second place
/// and `whole`, which can do everything, in the first.
pub(crate) fn function(
    lua: &Lua,
    shared: &Rc<Shared>,
    usual: ffi::lua_CFunction,
    whole: Function,
) -> mlua::Result<Function> {
    // `whole` holds on to it for as long as the interpreter has the new function.
    let hold = shared.clone();
    let hold = lua.create_function(move |_, ()| Ok(Rc::strong_count(&hold)))?;
    let place = Rc::as_ptr(shared).cast_mut().cast::<c_void>();
    // SAFETY: The stack holds two functions, and what `usual` expects to belong to it is what it
    // gets here. Nothing in the closure unwinds or needs dropping.
    unsafe {
        lua.exec_raw((whole, hold), |state| {
            ffi::luaL_checkstack(state, 3, std::ptr::null());
            ffi::lua_pushlightuserdata(state, place);
            ffi::lua_insert(state, 2);
            ffi::lua_pushcclosure(state, usual, 3);
        })
    }
}

/// Hands everything on.
unsafe fn whole(state: *mut lua_State) -> c_int {
    // SAFETY: As in `find`.
    unsafe {
        ffi::lua_pushvalue(state, FIRST);
        ffi::lua_insert(state, 1);
        ffi::lua_call(state, ffi::lua_gettop(state) - 1, ffi::LUA_MULTRET);
        ffi::lua_gettop(state)
    }
}

/// `world.find(name)`
pub(crate) unsafe extern "C-unwind" fn find(state: *mut lua_State) -> c_int {
    // SAFETY: The interpreter calls this with a state of its own, and everything here stays within
    // what is on its stack. Nothing needs dropping when something is called that may raise an error.
    unsafe {
        if ffi::lua_gettop(state) == 1
            && let Some(shared) = free(state, 0)
            && let Some(name) = text(state, 1)
            && let Ok(found) = shared.host(|host| host.find_by_name(name))
        {
            match found {
                Some(id) => push(state, id),
                None => ffi::lua_pushnil(state),
            }
            return 1;
        }
        whole(state)
    }
}

/// `world.time()`
pub(crate) unsafe extern "C-unwind" fn time(state: *mut lua_State) -> c_int {
    // SAFETY: As in `find`.
    unsafe {
        let Some(shared) = free(state, 0) else {
            return whole(state);
        };
        ffi::lua_pushnumber(state, shared.time.get());
    }
    1
}

/// `math.random()`, `math.random(high)` and `math.random(low, high)`
pub(crate) unsafe extern "C-unwind" fn random(state: *mut lua_State) -> c_int {
    // SAFETY: As in `find`.
    unsafe {
        let count = ffi::lua_gettop(state);
        let bound = |at: c_int| {
            let is_number = ffi::lua_type(state, at) == ffi::LUA_TNUMBER;
            let number = is_number.then(|| ffi::lua_tonumber(state, at));
            number.filter(|number| number.fract() == 0.0 && number.abs() < 9e15)
        };
        let bounds = match count {
            0 => Some(None),
            1 => bound(1).map(|high| Some((1, high as i64))),
            2 => (bound(1).zip(bound(2))).map(|(low, high)| Some((low as i64, high as i64))),
            _ => None,
        };
        if let Some(bounds) = bounds
            && bounds.is_none_or(|(low, high)| low <= high)
            && let Some(shared) = free(state, 0)
        {
            ffi::lua_pushnumber(state, draw(&mut shared.rng.borrow_mut(), bounds));
            return 1;
        }
        whole(state)
    }
}

/// A number from 0 up to 1, or a whole one between two others, which may come out themselves.
pub(crate) fn draw(rng: &mut foundation::rng::Rng, bounds: Option<(i64, i64)>) -> f64 {
    let Some((low, high)) = bounds else {
        return rng.next_f64_unit();
    };
    // Both bounds are below 2^53, so the span fits and the remainder's bias is negligible.
    let span = (high - low) as u64 + 1;
    (low + (rng.next_u64() % span) as i64) as f64
}
