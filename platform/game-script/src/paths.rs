//! Paths of a level, and what moves along them: what scripts ask of them.

use std::rc::Rc;

use foundation::vec::Vec3;
use live_link::level_document::{AtEnd, RideTurn, is_identifier};
use mlua::{Error, Table, UserDataFields, UserDataMethods, UserDataRef, UserDataRegistry, Vector};

use crate::api::{EntityRef, Options, fail, vec3, vector};
use crate::host::EntityId;
use crate::shared::Shared;

/// What looking for the nearest place of a path counts as, next to a single line of a script.
const NEAREST_WORK: u32 = 20;

/// A place on a path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathSpot {
    pub at: Vec3,
    /// The way the path goes, of length one.
    pub forward: Vec3,
    pub up: Vec3,
    pub width: f32,
}

/// How something is to move along a path.
#[derive(Clone, Debug, PartialEq)]
pub struct RideRequest {
    /// The entity with the path.
    pub path: EntityId,
    /// Metres per second. Below zero it goes backwards.
    pub speed: f32,
    /// Metres from the beginning of the path. Without it, it starts at the place of the path that
    /// is nearest to it.
    pub start: Option<f32>,
    pub end: AtEnd,
    /// Stays next to the nearest thing with this tag.
    pub near: Option<String>,
    pub turns: RideTurn,
}

/// Where something is on its path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Riding {
    pub path: EntityId,
    /// Metres from the beginning.
    pub along: f64,
    pub speed: f32,
}

/// The paths of a level. See [`crate::GameHost::paths`]. Without a path at `entity`, the answer is
/// `None`.
pub trait PathHost {
    fn path_length(&mut self, entity: EntityId) -> Option<f64>;

    /// The place after so many metres. An open path ends, a closed one goes round and round.
    fn path_at(&mut self, entity: EntityId, along: f64) -> Option<PathSpot>;

    /// How many metres along the path the nearest place to a point is, and how far it is away.
    fn path_nearest(&mut self, entity: EntityId, to: Vec3) -> Option<(f64, f64)>;

    /// Sends something along a path. `None` lets it stop where it is.
    fn ride(&mut self, entity: EntityId, request: Option<RideRequest>) -> Result<(), String>;

    fn riding(&self, entity: EntityId) -> Option<Riding>;

    /// Puts what rides somewhere else on its path, or gives it another speed.
    fn change_ride(
        &mut self,
        entity: EntityId,
        along: Option<f64>,
        speed: Option<f32>,
    ) -> Result<(), String>;
}

fn finite(name: &str, value: f64) -> mlua::Result<f64> {
    match value.is_finite() && value.abs() <= 1e9 {
        true => Ok(value),
        false => fail(format_args!("`{name}` must be a finite number")),
    }
}

fn ask<R>(s: &Shared, run: impl FnOnce(&mut dyn PathHost) -> Option<R>) -> mlua::Result<Option<R>> {
    s.host(|host| host.paths().and_then(run))
}

fn request(path: EntityId, table: Option<Table>) -> mlua::Result<RideRequest> {
    let known = ["speed", "start", "at_end", "near", "turned", "facing"];
    let options = Options::new(table, &known)?;
    let number = |name: &str| -> mlua::Result<Option<f32>> {
        let value = options.get::<f64>(name)?;
        let value = value.map(|value| finite(name, value)).transpose()?;
        Ok(value.map(|value| value as f32))
    };
    let end = match options.get::<String>("at_end")?.as_deref() {
        None | Some("stop") => AtEnd::Stop,
        Some("again") => AtEnd::Again,
        Some("back") => AtEnd::Back,
        Some(other) => {
            return fail(format_args!(
                "`at_end` is \"stop\", \"again\" or \"back\", not \"{other}\""
            ));
        }
    };
    let near = options.get::<String>("near")?;
    if let Some(tag) = near.as_ref().filter(|tag| !is_identifier(tag)) {
        return fail(format_args!("`near` is a tag, and \"{tag}\" cannot be one"));
    }
    let turns = match (options.flag("turned")?, options.flag("facing")?) {
        (true, true) => return fail("it is either `turned` or `facing`"),
        (true, false) => RideTurn::Along,
        (false, true) if near.is_none() => {
            return fail("`facing` needs `near`, which says what to face");
        }
        (false, true) => RideTurn::Near,
        (false, false) => RideTurn::No,
    };
    let speed = number("speed")?;
    let Some(speed) = speed else {
        return fail("`ride` needs a `speed` in metres per second");
    };
    if near.is_some() && (speed <= 0.0 || end != AtEnd::Stop) {
        return fail("with `near`, `speed` is above 0 and there is no `at_end`");
    }
    Ok(RideRequest {
        path,
        speed,
        start: number("start")?,
        end,
        near,
        turns,
    })
}

pub(crate) fn entity_methods(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let s = shared.clone();
    r.add_method("path_length", move |_, this, ()| {
        ask(&s, |paths| paths.path_length(this.0))
    });
    let s = shared.clone();
    r.add_method("path_at", move |_, this, along: f64| {
        let along = finite("the distance", along)?;
        let spot = ask(&s, |paths| paths.path_at(this.0, along))?;
        Ok(match spot {
            Some(spot) => (
                Some(vector(spot.at)),
                Some(vector(spot.forward)),
                Some(vector(spot.up)),
                Some(spot.width),
            ),
            None => (None, None, None, None),
        })
    });
    let s = shared.clone();
    r.add_method("path_nearest", move |lua, this, to: Vector| {
        let to = vec3("the point", to)?;
        s.charge(lua, NEAREST_WORK)?;
        let found = ask(&s, |paths| paths.path_nearest(this.0, to))?;
        Ok((found.map(|(along, _)| along), found.map(|(_, away)| away)))
    });
    let s = shared.clone();
    r.add_method(
        "ride",
        move |lua, this, (path, options): (UserDataRef<EntityRef>, Option<Table>)| {
            s.need_step("entity:ride")?;
            s.charge(lua, NEAREST_WORK)?;
            let request = request(path.0, options)?;
            s.host(|host| match host.paths() {
                Some(host) => host.ride(this.0, Some(request)),
                None => Ok(()),
            })?
            .map_err(Error::runtime)
        },
    );
    let s = shared.clone();
    r.add_method("stop_riding", move |_, this, ()| {
        s.need_step("entity:stop_riding")?;
        s.host(|host| match host.paths() {
            Some(host) => host.ride(this.0, None),
            None => Ok(()),
        })?
        .map_err(Error::runtime)
    });
}

pub(crate) fn entity_fields(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    type Read = fn(Riding) -> f64;
    let fields: [(&str, Read); 2] = [
        ("ride_distance", |now| now.along),
        ("ride_speed", |now| f64::from(now.speed)),
    ];
    for (name, read) in fields {
        let s = shared.clone();
        r.add_field_method_get(name, move |_, this| {
            Ok(ask(&s, |paths| paths.riding(this.0))?.map(read))
        });
        let s = shared.clone();
        r.add_field_method_set(name, move |_, this, value: f64| {
            s.need_step(name)?;
            let value = finite(name, value)?;
            let (along, speed) = match name {
                "ride_distance" => (Some(value), None),
                _ => (None, Some(value as f32)),
            };
            s.host(|host| match host.paths() {
                Some(host) => host.change_ride(this.0, along, speed),
                None => Ok(()),
            })?
            .map_err(Error::runtime)
        });
    }
}
