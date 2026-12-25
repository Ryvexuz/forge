//! What scripts say about playing together: values that others see, and calls between computers.
//!
//! The runtime checks every call that comes from outside against what the script declared. How it
//! travels is up to the host.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use mlua::{AnyUserData, Error, Function, Lua, Table, Value, Variadic, Vector};

use crate::api::{Library, Options, entity, entity_id, fail, from_lua_or_nil, ray, raycast};
use crate::host::EntityId;
use crate::shared::{Phase, Shared};
use crate::value::ScriptValue;

/// A person in the game. Numbers start at 1 and are not used twice.
pub type PlayerId = u32;

/// What this computer does in the game. One that plays alone, or that hosts with a window, does
/// both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Side {
    /// It decides what happens.
    pub server: bool,
    /// Somebody plays here.
    pub shows: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayerInfo {
    pub name: String,
    /// False for somebody whose connection broke and who may come back.
    pub connected: bool,
    /// Seconds to the player and back.
    pub ping: f64,
}

/// Who gets a replicated value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Audience {
    All,
    Owner,
}

/// Which players an entity is sent to, and how urgently.
#[derive(Clone, Debug, PartialEq)]
pub struct NetRules {
    /// Metres. `None` leaves it to the game's settings, infinity is everywhere.
    pub distance: Option<f32>,
    /// 2 is sent twice as often as 1 if there is not enough room for all.
    pub priority: f32,
    /// `None` is everybody. The owner always sees it.
    pub visible_to: Option<BTreeSet<PlayerId>>,
}

impl Default for NetRules {
    fn default() -> Self {
        Self {
            distance: None,
            priority: 1.0,
            visible_to: None,
        }
    }
}

