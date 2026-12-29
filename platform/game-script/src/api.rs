//! The functions and types scripts see. `types/forge.d.luau` describes them for editors, and a test
//! keeps the two in step.

use std::collections::BTreeMap;
use std::rc::Rc;

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use live_link::level_document::{GroundLayer, is_identifier};
use mlua::ffi;
use mlua::{Error, FromLua as _, Function, Lua, MultiValue, Table, Value, Variadic, Vector};

use crate::entity::Often;
pub(crate) use crate::entity::{EntityRef, EntityType, entity};
use crate::host::{
    AnimationRequest, EffectRequest, EntityId, GameHost, GraphMotion, GraphValue, LevelRequest,
    LoadCenter, LoadPoint, LogLevel, Menu, MusicRequest, MusicSync, Ray, RayHit, ScreenText,
    SoundRequest, StingerRequest, WarpTo,
};
use crate::interface;
use crate::net;
use crate::quick;
use crate::runtime::Event;
use crate::shared::{Action, Phase, Shared, Timer};
use crate::value::{MAX_DEPTH, ScriptValue};

type Result<T> = mlua::Result<T>;

/// Shortest pause between two runs of `task.every`, so that it cannot fall behind forever.
const MIN_INTERVAL: f64 = 0.001;

pub(crate) fn entity_or_nil(lua: &Lua, id: Option<EntityId>) -> Result<Value> {
    id.map_or(Ok(Value::Nil), |id| entity(lua, id).map(Value::UserData))
}

pub(crate) fn fail<T>(message: impl std::fmt::Display) -> Result<T> {
    Err(Error::runtime(message))
}

pub(crate) fn vector(v: Vec3) -> Vector {
    Vector::new(v.x, v.y, v.z)
}

pub(crate) fn vec3(what: &str, v: Vector) -> Result<Vec3> {
    let v = Vec3::new(v.x(), v.y(), v.z());
    if v.is_finite() {
        return Ok(v);
    }
    fail(format_args!("{what} must be made of finite numbers"))
}

pub(crate) fn finite(what: &str, value: f64) -> Result<f32> {
    if (value as f32).is_finite() {
        return Ok(value as f32);
    }
    fail(format_args!("{what} must be a finite number"))
}

// ---------------------------------------------------------------- plain data

pub(crate) fn to_lua(lua: &Lua, value: &ScriptValue) -> Result<Value> {
    Ok(match value {
        ScriptValue::Bool(v) => Value::Boolean(*v),
        ScriptValue::Number(v) => Value::Number(*v),
        ScriptValue::Text(v) => Value::String(lua.create_string(v)?),
        ScriptValue::Vec3([x, y, z]) => Value::Vector(Vector::new(*x, *y, *z)),
        ScriptValue::Entity(id) => Value::UserData(entity(lua, *id)?),
        ScriptValue::List(items) => {
            let table = lua.create_table_with_capacity(items.len(), 0)?;
            for item in items {
                table.raw_push(to_lua(lua, item)?)?;
            }
            Value::Table(table)
        }
        ScriptValue::Map(map) => Value::Table(map_to_lua(lua, map)?),
    })
}

pub(crate) fn map_to_lua(lua: &Lua, map: &BTreeMap<String, ScriptValue>) -> Result<Table> {
    let table = lua.create_table_with_capacity(0, map.len())?;
    for (key, value) in map {
        table.raw_set(key.as_str(), to_lua(lua, value)?)?;
    }
    Ok(table)
}

/// Copies a value out of the interpreter. Functions, coroutines and tables that mix list items with
/// named entries have no plain form.
pub(crate) fn from_lua(lua: &Lua, shared: &Shared, value: &Value) -> Result<ScriptValue> {
    copy(lua, shared, value, 0, &mut 0)
}

/// Like [`from_lua`], with `nil` as `None`.
pub(crate) fn from_lua_or_nil(
    lua: &Lua,
    shared: &Shared,
    value: &Value,
) -> Result<Option<ScriptValue>> {
    match value {
        Value::Nil => Ok(None),
        value => from_lua(lua, shared, value).map(Some),
    }
}

fn copy(
    lua: &Lua,
    shared: &Shared,
    value: &Value,
    depth: usize,
    items: &mut usize,
) -> Result<ScriptValue> {
    *items += 1;
    let most = shared.limits.values_at_once;
    if depth > MAX_DEPTH || *items > most {
        return fail(format_args!(
            "the table is too large to copy: at most {most} values and {MAX_DEPTH} levels, and it must not contain itself"
        ));
    }
    shared.charge(lua, 1)?;
    Ok(match value {
        Value::Boolean(v) => ScriptValue::Bool(*v),
        Value::Integer(v) => ScriptValue::Number(*v as f64),
        Value::Number(v) => ScriptValue::Number(*v),
        Value::String(v) => {
            let text = v
                .to_str()
                .map_err(|_| Error::runtime("the text is not valid UTF-8"))?;
            // Copies live outside the interpreter's memory limit, so long ones cost work.
            shared.charge(lua, u32::try_from(text.len() / 64).unwrap_or(u32::MAX))?;
            ScriptValue::Text(text.to_owned())
        }
        Value::Vector(v) => ScriptValue::Vec3([v.x(), v.y(), v.z()]),
        Value::UserData(_) => ScriptValue::Entity(EntityRef::from_lua(value.clone(), lua)?.0),
        Value::Table(table) => {
            let length = table.raw_len();
            let mut list = Vec::new();
            let mut map = BTreeMap::new();
            for pair in table.pairs::<Value, Value>() {
                let (key, item) = pair?;
                match key {
                    Value::String(key) if length == 0 => {
                        let key = key
                            .to_str()
                            .map_err(|_| Error::runtime("a table key is not valid UTF-8"))?
                            .to_owned();
                        let item = copy(lua, shared, &item, depth + 1, items)
                            .map_err(|e| Error::runtime(format!("in `{key}`: {}", plain(&e))))?;
                        map.insert(key, item);
                    }
                    Value::Integer(_) | Value::Number(_) if length > 0 && list.len() < length => {
                        // List items come in order. The reads below would find a gap.
                        list.push(copy(lua, shared, &item, depth + 1, items)?);
                    }
                    _ => return fail("a table must be either a list or have only text keys"),
                }
            }
            if length > 0 {
                if list.len() != length {
                    return fail("a list must not have gaps");
                }
                ScriptValue::List(list)
            } else {
                ScriptValue::Map(map)
            }
        }
        Value::Nil => return fail("nil has no plain form"),
        other => return fail(format_args!("a {} cannot be copied", kind(other))),
    })
}

/// The type of a value as scripts know it. The binding tells whole numbers apart, Luau does not.
pub(crate) fn kind(value: &Value) -> &'static str {
    match value {
        Value::Integer(_) => "number",
        other => other.type_name(),
    }
}

/// The message of an error without the traceback.
pub(crate) fn plain(error: &Error) -> String {
    match error {
        Error::CallbackError { cause, .. } => plain(cause),
        Error::RuntimeError(text) => text.lines().next().unwrap_or("").to_owned(),
        other => other.to_string(),
    }
}

/// Text for `print`. Tables and functions show no address, because that differs from run to run.
pub(crate) fn show(value: &Value) -> Result<String> {
    Ok(match value {
        Value::Table(table) => {
            let custom = table
                .metatable()
                .is_some_and(|meta| meta.contains_key("__tostring").unwrap_or(false));
            if custom {
                value.to_string()?
            } else {
                "table".to_owned()
            }
        }
        Value::Vector(v) => format!("{}, {}, {}", v.x(), v.y(), v.z()),
        // What `pcall` caught.
        Value::Error(error) => plain(error),
        Value::Function(_) | Value::Thread(_) | Value::Buffer(_) => value.type_name().to_owned(),
        other => other.to_string()?,
    })
}

