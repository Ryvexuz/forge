//! The entities that scripts hold.
//!
//! Hardly anything happens as often in a script as reading or setting a field of an entity, so that
//! does not go through the binding: the interpreter calls the functions here directly. They do
//! themselves what scripts do all the time, and hand on everything else to the functions that the
//! binding made. Where a limit of the script may be near, or a name does not exist, they leave it to
//! [`Slow`], which counts the same work.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::rc::Rc;

use foundation::vec::Vec3;
use mlua::ffi::{self, lua_State};
use mlua::state::RawLua;
use mlua::{
    AnyUserData, Error, FromLua, FromLuaMulti, Function, IntoLua, IntoLuaMulti, Lua, MultiValue,
    Table, Value, Variadic,
};

use crate::api::{animate, fail, set_field, set_property, show, to_degrees};
use crate::host::{EntityId, GraphValue};
use crate::shared::Shared;
use crate::value::ScriptValue;

type Result<T> = mlua::Result<T>;

/// What a script holds when it holds an entity. The entity itself may be gone.
#[derive(Clone, Copy)]
pub(crate) struct EntityRef(pub(crate) EntityId);

/// The interpreter knows our entities by this number. The binding uses none.
const TAG: c_int = 1;

/// Work of asking an entity for a method, and of using a field.
const LOOK: u32 = 1;
const USE: u32 = 2;

/// A field that scripts read or set all the time.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Often {
    Position,
    Rotation,
    Scale,
    Velocity,
    Forward,
    Id,
    Valid,
}

impl Often {
    const ALL: [(Self, &str); 7] = [
        (Self::Position, "position"),
        (Self::Rotation, "rotation"),
        (Self::Scale, "scale"),
        (Self::Velocity, "velocity"),
        (Self::Forward, "forward"),
        (Self::Id, "id"),
        (Self::Valid, "valid"),
    ];

    pub fn name(self) -> &'static str {
        Self::ALL[self as usize].1
    }
}

/// Methods that scripts call all the time. The interpreter keeps the place of a name in
/// [`Often::ALL`] and after that in here with each text.
const METHODS: [&str; 4] = ["get", "set", "has_tag", "animate"];

unsafe extern "C-unwind" fn number_of(
    _: *mut lua_State,
    text: *const c_char,
    length: usize,
) -> i16 {
    // SAFETY: The interpreter gives the bytes of one of its texts.
    let text = unsafe { std::slice::from_raw_parts(text.cast::<u8>(), length) };
    let fields = Often::ALL.iter().map(|(_, name)| *name);
    fields
        .chain(METHODS)
        .position(|name| name.as_bytes() == text)
        .map_or(-1, |at| at as i16)
}

pub(crate) fn entity(lua: &Lua, id: EntityId) -> Result<AnyUserData> {
    // SAFETY: The closure makes one value on a stack with room for it. Nothing in it unwinds or
    // needs dropping.
    unsafe { lua.exec_raw((), |state| push(state, id)) }
}

/// Puts an entity on the stack. Raises an error of the interpreter if there is no memory for it.
pub(crate) unsafe fn push(state: *mut lua_State, id: EntityId) {
    // SAFETY: `install` gave the tag its metatable, and the place is as large as asked for and
    // aligned for everything.
    unsafe {
        ffi::lua_newuserdatataggedwithmetatable(state, size_of::<EntityId>(), TAG)
            .cast::<EntityId>()
            .write(id);
    }
}

/// The entity at a place of the stack.
unsafe fn at(state: *mut lua_State, index: c_int) -> Option<EntityId> {
    // SAFETY: Only `push` makes values with this tag, so there is an id behind the pointer.
    unsafe {
        let held = ffi::lua_touserdatatagged(state, index, TAG).cast::<EntityId>();
        held.as_ref().copied()
    }
}

/// Why a value is no entity.
fn wrong(value: &Value) -> Error {
    match value {
        Value::UserData(_) => Error::UserDataTypeMismatch,
        other => Error::FromLuaConversionError {
            from: other.type_name(),
            to: "userdata".to_owned(),
            message: None,
        },
    }
}