/// A call to the script of an entity.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub entity: EntityId,
    pub name: String,
    pub args: Vec<Option<ScriptValue>>,
    /// Who calls the server. `None` for calls from the server.
    pub from: Option<PlayerId>,
    /// How many steps ago it was meant to run, because it took too long to get here.
    pub late: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallTarget {
    Server,
    Player(PlayerId),
    /// Every player that has the entity.
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum To {
    Server,
    Owner,
    Player,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Kind {
    /// As [`ScriptValue::type_name`] has it.
    name: &'static str,
    optional: bool,
}

pub(crate) struct CallSpec {
    pub to: To,
    args: Vec<Kind>,
    anyone: bool,
    per_second: f64,
    max_bytes: usize,
    reliable: bool,
    pub run: Function,
}

/// What a script declared with `replicate` and `calls`.
#[derive(Default)]
pub(crate) struct NetDeclaration {
    pub replicated: Option<BTreeMap<String, Audience>>,
    pub calls: Option<BTreeMap<String, Rc<CallSpec>>>,
}

/// Calls that a player may still make at once.
pub(crate) struct Allowance {
    left: f64,
    at: f64,
}

const MAX_CALL_ARGS: usize = 16;
const MAX_CALL_BYTES: usize = 32 * 1024;

/// `replicate({ health = "all", ammo = "owner" })`
pub(crate) fn replicate(shared: &Shared, keys: &Table) -> mlua::Result<()> {
    let mut found = BTreeMap::new();
    for pair in keys.pairs::<String, String>() {
        let (key, audience) = pair.map_err(|_| {
            Error::runtime("replicate needs a table such as { health = \"all\", ammo = \"owner\" }")
        })?;
        let audience = match audience.as_str() {
            "all" => Audience::All,
            "owner" => Audience::Owner,
            other => {
                return fail(format_args!(
                    "`{key}` can be sent to \"all\" or \"owner\", not to \"{other}\""
                ));
            }
        };
        found.insert(key, audience);
    }
    let mut loading = shared.loading.borrow_mut();
    if loading.net.replicated.replace(found).is_some() {
        return fail("replicate can be called only once");
    }
    Ok(())
}

/// `calls({ open = { to = "server", args = { "number" }, run = function(from, code) end } })`
pub(crate) fn calls(shared: &Shared, table: &Table) -> mlua::Result<()> {
    let mut found = BTreeMap::new();
    for pair in table.pairs::<String, Table>() {
        let (name, call) =
            pair.map_err(|_| Error::runtime("calls needs a table with a table for each call"))?;
        let spec = call_spec(call).map_err(|e| Error::runtime(format!("call `{name}`: {e}")))?;
        found.insert(name, Rc::new(spec));
    }
    let mut loading = shared.loading.borrow_mut();
    if loading.net.calls.replace(found).is_some() {
        return fail("calls can be called only once");
    }
    Ok(())
}

fn call_spec(table: Table) -> mlua::Result<CallSpec> {
    let known = [
        "to",
        "args",
        "from",
        "per_second",
        "max_bytes",
        "reliable",
        "run",
    ];
    let options = Options::new(Some(table), &known)?;
    let to = match options.get::<String>("to")?.as_deref() {
        Some("server") => To::Server,
        Some("owner") => To::Owner,
        Some("player") => To::Player,
        Some("all") => To::All,
        _ => return fail("`to` must be \"server\", \"owner\", \"player\" or \"all\""),
    };
    let names: Vec<String> = options.get("args")?.unwrap_or_default();
    if names.len() > MAX_CALL_ARGS {
        return fail(format_args!(
            "it can have at most {MAX_CALL_ARGS} arguments"
        ));
    }
    let args = names.iter().map(|name| argument(name));
    let anyone = match options.get::<String>("from")?.as_deref() {
        None | Some("owner") => false,
        Some("anyone") => true,
        Some(_) => return fail("`from` must be \"owner\" or \"anyone\""),
    };
    let run = options
        .get("run")?
        .ok_or_else(|| Error::runtime("it needs a function `run`"))?;
    Ok(CallSpec {
        to,
        args: args.collect::<mlua::Result<_>>()?,
        anyone,
        per_second: f64::from(options.number("per_second", 20.0)?.clamp(0.1, 60.0)),
        max_bytes: (options.number("max_bytes", 1024.0)?.max(0.0) as usize).min(MAX_CALL_BYTES),
        reliable: options.get("reliable")?.unwrap_or(true),
        run,
    })
}

fn argument(name: &str) -> mlua::Result<Kind> {
    let (plain, optional) = match name.strip_suffix('?') {
        Some(plain) => (plain, true),
        None => (name, false),
    };
    let name = match plain {
        "number" => "number",
        "string" => "string",
        "boolean" => "boolean",
        "vector" => "vector",
        "entity" => "Entity",
        "table" => "table",
        other => {
            return fail(format_args!(
                "an argument is number, string, boolean, vector, entity or table, with ? if it can be nil, not `{other}`"
            ));
        }
    };
    Ok(Kind { name, optional })
}

/// Whether every number in it is an ordinary one. Others spread through a game like a disease.
fn is_finite(value: &ScriptValue) -> bool {
    match value {
        ScriptValue::Number(v) => v.is_finite(),
        ScriptValue::Vec3(v) => v.iter().all(|x| x.is_finite()),
        ScriptValue::List(items) => items.iter().all(is_finite),
        ScriptValue::Map(map) => map.values().all(is_finite),
        ScriptValue::Bool(_) | ScriptValue::Text(_) | ScriptValue::Entity(_) => true,
    }
}

impl CallSpec {
    fn check(&self, args: &[Option<ScriptValue>]) -> Result<(), String> {
        if args.len() > self.args.len() {
            return Err(format!("takes {} arguments", self.args.len()));
        }
        for (index, kind) in self.args.iter().enumerate() {
            let number = index + 1;
            match args.get(index).and_then(Option::as_ref) {
                None if kind.optional => {}
                None => return Err(format!("needs a {} as argument {number}", kind.name)),
                Some(value) if value.type_name() != kind.name => {
                    let got = value.type_name();
                    return Err(format!(
                        "needs a {} as argument {number}, not a {got}",
                        kind.name
                    ));
                }
                Some(value) if !is_finite(value) => {
                    return Err(format!("needs finite numbers in argument {number}"));
                }
                Some(_) => {}
            }
        }
        Ok(())
    }
}

impl Shared {
    fn call_of(&self, entity: EntityId, name: &str) -> Option<Rc<CallSpec>> {
        let nets = self.nets.borrow();
        nets.get(&entity)?.calls.as_ref()?.get(name).cloned()
    }

    /// Whether a call that came over the network may run. `bytes` is how long it was.
    pub fn check_call(
        &self,
        call: &Call,
        bytes: usize,
        owner: Option<PlayerId>,
    ) -> Result<(), String> {
        let what = || format!("call `{}` of entity {}", call.name, call.entity);
        let spec = self
            .call_of(call.entity, &call.name)
            .ok_or_else(|| format!("there is no {}", what()))?;
        if (spec.to == To::Server) != call.from.is_some() {
            return Err(format!("{} goes the other way", what()));
        }
        if bytes > spec.max_bytes {
            return Err(format!(
                "{} is longer than {} bytes",
                what(),
                spec.max_bytes
            ));
        }
        spec.check(&call.args)
            .map_err(|error| format!("{} {error}", what()))?;
        let Some(from) = call.from else {
            return Ok(());
        };
        if !spec.anyone && owner != Some(from) {
            return Err(format!("{} is for its owner only", what()));
        }
        let now = self.time.get();
        let mut allowances = self.allowances.borrow_mut();
        let allowance = allowances
            .entry((call.entity, from, call.name.clone()))
            .or_insert(Allowance {
                left: spec.per_second,
                at: now,
            });
        // A second's worth may come at once, because networks hold packets back.
        let passed = (now - allowance.at).max(0.0) * spec.per_second;
        allowance.left = (allowance.left + passed).min(spec.per_second.max(1.0));
        allowance.at = now;
        if allowance.left < 1.0 {
            let most = spec.per_second;
            return Err(format!("{} came more than {most} times a second", what()));
        }
        allowance.left -= 1.0;
        Ok(())
    }

    pub fn run_of(&self, call: &Call) -> Option<Rc<CallSpec>> {
        self.call_of(call.entity, &call.name)
    }

    /// `entity:call(name, ...)`
    fn start_call(
        &self,
        lua: &Lua,
        id: EntityId,
        name: String,
        args: &[Value],
    ) -> mlua::Result<()> {
        self.need_running("entity:call")?;
        self.charge(lua, 20)?;
        let Some(spec) = self.call_of(id, &name) else {
            return fail(format_args!(
                "entity {id} has no call `{name}`; its script declares them with `calls`"
            ));
        };
        let side = self.side.get();
        let mut args = args;
        let mut from = None;
        let target = if spec.to == To::Server {
            if self.phase.get() == Phase::Control {
                return fail("`control` runs on the server as well, so it need not call it");
            }
            let me = self.host(|host| host.local_player())?;
            from = Some(me.ok_or_else(|| {
                Error::runtime(format!("`{name}` is for players, and none plays here"))
            })?);
            if !spec.anyone && self.host(|host| host.owner(id))? != from {
                return fail(format_args!(
                    "only the owner of entity {id} can call `{name}`"
                ));
            }
            CallTarget::Server
        } else {
            if !side.server {
                return fail(format_args!("only the server can call `{name}`"));
            }
            if self.is_replay() {
                return Ok(());
            }
            match spec.to {
                To::All => CallTarget::All,
                To::Owner => match self.host(|host| host.owner(id))? {
                    Some(owner) => CallTarget::Player(owner),
                    None => {
                        return fail(format_args!("entity {id} has no owner to call"));
                    }
                },
                _ => {
                    let (player, rest) = args.split_first().unwrap_or((&Value::Nil, &[]));
                    args = rest;
                    let player = match player {
                        Value::Integer(player) => PlayerId::try_from(*player).ok(),
                        Value::Number(player) => Some(*player as PlayerId),
                        _ => None,
                    };
                    let player = player.ok_or_else(|| {
                        Error::runtime(format!("`{name}` needs the player before its arguments"))
                    })?;
                    CallTarget::Player(player)
                }
            }
        };
        let args = args.iter().map(|value| from_lua_or_nil(lua, self, value));
        let args: Vec<Option<ScriptValue>> = args.collect::<mlua::Result<_>>()?;
        spec.check(&args)
            .map_err(|error| Error::runtime(format!("call `{name}` {error}")))?;
        let call = Call {
            entity: id,
            name,
            args,
            from,
            late: 0,
        };
        let me = self.host(|host| host.local_player())?;
        let here = match target {
            CallTarget::Server => side.server,
            CallTarget::All => side.shows,
            CallTarget::Player(player) => side.shows && me == Some(player),
        };
        let elsewhere = match target {
            CallTarget::Server => !side.server,
            CallTarget::All => true,
            CallTarget::Player(_) => !here,
        };
        if elsewhere {
            self.host(|host| host.send_call(&call, target, spec.reliable, spec.max_bytes))?
                .map_err(Error::runtime)?;
        }
        if here {
            self.calls.borrow_mut().push(call);
        }
        Ok(())
    }
}

pub(crate) fn call(
    lua: &Lua,
    shared: &Shared,
    id: EntityId,
    (name, args): (String, Variadic<Value>),
) -> mlua::Result<()> {
    shared.start_call(lua, id, name, &args)
}

pub(crate) fn library(lib: &Library<'_>) -> mlua::Result<()> {
    lib.add("is_server", |_, s, ()| Ok(s.side.get().server))?;
    lib.add("is_client", |_, s, ()| Ok(s.side.get().shows))?;
    lib.add("player", |_, s, ()| s.host(|host| host.local_player()))?;
    lib.add("players", |_, s, ()| s.host(|host| host.players()))?;
    lib.add("player_name", |_, s, player: PlayerId| {
        Ok(s.host(|host| host.player(player))?
            .map(|player| player.name))
    })?;
    lib.add("is_connected", |_, s, player: PlayerId| {
        Ok(s.host(|host| host.player(player))?
            .is_some_and(|player| player.connected))
    })?;
    lib.add("ping", |_, s, player: PlayerId| {
        Ok(s.host(|host| host.player(player))?
            .map_or(0.0, |player| player.ping))
    })?;
    lib.add("owner", |_, s, of: AnyUserData| {
        let id = entity_id(&of)?;
        s.host(|host| host.owner(id))
    })?;
    lib.add("is_mine", |_, s, of: AnyUserData| {
        let id = entity_id(&of)?;
        s.host(|host| {
            host.owner(id)
                .is_some_and(|owner| host.local_player() == Some(owner))
        })
    })?;
    lib.add(
        "set_owner",
        |_, s, (of, player): (AnyUserData, Option<PlayerId>)| {
            s.need_step("net.set_owner")?;
            let id = entity_id(&of)?;
            s.host(|host| host.set_owner(id, player))?
                .map_err(Error::runtime)
        },
    )?;
    lib.add("set_rules", |_, s, (of, rules): (AnyUserData, Table)| {
        s.need_step("net.set_rules")?;
        let id = entity_id(&of)?;
        let rules = Options::new(Some(rules), &["distance", "priority", "visible_to"])?;
        let distance: Option<f64> = rules.get("distance")?;
        if distance.is_some_and(|d| d.is_nan() || d < 0.0) {
            return fail("option `distance` must not be negative");
        }
        let visible_to: Option<Vec<PlayerId>> = rules.get("visible_to")?;
        let rules = NetRules {
            distance: distance.map(|d| d as f32),
            priority: rules.number("priority", 1.0)?.clamp(0.01, 100.0),
            visible_to: visible_to.map(|players| players.into_iter().collect()),
        };
        s.host(|host| host.set_net_rules(id, rules))?
            .map_err(Error::runtime)
    })?;
    lib.add(
        "raycast",
        |lua,
         s,
         (origin, direction, distance, ignore): (
            Vector,
            Vector,
            f64,
            Option<AnyUserData>,
        )| {
            // Whoever is being served: the player who called, or the owner of what is controlled.
            let (viewer, late) = match s.caller.get() {
                Some((player, late)) => (Some(player), late),
                None => {
                    let id = s.entity.get();
                    (s.host(|host| host.owner(id))?, 0)
                }
            };
            let ray = ray(lua, s, origin, direction, distance, ignore)?;
            raycast(lua, s, |host| host.raycast_seen_by(viewer, late, ray))
        },
    )
}

/// The arguments of a call as the script gets them.
pub(crate) fn arguments(lua: &Lua, call: &Call) -> mlua::Result<Variadic<Value>> {
    let mut out = Variadic::new();
    if let Some(from) = call.from {
        out.push(Value::Number(f64::from(from)));
    }
    for arg in &call.args {
        out.push(match arg {
            Some(ScriptValue::Entity(id)) => Value::UserData(entity(lua, *id)?),
            Some(value) => crate::api::to_lua(lua, value)?,
            None => Value::Nil,
        });
    }
    Ok(out)
}