/// A table of named options, checked for typing mistakes.
pub(crate) struct Options(Option<Table>);

impl Options {
    pub fn new(table: Option<Table>, known: &[&str]) -> Result<Self> {
        if let Some(table) = &table {
            for pair in table.pairs::<Value, Value>() {
                let (key, _) = pair?;
                let key = show(&key)?;
                if !known.contains(&key.as_str()) {
                    return fail(format_args!(
                        "there is no option `{key}`, only {}",
                        known.join(", ")
                    ));
                }
            }
        }
        Ok(Self(table))
    }

    pub fn get<T: mlua::FromLua>(&self, key: &str) -> Result<Option<T>> {
        let Some(table) = &self.0 else {
            return Ok(None);
        };
        table
            .raw_get(key)
            .map_err(|e| Error::runtime(format!("option `{key}`: {e}")))
    }

    pub fn number(&self, key: &str, default: f32) -> Result<f32> {
        self.get::<f64>(key)?
            .map_or(Ok(default), |value| finite(key, value))
    }

    pub fn flag(&self, key: &str) -> Result<bool> {
        Ok(self.get::<bool>(key)?.unwrap_or(false))
    }
}

// ---------------------------------------------------------------- entities

impl Shared {
    fn transform_of(&self, id: EntityId) -> Result<Transform> {
        self.host(|host| host.transform(id))?
            .ok_or_else(|| self.missing(id))
    }

    /// Why nothing is known about an entity.
    fn missing(&self, id: EntityId) -> Error {
        Error::runtime(match self.host(|host| host.is_asleep(id)) {
            Ok(true) => format!(
                "entity {id} is in a part of the world that is not loaded; ask `valid` first"
            ),
            _ => format!("entity {id} no longer exists"),
        })
    }

    fn change_transform(
        &self,
        id: EntityId,
        what: &str,
        change: impl FnOnce(&mut Transform),
    ) -> Result<()> {
        // Frames may place anything, because that is only for the eye.
        match self.phase.get() {
            Phase::Frame => {}
            Phase::Load => self.need_running(what)?,
            _ => self.need_control(what, id)?,
        }
        let mut transform = self.transform_of(id)?;
        change(&mut transform);
        self.host(|host| host.set_transform(id, transform))?
            .map_err(Error::runtime)
    }
}

/// Angles in degrees around x, then y, then z, with as little turning as there can be: what stands upright has only one
/// around y, and a script can add to that all the way around.
pub(crate) fn to_degrees(q: Quat) -> Vector {
    let (x, y, z) = q.to_least_euler_xyz();
    Vector::new(x.to_degrees(), y.to_degrees(), z.to_degrees())
}

pub(crate) fn from_degrees(v: Vec3) -> Quat {
    Quat::from_euler_xyz(v.x.to_radians(), v.y.to_radians(), v.z.to_radians())
}

/// The rotation without roll that points -Z along `direction`.
fn look_rotation(direction: Vec3) -> Result<Quat> {
    let d = direction
        .try_normalize_scaled()
        .ok_or_else(|| Error::runtime("look_at needs a point away from the entity"))?;
    let yaw = (-d.x).atan2(-d.z);
    let pitch = d.y.clamp(-1.0, 1.0).asin();
    Ok(Quat::from_axis_angle(Vec3::Y, yaw) * Quat::from_axis_angle(Vec3::X, pitch))
}

/// Sets one of the fields that are vectors and are set all the time.
pub(crate) fn set_field(s: &Shared, id: EntityId, field: Often, v: Vec3) -> Result<()> {
    let what = field.name();
    if field == Often::Velocity {
        s.need_control(what, id)?;
    }
    if !v.is_finite() {
        return fail(format_args!("{what} must be made of finite numbers"));
    }
    match field {
        Often::Position => s.change_transform(id, what, |t| t.translation = v),
        Often::Rotation => {
            let q = from_degrees(v);
            s.change_transform(id, what, |t| t.rotation = q)
        }
        Often::Scale if v.to_array().contains(&0.0) => fail("scale must not be zero"),
        Often::Scale => s.change_transform(id, what, |t| t.scale = v),
        Often::Velocity => s
            .host(|host| host.set_velocity(id, v))?
            .map_err(Error::runtime),
        Often::Forward | Often::Id | Often::Valid => {
            fail(format_args!("`{what}` of an entity cannot be set"))
        }
    }
}

/// Changes a property, and remembers what it was where somebody waits for changes.
pub(crate) fn set_property(
    s: &Shared,
    id: EntityId,
    key: &str,
    value: Option<ScriptValue>,
) -> Result<()> {
    let seen = s.side.get().shows
        && s.nets.borrow().get(&id).is_some_and(|net| {
            net.replicated
                .as_ref()
                .is_some_and(|keys| keys.contains_key(key))
        });
    let old = match seen {
        true => s.host(|host| host.property(id, key))?,
        false => None,
    };
    let changed = seen && old != value;
    s.host(|host| host.set_property(id, key, value))?
        .map_err(Error::runtime)?;
    if changed && !s.is_replay() {
        s.changes.borrow_mut().push((id, key.to_owned(), old));
    }
    Ok(())
}