impl FromLua for EntityRef {
    fn from_lua(value: Value, lua: &Lua) -> Result<Self> {
        if !value.is_userdata() {
            return Err(wrong(&value));
        }
        // SAFETY: The value is on top of the stack while `at` looks at it. There is always room for
        // a few values in the calls that lead here.
        let id = lua.exec_raw_lua(|raw| unsafe {
            raw.push_value(&value)?;
            let id = at(raw.state(), -1);
            ffi::lua_pop(raw.state(), 1);
            Ok::<_, Error>(id)
        })?;
        id.map(Self).ok_or_else(|| wrong(&value))
    }

    unsafe fn from_stack(index: c_int, lua: &RawLua) -> Result<Self> {
        // SAFETY: The caller names a place of the stack.
        unsafe {
            match at(lua.state(), index) {
                Some(id) => Ok(Self(id)),
                None => Err(wrong(&Value::from_stack(index, lua)?)),
            }
        }
    }
}

/// What a method is called with. Each part tells for itself whether it is right, because only the
/// function knows its own name.
struct Given<A>(Result<EntityRef>, Result<A>);

impl<A: FromLuaMulti> FromLuaMulti for Given<A> {
    fn from_lua_multi(mut values: MultiValue, lua: &Lua) -> Result<Self> {
        let this = values.pop_front().unwrap_or(Value::Nil);
        let this = EntityRef::from_lua(this, lua);
        Ok(Self(this, A::from_lua_args(values, 2, None, lua)))
    }

    unsafe fn from_stack_args(
        given: c_int,
        first: usize,
        to: Option<&str>,
        lua: &RawLua,
    ) -> Result<Self> {
        // SAFETY: The caller says that so many values are on top of the stack.
        unsafe {
            let this = match given {
                0 => Err(wrong(&Value::Nil)),
                _ => EntityRef::from_stack(-given, lua),
            };
            let rest = A::from_stack_args((given - 1).max(0), first + 1, to, lua);
            Ok(Self(this, rest))
        }
    }
}

/// A function that takes an entity first.
fn function<A: FromLuaMulti, R: IntoLuaMulti>(
    lua: &Lua,
    name: &str,
    call: impl Fn(&Lua, &EntityRef, A) -> Result<R> + 'static,
) -> Result<Function> {
    let name = format!("EntityRef.{name}");
    lua.create_function(move |lua, Given(this, args): Given<A>| {
        let this = this.map_err(|error| Error::BadArgument {
            to: Some(name.clone()),
            pos: 1,
            name: Some("self".to_owned()),
            cause: error.into(),
        })?;
        let args = args.map_err(|mut error| {
            if let Error::BadArgument { to, .. } = &mut error {
                to.get_or_insert_with(|| name.clone());
            }
            error
        })?;
        call(lua, &this, args)
    })
}

/// Collects what entities have.
pub(crate) struct EntityType<'a> {
    lua: &'a Lua,
    getters: Table,
    setters: Table,
    methods: Table,
    /// Goes wrong only if there is no memory.
    made: Result<()>,
}

impl<'a> EntityType<'a> {
    pub fn new(lua: &'a Lua) -> Result<Self> {
        Ok(Self {
            lua,
            getters: lua.create_table()?,
            setters: lua.create_table()?,
            methods: lua.create_table()?,
            made: Ok(()),
        })
    }

    pub fn add_field_method_get<R: IntoLua>(
        &mut self,
        name: &str,
        get: impl Fn(&Lua, &EntityRef) -> Result<R> + 'static,
    ) {
        let made = function(self.lua, name, move |lua, this, ()| get(lua, this));
        self.keep(&self.getters.clone(), name, made);
    }

    pub fn add_field_method_set<A: FromLua>(
        &mut self,
        name: &str,
        set: impl Fn(&Lua, &EntityRef, A) -> Result<()> + 'static,
    ) {
        let made = function(self.lua, name, set);
        self.keep(&self.setters.clone(), name, made);
    }

    pub fn add_method<A: FromLuaMulti, R: IntoLuaMulti>(
        &mut self,
        name: &str,
        call: impl Fn(&Lua, &EntityRef, A) -> Result<R> + 'static,
    ) {
        let made = function(self.lua, name, call);
        self.keep(&self.methods.clone(), name, made);
    }

