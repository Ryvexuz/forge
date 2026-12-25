//! What scripts change about how things look while the game goes on: lights, colours, whether
//! something is seen at all, and running effects.

use std::rc::Rc;

use foundation::vec::Vec3;
use mlua::{Error, Table, UserDataFields, UserDataMethods, UserDataRegistry, Vector};

use crate::api::{EntityRef, Library, Options, fail, finite, vec3, vector};
use crate::host::EntityId;
use crate::shared::Shared;

/// What to change about a light. What is `None` stays as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LightChange {
    pub on: Option<bool>,
    /// Linear red, green and blue.
    pub color: Option<[f32; 3]>,
    pub intensity: Option<f32>,
    /// Metres. Directional lights have none.
    pub range: Option<f32>,
}

/// A light as it is now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightNow {
    pub on: bool,
    pub color: [f32; 3],
    pub intensity: f32,
    pub range: Option<f32>,
}

/// What to change about an effect. What is `None` stays as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EffectChange {
    /// New particles per second, next to what the effect itself says.
    pub amount: Option<f32>,
    pub size: Option<f32>,
    pub speed: Option<f32>,
    /// Linear red, green and blue, also of the particles that are there.
    pub tint: Option<[f32; 3]>,
    pub opacity: Option<f32>,
}

/// One thing about the look of an entity. An outer `None` goes back to how the level has it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Look {
    /// Whether it is seen, with all that hangs on it.
    Visible(bool),
    Light(Option<LightChange>),
    /// The colours of its model are multiplied by this.
    Tint(Option<[f32; 3]>),
    /// Light that the surface of its model gives off, besides what its materials do.
    Glow(Option<[f32; 3]>),
    /// Whether the effect that the level gave it makes new particles, and how.
    Effect(Option<(Option<bool>, EffectChange)>),
}

/// The look of things. See [`crate::GameHost::looks`].
///
/// With `everyone` a server tells the others, and saved games keep it. Otherwise only this computer
/// sees it.
pub trait LookHost {
    fn set_look(&mut self, entity: EntityId, look: Look, everyone: bool) -> Result<(), String>;
    /// Whether the entity itself is to be seen. It may hang on something that is not.
    fn is_visible(&self, entity: EntityId) -> Result<bool, String>;
    /// `None` if it has no light.
    fn light(&self, entity: EntityId) -> Result<Option<LightNow>, String>;
    /// Changes an effect that [`crate::GameHost::play_effect`] started. One that is over is no
    /// mistake.
    fn change_effect(&mut self, handle: u64, change: EffectChange, everyone: bool);
}

fn looks<R>(
    s: &Shared,
    run: impl FnOnce(&mut dyn LookHost) -> Result<R, String>,
) -> mlua::Result<R> {
    s.host(|host| match host.looks() {
        Some(looks) => run(looks),
        None => Err("this game has no looks to change".to_owned()),
    })?
    .map_err(Error::runtime)
}

fn set(s: &Shared, what: &str, id: EntityId, look: Look) -> mlua::Result<()> {
    s.need_running(what)?;
    // Nobody sees it twice.
    if s.is_replay() {
        return Ok(());
    }
    looks(s, |looks| looks.set_look(id, look, s.is_for_everyone()))
}

fn color(what: &str, value: Vector) -> mlua::Result<[f32; 3]> {
    Ok(vec3(what, value)?.max(Vec3::ZERO).to_array())
}

fn positive(options: &Options, key: &str) -> mlua::Result<Option<f32>> {
    let value = options.get::<f64>(key)?;
    let value = value.map(|value| finite(key, value)).transpose()?;
    Ok(value.map(|value| value.max(0.0)))
}

fn colored(options: &Options, key: &str) -> mlua::Result<Option<[f32; 3]>> {
    let value = options.get::<Vector>(key)?;
    value.map(|value| color(key, value)).transpose()
}

const EFFECT: [&str; 5] = ["amount", "size", "speed", "tint", "opacity"];

fn effect_change(options: &Options) -> mlua::Result<EffectChange> {
    Ok(EffectChange {
        amount: positive(options, "amount")?,
        size: positive(options, "size")?,
        speed: positive(options, "speed")?,
        tint: colored(options, "tint")?,
        opacity: positive(options, "opacity")?.map(|value| value.min(1.0)),
    })
}

pub(crate) fn entity_fields(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let s = shared.clone();
    r.add_field_method_get("visible", move |_, this| {
        looks(&s, |looks| looks.is_visible(this.0))
    });
    let s = shared.clone();
    r.add_field_method_set("visible", move |_, this, visible: bool| {
        set(&s, "entity.visible", this.0, Look::Visible(visible))
    });
}

pub(crate) fn entity_methods(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let s = shared.clone();
    r.add_method("set_light", move |_, this, change: Option<Table>| {
        let change = match change {
            None => None,
            Some(table) => {
                let options = Options::new(Some(table), &["on", "color", "intensity", "range"])?;
                Some(LightChange {
                    on: options.get("on")?,
                    color: colored(&options, "color")?,
                    intensity: positive(&options, "intensity")?,
                    range: positive(&options, "range")?,
                })
            }
        };
        set(&s, "entity:set_light", this.0, Look::Light(change))
    });
    let s = shared.clone();
    r.add_method("light", move |lua, this, ()| {
        let Some(light) = looks(&s, |looks| looks.light(this.0))? else {
            return Ok(None);
        };
        let table = lua.create_table()?;
        table.raw_set("on", light.on)?;
        table.raw_set("color", vector(Vec3::from_array(light.color)))?;
        table.raw_set("intensity", light.intensity)?;
        table.raw_set("range", light.range)?;
        Ok(Some(table))
    });
    let s = shared.clone();
    r.add_method("set_tint", move |_, this, tint: Option<Vector>| {
        let tint = tint.map(|tint| color("the tint", tint)).transpose()?;
        set(&s, "entity:set_tint", this.0, Look::Tint(tint))
    });
    let s = shared.clone();
    r.add_method("set_glow", move |_, this, glow: Option<Vector>| {
        let glow = glow.map(|glow| color("the glow", glow)).transpose()?;
        set(&s, "entity:set_glow", this.0, Look::Glow(glow))
    });
    let s = shared.clone();
    r.add_method("set_effect", move |_, this, change: Option<Table>| {
        let change = match change {
            None => None,
            Some(table) => {
                let known: Vec<&str> = EFFECT.into_iter().chain(["on"]).collect();
                let options = Options::new(Some(table), &known)?;
                Some((options.get("on")?, effect_change(&options)?))
            }
        };
        set(&s, "entity:set_effect", this.0, Look::Effect(change))
    });
}

/// Adds to the `effects` library.
pub(crate) fn effects(lib: &Library<'_>) -> mlua::Result<()> {
    lib.add("change", |_, s, (handle, change): (f64, Table)| {
        s.need_running("effects.change")?;
        let change = effect_change(&Options::new(Some(change), &EFFECT)?)?;
        if change == EffectChange::default() {
            return fail(format_args!("say what to change: {}", EFFECT.join(", ")));
        }
        if s.is_replay() {
            return Ok(());
        }
        let everyone = s.is_for_everyone();
        looks(s, |looks| {
            looks.change_effect(handle as u64, change, everyone);
            Ok(())
        })
    })
}