fn register_entity(lua: &Lua, shared: &Rc<Shared>) -> Result<()> {
    let mut made = EntityType::new(lua)?;
    let r = &mut made;
    let s = shared.clone();
    r.add_field_method_get("id", |_, this| Ok(this.0 as f64));
    r.add_field_method_get("valid", move |_, this| {
        Ok(!s.is_doomed(this.0) && s.host(|host| host.exists(this.0))?)
    });
    let s = shared.clone();
    r.add_field_method_get("asleep", move |_, this| {
        Ok(!s.is_doomed(this.0) && s.host(|host| host.is_asleep(this.0))?)
    });
    let s = shared.clone();
    r.add_field_method_get("name", move |_, this| {
        s.host(|host| host.name(this.0))?
            .ok_or_else(|| s.missing(this.0))
    });
    let s = shared.clone();
    r.add_field_method_get("parent", move |lua, this| {
        entity_or_nil(lua, s.host(|host| host.parent(this.0))?)
    });

    let s = shared.clone();
    r.add_field_method_get("position", move |_, this| {
        Ok(vector(s.transform_of(this.0)?.translation))
    });
    let s = shared.clone();
    r.add_field_method_set("position", move |_, this, v: Vector| {
        set_field(&s, this.0, Often::Position, Vec3::new(v.x(), v.y(), v.z()))
    });
    let s = shared.clone();
    r.add_field_method_get("rotation", move |_, this| {
        Ok(to_degrees(s.transform_of(this.0)?.rotation))
    });
    let s = shared.clone();
    r.add_field_method_set("rotation", move |_, this, v: Vector| {
        set_field(&s, this.0, Often::Rotation, Vec3::new(v.x(), v.y(), v.z()))
    });
    let s = shared.clone();
    r.add_field_method_get("scale", move |_, this| {
        Ok(vector(s.transform_of(this.0)?.scale))
    });
    let s = shared.clone();
    r.add_field_method_set("scale", move |_, this, v: Vector| {
        set_field(&s, this.0, Often::Scale, Vec3::new(v.x(), v.y(), v.z()))
    });
    crate::nav::entity_fields(r, shared);
    crate::look::entity_fields(r, shared);
    crate::breaking::entity_fields(r, shared);
    crate::joints::entity_fields(r, shared);
    crate::limp::entity_fields(r, shared);
    crate::carry::entity_fields(r, shared);
    crate::sequence::entity_fields(r, shared);
    crate::paths::entity_fields(r, shared);
    crate::water::entity_fields(r, shared);
    crate::nav::entity_methods(r, shared);
    crate::look::entity_methods(r, shared);
    crate::breaking::entity_methods(r, shared);
    crate::joints::entity_methods(r, shared);
    crate::limp::entity_methods(r, shared);
    crate::carry::entity_methods(r, shared);
    crate::minds::entity_methods(r, shared);
    crate::aim::entity_methods(r, shared);
    crate::sequence::entity_methods(r, shared);
    crate::paths::entity_methods(r, shared);
    let s = shared.clone();
    r.add_field_method_get("forward", move |_, this| {
        let t = s.transform_of(this.0)?;
        Ok(vector(t.rotation.rotate_vec(-Vec3::Z)))
    });
    let s = shared.clone();
    r.add_field_method_get("velocity", move |_, this| {
        Ok(vector(
            s.host(|host| host.velocity(this.0))?.unwrap_or(Vec3::ZERO),
        ))
    });
    let s = shared.clone();
    r.add_field_method_set("velocity", move |_, this, v: Vector| {
        set_field(&s, this.0, Often::Velocity, Vec3::new(v.x(), v.y(), v.z()))
    });

    crate::forces::entity_methods(r, shared);

    let s = shared.clone();
    r.add_method("has_tag", move |_, this, tag: String| {
        s.host(|host| host.has_tag(this.0, &tag))
    });
    for (name, on) in [("add_tag", true), ("remove_tag", false)] {
        let s = shared.clone();
        r.add_method(name, move |_, this, tag: String| {
            // Guests can do that with what is only on their own computer.
            let own = s.phase.get() == Phase::Client && s.host(|host| host.is_local(this.0))?;
            if !own {
                s.need_step(&format!("entity:{name}"))?;
            }
            if !is_identifier(&tag) {
                return fail(format_args!(
                    "a tag has 1 to 64 letters, digits, `_`, `-` or `.`, and starts with a letter or `_`"
                ));
            }
            s.host(|host| host.set_tag(this.0, &tag, on))?
                .map_err(Error::runtime)
        });
    }
    let s = shared.clone();
    r.add_method("get", move |lua, this, key: String| {
        match s.host(|host| host.property(this.0, &key))? {
            Some(value) => to_lua(lua, &value),
            None => Ok(Value::Nil),
        }
    });
    let s = shared.clone();
    r.add_method("set", move |lua, this, (key, value): (String, Value)| {
        s.need_control("entity:set", this.0)?;
        let value = from_lua_or_nil(lua, &s, &value)?;
        set_property(&s, this.0, &key, value)
    });
    let s = shared.clone();
    r.add_method("send", move |lua, this, (name, data): (String, Value)| {
        send(lua, &s, "entity:send", Some(this.0), name, &data)
    });
    let s = shared.clone();
    r.add_method("call", move |lua, this, args: (String, Variadic<Value>)| {
        net::call(lua, &s, this.0, args)
    });
    let s = shared.clone();
    r.add_method("destroy", move |_, this, ()| {
        // What is only here may go at any time.
        let anytime = matches!(s.phase.get(), Phase::Client | Phase::Frame);
        if !anytime || !s.host(|host| host.is_local(this.0))? {
            s.need_step("entity:destroy")?;
        }
        // Its children stop acting at once as well.
        let gone = s.host(|host| match host.exists(this.0) {
            true => host.subtree(this.0),
            false if host.is_asleep(this.0) => vec![this.0],
            false => Vec::new(),
        })?;
        s.doomed.borrow_mut().extend(gone);
        Ok(())
    });
    let s = shared.clone();
    r.add_method("keep_loaded", move |_, this, keep: bool| {
        s.need_step("entity:keep_loaded")?;
        s.host(|host| host.keep_loaded(this.0, keep))?
            .map_err(Error::runtime)
    });
    let s = shared.clone();
    r.add_method("look_at", move |_, this, point: Vector| {
        let from = s.transform_of(this.0)?.translation;
        let q = look_rotation(vec3("the point", point)? - from)?;
        s.change_transform(this.0, "entity:look_at", |t| t.rotation = q)
    });
    let s = shared.clone();
    r.add_method(
        "play_animation",
        move |_, this, (clip, options): (String, Option<Table>)| {
            s.need_running("entity:play_animation")?;
            let options = Options::new(options, &["loop", "speed", "blend"])?;
            let request = AnimationRequest {
                clip: Some(clip),
                looping: options.flag("loop")?,
                speed: options.number("speed", 1.0)?,
                blend: options.number("blend", 0.2)?.max(0.0),
                everyone: s.is_for_everyone(),
            };
            if s.is_replay() {
                return Ok(());
            }
            s.host(|host| host.play_animation(this.0, request))?
                .map_err(Error::runtime)
        },
    );
    let s = shared.clone();
    r.add_method("stop_animation", move |_, this, blend: Option<f64>| {
        s.need_running("entity:stop_animation")?;
        let request = AnimationRequest {
            clip: None,
            looping: false,
            speed: 1.0,
            blend: finite("blend", blend.unwrap_or(0.2))?.max(0.0),
            everyone: s.is_for_everyone(),
        };
        if s.is_replay() {
            return Ok(());
        }
        s.host(|host| host.play_animation(this.0, request))?
            .map_err(Error::runtime)
    });
    let s = shared.clone();
    r.add_method(
        "animate",
        move |_, this, (name, value): (String, Option<Value>)| {
            let value = match value {
                None | Some(Value::Nil) => GraphValue::Trigger,
                Some(Value::Boolean(value)) => GraphValue::Switch(value),
                Some(Value::Integer(value)) => GraphValue::Number(value as f64),
                Some(Value::Number(value)) => GraphValue::Number(value),
                Some(other) => {
                    return Err(Error::runtime(format!(
                        "an animation graph takes numbers and booleans, not a {}",
                        other.type_name()
                    )));
                }
            };
            animate(&s, this.0, &name, value)
        },
    );
    let s = shared.clone();
    r.add_method(
        "set_shape",
        move |_, this, (name, weight): (String, Option<f64>)| {
            s.need_running("entity:set_shape")?;
            let weight = weight.map(|w| finite("weight", w)).transpose()?;
            if s.is_replay() {
                return Ok(());
            }
            let everyone = s.is_for_everyone();
            s.host(|host| host.set_shape(this.0, &name, weight, everyone))?
                .map_err(Error::runtime)
        },
    );
    let s = shared.clone();
    r.add_method("shapes", move |_, this, ()| {
        s.host(|host| host.shapes(this.0))?.map_err(Error::runtime)
    });
    let s = shared.clone();
    r.add_method("animation_state", move |_, this, machine: String| {
        s.host(|host| host.graph_state(this.0, &machine))?
            .map_err(Error::runtime)
    });
    let s = shared.clone();
    r.add_method(
        "warp",
        move |_, this, (name, place, facing): (String, Option<Vector>, Option<f64>)| {
            s.need_running("entity:warp")?;
            let place = place.map(|place| vec3("the place", place)).transpose()?;
            let facing = facing.map(|facing| finite("facing", facing)).transpose()?;
            if place.is_none() && facing.is_some() {
                return fail("entity:warp needs a place to face from");
            }
            if s.is_replay() {
                return Ok(());
            }
            let to = place.map(|place| WarpTo { place, facing });
            s.host(|host| host.warp(this.0, &name, to))?
                .map_err(Error::runtime)
        },
    );
    let s = shared.clone();
    r.add_method("animation_motion", move |_, this, ()| {
        let motion = s.host(|host| host.graph_motion(this.0))?;
        let GraphMotion { velocity, turn } = motion.ok_or_else(|| {
            Error::runtime("the entity has no animation graph, so nothing moves it")
        })?;
        Ok((vector(velocity), turn.to_degrees()))
    });

    let s = shared.clone();
    made.install(shared, move |_, this| {
        let name = s.host(|host| host.name(this.0))?;
        Ok(format!(
            "Entity({}, {})",
            this.0,
            name.as_deref().unwrap_or("gone")
        ))
    })
}