    fn keep(&mut self, table: &Table, name: &str, made: Result<Function>) {
        let kept = made.and_then(|function| table.raw_set(name, function));
        if self.made.is_ok() {
            self.made = kept;
        }
    }

    /// From here on [`entity`] works in the interpreter. `shared` is what the functions belong to,
    /// and `text` says how an entity looks as text.
    pub fn install(
        self,
        shared: &Rc<Shared>,
        text: impl Fn(&Lua, &EntityRef) -> Result<String> + 'static,
    ) -> Result<()> {
        self.made?;
        let lua = self.lua;
        // The functions below point at what is shared, so the interpreter has to hold on to it.
        let hold = shared.clone();
        let hold = lua.create_function(move |_, ()| Ok(Rc::strong_count(&hold)))?;
        lua.set_named_registry_value("what entities share", hold)?;
        let slow = Rc::new(Slow {
            shared: shared.clone(),
            getters: self.getters.clone(),
            setters: self.setters.clone(),
            methods: self.methods.clone(),
        });
        let (get, set) = (slow.clone(), slow.clone());
        let given = (
            lua.create_table_from([("__type", "EntityRef")])?,
            self.getters,
            self.methods,
            self.setters,
            lua.create_function(move |lua, (this, key)| get.index(lua, this, key))?,
            lua.create_function(move |lua, (this, key, value)| set.set(lua, this, key, value))?,
            lua.create_function(move |lua, (key, args)| slow.call(lua, key, args))?,
            function(lua, "__tostring", move |lua, this, ()| text(lua, this))?,
        );
        let [
            meta,
            getters,
            methods,
            setters,
            index_slow,
            set_slow,
            call_slow,
            text,
        ] = [1, 2, 3, 4, 5, 6, 7, 8];
        let place = Rc::as_ptr(shared).cast_mut().cast::<c_void>();
        // SAFETY: The stack holds the values of `given`, and what the functions expect to belong to
        // them is what they get here. Nothing in the closure unwinds or needs dropping.
        unsafe {
            lua.exec_raw(given, |state| {
                ffi::luaL_checkstack(state, 8, std::ptr::null());
                let add = |name: &CStr, function: ffi::lua_CFunction, held: &[c_int]| {
                    for (at, held) in held.iter().enumerate() {
                        ffi::lua_pushvalue(state, *held);
                        // The debugger looks for a table of fields in the first place.
                        if at == 0 {
                            ffi::lua_pushlightuserdata(state, place);
                        }
                    }
                    let count = if held.is_empty() { 0 } else { held.len() + 1 };
                    ffi::lua_pushcclosure(state, function, count as c_int);
                    ffi::lua_rawsetfield(state, meta, name.as_ptr());
                };
                add(c"__index", index, &[getters, methods, index_slow]);
                add(c"__newindex", newindex, &[setters, set_slow]);
                add(c"__namecall", namecall, &[methods, call_slow]);
                add(c"__eq", equal, &[]);
                ffi::lua_pushvalue(state, text);
                ffi::lua_rawsetfield(state, meta, c"__tostring".as_ptr());
                ffi::lua_pushboolean(state, 0);
                ffi::lua_rawsetfield(state, meta, c"__metatable".as_ptr());
                (*ffi::lua_callbacks(state)).useratom = Some(number_of);
                ffi::lua_pushvalue(state, meta);
                ffi::lua_setuserdatametatable(state, TAG);
                ffi::lua_settop(state, 0);
            })
        }
    }
}

// ------------------------------------------------------- called by the interpreter

/// Places of what belongs to the functions below.
pub(crate) const FIRST: c_int = ffi::lua_upvalueindex(1);
const SHARED: c_int = ffi::lua_upvalueindex(2);
const SECOND: c_int = ffi::lua_upvalueindex(3);
const THIRD: c_int = ffi::lua_upvalueindex(4);

/// What `install` gave to a function, if the script may do `work` more without a look at its limits.
pub(crate) unsafe fn free<'a>(state: *mut lua_State, work: u32) -> Option<&'a Shared> {
    // SAFETY: `SHARED` of each function is the place of what is shared, and the
    // interpreter holds on to that. The count of bytes can be read at any time.
    unsafe {
        let shared = ffi::lua_tolightuserdata(state, SHARED).cast::<Shared>();
        let shared = shared.as_ref()?;
        let bytes = ffi::lua_totalbytes(state, -1);
        shared.is_free(work, bytes).then_some(shared)
    }
}

