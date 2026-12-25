//! Things that move along with other things, such as a sword in a hand: what scripts ask of them.

use std::rc::Rc;

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use mlua::{
    Error, IntoLuaMulti as _, Table, UserDataFields, UserDataMethods, UserDataRef,
    UserDataRegistry, Vector,
};

use crate::api::{EntityRef, Options, entity_or_nil, from_degrees, to_degrees, vec3, vector};
use crate::host::EntityId;
use crate::shared::Shared;

/// What finding a joint counts as, next to a single line of a script.
const JOINT_WORK: u32 = 40;

/// Things that carry others. See [`crate::GameHost::carrying`].
pub trait CarryHost {
    /// Lets an entity move along with another one, or with a joint of its figure. `place` is where
    /// it is next to that from now on, and `None` keeps it where it is in the world. It gets there
    /// in `seconds`.
    fn attach(
        &mut self,
        entity: EntityId,
        to: EntityId,
        joint: Option<&str>,
        place: Option<(Vec3, Quat)>,
        seconds: f32,
    ) -> Result<(), String>;

    /// Lets go of an entity where it is. What falls goes on as fast as it was carried.
    fn detach(&mut self, entity: EntityId) -> Result<(), String>;

    /// What an entity moves along with.
    fn carrier(&self, entity: EntityId) -> Option<EntityId>;

    /// Where a joint of an entity's figure is in the world.
    fn joint_place(&self, entity: EntityId, joint: &str) -> Result<Transform, String>;
}

pub(crate) fn entity_methods(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let s = shared.clone();
    r.add_method(
        "attach_to",
        move |lua, this, (to, options): (UserDataRef<EntityRef>, Option<Table>)| {
            s.need_step("entity:attach_to")?;
            s.charge(lua, JOINT_WORK)?;
            let options = Options::new(options, &["joint", "position", "rotation", "keep", "seconds"])?;
            let joint: Option<String> = options.get("joint")?;
            let position = options.get::<Vector>("position")?;
            let position = position.map(|v| vec3("position", v)).transpose()?;
            let rotation = options.get::<Vector>("rotation")?;
            let rotation = rotation.map(|v| vec3("rotation", v)).transpose()?;
            let seconds = options.number("seconds", 0.0)?;
            if seconds < 0.0 {
                return Err(Error::runtime("`seconds` cannot be less than 0"));
            }
            let place = if options.flag("keep")? {
                if position.is_some() || rotation.is_some() || seconds > 0.0 {
                    return Err(Error::runtime(
                        "with `keep` it stays where it is, so it cannot have a position or rotation, \
                         or `seconds` to get there",
                    ));
                }
                None
            } else {
                let turn = rotation.map_or(Quat::IDENTITY, from_degrees);
                Some((position.unwrap_or(Vec3::ZERO), turn))
            };
            s.host(|host| match host.carrying() {
                Some(host) => host.attach(this.0, to.0, joint.as_deref(), place, seconds),
                None => Ok(()),
            })?
            .map_err(Error::runtime)
        },
    );
    let s = shared.clone();
    r.add_method("detach", move |lua, this, ()| {
        s.need_step("entity:detach")?;
        s.charge(lua, JOINT_WORK)?;
        s.host(|host| match host.carrying() {
            Some(host) => host.detach(this.0),
            None => Ok(()),
        })?
        .map_err(Error::runtime)
    });
    let s = shared.clone();
    r.add_method("joint_place", move |lua, this, joint: String| {
        s.charge(lua, JOINT_WORK)?;
        let place = s.host(|host| match host.carrying() {
            Some(host) => host.joint_place(this.0, &joint),
            None => host
                .transform(this.0)
                .ok_or_else(|| format!("entity {} no longer exists", this.0)),
        })?;
        let place = place.map_err(Error::runtime)?;
        (vector(place.translation), to_degrees(place.rotation)).into_lua_multi(lua)
    });
}

pub(crate) fn entity_fields(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let s = shared.clone();
    r.add_field_method_get("carrier", move |lua, this| {
        let carrier = s.host(|host| host.carrying().and_then(|host| host.carrier(this.0)))?;
        entity_or_nil(lua, carrier)
    });
}