fn send(
    lua: &Lua,
    shared: &Shared,
    what: &str,
    target: Option<EntityId>,
    name: String,
    data: &Value,
) -> Result<()> {
    if shared.phase.get() != Phase::Client {
        shared.need_step(what)?;
    }
    let data = from_lua_or_nil(lua, shared, data)?;
    let event = Event {
        name,
        data,
        sender: Some(shared.entity.get()),
        everywhere: false,
    };
    shared.events.borrow_mut().push((target, event));
    Ok(())
}

// ---------------------------------------------------------------- libraries

/// Collects the functions of one library table.
pub(crate) struct Library<'a> {
    lua: &'a Lua,
    shared: &'a Rc<Shared>,
    table: Table,
}

impl<'a> Library<'a> {
    fn new(lua: &'a Lua, shared: &'a Rc<Shared>, name: &str) -> Result<Self> {
        let table = lua.create_table()?;
        lua.globals().raw_set(name, &table)?;
        Ok(Self { lua, shared, table })
    }

    pub fn add<A, R>(
        &self,
        name: &str,
        function: impl Fn(&Lua, &Rc<Shared>, A) -> Result<R> + 'static,
    ) -> Result<()>
    where
        A: mlua::FromLuaMulti,
        R: mlua::IntoLuaMulti,
    {
        let shared = self.shared.clone();
        let function = self
            .lua
            .create_function(move |lua, args: A| function(lua, &shared, args))?;
        self.table.raw_set(name, function)
    }

    /// One that scripts call all the time, see [`quick`].
    fn add_quick<A, R>(
        &self,
        name: &str,
        usual: ffi::lua_CFunction,
        function: impl Fn(&Lua, &Rc<Shared>, A) -> Result<R> + 'static,
    ) -> Result<()>
    where
        A: mlua::FromLuaMulti,
        R: mlua::IntoLuaMulti,
    {
        self.add(name, function)?;
        let whole = self.table.raw_get(name)?;
        let quick = quick::function(self.lua, self.shared, usual, whole)?;
        self.table.raw_set(name, quick)
    }
}

pub(crate) fn install(lua: &Lua, shared: &Rc<Shared>) -> Result<()> {
    register_entity(lua, shared)?;
    globals(lua, shared)?;
    let things = Library::new(lua, shared, "world")?;
    world(&things)?;
    crate::minds::world(&things)?;
    audio(&Library::new(lua, shared, "audio")?)?;
    effects(&Library::new(lua, shared, "effects")?)?;
    crate::decals::library(&Library::new(lua, shared, "decals")?)?;
    crate::plants::library(&Library::new(lua, shared, "plants")?)?;
    crate::water::library(&Library::new(lua, shared, "water")?)?;
    input(&Library::new(lua, shared, "input")?)?;
    ui(&Library::new(lua, shared, "ui")?)?;
    save(&Library::new(lua, shared, "save")?)?;
    crate::language::library(&Library::new(lua, shared, "text")?)?;
    game(&Library::new(lua, shared, "game")?)?;
    let together = Library::new(lua, shared, "net")?;
    net::library(&together)?;
    crate::meet::library(&together)?;
    let nav = Library::new(lua, shared, "nav")?;
    crate::nav::library(&nav)?;
    let tasks = Library::new(lua, shared, "task")?;
    task(&tasks)?;
    lua.load(include_str!("prelude.luau"))
        .set_name("=engine")
        .call::<()>((tasks.table, nav.table))
}

fn world(lib: &Library<'_>) -> Result<()> {
    lib.add_quick("time", quick::time, |_, s, ()| Ok(s.time.get()))?;
    lib.add_quick("find", quick::find, |lua, s, name: String| {
        entity_or_nil(lua, s.host(|host| host.find_by_name(&name))?)
    })?;
    lib.add("find_all", |lua, s, tag: String| {
        let found = s.host(|host| host.find_by_tag(&tag))?;
        s.charge(lua, u32::try_from(found.len()).unwrap_or(u32::MAX))?;
        let list = lua.create_table_with_capacity(found.len(), 0)?;
        for id in found {
            list.raw_push(entity(lua, id)?)?;
        }
        Ok(list)
    })?;
    lib.add(
        "spawn",
        |lua, s, (prefab, position, options): (String, Vector, Option<Table>)| {
            if s.phase.get() != Phase::Client {
                s.need_step("world.spawn")?;
            }
            s.charge(lua, 500)?;
            let options = Options::new(options, &["rotation", "scale", "properties", "lifetime"])?;
            let mut transform = Transform::IDENTITY;
            transform.translation = vec3("position", position)?;
            if let Some(rotation) = options.get("rotation")? {
                transform.rotation = from_degrees(vec3("rotation", rotation)?);
            }
            if let Some(scale) = options.get("scale")? {
                transform.scale = vec3("scale", scale)?;
            }
            let lifetime: Option<f64> = options.get("lifetime")?;
            if lifetime.is_some_and(|seconds| !(seconds.is_finite() && seconds > 0.0)) {
                return fail("option `lifetime` must be more than 0 seconds");
            }
            let properties = match options.get::<Value>("properties")? {
                None => BTreeMap::new(),
                Some(value) => match from_lua(lua, s, &value)? {
                    ScriptValue::Map(map) => map,
                    _ => return fail("option `properties` must be a table with text keys"),
                },
            };
            let spawned = s
                .host(|host| host.spawn(&prefab, transform, properties, s.is_for_everyone()))?
                .map_err(Error::runtime)?;
            s.spawned.borrow_mut().extend(spawned.scripts);
            if let Some(seconds) = lifetime {
                s.host(|host| host.set_lifetime(spawned.root, seconds as f32))?;
            }
            entity(lua, spawned.root)
        },
    )?;
    lib.add("broadcast", |lua, s, (name, data): (String, Value)| {
        send(lua, s, "world.broadcast", None, name, &data)
    })?;
    lib.add(
        "raycast",
        |lua,
         s,
         (origin, direction, distance, ignore): (Vector, Vector, f64, Option<EntityRef>)| {
            let ray = ray(lua, s, origin, direction, distance, ignore)?;
            raycast(lua, s, |host| host.raycast(ray))
        },
    )?;
    lib.add("ground_material", |lua, s, at: Vector| {
        let at = vec3("the place", at)?;
        let layer = s.host(|host| host.ground_material(at, None))?;
        layer.map(|layer| material(lua, &layer)).transpose()
    })?;
    lib.add(
        "load_around",
        |lua, s, (name, center, reach): (String, Value, Option<f64>)| {
            s.need_step("world.load_around")?;
            let at = match &center {
                Value::Nil => None,
                Value::Vector(at) => Some(LoadCenter::Place(vec3("the place", *at)?)),
                Value::UserData(_) => Some(LoadCenter::Entity(
                    EntityRef::from_lua(center.clone(), lua)?.0,
                )),
                other => {
                    return fail(format_args!(
                        "world.load_around needs an entity, a vector or nil, not a {}",
                        kind(other)
                    ));
                }
            };
            let reach = reach.map(|reach| finite("the reach", reach)).transpose()?;
            if reach.is_some_and(|reach| reach <= 0.0) {
                return fail("the reach must be more than zero");
            }
            let around = at.map(|at| LoadPoint { at, reach });
            let me = s.entity.get();
            s.host(|host| host.load_around(me, &name, around))?
                .map_err(Error::runtime)
        },
    )?;
    lib.add("is_loaded", |lua, s, (at, reach): (Vector, Option<f64>)| {
        s.charge(lua, 50)?;
        let at = vec3("the place", at)?;
        let reach = finite("the reach", reach.unwrap_or(0.0))?.max(0.0);
        s.host(|host| host.is_loaded(at, reach))
    })?;
    crate::breaking::world(lib)?;
    lib.add("preload", |lua, s, prefab: String| {
        s.need_running("world.preload")?;
        s.charge(lua, 50)?;
        s.host(|host| host.preload(&prefab))?
            .map_err(Error::runtime)
    })?;
    lib.add("layer", |_, s, name: String| {
        s.host(|host| host.layer(&name))?.map_err(Error::runtime)
    })?;
    lib.add("set_layer", |_, s, (name, on): (String, bool)| {
        s.need_step("world.set_layer")?;
        s.host(|host| host.set_layer(&name, on))?
            .map_err(Error::runtime)
    })?;
    crate::sight::world(lib)
}