/// The text at a place of the stack. Numbers are none.
pub(crate) unsafe fn text<'a>(state: *mut lua_State, index: c_int) -> Option<&'a str> {
    // SAFETY: The caller lets the value stay on the stack as long as it uses the text.
    unsafe {
        if ffi::lua_type(state, index) != ffi::LUA_TSTRING {
            return None;
        }
        let mut length = 0;
        let start = ffi::lua_tolstring(state, index, &mut length).cast::<u8>();
        str::from_utf8(std::slice::from_raw_parts(start, length)).ok()
    }
}

unsafe fn push_vector(state: *mut lua_State, v: Vec3) {
    // SAFETY: Every function starts with room for twenty values.
    unsafe { ffi::lua_pushvector(state, v.x, v.y, v.z) };
}

/// Reads a field if that can be done without memory and without an error.
unsafe fn read(state: *mut lua_State, shared: &Shared, id: EntityId, field: Often) -> bool {
    let place = || shared.host(|host| host.transform(id)).ok().flatten();
    let vector = match field {
        Often::Position => place().map(|t| t.translation),
        Often::Rotation => place().map(|t| {
            let v = to_degrees(t.rotation);
            Vec3::new(v.x(), v.y(), v.z())
        }),
        Often::Scale => place().map(|t| t.scale),
        Often::Forward => place().map(|t| t.rotation.rotate_vec(-Vec3::Z)),
        Often::Velocity => {
            let velocity = shared.host(|host| host.velocity(id));
            velocity.ok().map(|v| v.unwrap_or(Vec3::ZERO))
        }
        Often::Id => {
            // SAFETY: As in `push_vector`.
            unsafe { ffi::lua_pushnumber(state, id as f64) };
            return true;
        }
        Often::Valid => {
            let Ok(exists) = shared.host(|host| host.exists(id)) else {
                return false;
            };
            let valid = exists && !shared.is_doomed(id);
            // SAFETY: As in `push_vector`.
            unsafe { ffi::lua_pushboolean(state, valid.into()) };
            return true;
        }
    };
    if let Some(v) = vector {
        // SAFETY: As in `push_vector`.
        unsafe { push_vector(state, v) };
    }
    vector.is_some()
}

/// `__index`, called with an entity and a name.
unsafe extern "C-unwind" fn index(state: *mut lua_State) -> c_int {
    // SAFETY: The interpreter calls this with a state of its own, and everything here stays within
    // what is on its stack. Nothing needs dropping when something is called that may raise an error.
    unsafe {
        if let Some(id) = at(state, 1)
            && ffi::lua_type(state, 2) == ffi::LUA_TSTRING
            && let Some(shared) = free(state, USE)
        {
            let mut number = -1;
            ffi::lua_tostringatom(state, 2, &mut number);
            let often = usize::try_from(number).ok();
            if let Some((field, _)) = often.and_then(|at| Often::ALL.get(at))
                && read(state, shared, id, *field)
            {
                shared.work.update(|work| work + USE);
                return 1;
            }
            ffi::lua_pushvalue(state, 2);
            if ffi::lua_rawget(state, FIRST) == ffi::LUA_TFUNCTION {
                shared.work.update(|work| work + USE);
                ffi::lua_pushvalue(state, 1);
                ffi::lua_call(state, 1, 1);
                return 1;
            }
            ffi::lua_pushvalue(state, 2);
            if ffi::lua_rawget(state, SECOND) == ffi::LUA_TFUNCTION {
                shared.work.update(|work| work + LOOK);
                return 1;
            }
        }
        ffi::lua_settop(state, 2);
        ffi::lua_pushvalue(state, THIRD);
        ffi::lua_insert(state, 1);
        ffi::lua_call(state, 2, 1);
        1
    }
}

