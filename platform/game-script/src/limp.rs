//! Figures that fall down without strength, and get up again: what scripts ask of them.

use std::rc::Rc;

use foundation::vec::Vec3;
use mlua::{Error, Table, UserDataFields, UserDataMethods, UserDataRegistry, Vector};

use crate::api::{EntityRef, Options, finite, vec3};
use crate::host::EntityId;
use crate::shared::Shared;

/// What falling down counts as, next to a single line of a script.
const FALL_WORK: u32 = 300;
/// Seconds that somebody takes to get up unless the script says otherwise.
const UP: f64 = 0.5;

/// A blow on something limp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Push {
    /// Newton seconds.
    pub impulse: Vec3,
    /// Where it hits. `None` pushes all of it.
    pub at: Option<Vec3>,
}

/// How somebody lay who gets up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LyingOn {
    Back,
    Front,
}

impl LyingOn {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Back => "back",
            Self::Front => "front",
        }
    }
}

/// The limp figures of a game. See [`crate::GameHost::limp`].
pub trait LimpHost {
    /// Lets the figure of an entity fall, or pushes one that lies there already.
    fn go_limp(&mut self, entity: EntityId, push: Option<Push>) -> Result<(), String>;

    /// Lets it stand up near to where it lies, and go back to its animation in `blend` seconds.
    /// `None` if it was not limp or if there is no room.
    fn get_up(&mut self, entity: EntityId, blend: f32) -> Result<Option<LyingOn>, String>;

    fn is_limp(&self, entity: EntityId) -> bool;
}

pub(crate) fn entity_methods(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let s = shared.clone();
    r.add_method("go_limp", move |lua, this, options: Option<Table>| {
        s.need_step("entity:go_limp")?;
        s.charge(lua, FALL_WORK)?;
        let options = Options::new(options, &["push", "at"])?;
        let place = |key: &str| {
            let value = options.get::<Vector>(key)?;
            value.map(|value| vec3(key, value)).transpose()
        };
        let at = place("at")?;
        let push = place("push")?.map(|impulse| Push { impulse, at });
        s.host(|host| match host.limp() {
            Some(host) => host.go_limp(this.0, push),
            None => Ok(()),
        })?
        .map_err(Error::runtime)
    });
    let s = shared.clone();
    r.add_method("get_up", move |lua, this, blend: Option<f64>| {
        s.need_step("entity:get_up")?;
        s.charge(lua, FALL_WORK)?;
        let blend = finite("the seconds", blend.unwrap_or(UP))?.max(0.0);
        let side = s.host(|host| match host.limp() {
            Some(host) => host.get_up(this.0, blend),
            None => Ok(None),
        })?;
        side.map(|side| side.map(LyingOn::as_str))
            .map_err(Error::runtime)
    });
}

pub(crate) fn entity_fields(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let s = shared.clone();
    r.add_field_method_get("limp", move |_, this| {
        s.host(|host| host.limp().is_some_and(|host| host.is_limp(this.0)))
    });
}
