//! `water`: where the surface of water is, and how things are in it.

use std::rc::Rc;

use foundation::vec::Vec3;
use mlua::{UserDataFields, UserDataRegistry, Vector};

use crate::api::{EntityRef, Library, entity, vec3, vector};
use crate::host::EntityId;
use crate::shared::Shared;

/// Asking for the surface counts as so many lines of a script.
const WORK: u32 = 5;

/// The surface of water above or below a place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaterSpot {
    /// The entity that is the sea, a lake or a river.
    pub entity: EntityId,
    /// Of the surface with its waves.
    pub height: f32,
    /// Away from the water, of length one.
    pub normal: Vec3,
    /// How fast the water moves, in metres per second.
    pub flow: Vec3,
}

/// How something is in the water.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InWater {
    pub entity: EntityId,
    /// The part of it that is below the surface, from 0 to 1.
    pub share: f32,
    /// A character that the water carries, and that does not stand on anything.
    pub swims: bool,
}

/// The water of a level. See [`crate::GameHost::water`].
pub trait WaterHost {
    /// `None` where there is no water, and below its ground.
    fn water_at(&self, at: Vec3) -> Option<WaterSpot>;

    /// As it was at the last step. `None` for what is not in any.
    fn in_water(&mut self, entity: EntityId) -> Option<InWater>;
}

pub(crate) fn library(lib: &Library<'_>) -> mlua::Result<()> {
    lib.add("at", |lua, s, at: Vector| {
        s.charge(lua, WORK)?;
        let at = vec3("the place", at)?;
        let found = s.host(|host| host.water().and_then(|water| water.water_at(at)))?;
        let Some(found) = found else {
            return Ok(None);
        };
        let table = lua.create_table_with_capacity(0, 5)?;
        table.raw_set("height", found.height)?;
        table.raw_set("depth", found.height - at.y)?;
        table.raw_set("normal", vector(found.normal))?;
        table.raw_set("flow", vector(found.flow))?;
        table.raw_set("entity", entity(lua, found.entity)?)?;
        Ok(Some(table))
    })
}

pub(crate) fn entity_fields(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let know = |s: &Shared, id: EntityId| s.host(|host| host.water()?.in_water(id));
    let s = shared.clone();
    r.add_field_method_get("swimming", move |_, this| {
        Ok(know(&s, this.0)?.is_some_and(|now| now.swims))
    });
    let s = shared.clone();
    r.add_field_method_get("submerged", move |_, this| {
        Ok(know(&s, this.0)?.map_or(0.0, |now| now.share))
    });
}