/// Checks what a script wants to shoot at.
pub(crate) fn ray(
    lua: &Lua,
    shared: &Shared,
    origin: Vector,
    direction: Vector,
    distance: f64,
    ignore: Option<EntityRef>,
) -> Result<Ray> {
    shared.charge(lua, 50)?;
    Ok(Ray {
        origin: vec3("origin", origin)?,
        direction: vec3("direction", direction)?
            .try_normalize_scaled()
            .ok_or_else(|| Error::runtime("the direction must not be zero"))?,
        max_distance: finite("the distance", distance)?.max(0.0),
        ignore: ignore.map(|ignore| ignore.0),
    })
}

pub(crate) fn raycast(
    lua: &Lua,
    shared: &Shared,
    cast: impl FnOnce(&mut dyn GameHost) -> Option<RayHit>,
) -> Result<Option<Table>> {
    let Some(hit) = shared.host(cast)? else {
        return Ok(None);
    };
    let table = lua.create_table_with_capacity(0, 5)?;
    table.raw_set("entity", entity(lua, hit.entity)?)?;
    table.raw_set("point", vector(hit.point))?;
    table.raw_set("normal", vector(hit.normal))?;
    table.raw_set("distance", hit.distance)?;
    set_material(lua, shared, &table, hit.point, hit.entity)?;
    Ok(Some(table))
}

/// The table that tells a script of a touch. Where much falls and rolls these are by far the most
/// common tables that the engine makes, so it is filled in one go.
pub(crate) fn touch(lua: &Lua, point: Vec3, normal: Vec3, impulse: f32) -> Result<Table> {
    // SAFETY: The closure makes one table on a stack that was checked for it and for one value
    // more, and the names end with a zero. Nothing in it unwinds or needs dropping.
    unsafe {
        lua.exec_raw((), |state| {
            ffi::luaL_checkstack(state, 2, std::ptr::null());
            ffi::lua_createtable(state, 0, 4);
            for (name, v) in [(c"point", point), (c"normal", normal)] {
                ffi::lua_pushvector(state, v.x, v.y, v.z);
                ffi::lua_rawsetfield(state, -2, name.as_ptr());
            }
            ffi::lua_pushnumber(state, f64::from(impulse));
            ffi::lua_rawsetfield(state, -2, c"impulse".as_ptr());
        })
    }
}

/// Says in the table of a touch what the ground is like there, if it was the ground.
pub(crate) fn set_material(
    lua: &Lua,
    shared: &Shared,
    table: &Table,
    at: Vec3,
    of: EntityId,
) -> Result<()> {
    match shared.host(|host| host.ground_material(at, Some(of)))? {
        Some(layer) => table.raw_set("material", material(lua, &layer)?),
        None => Ok(()),
    }
}

fn material(lua: &Lua, layer: &GroundLayer) -> Result<Table> {
    let table = lua.create_table_with_capacity(0, 7)?;
    table.raw_set("name", layer.name.as_str())?;
    table.raw_set("friction", layer.friction)?;
    table.raw_set("bounce", layer.bounce)?;
    table.raw_set("grip", layer.tyre_grip())?;
    let names = [&layer.step, &layer.hit, &layer.dust];
    for (key, name) in ["step", "hit", "dust"].into_iter().zip(names) {
        if let Some(name) = name {
            table.raw_set(key, name.as_str())?;
        }
    }
    Ok(table)
}

fn parse_number_map(table: Option<Table>) -> Result<Vec<(String, f32)>> {
    let Some(table) = table else {
        return Ok(Vec::new());
    };
    let mut out = BTreeMap::new();
    for pair in table.pairs::<String, f64>() {
        let (key, value) = pair?;
        out.insert(key.clone(), finite(&key, value)?);
    }
    Ok(out.into_iter().collect())
}

fn parse_text_map(table: Option<Table>) -> Result<Vec<(String, String)>> {
    let Some(table) = table else {
        return Ok(Vec::new());
    };
    let mut out = BTreeMap::new();
    for pair in table.pairs::<String, String>() {
        let (key, value) = pair?;
        out.insert(key, value);
    }
    Ok(out.into_iter().collect())
}

fn parse_music_sync(
    sync: Option<String>,
    grid: Option<u32>,
    marker: Option<u32>,
) -> Result<Option<MusicSync>> {
    if let Some(id) = marker {
        return Ok(Some(MusicSync::Marker(id)));
    }
    let Some(word) = sync else {
        return Ok(grid.map(|div| MusicSync::Grid(div.max(1))));
    };
    match word.as_str() {
        "immediate" => Ok(Some(MusicSync::Immediate)),
        "beat" => Ok(Some(MusicSync::NextBeat)),
        "bar" => Ok(Some(MusicSync::NextBar)),
        "grid" => Ok(Some(MusicSync::Grid(grid.unwrap_or(4).max(1)))),
        "end" => Ok(Some(MusicSync::SegmentEnd)),
        other => fail(format_args!(
            "sync `{other}` is unknown; use immediate, beat, bar, grid or end"
        )),
    }
}

fn play_or_post(s: &Shared, sound: String, options: Option<Table>, what: &str) -> Result<f64> {
    s.need_running(what)?;
    let options = Options::new(
        options,
        &["at", "on", "volume", "pitch", "loop", "params", "state"],
    )?;
    let on = options.get::<EntityRef>("on")?.map(|on| on.0);
    let request = SoundRequest {
        sound,
        at: options.get("at")?.map(|at| vec3("at", at)).transpose()?,
        on,
        volume: options.number("volume", 1.0)?.max(0.0),
        pitch: options.number("pitch", 1.0)?.max(0.01),
        looping: options.flag("loop")?,
        start: 0.0,
        params: parse_number_map(options.get("params")?)?,
        states: parse_text_map(options.get("state")?)?,
        seed: s.rng.borrow_mut().next_u64(),
        everyone: s.is_for_everyone(),
    };
    if s.is_replay() {
        return Ok(0.0);
    }
    let handle = s
        .host(|host| host.play_sound(request))?
        .map_err(Error::runtime)?;
    Ok(handle as f64)
}

