//! Things that come apart: what scripts ask of a game's breakable entities.

use std::rc::Rc;

use foundation::vec::Vec3;
use mlua::{Error, Lua, Table, UserDataMethods, UserDataRegistry, Vector};

use crate::api::{EntityRef, Library, fail, finite, vec3, vector};
use crate::host::EntityId;
use crate::shared::Shared;

/// What a blow counts as, next to a single line of a script.
const BLOW_WORK: u32 = 200;
/// Metres per second that an explosion throws things at unless the script says otherwise.
const THROWN: f32 = 10.0;
/// Explosions reach no further than this, in metres.
const FARTHEST: f64 = 1_000.0;

/// What broke something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BreakCause {
    /// Something hit it.
    Impact,
    Blast,
    Script,
    /// It could not carry its own weight.
    Load,
}

impl BreakCause {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Impact => "impact",
            Self::Blast => "blast",
            Self::Script => "script",
            Self::Load => "load",
        }
    }
}

/// Everything that came apart in one entity in one step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BreakEvent {
    /// The middle of what broke.
    pub position: Vec3,
    /// Newton seconds behind it.
    pub strength: f32,
    /// Square metres that came apart.
    pub area: f32,
    /// How much of all joints has given way so far, from 0 to 1.
    pub share: f32,
    pub cause: BreakCause,
}

/// The breakable things of a game. See [`crate::GameHost::breaking`].
pub trait BreakHost {
    /// Hits an entity with some newton seconds, in the next step. `at` is where, its own place
    /// without it. `reach` is how far around that joints feel it, in metres.
    fn strike(
        &mut self,
        entity: EntityId,
        impulse: f32,
        at: Option<Vec3>,
        reach: Option<f32>,
    ) -> Result<(), String>;

    /// Breaks an entity into all of its pieces.
    fn shatter(&mut self, entity: EntityId) -> Result<(), String>;

    /// An explosion. It breaks what can break and throws what is loose outwards, at up to `speed`
    /// metres per second. What it does fades out towards `radius`.
    fn blast(&mut self, at: Vec3, radius: f32, impulse: f32, speed: f32) -> Result<(), String>;

    /// How much of the joints of an entity has given way, or `None` if it cannot break.
    fn broken(&self, entity: EntityId) -> Option<f32>;

    /// What broke since the last call, for `on_break`.
    fn take_breaks(&mut self) -> Vec<(EntityId, BreakEvent)>;
}

/// Runs something on the game's breakable things. A game without them does nothing.
fn breaking(
    s: &Shared,
    call: impl FnOnce(&mut dyn BreakHost) -> Result<(), String>,
) -> mlua::Result<()> {
    s.host(|host| host.breaking().map_or(Ok(()), call))?
        .map_err(Error::runtime)
}

fn amount(what: &str, value: f64) -> mlua::Result<f32> {
    let value = finite(what, value)?;
    if value > 0.0 {
        Ok(value)
    } else {
        fail(format_args!("{what} must be more than zero"))
    }
}

pub(crate) fn entity_methods(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let s = shared.clone();
    r.add_method(
        "strike",
        move |lua, this, (impulse, at, reach): (f64, Option<Vector>, Option<f64>)| {
            s.need_step("entity:strike")?;
            s.charge(lua, BLOW_WORK)?;
            let impulse = amount("the impulse", impulse)?;
            let at = at.map(|at| vec3("the place", at)).transpose()?;
            let reach = reach.map(|reach| amount("the reach", reach)).transpose()?;
            breaking(&s, |host| host.strike(this.0, impulse, at, reach))
        },
    );
    let s = shared.clone();
    r.add_method("shatter", move |lua, this, ()| {
        s.need_step("entity:shatter")?;
        s.charge(lua, BLOW_WORK)?;
        breaking(&s, |host| host.shatter(this.0))
    });
}

pub(crate) fn entity_fields(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    use mlua::UserDataFields;
    let s = shared.clone();
    r.add_field_method_get("broken", move |_, this| {
        s.host(|host| host.breaking().and_then(|host| host.broken(this.0)))
    });
}

/// Adds to the `world` library.
pub(crate) fn world(lib: &Library<'_>) -> mlua::Result<()> {
    lib.add(
        "blast",
        |lua, s, (at, radius, impulse, speed): (Vector, f64, f64, Option<f64>)| {
            s.need_step("world.blast")?;
            s.charge(lua, BLOW_WORK)?;
            let at = vec3("the place", at)?;
            if radius > FARTHEST {
                return fail(format_args!("the radius must be at most {FARTHEST}"));
            }
            let radius = amount("the radius", radius)?;
            let impulse = amount("the impulse", impulse)?;
            let speed = speed.map(|speed| finite("the speed", speed)).transpose()?;
            let speed = speed.unwrap_or(THROWN).max(0.0);
            breaking(s, |host| host.blast(at, radius, impulse, speed))
        },
    )
}

/// What `on_break` gets.
pub(crate) fn event(lua: &Lua, event: &BreakEvent) -> mlua::Result<Table> {
    let table = lua.create_table_with_capacity(0, 5)?;
    table.raw_set("position", vector(event.position))?;
    table.raw_set("strength", event.strength)?;
    table.raw_set("area", event.area)?;
    table.raw_set("share", event.share)?;
    table.raw_set("cause", event.cause.as_str())?;
    Ok(table)
}
