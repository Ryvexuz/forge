//! What scripts change about how things look while the game goes on: lights, colours, whether
//! something is seen at all, and running effects.

use std::rc::Rc;

use foundation::vec::Vec3;
use live_link::level_document::Camera;
use mlua::{Error, Table, UserDataFields, UserDataMethods, UserDataRegistry, Value, Vector};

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

/// What to change about a camera. What is `None` stays as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CameraChange {
    /// Upright field of view in degrees.
    pub fov: Option<f32>,
    /// How many metres away things are sharp. All are at zero.
    pub focus: Option<f32>,
    pub stop: Option<f32>,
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

/// A colour for a model.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Coloring {
    /// Linear red, green and blue, or `None` for how the model is.
    pub color: Option<[f32; 3]>,
    /// The name of one of its materials. Otherwise all, next to what is said about each.
    pub material: Option<String>,
    /// How long it takes to get from the colour of now to this one.
    pub seconds: f32,
}

/// Another value for a parameter of the materials that a model wears.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MaterialChange {
    pub name: String,
    /// One to four numbers, or `None` for how the material has it.
    pub numbers: Option<Vec<f32>>,
    /// Only on this one of the materials of the model.
    pub part: Option<String>,
    /// How long it takes to get there from the value of now.
    pub seconds: f32,
}

/// One thing about the look of an entity. An outer `None` goes back to how the level has it.
#[derive(Clone, Debug, PartialEq)]
pub enum Look {
    /// Whether it is seen, with all that hangs on it.
    Visible(bool),
    Light(Option<LightChange>),
    Camera(Option<CameraChange>),
    /// The colours of its model are multiplied by this.
    Tint(Coloring),
    /// Light that the surface of its model gives off, besides what its materials do.
    Glow(Coloring),
    /// What its model wears.
    Material {
        /// A material of the level, or an empty name for what the model has itself.
        asset: Option<String>,
        /// In place of the material of this name, or else of all that wear nothing else.
        part: Option<String>,
    },
    Parameter(MaterialChange),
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
    /// Its camera as it is now. `None` if it has none.
    fn camera(&self, entity: EntityId) -> Result<Option<Camera>, String>;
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

fn coloring(
    what: &str,
    (value, options): (Option<Vector>, Option<Table>),
) -> mlua::Result<Coloring> {
    let options = Options::new(options, &["material", "seconds"])?;
    Ok(Coloring {
        color: value.map(|value| color(what, value)).transpose()?,
        material: options.get("material")?,
        seconds: positive(&options, "seconds")?.unwrap_or(0.0),
    })
}

/// A number, a vector, or a list of one to four numbers.
fn numbers(what: &str, value: Value) -> mlua::Result<Option<Vec<f32>>> {
    let all = match value {
        Value::Nil => return Ok(None),
        Value::Integer(value) => vec![value as f64],
        Value::Number(value) => vec![value],
        Value::Vector(value) => return Ok(Some(vec3(what, value)?.to_array().to_vec())),
        Value::Table(list) => list.sequence_values().collect::<mlua::Result<Vec<f64>>>()?,
        _ => Vec::new(),
    };
    if !(1..=4).contains(&all.len()) {
        return fail(format_args!(
            "{what} has to be a number, a vector or a list of up to four numbers"
        ));
    }
    let all = all.into_iter().map(|v| finite(what, v));
    all.collect::<mlua::Result<_>>().map(Some)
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
    r.add_method("set_camera", move |_, this, change: Option<Table>| {
        let change = match change {
            None => None,
            Some(table) => {
                let options = Options::new(Some(table), &["fov", "focus", "stop"])?;
                let within = |key: &str, least: f32, most: f32| {
                    let value = positive(&options, key)?;
                    Ok::<_, Error>(value.map(|value| value.clamp(least, most)))
                };
                Some(CameraChange {
                    fov: within("fov", 1.0, 179.0)?,
                    focus: positive(&options, "focus")?,
                    stop: within("stop", *Camera::STOPS.start(), *Camera::STOPS.end())?,
                })
            }
        };
        set(&s, "entity:set_camera", this.0, Look::Camera(change))
    });
    let s = shared.clone();
    r.add_method("camera", move |lua, this, ()| {
        let Some(camera) = looks(&s, |looks| looks.camera(this.0))? else {
            return Ok(None);
        };
        let table = lua.create_table()?;
        table.raw_set("fov", camera.fov)?;
        table.raw_set("focus", camera.focus.unwrap_or(0.0))?;
        table.raw_set("stop", camera.stop)?;
        Ok(Some(table))
    });
    let s = shared.clone();
    r.add_method("set_tint", move |_, this, tint: (Option<Vector>, _)| {
        let tint = coloring("the tint", tint)?;
        set(&s, "entity:set_tint", this.0, Look::Tint(tint))
    });
    let s = shared.clone();
    r.add_method("set_glow", move |_, this, glow: (Option<Vector>, _)| {
        let glow = coloring("the glow", glow)?;
        set(&s, "entity:set_glow", this.0, Look::Glow(glow))
    });
    let s = shared.clone();
    r.add_method(
        "set_material",
        move |_, this, (asset, options): (Option<String>, Option<Table>)| {
            let options = Options::new(options, &["on"])?;
            let part = options.get("on")?;
            set(
                &s,
                "entity:set_material",
                this.0,
                Look::Material { asset, part },
            )
        },
    );
    let s = shared.clone();
    r.add_method(
        "set_material_value",
        move |_, this, (name, value, options): (String, Value, Option<Table>)| {
            let options = Options::new(options, &["on", "seconds"])?;
            let change = MaterialChange {
                numbers: numbers(&format!("`{name}`"), value)?,
                part: options.get("on")?,
                seconds: positive(&options, "seconds")?.unwrap_or(0.0),
                name,
            };
            let look = Look::Parameter(change);
            set(&s, "entity:set_material_value", this.0, look)
        },
    );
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