/// `__newindex`, called with an entity, a name and a value.
unsafe extern "C-unwind" fn newindex(state: *mut lua_State) -> c_int {
    // SAFETY: As in `index`.
    unsafe {
        if let Some(id) = at(state, 1)
            && ffi::lua_type(state, 2) == ffi::LUA_TSTRING
            && let Some(shared) = free(state, USE)
        {
            let mut number = -1;
            ffi::lua_tostringatom(state, 2, &mut number);
            let often = usize::try_from(number).ok();
            let vector = ffi::lua_tovector(state, 3).cast::<[f32; 3]>();
            // What goes wrong has changed nothing. It goes wrong again below, with an error.
            if let Some((field, _)) = often.and_then(|at| Often::ALL.get(at))
                && let Some([x, y, z]) = vector.as_ref()
                && set_field(shared, id, *field, Vec3::new(*x, *y, *z)).is_ok()
            {
                shared.work.update(|work| work + USE);
                return 0;
            }
            ffi::lua_pushvalue(state, 2);
            if ffi::lua_rawget(state, FIRST) == ffi::LUA_TFUNCTION {
                shared.work.update(|work| work + USE);
                ffi::lua_pushvalue(state, 1);
                ffi::lua_pushvalue(state, 3);
                ffi::lua_call(state, 2, 0);
                return 0;
            }
        }
        ffi::lua_settop(state, 3);
        ffi::lua_pushvalue(state, SECOND);
        ffi::lua_insert(state, 1);
        ffi::lua_call(state, 3, 0);
        0
    }
}

/// The plain form of a value that needs no more than a look.
unsafe fn plain(state: *mut lua_State, index: c_int) -> Option<ScriptValue> {
    // SAFETY: The caller names a place of the stack.
    unsafe {
        Some(match ffi::lua_type(state, index) {
            ffi::LUA_TBOOLEAN => ScriptValue::Bool(ffi::lua_toboolean(state, index) != 0),
            ffi::LUA_TNUMBER => ScriptValue::Number(ffi::lua_tonumber(state, index)),
            // Long ones cost more work.
            ffi::LUA_TSTRING => {
                let text = text(state, index).filter(|text| text.len() < 64)?;
                ScriptValue::Text(text.to_owned())
            }
            ffi::LUA_TVECTOR => {
                let vector = ffi::lua_tovector(state, index).cast::<[f32; 3]>();
                ScriptValue::Vec3(*vector.as_ref()?)
            }
            _ => return None,
        })
    }
}

/// Does what [`METHODS`] has at `method` if nothing is wrong with it. Otherwise it changes nothing. Returns how much it gives
/// back.
unsafe fn call_often(
    state: *mut lua_State,
    shared: &Shared,
    id: EntityId,
    method: &str,
) -> Option<c_int> {
    // SAFETY: As in `index`. If there is no memory for a text, what is raised drops the value.
    unsafe {
        let name = text(state, 2)?;
        match (method, ffi::lua_gettop(state)) {
            ("has_tag", 2) => {
                let has = shared.host(|host| host.has_tag(id, name)).ok()?;
                ffi::lua_pushboolean(state, has.into());
                Some(1)
            }
            ("get", 2) => {
                match shared.host(|host| host.property(id, name)).ok()? {
                    None => ffi::lua_pushnil(state),
                    Some(ScriptValue::Bool(v)) => ffi::lua_pushboolean(state, v.into()),
                    Some(ScriptValue::Number(v)) => ffi::lua_pushnumber(state, v),
                    Some(ScriptValue::Vec3([x, y, z])) => ffi::lua_pushvector(state, x, y, z),
                    Some(ScriptValue::Text(v)) => {
                        ffi::lua_pushlstring_(state, v.as_ptr().cast(), v.len());
                    }
                    Some(ScriptValue::Entity(other)) => push(state, other),
                    Some(ScriptValue::List(_) | ScriptValue::Map(_)) => return None,
                }
                Some(1)
            }
            ("set", 3) => {
                let value = plain(state, 3)?;
                shared.need_control("entity:set", id).ok()?;
                set_property(shared, id, name, Some(value)).ok()?;
                shared.work.update(|work| work + 1);
                Some(0)
            }
            ("animate", 3) => {
                let value = match ffi::lua_type(state, 3) {
                    ffi::LUA_TNUMBER => GraphValue::Number(ffi::lua_tonumber(state, 3)),
                    ffi::LUA_TBOOLEAN => GraphValue::Switch(ffi::lua_toboolean(state, 3) != 0),
                    _ => return None,
                };
                animate(shared, id, name, value).ok()?;
                Some(0)
            }
            _ => None,
        }
    }
}

