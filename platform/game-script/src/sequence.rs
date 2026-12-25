//! Cutscenes, which belong to entities: what scripts ask of them.

use std::collections::BTreeMap;
use std::rc::Rc;

use mlua::{Error, Table, UserDataFields, UserDataMethods, UserDataRef, UserDataRegistry};

use crate::api::{EntityRef, Options};
use crate::host::EntityId;
use crate::shared::Shared;

/// What beginning or ending a cutscene counts as, next to a single line of a script.
const SEQUENCE_WORK: u32 = 400;

/// How an entity should play a cutscene. What is `None` is as in the level.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SequenceRequest {
    /// The asset.
    pub sequence: Option<String>,
    /// Seconds from its beginning.
    pub from: f64,
    /// Backwards if it is less than 0.
    pub speed: Option<f64>,
    /// Who plays roles, besides those that the level names.
    pub roles: BTreeMap<String, EntityId>,
}

/// Where a cutscene is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SequenceNow {
    pub time: f64,
    pub speed: f64,
    pub length: f64,
}

/// Entities that play cutscenes. See [`crate::GameHost::sequences`].
pub trait SequenceHost {
    /// Begins one. If the entity plays one already, that ends first.
    fn play_sequence(&mut self, entity: EntityId, request: SequenceRequest) -> Result<(), String>;

    /// Ends the one that the entity plays, if there is one. With `finish` everything is as if it
    /// had played to its end.
    fn stop_sequence(&mut self, entity: EntityId, finish: bool) -> Result<(), String>;

    /// Where the one is that the entity plays.
    fn sequence(&self, entity: EntityId) -> Option<SequenceNow>;

    /// Goes to another time or speed. What is between two times does not happen.
    fn change_sequence(
        &mut self,
        entity: EntityId,
        time: Option<f64>,
        speed: Option<f64>,
    ) -> Result<(), String>;
}

fn finite(name: &str, value: f64) -> Result<f64, Error> {
    match value.is_finite() {
        true => Ok(value),
        false => Err(Error::runtime(format!("`{name}` must be a finite number"))),
    }
}

pub(crate) fn entity_methods(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let s = shared.clone();
    r.add_method("play_sequence", move |lua, this, options: Option<Table>| {
        s.need_step("entity:play_sequence")?;
        s.charge(lua, SEQUENCE_WORK)?;
        let options = Options::new(options, &["sequence", "from", "speed", "roles"])?;
        let mut roles = BTreeMap::new();
        if let Some(given) = options.get::<Table>("roles")? {
            for pair in given.pairs::<String, UserDataRef<EntityRef>>() {
                let (role, entity) = pair?;
                s.charge(lua, 1)?;
                roles.insert(role, entity.0);
            }
        }
        let from = options.get("from")?.unwrap_or(0.0);
        let speed = options.get("speed")?;
        let request = SequenceRequest {
            sequence: options.get("sequence")?,
            from: finite("from", from)?,
            speed: speed.map(|speed| finite("speed", speed)).transpose()?,
            roles,
        };
        s.host(|host| match host.sequences() {
            Some(host) => host.play_sequence(this.0, request),
            None => Ok(()),
        })?
        .map_err(Error::runtime)
    });
    let s = shared.clone();
    r.add_method("stop_sequence", move |lua, this, options: Option<Table>| {
        s.need_step("entity:stop_sequence")?;
        s.charge(lua, SEQUENCE_WORK)?;
        let finish = Options::new(options, &["finish"])?.flag("finish")?;
        s.host(|host| match host.sequences() {
            Some(host) => host.stop_sequence(this.0, finish),
            None => Ok(()),
        })?
        .map_err(Error::runtime)
    });
}

pub(crate) fn entity_fields(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    type Read = fn(SequenceNow) -> f64;
    let fields: [(&str, Read); 3] = [
        ("sequence_time", |now| now.time),
        ("sequence_speed", |now| now.speed),
        ("sequence_length", |now| now.length),
    ];
    for (name, read) in fields {
        let s = shared.clone();
        r.add_field_method_get(name, move |_, this| {
            let now = s.host(|host| host.sequences().and_then(|host| host.sequence(this.0)))?;
            Ok(now.map(read))
        });
    }
    for name in ["sequence_time", "sequence_speed"] {
        let s = shared.clone();
        r.add_field_method_set(name, move |_, this, value: f64| {
            s.need_step(name)?;
            let value = Some(finite(name, value)?);
            let (time, speed) = match name {
                "sequence_time" => (value, None),
                _ => (None, value),
            };
            s.host(|host| match host.sequences() {
                Some(host) => host.change_sequence(this.0, time, speed),
                None => Ok(()),
            })?
            .map_err(Error::runtime)
        });
    }
}