fn audio(lib: &Library<'_>) -> Result<()> {
    lib.add("play", |_, s, (sound, options): (String, Option<Table>)| {
        play_or_post(s, sound, options, "audio.play")
    })?;
    lib.add("post", |_, s, (event, options): (String, Option<Table>)| {
        play_or_post(s, event, options, "audio.post")
    })?;
    lib.add("stop", |_, s, (handle, fade): (f64, Option<f64>)| {
        let fade = fade
            .map(|v| finite("fade", v))
            .transpose()?
            .map(|v| v.max(0.0));
        if s.is_replay() {
            return Ok(());
        }
        s.host(|host| host.stop_sound(handle as u64, fade))
    })?;
    lib.add(
        "set_param",
        |_, s, (name, value, handle): (String, f64, Option<f64>)| {
            s.need_running("audio.set_param")?;
            let value = finite("value", value)?;
            if s.is_replay() {
                return Ok(());
            }
            let handle = handle.map(|h| h as u64);
            let everyone = s.is_for_everyone();
            s.host(|host| host.set_sound_param(&name, value, handle, everyone))?
                .map_err(Error::runtime)
        },
    )?;
    lib.add(
        "set_state",
        |_, s, (name, value, handle): (String, String, Option<f64>)| {
            s.need_running("audio.set_state")?;
            if s.is_replay() {
                return Ok(());
            }
            let handle = handle.map(|h| h as u64);
            let everyone = s.is_for_everyone();
            s.host(|host| host.set_sound_state(&name, &value, handle, everyone))?
                .map_err(Error::runtime)
        },
    )?;
    lib.add("music", |_, s, (name, options): (String, Option<Table>)| {
        s.need_running("audio.music")?;
        let options = Options::new(
            options,
            &["fade", "sync", "grid", "marker", "stinger", "everyone"],
        )?;
        let fade = options
            .get::<f64>("fade")?
            .map(|v| finite("fade", v))
            .transpose()?
            .map(|v| v.max(0.0));
        let grid = options.get::<u32>("grid")?;
        let marker = options.get::<u32>("marker")?;
        let sync = parse_music_sync(options.get("sync")?, grid, marker)?;
        let stinger = options.get::<String>("stinger")?;
        let everyone = options.flag("everyone")? && s.is_for_everyone();
        if s.is_replay() {
            return Ok(());
        }
        let request = MusicRequest {
            name,
            fade,
            sync,
            stinger,
            everyone,
        };
        s.host(|host| host.play_music(request))?
            .map_err(Error::runtime)
    })?;
    lib.add(
        "stop_music",
        |_, s, (fade, everyone): (Option<f64>, Option<bool>)| {
            s.need_running("audio.stop_music")?;
            let fade = fade
                .map(|v| finite("fade", v))
                .transpose()?
                .map(|v| v.max(0.0));
            let everyone = everyone.unwrap_or(false) && s.is_for_everyone();
            if s.is_replay() {
                return Ok(());
            }
            s.host(|host| host.stop_music(fade, everyone))?
                .map_err(Error::runtime)
        },
    )?;
    lib.add(
        "stinger",
        |_, s, (sound, options): (String, Option<Table>)| {
            s.need_running("audio.stinger")?;
            let options = Options::new(options, &["sync", "grid", "volume", "everyone"])?;
            let grid = options.get::<u32>("grid")?;
            let sync =
                parse_music_sync(options.get("sync")?, grid, None)?.unwrap_or(MusicSync::NextBeat);
            let volume = options.number("volume", 1.0)?.max(0.0);
            let everyone = options.flag("everyone")? && s.is_for_everyone();
            if s.is_replay() {
                return Ok(());
            }
            let request = StingerRequest {
                sound,
                sync,
                volume,
                everyone,
            };
            s.host(|host| host.play_stinger(request))?
                .map_err(Error::runtime)
        },
    )?;
    lib.add(
        "bus",
        |_, s, (name, volume, fade): (String, f64, Option<f64>)| {
            s.need_running("audio.bus")?;
            let volume = finite("volume", volume)?.max(0.0);
            let fade = fade
                .map(|v| finite("fade", v))
                .transpose()?
                .map(|v| v.max(0.0));
            if s.is_replay() {
                return Ok(());
            }
            s.host(|host| host.set_bus_volume(&name, volume, fade))?
                .map_err(Error::runtime)
        },
    )?;
    lib.add("snapshot", |_, s, (name, fade): (String, Option<f64>)| {
        s.need_running("audio.snapshot")?;
        let fade = fade
            .map(|v| finite("fade", v))
            .transpose()?
            .map(|v| v.max(0.0));
        if s.is_replay() {
            return Ok(());
        }
        s.host(|host| host.apply_snapshot(&name, fade))?
            .map_err(Error::runtime)
    })
}

/// The shortest turn that points up along `direction`.
fn up_along(direction: Vec3) -> Result<Quat> {
    let to = direction
        .try_normalize_scaled()
        .ok_or_else(|| Error::runtime("the direction must not be zero"))?;
    if to.y < -0.999_999 {
        return Ok(Quat::from_axis_angle(Vec3::X, std::f32::consts::PI));
    }
    let across = Vec3::Y.cross(to);
    Ok(Quat::new(1.0 + to.y, across.x, across.y, across.z).normalize())
}

fn effects(lib: &Library<'_>) -> Result<()> {
    lib.add(
        "play",
        |lua, s, (effect, options): (String, Option<Table>)| {
            s.need_running("effects.play")?;
            // A burst of particles costs more than a call.
            s.charge(lua, 20)?;
            let options = Options::new(
                options,
                &[
                    "at",
                    "on",
                    "direction",
                    "amount",
                    "size",
                    "speed",
                    "tint",
                    "opacity",
                ],
            )?;
            let entity = options.get::<EntityRef>("on")?;
            let tint = match options.get("tint")? {
                Some(tint) => vec3("tint", tint)?.max(Vec3::ZERO),
                None => Vec3::ONE,
            };
            let opacity = options.number("opacity", 1.0)?.clamp(0.0, 1.0);
            let request = EffectRequest {
                effect,
                entity: entity.map(|entity| entity.0),
                at: match options.get("at")? {
                    Some(at) => vec3("at", at)?,
                    None if entity.is_some() => Vec3::ZERO,
                    None => return fail("say where with `at` or on which entity with `on`"),
                },
                rotation: match options.get("direction")? {
                    Some(direction) => up_along(vec3("direction", direction)?)?,
                    None => Quat::IDENTITY,
                },
                amount: options.number("amount", 1.0)?.max(0.0),
                size: options.number("size", 1.0)?.max(0.0),
                speed: options.number("speed", 1.0)?.max(0.0),
                tint: [tint.x, tint.y, tint.z, opacity],
                everyone: s.is_for_everyone(),
            };
            if s.is_replay() {
                return Ok(0.0);
            }
            let handle = s
                .host(|host| host.play_effect(request))?
                .map_err(Error::runtime)?;
            Ok(handle as f64)
        },
    )?;
    lib.add("stop", |_, s, handle: f64| {
        s.host(|host| host.stop_effect(handle as u64))
    })?;
    crate::look::effects(lib)
}