/// `__namecall`: a call like `entity:name(…)`, with the entity and what is in the brackets.
unsafe extern "C-unwind" fn namecall(state: *mut lua_State) -> c_int {
    // SAFETY: As in `index`. A call like this always has a name.
    unsafe {
        let mut number = -1;
        let name = ffi::lua_namecallatom(state, &mut number);
        if let Some(id) = at(state, 1)
            // Room for the value that `entity:set` counts.
            && let Some(shared) = free(state, LOOK + 1)
        {
            let often = usize::try_from(number).ok();
            let often = often.and_then(|at| METHODS.get(at.checked_sub(Often::ALL.len())?));
            if let Some(results) = often.and_then(|name| call_often(state, shared, id, name)) {
                shared.work.update(|work| work + LOOK);
                return results;
            }
            if ffi::lua_rawgetfield(state, FIRST, name) == ffi::LUA_TFUNCTION {
                shared.work.update(|work| work + LOOK);
                ffi::lua_insert(state, 1);
                ffi::lua_call(state, ffi::lua_gettop(state) - 1, ffi::LUA_MULTRET);
                return ffi::lua_gettop(state);
            }
            ffi::lua_pop(state, 1);
        }
        ffi::lua_pushstring(state, name);
        ffi::lua_insert(state, 1);
        ffi::lua_pushvalue(state, SECOND);
        ffi::lua_insert(state, 1);
        ffi::lua_call(state, ffi::lua_gettop(state) - 1, ffi::LUA_MULTRET);
        ffi::lua_gettop(state)
    }
}

/// `__eq`, which the interpreter only asks for two different values.
unsafe extern "C-unwind" fn equal(state: *mut lua_State) -> c_int {
    // SAFETY: As in `index`.
    unsafe {
        let same = at(state, 1).is_some_and(|id| at(state, 2) == Some(id));
        ffi::lua_pushboolean(state, same.into());
    }
    1
}

// ------------------------------------------------------- near the limits, and errors

/// What the functions above leave alone.
struct Slow {
    shared: Rc<Shared>,
    getters: Table,
    setters: Table,
    methods: Table,
}

impl Slow {
    fn count(&self, lua: &Lua, work: u32) -> Result<()> {
        for _ in 0..work {
            self.shared.safepoint(lua)?;
        }
        Ok(())
    }

    fn index(&self, lua: &Lua, this: Value, key: Value) -> Result<Value> {
        if let Some(get) = self.getters.raw_get::<Option<Function>>(&key)? {
            self.count(lua, USE)?;
            return get.call(this);
        }
        self.method(lua, &key).map(Value::Function)
    }

    fn method(&self, lua: &Lua, key: &Value) -> Result<Function> {
        self.count(lua, LOOK)?;
        if let Some(method) = self.methods.raw_get(key)? {
            return Ok(method);
        }
        let key = show(key)?;
        fail(format_args!(
            "an entity has no `{key}`; properties are read with entity:get(\"{key}\")"
        ))
    }

    fn set(&self, lua: &Lua, this: Value, key: Value, value: Value) -> Result<()> {
        self.count(lua, USE)?;
        if let Some(set) = self.setters.raw_get::<Option<Function>>(&key)? {
            return set.call((this, value));
        }
        let key = show(&key)?;
        fail(format_args!(
            "`{key}` of an entity cannot be set; properties are set with entity:set(\"{key}\", value)"
        ))
    }

    fn call(&self, lua: &Lua, key: Value, args: Variadic<Value>) -> Result<MultiValue> {
        let method = match self.getters.raw_get::<Option<Function>>(&key)? {
            // The value of a field that is called like a method. Calling it says what is wrong.
            Some(_) => self.index(lua, args.first().cloned().unwrap_or(Value::Nil), key)?,
            None => Value::Function(self.method(lua, &key)?),
        };
        match method {
            Value::Function(method) => method.call(args),
            other => fail(format_args!(
                "attempt to call a {} value",
                other.type_name()
            )),
        }
    }
}
