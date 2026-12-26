//! Figures that take blows, fall down with little strength or none, and get up again: what scripts
//! ask of them.

use std::rc::Rc;

use foundation::vec::Vec3;
use mlua::{
    Error, FromLua as _, Result as Told, Table, UserDataFields, UserDataMethods, UserDataRegistry,
    Value, Vector,
};

use crate::api::{EntityRef, Options, fail, finite, ray, vec3, vector};
use crate::host::{EntityId, Ray};
use crate::shared::Shared;

/// What falling down counts as, next to a single line of a script.
const FALL_WORK: u32 = 300;
/// Seconds that somebody takes to get up unless the script says otherwise.
const UP: f64 = 0.5;
/// A blow, and looking for the limb that a ray hits.
const FLINCH_WORK: u32 = 100;
/// How stiff somebody is who takes a blow, unless the script says otherwise.
const STIFF: f32 = 0.4;
/// Metres that a ray goes unless the script says otherwise.
const FAR: f64 = 1000.0;

/// A blow on something limp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Push {
    /// Newton seconds.
    pub impulse: Vec3,
    /// Where it hits. `None` pushes all of it.
    pub at: Option<Vec3>,
}

/// A blow on somebody who stands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Blow {
    pub push: Push,
    /// From 0 to 1.
    pub stiff: f32,
    /// Whether it moves them, so that they have to keep their balance with their feet, or fall.
    pub balance: bool,
}

/// How somebody falls. What is `None` stays as it is, or is nothing for somebody who stood.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fall {
    pub push: Option<Push>,
    /// How firmly the limbs keep to what the figure plays, from 0 to 1.
    pub stiff: Option<f32>,
    /// Seconds in which that strength goes away.
    pub soften: Option<f32>,
    /// Whether arms and head protect the body when it is about to hit something.
    pub protect: Option<bool>,
}

/// Where a ray meets a figure.
#[derive(Clone, Debug, PartialEq)]
pub struct LimbHit {
    /// The joint that the limb belongs to.
    pub limb: String,
    pub point: Vec3,
    pub normal: Vec3,
    pub distance: f32,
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
    /// Lets the figure of an entity fall, or changes how one lies there that fell already.
    fn go_limp(&mut self, entity: EntityId, fall: Fall) -> Result<(), String>;

    /// Lets somebody who stands give way to a blow and come back. One without strength is pushed.
    fn flinch(&mut self, entity: EntityId, blow: Blow) -> Result<(), String>;

    /// Whether somebody is busy keeping their balance, and goes nowhere else meanwhile.
    fn is_unsteady(&self, entity: EntityId) -> bool;

    /// The limb that a ray hits first, whatever else is in between.
    fn limb_at(&self, entity: EntityId, ray: Ray) -> Result<Option<LimbHit>, String>;

    /// Lets it stand up near to where it lies, and go back to its animation in `blend` seconds.
    /// `None` if it was not limp or if there is no room. With `when_free` it does so by itself as
    /// soon as there is, unless it falls again before.
    fn get_up(
        &mut self,
        entity: EntityId,
        blend: f32,
        when_free: bool,
    ) -> Result<Option<LyingOn>, String>;

    fn is_limp(&self, entity: EntityId) -> bool;
}

/// The blow in some options.
fn push_of(options: &Options) -> Told<Option<Push>> {
    let place = |key: &str| {
        let value = options.get::<Vector>(key)?;
        value.map(|value| vec3(key, value)).transpose()
    };
    let at = place("at")?;
    Ok(place("push")?.map(|impulse| Push { impulse, at }))
}

fn number(options: &Options, key: &str) -> Told<Option<f32>> {
    let value = options.get::<f64>(key)?;
    value.map(|value| finite(key, value)).transpose()
}

/// A number from 0 to 1.
fn share(options: &Options, key: &str) -> Told<Option<f32>> {
    match number(options, key)? {
        Some(value) if !(0.0..=1.0).contains(&value) => {
            fail(format_args!("`{key}` goes from 0 to 1, not {value}"))
        }
        value => Ok(value),
    }
}

pub(crate) fn entity_methods(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let s = shared.clone();
    r.add_method("go_limp", move |lua, this, options: Option<Table>| {
        s.need_step("entity:go_limp")?;
        s.charge(lua, FALL_WORK)?;
        let options = Options::new(options, &["push", "at", "stiff", "soften", "protect"])?;
        let soften = number(&options, "soften")?;
        if soften.is_some_and(|seconds| seconds < 0.0) {
            return fail("`soften` cannot be less than 0 seconds");
        }
        let fall = Fall {
            push: push_of(&options)?,
            stiff: share(&options, "stiff")?,
            soften,
            protect: options.get("protect")?,
        };
        s.host(|host| match host.limp() {
            Some(host) => host.go_limp(this.0, fall),
            None => Ok(()),
        })?
        .map_err(Error::runtime)
    });
    let s = shared.clone();
    r.add_method("flinch", move |lua, this, options: Table| {
        s.need_step("entity:flinch")?;
        s.charge(lua, FLINCH_WORK)?;
        let options = Options::new(Some(options), &["push", "at", "stiff", "balance"])?;
        let Some(push) = push_of(&options)? else {
            return fail("`entity:flinch` needs a `push`");
        };
        let blow = Blow {
            push,
            stiff: share(&options, "stiff")?.unwrap_or(STIFF),
            balance: options.get("balance")?.unwrap_or(false),
        };
        s.host(|host| match host.limp() {
            Some(host) => host.flinch(this.0, blow),
            None => Ok(()),
        })?
        .map_err(Error::runtime)
    });
    let s = shared.clone();
    type Shot = (Vector, Vector, Option<f64>);
    r.add_method("limb_at", move |lua, this, (from, way, far): Shot| {
        s.charge(lua, FLINCH_WORK)?;
        let ray = ray(lua, &s, from, way, far.unwrap_or(FAR), None)?;
        let hit = s.host(|host| match host.limp() {
            Some(host) => host.limb_at(this.0, ray),
            None => Ok(None),
        })?;
        let Some(hit) = hit.map_err(Error::runtime)? else {
            return Ok(None);
        };
        let table = lua.create_table()?;
        table.set("limb", hit.limb)?;
        table.set("point", vector(hit.point))?;
        table.set("normal", vector(hit.normal))?;
        table.set("distance", hit.distance)?;
        Ok(Some(table))
    });
    let s = shared.clone();
    r.add_method("get_up", move |lua, this, options: Value| {
        s.need_step("entity:get_up")?;
        s.charge(lua, FALL_WORK)?;
        // Only the seconds, or a table.
        let (blend, when_free) = match Option::<f64>::from_lua(options.clone(), lua) {
            Ok(seconds) => (finite("the seconds", seconds.unwrap_or(UP))?, false),
            Err(_) => {
                let options = Options::new(
                    Table::from_lua(options, lua).map(Some)?,
                    &["seconds", "when_free"],
                )?;
                (
                    options.number("seconds", UP as f32)?,
                    options.flag("when_free")?,
                )
            }
        };
        let blend = blend.max(0.0);
        let side = s.host(|host| match host.limp() {
            Some(host) => host.get_up(this.0, blend, when_free),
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
    let s = shared.clone();
    r.add_field_method_get("unsteady", move |_, this| {
        s.host(|host| host.limp().is_some_and(|host| host.is_unsteady(this.0)))
    });
}