fn input(lib: &Library<'_>) -> Result<()> {
    // Half way counts as pressed, so that analogue triggers work as buttons.
    fn down(value: f32) -> bool {
        value.abs() >= 0.5
    }
    fn both(s: &Shared, action: &str) -> Result<(f32, f32)> {
        s.host(|host| Ok((host.action(action)?, host.previous_action(action)?)))?
            .map_err(|e: String| Error::runtime(e))
    }
    lib.add("value", |_, s, action: String| Ok(both(s, &action)?.0))?;
    lib.add("down", |_, s, action: String| Ok(down(both(s, &action)?.0)))?;
    lib.add("pressed", |_, s, action: String| {
        let (now, before) = both(s, &action)?;
        Ok(down(now) && !down(before))
    })?;
    lib.add("released", |_, s, action: String| {
        let (now, before) = both(s, &action)?;
        Ok(!down(now) && down(before))
    })?;
    lib.add("hold_mouse", |_, s, held: bool| {
        s.need_running("input.hold_mouse")?;
        if s.is_replay() {
            return Ok(());
        }
        s.host(|host| host.hold_mouse(held))
    })?;
    crate::sight::input(lib)
}

fn ui(lib: &Library<'_>) -> Result<()> {
    lib.add(
        "text",
        |_, s, (id, text, options): (String, String, Option<Table>)| {
            s.need_running("ui.text")?;
            if s.is_replay() {
                return Ok(());
            }
            let options = Options::new(options, &["x", "y", "size", "color", "opacity"])?;
            let color = match options.get("color")? {
                Some(color) => vec3("color", color)?,
                None => Vec3::ONE,
            };
            let text = ScreenText {
                text,
                x: options.number("x", 0.02)?,
                y: options.number("y", 0.02)?,
                size: options.number("size", 0.04)?,
                color: [color.x, color.y, color.z, options.number("opacity", 1.0)?],
            };
            s.host(|host| host.show_text(&id, text))
        },
    )?;
    lib.add("clear", |_, s, id: Option<String>| {
        s.need_running("ui.clear")?;
        s.host(|host| host.clear_text(id.as_deref()))
    })?;
    lib.add(
        "menu",
        |_, s, (id, title, items): (String, String, Vec<String>)| {
            s.need_running("ui.menu")?;
            if items.is_empty() {
                return fail("a menu needs at least one item");
            }
            s.host(|host| host.show_menu(&id, Menu { title, items }))
        },
    )?;
    lib.add("close_menu", |_, s, id: String| {
        s.need_running("ui.close_menu")?;
        s.host(|host| host.close_menu(&id))
    })?;
    interface::library(lib)
}

fn save(lib: &Library<'_>) -> Result<()> {
    lib.add("set", |lua, s, (key, value): (String, Value)| {
        if s.phase.get() != Phase::Client {
            s.need_step("save.set")?;
        }
        let value = from_lua_or_nil(lua, s, &value)?;
        s.host(|host| host.save_value(&key, value))?
            .map_err(Error::runtime)
    })?;
    lib.add("get", |lua, s, (key, default): (String, Value)| {
        match s.host(|host| host.load_value(&key))? {
            Some(value) => to_lua(lua, &value),
            None => Ok(default),
        }
    })
}

fn game(lib: &Library<'_>) -> Result<()> {
    fn request(s: &Shared, what: &str, request: LevelRequest) -> Result<()> {
        s.need_step(what)?;
        s.host(|host| host.level_request(request))?
            .map_err(Error::runtime)
    }
    lib.add("win", |_, s, message: Option<String>| {
        request(
            s,
            "game.win",
            LevelRequest::Win(message.unwrap_or_default()),
        )
    })?;
    lib.add("lose", |_, s, message: Option<String>| {
        request(
            s,
            "game.lose",
            LevelRequest::Lose(message.unwrap_or_default()),
        )
    })?;
    lib.add("load_level", |_, s, name: String| {
        request(s, "game.load_level", LevelRequest::Load(name))
    })?;
    lib.add("restart", |_, s, ()| {
        request(s, "game.restart", LevelRequest::Restart)
    })?;
    lib.add("set_quality", |_, s, level: String| {
        s.need_running("game.set_quality")?;
        if s.is_replay() {
            return Ok(());
        }
        s.host(|host| host.set_quality(&level))?
            .map_err(Error::runtime)
    })?;
    lib.add("set_smoothing", |_, s, way: Option<String>| {
        s.need_running("game.set_smoothing")?;
        if s.is_replay() {
            return Ok(());
        }
        s.host(|host| host.set_smoothing(way.as_deref()))?
            .map_err(Error::runtime)
    })?;
    lib.add("set_blur", |_, s, (what, on): (String, Option<bool>)| {
        s.need_running("game.set_blur")?;
        if s.is_replay() {
            return Ok(());
        }
        s.host(|host| host.set_blur(&what, on))?
            .map_err(Error::runtime)
    })?;
    lib.add("set_gpu_time", |_, s, ms: Option<f64>| {
        s.need_running("game.set_gpu_time")?;
        if s.is_replay() {
            return Ok(());
        }
        s.host(|host| host.set_gpu_time(ms))?
            .map_err(Error::runtime)
    })?;
    crate::clock::library(lib)
}

fn task(lib: &Library<'_>) -> Result<()> {
    fn need_task(s: &Shared, what: &str) -> Result<()> {
        match s.phase.get() {
            Phase::Client => Ok(()),
            Phase::Control => fail(format_args!(
                "`{what}` does not work in `control`, which may run a step again"
            )),
            _ => s.need_step(what),
        }
    }

    lib.add(
        "spawn",
        |lua, s, (function, args): (Function, Variadic<Value>)| {
            need_task(s, "task.spawn")?;
            let id = s.timers.borrow_mut().new_id();
            s.run_task(id, lua.create_thread(function)?, args.into())?;
            Ok(id as f64)
        },
    )?;
    fn later(s: &Shared, seconds: f64, action: Action) -> Result<f64> {
        if seconds.is_nan() {
            return fail("the delay is not a number");
        }
        let mut timers = s.timers.borrow_mut();
        let id = timers.new_id();
        let timer = Timer {
            id,
            entity: s.entity.get(),
            phase: s.phase.get(),
            action,
        };
        timers.add(s.time.get() + seconds.max(0.0), timer);
        Ok(id as f64)
    }
    lib.add(
        "delay",
        |_, s, (seconds, function, args): (f64, Function, Variadic<Value>)| {
            need_task(s, "task.delay")?;
            later(s, seconds, Action::Call(function, args.into()))
        },
    )?;
    lib.add("every", |_, s, (seconds, function): (f64, Function)| {
        need_task(s, "task.every")?;
        let seconds = seconds.max(MIN_INTERVAL);
        later(s, seconds, Action::Repeat(function, seconds))
    })?;
    lib.add("cancel", |_, s, id: f64| {
        Ok(s.timers.borrow_mut().cancel(id as u64, s.entity.get()))
    })
}

