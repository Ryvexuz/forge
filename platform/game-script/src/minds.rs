//! Characters that decide by themselves: what scripts tell their minds and senses, and what they
//! can ask them.

use std::rc::Rc;

use foundation::vec::Vec3;
use mlua::{Error, Table, UserDataMethods, UserDataRef, UserDataRegistry, Vector};

use crate::api::{EntityRef, Library, entity, entity_id, fail, vec3, vector};
use crate::host::EntityId;
use crate::shared::Shared;

/// What to look for somebody costs, next to a single line of a script.
const NOISE_WORK: u32 = 50;

/// Somebody whom a character has noticed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sensed {
    pub entity: EntityId,
    /// In sight right now.
    pub seen: bool,
    /// Where they were the last time.
    pub at: Vec3,
    /// Seconds since then.
    pub ago: f32,
}

/// Minds and senses. See [`crate::GameHost::minds`].
pub trait MindHost {
    /// Something that can be heard as far as `loud` metres.
    fn make_noise(&mut self, at: Vec3, loud: f32, by: Option<EntityId>) -> Result<(), String>;

    /// Lets an entity with senses know of another one, as if it had seen it.
    fn notice(&mut self, entity: EntityId, other: EntityId) -> Result<(), String>;

    /// Whom it has noticed, those in sight first and then the latest.
    fn sensed(&self, entity: EntityId) -> Vec<Sensed>;

    /// Gives an entity another mind from the assets of the level, or none.
    fn use_mind(&mut self, entity: EntityId, mind: Option<&str>) -> Result<(), String>;

    /// What its mind does right now, for people.
    fn doing(&self, entity: EntityId) -> Vec<String>;
}

/// What became of a function that a mind began.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskState {
    /// It waits, and goes on by itself. The number is for asking again.
    Running(u64),
    /// Whether it succeeded: it returned something other than `false`.
    Over(bool),
}

fn minds<R>(
    s: &Shared,
    otherwise: R,
    run: impl FnOnce(&mut dyn MindHost) -> Result<R, String>,
) -> mlua::Result<R> {
    s.host(|host| match host.minds() {
        Some(minds) => run(minds),
        None => Ok(otherwise),
    })?
    .map_err(Error::runtime)
}

fn loud(value: f64) -> mlua::Result<f32> {
    match (0.0..=10_000.0).contains(&value) {
        true => Ok(value as f32),
        false => fail("a noise is heard from 0 to 10000 metres"),
    }
}

pub(crate) fn entity_methods(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let s = shared.clone();
    r.add_method("make_noise", move |lua, this, metres: f64| {
        s.need_step("entity:make_noise")?;
        s.charge(lua, NOISE_WORK)?;
        let metres = loud(metres)?;
        let at = s.host(|host| host.transform(this.0))?;
        let Some(at) = at else {
            return fail(format_args!("entity {} no longer exists", this.0));
        };
        minds(&s, (), |minds| {
            minds.make_noise(at.translation, metres, Some(this.0))
        })
    });
    let s = shared.clone();
    r.add_method("notice", move |_, this, other: UserDataRef<EntityRef>| {
        s.need_step("entity:notice")?;
        minds(&s, (), |minds| minds.notice(this.0, other.0))
    });
    let s = shared.clone();
    r.add_method("sensed", move |lua, this, ()| {
        let all = minds(&s, Vec::new(), |minds| Ok(minds.sensed(this.0)))?;
        s.charge(lua, 2 * all.len() as u32)?;
        let out = lua.create_table_with_capacity(all.len(), 0)?;
        for sensed in all {
            let one = lua.create_table_with_capacity(0, 4)?;
            one.raw_set("entity", entity(lua, sensed.entity)?)?;
            one.raw_set("seen", sensed.seen)?;
            one.raw_set("at", vector(sensed.at))?;
            one.raw_set("ago", sensed.ago)?;
            out.raw_push(one)?;
        }
        Ok(out)
    });
    let s = shared.clone();
    r.add_method("use_mind", move |_, this, mind: Option<String>| {
        s.need_step("entity:use_mind")?;
        minds(&s, (), |minds| minds.use_mind(this.0, mind.as_deref()))
    });
    let s = shared.clone();
    r.add_method("doing", move |_, this, ()| {
        minds(&s, Vec::new(), |minds| Ok(minds.doing(this.0)))
    });
}

/// `world.noise`.
pub(crate) fn world(lib: &Library<'_>) -> mlua::Result<()> {
    lib.add(
        "noise",
        |lua, s, (at, metres, options): (Vector, f64, Option<Table>)| {
            s.need_step("world.noise")?;
            s.charge(lua, NOISE_WORK)?;
            let at = vec3("the place", at)?;
            let metres = loud(metres)?;
            let options = crate::api::Options::new(options, &["by"])?;
            let by = options.get::<mlua::AnyUserData>("by")?;
            let by = by.map(|by| entity_id(&by)).transpose()?;
            minds(s, (), |minds| minds.make_noise(at, metres, by))
        },
    )
}
