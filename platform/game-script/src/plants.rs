//! `plants`: what grows on the ground, to find it and to take it away.

use foundation::vec::Vec3;
use mlua::{Error, Lua, Table, Vector};

use crate::api::{Library, finite, vec3, vector};
use crate::shared::Shared;

/// A plant that stands somewhere.
#[derive(Clone, Debug, PartialEq)]
pub struct PlantFound {
    /// The name that the level gives its kind.
    pub kind: String,
    /// Its foot.
    pub at: Vec3,
    /// Times the size of its model.
    pub size: f32,
    /// Around the vertical, in radians.
    pub turn: f32,
}

/// What grows on the ground. See [`crate::GameHost::plants`].
pub trait PlantHost {
    /// Those with a foot nearer than `radius`, along the ground, the nearest first. Blades of
    /// grass are not told.
    fn plants_near(
        &mut self,
        at: Vec3,
        radius: f32,
        kind: Option<&str>,
    ) -> Result<Vec<PlantFound>, String>;

    /// Takes them away for good, grass as well. Returns those that were there.
    fn clear_plants(
        &mut self,
        at: Vec3,
        radius: f32,
        kind: Option<&str>,
    ) -> Result<Vec<PlantFound>, String>;
}

fn list(lua: &Lua, s: &Shared, found: &[PlantFound]) -> mlua::Result<Table> {
    s.charge(lua, u32::try_from(found.len()).unwrap_or(u32::MAX))?;
    let list = lua.create_table_with_capacity(found.len(), 0)?;
    for plant in found {
        let table = lua.create_table_with_capacity(0, 4)?;
        table.raw_set("kind", plant.kind.as_str())?;
        table.raw_set("at", vector(plant.at))?;
        table.raw_set("size", plant.size)?;
        table.raw_set("turn", plant.turn.to_degrees())?;
        list.raw_push(table)?;
    }
    Ok(list)
}

fn plants<R>(
    s: &Shared,
    run: impl FnOnce(&mut dyn PlantHost) -> Result<R, String>,
) -> mlua::Result<R> {
    s.host(|host| match host.plants() {
        Some(plants) => run(plants),
        None => Err("this game has no plants".to_owned()),
    })?
    .map_err(Error::runtime)
}

type Place = (Vector, f64, Option<String>);

pub(crate) fn library(lib: &Library<'_>) -> mlua::Result<()> {
    lib.add("near", |lua, s, (at, radius, kind): Place| {
        s.need_running("plants.near")?;
        s.charge(lua, 20)?;
        let (at, radius) = (vec3("the place", at)?, finite("the radius", radius)?);
        let found = plants(s, |plants| plants.plants_near(at, radius, kind.as_deref()))?;
        list(lua, s, &found)
    })?;
    lib.add("clear", |lua, s, (at, radius, kind): Place| {
        s.need_step("plants.clear")?;
        s.charge(lua, 50)?;
        let (at, radius) = (vec3("the place", at)?, finite("the radius", radius)?);
        let found = plants(s, |plants| plants.clear_plants(at, radius, kind.as_deref()))?;
        list(lua, s, &found)
    })
}