fn globals(lua: &Lua, shared: &Rc<Shared>) -> Result<()> {
    let globals = lua.globals();
    let text = |values: Variadic<Value>| -> Result<String> {
        let all: Vec<_> = values.iter().map(show).collect::<Result<_>>()?;
        Ok(all.join(" "))
    };
    for (name, level) in [("print", LogLevel::Info), ("warn", LogLevel::Warning)] {
        let s = shared.clone();
        let log = lua.create_function(move |_, values: Variadic<Value>| {
            if s.is_replay() {
                return Ok(());
            }
            let line = format!(
                "{} #{}: {}",
                s.script.borrow(),
                s.entity.get(),
                crate::language::finished(&s, text(values)?)?
            );
            s.host(|host| host.log(level, &line))
        })?;
        globals.raw_set(name, log)?;
    }
    basics(lua, shared)?;

    let s = shared.clone();
    let parameters = lua.create_function(move |lua, defaults: Table| {
        only_while_loading(&s, "parameters")?;
        let declared = declared(lua, &s, "parameters", &defaults)?;
        let mut loading = s.loading.borrow_mut();
        if loading.declared.is_some() {
            return fail("parameters can be called only once");
        }
        let table = lua.create_table_with_capacity(0, declared.len())?;
        for (key, default) in &declared {
            let value = match loading.params.get(key) {
                Some(value) if value.type_name() == default.type_name() => value,
                Some(value) => {
                    return fail(format_args!(
                        "parameter `{key}` must be a {}, but the level sets a {}",
                        default.type_name(),
                        value.type_name()
                    ));
                }
                None => default,
            };
            table.raw_set(key.as_str(), to_lua(lua, value)?)?;
        }
        table.set_readonly(true);
        loading.declared = Some(declared);
        Ok(table)
    })?;
    globals.raw_set("parameters", parameters)?;

    let s = shared.clone();
    let persist = lua.create_function(move |lua, defaults: Table| {
        only_while_loading(&s, "persist")?;
        let declared = declared(lua, &s, "persist", &defaults)?;
        let mut loading = s.loading.borrow_mut();
        if loading.persisted.is_some() {
            return fail("persist can be called only once");
        }
        if let Some(kept) = loading.kept.take() {
            for (key, value) in &kept {
                let same = declared
                    .get(key)
                    .is_some_and(|default| default.type_name() == value.type_name());
                if same {
                    defaults.raw_set(key.as_str(), to_lua(lua, value)?)?;
                } else {
                    loading.dropped.push(key.clone());
                }
            }
        }
        loading.persisted = Some(defaults.clone());
        Ok(defaults)
    })?;
    globals.raw_set("persist", persist)?;

    let s = shared.clone();
    let replicate = lua.create_function(move |_, keys: Table| {
        only_while_loading(&s, "replicate")?;
        net::replicate(&s, &keys)
    })?;
    globals.raw_set("replicate", replicate)?;
    let s = shared.clone();
    let calls = lua.create_function(move |_, table: Table| {
        only_while_loading(&s, "calls")?;
        net::calls(&s, &table)
    })?;
    globals.raw_set("calls", calls)
}

/// Parts of Luau that would differ from run to run.
pub(crate) fn basics(lua: &Lua, shared: &Rc<Shared>) -> Result<()> {
    let globals = lua.globals();
    globals.raw_set(
        "tostring",
        lua.create_function(|_, value: Value| show(&value))?,
    )?;
    // Random numbers come from the engine, one stream per entity, so that replays repeat them.
    let math: Table = globals.raw_get("math")?;
    math.raw_set("randomseed", Value::Nil)?;
    let s = shared.clone();
    let random = lua.create_function(move |_, args: MultiValue| {
        let mut bounds = [0_i64; 2];
        for (slot, value) in bounds.iter_mut().zip(args.iter()) {
            *slot = match value {
                Value::Integer(v) => *v,
                Value::Number(v) if v.fract() == 0.0 && v.abs() < 9e15 => *v as i64,
                _ => return fail("math.random needs whole numbers"),
            };
        }
        let bounds = match args.len() {
            0 => None,
            1 => Some((1, bounds[0])),
            2 => Some((bounds[0], bounds[1])),
            _ => return fail("math.random takes at most two numbers"),
        };
        if let Some((low, high)) = bounds
            && low > high
        {
            return fail(format_args!("math.random: {low} to {high} is empty"));
        }
        Ok(quick::draw(&mut s.rng.borrow_mut(), bounds))
    })?;
    math.raw_set(
        "random",
        quick::function(lua, shared, quick::random, random)?,
    )
}

pub(crate) fn animate(
    shared: &Shared,
    entity: EntityId,
    name: &str,
    value: GraphValue,
) -> Result<()> {
    shared.need_running("entity:animate")?;
    if shared.is_replay() {
        return Ok(());
    }
    let everyone = shared.is_for_everyone();
    let set = shared.host(|host| host.set_graph_value(entity, name, value, everyone))?;
    set.map_err(Error::runtime)
}

fn only_while_loading(shared: &Shared, what: &str) -> Result<()> {
    if shared.phase.get() == Phase::Load {
        return Ok(());
    }
    fail(format_args!(
        "`{what}` belongs at the top of the script, outside every function"
    ))
}

fn declared(
    lua: &Lua,
    shared: &Shared,
    what: &str,
    defaults: &Table,
) -> Result<BTreeMap<String, ScriptValue>> {
    match from_lua(lua, shared, &Value::Table(defaults.clone()))? {
        ScriptValue::Map(map) => Ok(map),
        _ => fail(format_args!("{what} needs a table with text keys")),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::rc::Rc;

    use mlua::{Function, Lua, Variadic, ffi};

    use super::{Table, Value, entity, register_entity};
    use crate::shared::Shared;
    use crate::{ScriptLimits, TYPE_DEFINITIONS};

    /// The names in the tables that a function of the metatable of entities looks in. Asking an
    /// entity itself only tells whether it has a name that is known already.
    fn names(lua: &Lua, find: Function) -> BTreeSet<String> {
        // SAFETY: the closure only pushes what the function at place 1 holds, one value for each
        // name that is not null, onto a stack that was checked for them. Nothing in it unwinds or
        // needs dropping.
        let held: Variadic<Value> = unsafe {
            lua.exec_raw(find, |state| {
                ffi::luaL_checkstack(state, 260, std::ptr::null());
                // A function holds 255 values at most.
                for n in 1..=255 {
                    if ffi::lua_getupvalue(state, 1, n).is_null() {
                        break;
                    }
                }
                ffi::lua_remove(state, 1);
            })
        }
        .unwrap();
        let tables = held.iter().filter_map(Value::as_table);
        tables
            .flat_map(Table::pairs::<String, Value>)
            .map(|pair| pair.unwrap().0)
            .collect()
    }

    #[test]
    fn everything_that_entities_have_is_declared() {
        let lua = Lua::new();
        let shared = Rc::new(Shared::new(ScriptLimits::default()));
        register_entity(&lua, &shared).unwrap();
        let held = entity(&lua, 1).unwrap();
        // SAFETY: an entity has a metatable, which takes its place on the stack.
        let meta: Table = unsafe {
            lua.exec_raw(held, |state| {
                ffi::lua_getmetatable(state, 1);
                ffi::lua_remove(state, 1);
            })
        }
        .unwrap();
        let read = names(&lua, meta.raw_get("__index").unwrap());
        let written = names(&lua, meta.raw_get("__newindex").unwrap());
        // One field, one method and one that can be set, so the lists are what they should be.
        assert!(
            read.contains("valid") && read.contains("walk_to"),
            "{read:?}"
        );
        assert!(written.contains("velocity"), "{written:?}");

        let mut lines = TYPE_DEFINITIONS.lines();
        assert!(lines.any(|line| line == "declare extern type Entity with"));
        let declared: BTreeSet<String> = lines
            .take_while(|line| *line != "end")
            .filter_map(|line| line.strip_prefix('\t'))
            .filter_map(|line| {
                let line = line.strip_prefix("function ").unwrap_or(line);
                let end = line.find(|c: char| c != '_' && !c.is_ascii_alphanumeric())?;
                (end > 0).then(|| line[..end].to_owned())
            })
            .collect();
        assert_eq!(read, declared);
        assert_eq!(written.difference(&declared).count(), 0, "{written:?}");
    }
}
