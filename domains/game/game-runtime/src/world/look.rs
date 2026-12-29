//! What scripts change about how entities look: lights, colours, effects, and whether they are seen.
//!
//! Each change is a number under a name of its own among the values that an entity's animation graph
//! gets. So it goes the same ways as those: to the other players, also those who come later, into
//! saved games, and along with a thing whose part of the world is put away.
//!
//! Tint and glow are of the whole model or of one of its materials, and can take their time. Every
//! computer works out for itself how far they are, from the step in which they began. So do the
//! parameters of the materials of nodes that a model wears.

use std::collections::{BTreeMap, BTreeSet};

use game_script::{
    CameraChange, Coloring, EffectChange, EntityId, GraphValue, LightNow, Look, LookHost,
    MaterialChange,
};
use gpu::scene::{self, Paint};
use live_link::level_document::{self as level, Camera, Effect, GroundLayer, Light, LightKind};
use vfx::Tuning;

use super::effects::tuning_of;
use super::entities::{Entity, Seen};
use super::materials::{LoadedMaterial, ShownDress};
use super::models::Model;
use super::state::{STEP, World};

/// Names of looks begin with this, and no graph has such names.
pub(super) const LOOK: &str = "\u{3}";

const NAMES: [&str; 24] = [
    "visible",
    "light",
    "light r",
    "light g",
    "light b",
    "light intensity",
    "light range",
    "tint r",
    "tint g",
    "tint b",
    "glow r",
    "glow g",
    "glow b",
    "effect",
    "effect amount",
    "effect size",
    "effect speed",
    "effect r",
    "effect g",
    "effect b",
    "effect opacity",
    "camera fov",
    "camera focus",
    "camera stop",
];
/// The parameter of materials that lays them along a road.
const ALONG: &str = "along";

const VISIBLE: usize = 0;
const LIGHT: usize = 1;
const LIGHT_COLOR: usize = 2;
const INTENSITY: usize = 5;
const RANGE: usize = 6;
const TINT: usize = 7;
const GLOW: usize = 10;
const EFFECT: usize = 13;
const AMOUNT: usize = 14;
const EFFECT_COLOR: usize = 17;
const OPACITY: usize = 20;
const CAMERA: usize = 21;
const FOCUS: usize = 22;
const STOP: usize = 23;

/// What cutscenes change by keys: the name in their files, the place in [`NAMES`], and how many
/// numbers it has.
const SCENE_NAMES: [(&str, usize, usize); 16] = [
    ("visible", VISIBLE, 1),
    ("light", LIGHT, 1),
    ("light.color", LIGHT_COLOR, 3),
    ("light.intensity", INTENSITY, 1),
    ("light.range", RANGE, 1),
    ("tint", TINT, 3),
    ("glow", GLOW, 3),
    ("effect", EFFECT, 1),
    ("effect.amount", AMOUNT, 1),
    ("effect.size", AMOUNT + 1, 1),
    ("effect.speed", AMOUNT + 2, 1),
    ("effect.color", EFFECT_COLOR, 3),
    ("effect.opacity", OPACITY, 1),
    ("camera.fov", CAMERA, 1),
    ("camera.focus", FOCUS, 1),
    ("camera.stop", STOP, 1),
];

/// Values of cutscenes begin with this if they are a parameter of what a model wears.
pub const SCENE_MATERIAL: &str = "material.";

/// A look that a cutscene can change by its name there.
#[derive(Clone, Debug)]
pub(super) enum SceneLook {
    /// A place in [`NAMES`], and how many follow each other.
    Place(usize, usize),
    /// A parameter of the materials that a model wears.
    Material(String),
}

/// The names of the looks that a cutscene can change, and how many numbers each of them has.
pub fn scene_looks() -> impl Iterator<Item = (&'static str, usize)> {
    SCENE_NAMES.iter().map(|&(name, _, count)| (name, count))
}

/// How something looks with what a cutscene says of it, to show a level as one has it while no game
/// plays.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneDress {
    pub visible: bool,
    /// `None` while it is off, and without one.
    pub light: Option<Light>,
    pub camera: Option<Camera>,
    pub tint: [f32; 3],
    pub glow: [f32; 3],
    pub effect: Option<Tuning>,
    /// Parameters of the materials that it wears.
    pub values: Vec<gpu::scene::GraphValue>,
}

impl SceneDress {
    /// `light`, `effect` and `camera` are those of the level. Values that are no looks change nothing here.
    pub fn new<'a>(
        light: Option<&Light>,
        effect: Option<&Effect>,
        camera: Option<&Camera>,
        values: impl IntoIterator<Item = (&'a str, &'a [f32])>,
    ) -> Self {
        let mut worn = Worn::default();
        let mut given = Vec::new();
        for (name, value) in values {
            match SceneLook::named(name) {
                Some(SceneLook::Place(place, count)) if count == value.len() => {
                    worn.follow(place, count, Some(value));
                }
                Some(SceneLook::Material(name)) => {
                    given.push(gpu::scene::GraphValue::new(&name, value));
                }
                _ => {}
            }
        }
        Self {
            visible: worn.is_on(VISIBLE),
            light: light.and_then(|light| lit(Some(worn), light)),
            camera: camera.map(|camera| worn.camera(camera)),
            tint: worn.color(TINT, [1.0; 3]),
            glow: worn.color(GLOW, [0.0; 3]),
            effect: effect.map(|effect| worn.tune(tuning_of(effect))),
            values: given,
        }
    }
}

impl SceneLook {
    pub fn named(name: &str) -> Option<Self> {
        if let Some(parameter) = name.strip_prefix(SCENE_MATERIAL) {
            return Some(Self::Material(parameter.to_owned()));
        }
        let known = SCENE_NAMES.iter().find(|(known, ..)| *known == name);
        known.map(|&(_, place, count)| Self::Place(place, count))
    }
}

/// The numbers of a colour, after `tint ` or `glow `. The name of a material can follow after a colon.
const CHANNELS: [&str; 8] = [
    "r", "g", "b", "from r", "from g", "from b", "seconds", "since",
];
const SECONDS: usize = 6;
const SINCE: usize = 7;

/// Tint or glow, the place in [`CHANNELS`], and the material or nothing.
fn channel_of(name: &str) -> Option<(usize, usize, &str)> {
    let (name, material) = name.split_once(':').unwrap_or((name, ""));
    let (what, channel) = name.split_once(' ')?;
    let what = match what {
        "tint" => TINT,
        "glow" => GLOW,
        _ => return None,
    };
    let channel = CHANNELS.iter().position(|known| *known == channel)?;
    Some((what, channel, material))
}

fn channel_name(what: usize, channel: usize, material: &str) -> String {
    let what = if what == TINT { "tint" } else { "glow" };
    let colon = if material.is_empty() { "" } else { ":" };
    format!("{what} {}{colon}{material}", CHANNELS[channel])
}

/// The colour that a model or one of its materials has when nobody changes it.
const fn usual_color(what: usize) -> [f32; 3] {
    if what == TINT { [1.0; 3] } else { [0.0; 3] }
}

/// A colour that scripts gave, by the place in [`CHANNELS`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Coat([Option<f64>; CHANNELS.len()]);

impl Coat {
    fn seconds(&self) -> f64 {
        self.0[SECONDS].unwrap_or(0.0)
    }

    fn goal(&self) -> [Option<f32>; 3] {
        std::array::from_fn(|i| self.0[i].map(|value| value as f32))
    }

    /// The part of the way that it has come, unless it is there. `clock` is in steps.
    fn way(&self, clock: f64) -> Option<f32> {
        part_of(self.0[SINCE], self.seconds(), clock)
    }

    fn now(&self, usual: [f32; 3], clock: f64) -> [f32; 3] {
        let goal = self.goal();
        let goal: [f32; 3] = std::array::from_fn(|i| goal[i].unwrap_or(usual[i]));
        let Some(part) = self.way(clock) else {
            return goal;
        };
        std::array::from_fn(|i| {
            let from = self.0[3 + i].map_or(usual[i], |value| value as f32);
            from + (goal[i] - from) * part
        })
    }
}

/// How far something has come that began at a step and takes some seconds, from 0 to 1. `None` once
/// it is over.
fn part_of(since: Option<f64>, seconds: f64, clock: f64) -> Option<f32> {
    let passed = (clock - since.unwrap_or(f64::MIN)) * STEP;
    (seconds > 0.0 && passed < seconds).then(|| (passed / seconds).max(0.0) as f32)
}

/// Names of values are `value `, the place in [`Dye`], a space, the parameter, a colon and the
/// material of the model or nothing.
const VALUE: &str = "value ";
/// Names of materials are `wear `, the asset or nothing for the model's own, a colon and the
/// material of the model or nothing. One of them at most is on for each.
const WEAR: &str = "wear ";

/// A parameter of a material that scripts gave: its numbers, those that it comes from, the seconds
/// that this takes and the step in which it began.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Dye([Option<f64>; 10]);
const DYE_FROM: usize = 4;
const DYE_SECONDS: usize = 8;
const DYE_SINCE: usize = 9;

impl Dye {
    fn seconds(&self) -> f64 {
        self.0[DYE_SECONDS].unwrap_or(0.0)
    }

    /// See [`Coat::way`].
    fn way(&self, clock: f64) -> Option<f32> {
        part_of(self.0[DYE_SINCE], self.seconds(), clock)
    }

    /// Nothing if it is as usual.
    fn now(&self, usual: [f32; 4], clock: f64) -> Option<[f32; 4]> {
        let of = |first: usize| -> [f32; 4] {
            std::array::from_fn(|i| self.0[first + i].map_or(usual[i], |value| value as f32))
        };
        let goal = of(0);
        let Some(part) = self.way(clock) else {
            let given = self.0[..DYE_FROM].iter().any(Option::is_some);
            return given.then_some(goal);
        };
        let from = of(DYE_FROM);
        Some(std::array::from_fn(|i| {
            from[i] + (goal[i] - from[i]) * part
        }))
    }
}

/// The place in [`Dye`], the parameter, and the material of the model or nothing.
fn value_of(name: &str) -> Option<(usize, &str, &str)> {
    let (channel, name) = name.strip_prefix(VALUE)?.split_once(' ')?;
    let (parameter, part) = name.split_once(':')?;
    let channel = channel.parse().ok().filter(|channel| *channel < 10)?;
    Some((channel, parameter, part))
}

/// What was changed about one entity, by the place in [`NAMES`]. Colours of models that scripts
/// change are in [`Coat`] instead.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Worn([Option<f32>; NAMES.len()]);

impl Worn {
    /// Does what a cutscene says of a look, or with `None` takes it back.
    fn follow(&mut self, place: usize, count: usize, value: Option<&[f32]>) {
        for at in 0..count {
            self.0[place + at] = value.map(|value| match place {
                // Between on and off it is what is nearer.
                VISIBLE | LIGHT | EFFECT => f32::from(u8::from(value[at] >= 0.5)),
                _ => value[at].max(0.0),
            });
        }
    }

    /// This one, and below it another one.
    fn over(&self, other: &Self) -> Self {
        Self(std::array::from_fn(|place| {
            self.0[place].or(other.0[place])
        }))
    }

    fn color(&self, first: usize, usual: [f32; 3]) -> [f32; 3] {
        std::array::from_fn(|i| self.0[first + i].unwrap_or(usual[i]))
    }

    fn is_on(&self, name: usize) -> bool {
        self.0[name] != Some(0.0)
    }

    fn light(&self, light: &Light) -> LightNow {
        let range = match light.kind {
            LightKind::Directional => None,
            LightKind::Point { range } | LightKind::Spot { range, .. } => {
                Some(self.0[RANGE].unwrap_or(range))
            }
        };
        LightNow {
            on: self.is_on(LIGHT),
            color: self.color(LIGHT_COLOR, light.color),
            intensity: self.0[INTENSITY].unwrap_or(light.intensity),
            range,
        }
    }

    /// Focused at nothing, everything is sharp.
    pub fn camera(&self, camera: &Camera) -> Camera {
        let stop = self.0[STOP].unwrap_or(camera.stop);
        let focus = self.0[FOCUS].or(camera.focus);
        Camera {
            fov: self.0[CAMERA].unwrap_or(camera.fov).clamp(1.0, 179.0),
            focus: focus.filter(|focus| *focus > 0.0),
            stop: stop.clamp(*Camera::STOPS.start(), *Camera::STOPS.end()),
            ..*camera
        }
    }

    fn tune(&self, usual: Tuning) -> Tuning {
        let [r, g, b, a] = usual.tint;
        let [r, g, b] = self.color(EFFECT_COLOR, [r, g, b]);
        let of = |name: usize, usual: f32| self.0[name].unwrap_or(usual);
        Tuning {
            amount: match self.is_on(EFFECT) {
                true => of(AMOUNT, usual.amount),
                false => 0.0,
            },
            size: of(AMOUNT + 1, usual.size),
            speed: of(AMOUNT + 2, usual.speed),
            tint: [r, g, b, of(OPACITY, a)],
        }
    }
}

/// What a light is like to draw, or `None` while it is off.
pub(super) fn lit(worn: Option<Worn>, light: &Light) -> Option<Light> {
    let Some(worn) = worn else {
        return Some(light.clone());
    };
    let now = worn.light(light);
    let mut kind = light.kind;
    if let LightKind::Point { range } | LightKind::Spot { range, .. } = &mut kind {
        // Nothing divides by zero then.
        *range = now.range.unwrap_or(*range).max(0.01);
    }
    now.on.then_some(Light {
        kind,
        color: now.color,
        intensity: now.intensity,
        size: light.size,
        shadows: light.shadows,
    })
}

/// The looks of a level that are not as the level has them.
#[derive(Debug, Default)]
pub(super) struct Looks {
    /// By scripts.
    worn: BTreeMap<EntityId, Worn>,
    /// By cutscenes, which every computer plays by itself. They count more, and leave what is below
    /// as it is.
    scenes: BTreeMap<EntityId, Worn>,
    /// Tints and glows by scripts, for each material or for all, which is `""`.
    coats: BTreeMap<EntityId, BTreeMap<(usize, String), Coat>>,
    /// Materials by scripts, for each material of the model or for all, which is `""`. One without
    /// a name is the model's own.
    outfits: BTreeMap<EntityId, BTreeMap<String, String>>,
    /// Parameters by scripts, by the material of the model or `""`, and by their names.
    dyes: BTreeMap<EntityId, BTreeMap<(String, String), Dye>>,
    /// Those by cutscenes.
    scene_dyes: BTreeMap<EntityId, BTreeMap<String, Vec<f32>>>,
    /// The step that is shown, unless the server counts them.
    pub clock: f64,
}

impl Looks {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn forget(&mut self, entity: EntityId) {
        self.worn.remove(&entity);
        self.scenes.remove(&entity);
        self.coats.remove(&entity);
        self.outfits.remove(&entity);
        self.dyes.remove(&entity);
        self.scene_dyes.remove(&entity);
    }

    pub fn get(&self, entity: EntityId) -> Option<Worn> {
        match (self.scenes.get(&entity), self.worn.get(&entity)) {
            (Some(scene), Some(worn)) => Some(scene.over(worn)),
            (scene, worn) => scene.or(worn).copied(),
        }
    }

    fn coat(&self, entity: EntityId, what: usize, material: &str) -> Coat {
        let coats = self.coats.get(&entity);
        let coat = coats.and_then(|coats| coats.get(&(what, material.to_owned())));
        coat.copied().unwrap_or_default()
    }

    fn dye(&self, entity: EntityId, part: &str, parameter: &str) -> Dye {
        let dyes = self.dyes.get(&entity);
        let dye = dyes.and_then(|dyes| dyes.get(&(part.to_owned(), parameter.to_owned())));
        dye.copied().unwrap_or_default()
    }

    /// What was said about whether it is seen. Without that it is as the level has it.
    fn is_visible(&self, entity: EntityId) -> Option<bool> {
        let seen = self.get(entity)?.0[VISIBLE];
        seen.map(|seen| seen != 0.0)
    }
}

impl World {
    fn look_clock(&self) -> f64 {
        match self.party.tells() {
            true => self.party.step.into(),
            false => self.looks.clock,
        }
    }

    /// The camera of an entity with what scripts and cutscenes say of it.
    pub(super) fn camera_now(&self, entity: EntityId, camera: &Camera) -> Camera {
        let worn = self.looks.get(entity);
        worn.map_or(*camera, |worn| worn.camera(camera))
    }

    /// A value of an entity for later, with a name that may begin with [`LOOK`]. How a colour gets
    /// to where it goes only counts until it is there, and the step in which it began is said as
    /// how many have passed since.
    pub(super) fn kept_look(
        &self,
        entity: EntityId,
        name: &str,
        value: GraphValue,
    ) -> Option<GraphValue> {
        let Some((goes_on, began)) = self.on_the_way(entity, name) else {
            return Some(value);
        };
        goes_on.then_some(match value {
            GraphValue::Number(at) if began => GraphValue::Number(self.look_clock() - at),
            value => value,
        })
    }

    /// What [`Self::kept_look`] said, for an entity that is back.
    pub(super) fn look_again(&self, entity: EntityId, name: &str, value: GraphValue) -> GraphValue {
        match (self.on_the_way(entity, name), value) {
            (Some((_, true)), GraphValue::Number(passed)) => {
                GraphValue::Number(self.look_clock() - passed)
            }
            (_, value) => value,
        }
    }

    /// For a name that says how a colour gets to where it goes: whether it is not there yet, and
    /// whether this is the step in which it began.
    fn on_the_way(&self, entity: EntityId, name: &str) -> Option<(bool, bool)> {
        let look = name.strip_prefix(LOOK)?;
        let clock = self.look_clock();
        if let Some((what, channel, material)) = channel_of(look) {
            let coat = self.looks.coat(entity, what, material);
            return (channel >= 3).then(|| (coat.way(clock).is_some(), channel == SINCE));
        }
        let (channel, parameter, part) = value_of(look)?;
        let dye = self.looks.dye(entity, part, parameter);
        (channel >= DYE_FROM).then(|| (dye.way(clock).is_some(), channel == DYE_SINCE))
    }

    /// Factors for the colours of a model, and what it glows with.
    pub(super) fn colors(&self, entity: EntityId) -> ([f32; 3], [f32; 3]) {
        let coats = self.looks.coats.get(&entity);
        let scene = self.looks.scenes.get(&entity);
        let [tint, glow] = [TINT, GLOW].map(|what| {
            let usual = usual_color(what);
            let coat = coats.and_then(|coats| coats.get(&(what, String::new())));
            let color = coat.map_or(usual, |coat| coat.now(usual, self.look_clock()));
            scene.map_or(color, |scene| scene.color(what, color))
        });
        (tint, glow)
    }

    /// The materials of a model that differ from the rest of it, with what `colors` says about all.
    pub(super) fn paints(
        &self,
        entity: EntityId,
        model: &str,
        (tint, glow): ([f32; 3], [f32; 3]),
    ) -> Vec<Paint> {
        let coats = self.looks.coats.get(&entity).into_iter().flatten();
        let coats = coats.filter(|((_, material), _)| !material.is_empty());
        let mut out = Vec::<Paint>::new();
        for ((what, material), coat) in coats {
            let color = coat.now(usual_color(*what), self.look_clock());
            let model = self.assets.model(model);
            for index in model.into_iter().flat_map(|m| materials_named(m, material)) {
                let known = out.iter().position(|paint| paint.material == index);
                let known = known.unwrap_or_else(|| {
                    out.push(Paint {
                        material: index,
                        tint,
                        glow,
                    });
                    out.len() - 1
                });
                let paint = &mut out[known];
                for (i, value) in color.into_iter().enumerate() {
                    match *what {
                        TINT => paint.tint[i] *= value,
                        _ => paint.glow[i] += value,
                    }
                }
            }
        }
        out
    }

    /// The same as [`Self::is_hidden`], sooner for what hangs on nothing.
    pub(super) fn is_left_out(&self, entity: EntityId, seen: &Seen) -> bool {
        match seen.alone() {
            true => !self.looks.is_visible(entity).unwrap_or(true),
            false => self.is_hidden(entity),
        }
    }

    /// Whether neither scripts nor cutscenes have changed how its model looks, and it plays no
    /// clip. They may have hidden it.
    pub(super) fn is_as_it_was(&self, entity: EntityId) -> bool {
        let looks = &self.looks;
        !(looks.scenes.contains_key(&entity)
            || looks.coats.contains_key(&entity)
            || looks.outfits.contains_key(&entity)
            || self.animations.contains_key(&entity))
    }

    /// Whether the entity or something that it hangs on is not to be seen.
    pub(super) fn is_hidden(&self, entity: EntityId) -> bool {
        if self.looks.worn.is_empty() && self.looks.scenes.is_empty() && !self.entities.hides() {
            return false;
        }
        let mut next = Some(entity);
        while let Some(id) = next {
            let known = self.entities.get(id);
            let hidden = known.is_some_and(|known| known.components.hidden);
            if !self.looks.is_visible(id).unwrap_or(!hidden) {
                return true;
            }
            next = known.and_then(Entity::base);
        }
        false
    }

    /// Changes one thing about how an entity looks here.
    pub(super) fn wear(
        &mut self,
        entity: EntityId,
        name: &str,
        value: GraphValue,
    ) -> Result<(), String> {
        if let Some((what, channel, material)) = channel_of(name) {
            let coats = self.looks.coats.entry(entity).or_default();
            let coat = coats.entry((what, material.to_owned())).or_default();
            coat.0[channel] = match value {
                GraphValue::Number(value) => Some(value),
                _ => None,
            };
            return Ok(());
        }
        if let Some((channel, parameter, part)) = value_of(name) {
            let dyes = self.looks.dyes.entry(entity).or_default();
            let key = (part.to_owned(), parameter.to_owned());
            let dye = dyes.entry(key).or_default();
            dye.0[channel] = match value {
                GraphValue::Number(value) => Some(value),
                _ => None,
            };
            return Ok(());
        }
        if let Some((material, part)) = name.strip_prefix(WEAR).and_then(|n| n.split_once(':')) {
            let outfit = self.looks.outfits.entry(entity).or_default();
            if let GraphValue::Number(_) = value {
                outfit.insert(part.to_owned(), material.to_owned());
            } else if outfit.get(part).is_some_and(|worn| worn == material) {
                outfit.remove(part);
            }
            self.hold_tyres(entity);
            return Ok(());
        }
        let place = NAMES.iter().position(|known| *known == name);
        let place = place.ok_or_else(|| format!("nothing looks like `{name}`"))?;
        let worn = self.looks.worn.entry(entity).or_default();
        worn.0[place] = match value {
            GraphValue::Number(value) => Some(value as f32),
            _ => None,
        };
        self.retune(entity, place)
    }

    /// The effect of an entity is as its looks say, if one at this place changed that.
    fn retune(&mut self, entity: EntityId, place: usize) -> Result<(), String> {
        if (EFFECT..=OPACITY).contains(&place)
            && let Some(effect) = self.known(entity)?.components.effect.as_ref()
        {
            let worn = self.looks.get(entity).unwrap_or_default();
            self.effects.tune_own(entity, worn.tune(tuning_of(effect)));
        }
        Ok(())
    }

    /// What a cutscene does to how an entity looks. `None` takes it back.
    pub(super) fn set_scene_look(
        &mut self,
        entity: EntityId,
        look: SceneLook,
        value: Option<&[f32]>,
    ) -> Result<(), String> {
        let (place, count) = match look {
            SceneLook::Place(place, count) => (place, count),
            SceneLook::Material(parameter) => {
                let Some(value) = value else {
                    if let Some(dyes) = self.looks.scene_dyes.get_mut(&entity) {
                        dyes.remove(&parameter);
                    }
                    return Ok(());
                };
                self.wearing(entity, None, &parameter, value)?;
                let dyes = self.looks.scene_dyes.entry(entity).or_default();
                dyes.insert(parameter, value.to_vec());
                return Ok(());
            }
        };
        if let Some(value) = value {
            let known = self.known(entity)?;
            let parts = &known.components;
            let missing = match place {
                VISIBLE => None,
                LIGHT..=RANGE => parts.light.is_none().then_some("light"),
                TINT..EFFECT => parts.model.is_none().then_some("model"),
                CAMERA.. => parts.camera.is_none().then_some("camera"),
                _ => parts.effect.is_none().then_some("effect of its own"),
            };
            if let Some(missing) = missing {
                return Err(format!("`{}` has no {missing}", known.name));
            }
            if value.len() != count {
                return Err(format!("it takes {count} curves and not {}", value.len()));
            }
        }
        let worn = self.looks.scenes.entry(entity).or_default();
        worn.follow(place, count, value);
        if worn.0.iter().all(Option::is_none) {
            self.looks.scenes.remove(&entity);
        }
        self.retune(entity, place)
    }

    /// Ends what a cutscene does to a look. With `stays` it is as if a script had done it, for
    /// everybody and in saved games.
    pub(super) fn end_scene_look(
        &mut self,
        entity: EntityId,
        look: SceneLook,
        stays: bool,
    ) -> Result<(), String> {
        let (place, count) = match look {
            SceneLook::Place(place, count) => (place, count),
            SceneLook::Material(ref parameter) => {
                let dyes = self.looks.scene_dyes.get_mut(&entity);
                let last = dyes.and_then(|dyes| dyes.remove(parameter));
                return match last {
                    Some(last) if stays => {
                        self.dye(entity, None, parameter, Some(&last), 0.0, true)
                    }
                    _ => Ok(()),
                };
            }
        };
        let places = place..place + count;
        let scene = self.looks.scenes.get(&entity).copied().unwrap_or_default();
        self.set_scene_look(entity, look, None)?;
        match stays {
            true => {
                if let TINT | GLOW = place {
                    // It is there at once.
                    self.stop_fading(entity, place, "", true)?;
                }
                let changes = places.map(|place| (place, scene.0[place]));
                self.dress(entity, changes.collect(), true)
            }
            false => Ok(()),
        }
    }
}

/// Numbers for places in [`NAMES`] from `first` on. `None` takes back all of them.
fn numbers<const N: usize>(first: usize, values: Option<[f32; N]>) -> Vec<(usize, Option<f32>)> {
    (0..N)
        .map(|i| (first + i, values.map(|values| values[i])))
        .collect()
}

impl LookHost for World {
    fn set_look(&mut self, entity: EntityId, look: Look, everyone: bool) -> Result<(), String> {
        let known = self.known(entity)?;
        let parts = &known.components;
        let lacks = |what: &str| format!("`{}` has no {what}", known.name);
        let on = |on: bool| Some(f32::from(u8::from(on)));
        if let Look::Tint(coloring) | Look::Glow(coloring) = &look {
            let model = parts.model.as_ref().ok_or_else(|| lacks("model"))?;
            if let Some(material) = &coloring.material {
                self.has_part(&model.asset, material)?;
            }
            let what = if matches!(look, Look::Tint(_)) {
                TINT
            } else {
                GLOW
            };
            return self.paint(entity, what, coloring, everyone);
        }
        match &look {
            Look::Material { asset, part } => {
                return self.put_on_material(entity, asset.as_deref(), part.as_deref(), everyone);
            }
            Look::Parameter(MaterialChange {
                name,
                numbers,
                part,
                seconds,
            }) => {
                let (part, numbers) = (part.as_deref(), numbers.as_deref());
                return self.dye(entity, part, name, numbers, *seconds, everyone);
            }
            _ => {}
        }
        // What a script does not say stays as it is.
        let said = |place: usize, value: Option<f32>| value.map(|value| (place, Some(value)));
        let mut changes = Vec::new();
        match look {
            Look::Visible(visible) => {
                // Nothing to say where it is as the level has it.
                changes.push((VISIBLE, on(visible).filter(|_| visible == parts.hidden)));
            }
            Look::Light(light) => {
                let kind = parts.light.as_ref().ok_or_else(|| lacks("light"))?.kind;
                let Some(light) = light else {
                    changes.extend((LIGHT..=RANGE).map(|place| (place, None)));
                    return self.dress(entity, changes, everyone);
                };
                if light.range.is_some() && kind == LightKind::Directional {
                    return Err(format!("the light of `{}` reaches everything", known.name));
                }
                changes.extend(said(LIGHT, light.on.and_then(on)));
                changes.extend(said(INTENSITY, light.intensity));
                changes.extend(said(RANGE, light.range));
                changes.extend(
                    light
                        .color
                        .iter()
                        .flat_map(|c| numbers(LIGHT_COLOR, Some(*c))),
                );
            }
            Look::Camera(camera) => {
                if parts.camera.is_none() {
                    return Err(lacks("camera"));
                }
                let Some(CameraChange { fov, focus, stop }) = camera else {
                    changes.extend((CAMERA..=STOP).map(|place| (place, None)));
                    return self.dress(entity, changes, everyone);
                };
                for (place, value) in (CAMERA..).zip([fov, focus, stop]) {
                    changes.extend(said(place, value));
                }
            }
            // These are done.
            Look::Tint(_) | Look::Glow(_) | Look::Material { .. } | Look::Parameter(_) => {}
            Look::Effect(effect) => {
                if parts.effect.is_none() {
                    return Err(lacks("effect of its own"));
                }
                let Some((switch, effect)) = effect else {
                    changes.extend((EFFECT..=OPACITY).map(|place| (place, None)));
                    return self.dress(entity, changes, everyone);
                };
                let EffectChange {
                    amount,
                    size,
                    speed,
                    tint,
                    opacity,
                } = effect;
                changes.extend(said(EFFECT, switch.and_then(on)));
                for (place, value) in (AMOUNT..).zip([amount, size, speed]) {
                    changes.extend(said(place, value));
                }
                changes.extend(tint.iter().flat_map(|c| numbers(EFFECT_COLOR, Some(*c))));
                changes.extend(said(OPACITY, opacity));
            }
        }
        self.dress(entity, changes, everyone)
    }

    fn is_visible(&self, entity: EntityId) -> Result<bool, String> {
        let hidden = self.known(entity)?.components.hidden;
        Ok(self.looks.is_visible(entity).unwrap_or(!hidden))
    }

    fn light(&self, entity: EntityId) -> Result<Option<LightNow>, String> {
        let light = self.known(entity)?.components.light.as_ref();
        let worn = self.looks.get(entity).unwrap_or_default();
        Ok(light.map(|light| worn.light(light)))
    }

    fn camera(&self, entity: EntityId) -> Result<Option<Camera>, String> {
        let camera = self.known(entity)?.components.camera.as_ref();
        Ok(camera.map(|camera| self.camera_now(entity, camera)))
    }

    fn change_effect(&mut self, handle: u64, change: EffectChange, everyone: bool) {
        self.effects.tune(handle, &change);
        if self.party.tells() && everyone {
            self.party.news.tuned.push((handle, change));
        }
    }
}

/// Its materials of this name, which several can have.
/// The numbers of the materials of a model that have a name.
pub fn materials_named<'a>(model: &'a Model, name: &'a str) -> impl Iterator<Item = u32> + 'a {
    let all = (0..).zip(&model.document.materials);
    all.filter(move |(_, material)| material.name.as_deref() == Some(name))
        .map(|(index, _)| index)
}

/// For messages.
pub(super) fn names_of(model: &Model) -> String {
    let all = model.document.materials.iter();
    let names: BTreeSet<&str> = all.filter_map(|m| m.name.as_deref()).collect();
    if names.is_empty() {
        return "and its materials have no names".to_owned();
    }
    let names: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
    format!("only {}", names.join(", "))
}

impl World {
    /// Gives a model or one of its materials a colour, at once or bit by bit.
    fn paint(
        &mut self,
        entity: EntityId,
        what: usize,
        coloring: &Coloring,
        everyone: bool,
    ) -> Result<(), String> {
        let material = coloring.material.as_deref().unwrap_or_default();
        let coat = self.looks.coat(entity, what, material);
        let goal = coloring.color.map_or([None; 3], |color| color.map(Some));
        let seconds = coloring.seconds;
        if seconds > 0.0 {
            // Whoever says it in every step does not begin anew each time.
            if coat.goal() == goal && coat.seconds() > 0.0 {
                return Ok(());
            }
            let clock = self.look_clock();
            let from = coat.now(usual_color(what), clock);
            let way = from.map(f64::from).into_iter();
            let way = way.chain([f64::from(seconds), clock]);
            for (channel, value) in (3..).zip(way) {
                let name = channel_name(what, channel, material);
                self.put_on(entity, &name, Some(value), everyone)?;
            }
        } else {
            self.stop_fading(entity, what, material, everyone)?;
        }
        for (channel, value) in goal.into_iter().enumerate() {
            let name = channel_name(what, channel, material);
            self.put_on(entity, &name, value.map(f64::from), everyone)?;
        }
        Ok(())
    }

    /// The next colour is there at once.
    fn stop_fading(
        &mut self,
        entity: EntityId,
        what: usize,
        material: &str,
        everyone: bool,
    ) -> Result<(), String> {
        if self.looks.coat(entity, what, material).seconds() > 0.0 {
            let name = channel_name(what, SECONDS, material);
            self.put_on(entity, &name, Some(0.0), everyone)?;
        }
        Ok(())
    }

    fn put_on(
        &mut self,
        entity: EntityId,
        name: &str,
        value: Option<f64>,
        everyone: bool,
    ) -> Result<(), String> {
        let value = value.map_or(GraphValue::Switch(false), GraphValue::Number);
        let name = format!("{LOOK}{name}");
        game_script::GameHost::set_graph_value(self, entity, &name, value, everyone)
    }

    fn dress(
        &mut self,
        entity: EntityId,
        changes: Vec<(usize, Option<f32>)>,
        everyone: bool,
    ) -> Result<(), String> {
        for (place, value) in changes {
            self.put_on(entity, NAMES[place], value.map(f64::from), everyone)?;
        }
        Ok(())
    }
}

/// What a model wears by the names of its materials: as the level says, or else as scripts do.
fn outfit<'a>(
    model: &'a level::Model,
    scripts: Option<&'a BTreeMap<String, String>>,
) -> BTreeMap<&'a str, &'a str> {
    let all = model.materials.iter().chain(scripts.into_iter().flatten());
    all.map(|(part, material)| (part.as_str(), material.as_str()))
        .collect()
}

impl World {
    /// Whether a model has a material of this name.
    fn has_part(&self, name: &str, part: &str) -> Result<(), String> {
        let model = self.assets.model(name);
        let model = model.ok_or_else(|| format!("model `{name}` is not loaded"))?;
        if materials_named(model, part).next().is_some() {
            return Ok(());
        }
        let known = names_of(model);
        Err(format!("model `{name}` has no material `{part}`, {known}"))
    }

    /// What a model wears in place of its materials. `cut` is for one in pieces, which has another
    /// material for its inside, and that stays.
    pub(super) fn dresses<'a>(
        &'a self,
        entity: EntityId,
        model: &'a level::Model,
        cut: bool,
    ) -> Vec<ShownDress<'a>> {
        let scripts = self.looks.outfits.get(&entity);
        if model.materials.is_empty() && scripts.is_none_or(BTreeMap::is_empty) {
            return Vec::new();
        }
        let Some(file) = self.assets.model(&model.asset) else {
            return Vec::new();
        };
        let outfit = outfit(model, scripts);
        let dyes = self.looks.dyes.get(&entity);
        let all = outfit.get("").copied().unwrap_or_default();
        // By the number of the material: what it wears, and its name.
        let mut parts = BTreeMap::new();
        for (part, material) in outfit.iter().filter(|(part, _)| !part.is_empty()) {
            parts.extend(materials_named(file, part).map(|index| (index, (*material, *part))));
        }
        // One that keeps its own material does not get that of all others.
        let bare = parts.values().any(|(material, _)| material.is_empty());
        let one_by_one = cut || bare;
        if !all.is_empty() {
            for (part, _) in dyes.into_iter().flat_map(BTreeMap::keys) {
                for index in materials_named(file, part) {
                    parts.entry(index).or_insert((all, part));
                }
            }
            if one_by_one {
                for index in 0..file.document.materials.len() as u32 {
                    parts.entry(index).or_insert((all, ""));
                }
            }
        }
        let road = super::laid::is_road(&model.asset);
        let rest = (!all.is_empty() && !one_by_one).then_some((None, (all, "")));
        let parts = parts.into_iter().map(|(index, worn)| (Some(index), worn));
        (rest.into_iter().chain(parts))
            .filter(|(_, (material, _))| !material.is_empty())
            .map(|(index, (material, part))| ShownDress {
                part: index,
                material,
                values: match self.level.materials.get(material) {
                    Some(loaded) => {
                        let mut values = self.dyed(entity, part, loaded);
                        let told = |value: &scene::GraphValue| &*value.name == ALONG;
                        if road && !values.iter().any(told) && loaded.takes(ALONG, &[1.0]).is_ok() {
                            values.push(scene::GraphValue::new(ALONG, &[1.0]));
                        }
                        values
                    }
                    None => Vec::new(),
                },
            })
            .collect()
    }

    /// Tells the physics how well tyres hold on a thing by the material that it wears, and on what it
    /// is a part of.
    pub(super) fn hold_tyres(&mut self, entity: EntityId) {
        let mut next = Some(entity);
        while let Some(id) = next {
            let Some(known) = self.entities.get(id) else {
                return;
            };
            next = known.parent;
            if known.components.collider.is_some() {
                let grip = self.feel_of(id).and_then(|layer| layer.grip);
                // A material with one that cannot be is not read.
                let _ = self.bodies.physics.set_grip(id, grip);
            }
        }
    }

    /// What a thing is like to touch by the material of nodes that it wears: the one of its whole
    /// model, or else the first one. How it slides and throws back is up to its collider.
    pub(super) fn feel_of(&self, entity: EntityId) -> Option<GroundLayer> {
        let feels = |id: EntityId| {
            let model = self.entities.get(id)?.components.model.as_ref()?;
            let worn = outfit(model, self.looks.outfits.get(&id));
            let mut worn = worn.into_values().filter(|name| !name.is_empty());
            let name = worn.next()?;
            Some((name.to_owned(), self.level.materials.get(name)?))
        };
        // The model can be on a part of what has the collider.
        let (name, material) =
            feels(entity).or_else(|| self.entities.subtree(entity).into_iter().find_map(feels))?;
        let mut layer = GroundLayer::new(name);
        let parts = self.entities.get(entity).map(|entity| &entity.components);
        if let Some(collider) = parts.and_then(|parts| parts.collider.as_ref()) {
            layer.friction = collider.friction;
            layer.bounce = collider.bounce;
        }
        material.fill(&mut layer);
        Some(layer)
    }

    /// The parameters of a material that are not as in its file, on one material of a model.
    fn dyed(
        &self,
        entity: EntityId,
        part: &str,
        material: &LoadedMaterial,
    ) -> Vec<gpu::scene::GraphValue> {
        let dyes = self.looks.dyes.get(&entity).into_iter().flatten();
        let clock = self.look_clock();
        // What is said about this one comes after what is said about all.
        let dyes = dyes.filter(|((of, _), _)| of.is_empty() || of == part);
        let dyes = dyes.filter_map(|((_, parameter), dye)| {
            let (usual, count) = material.usual(parameter)?;
            let now = dye.now(usual, clock)?;
            Some(gpu::scene::GraphValue::new(parameter, &now[..count]))
        });
        let scene = self.looks.scene_dyes.get(&entity).into_iter().flatten();
        let scene = scene.map(|(parameter, value)| gpu::scene::GraphValue::new(parameter, value));
        dyes.chain(scene).collect()
    }

    /// The materials that a thing wears and that have this parameter, for one material of its model
    /// or for all.
    fn wearing(
        &self,
        entity: EntityId,
        part: Option<&str>,
        parameter: &str,
        numbers: &[f32],
    ) -> Result<Vec<&LoadedMaterial>, String> {
        let known = self.known(entity)?;
        let model = known.components.model.as_ref();
        let model = model.ok_or_else(|| format!("`{}` has no model", known.name))?;
        let outfit = outfit(model, self.looks.outfits.get(&entity));
        let worn: Vec<&str> = match part {
            Some(part) => {
                self.has_part(&model.asset, part)?;
                let one = outfit.get(part).or_else(|| outfit.get(""));
                one.copied().into_iter().collect()
            }
            None => outfit.into_values().collect(),
        };
        let worn = worn.into_iter().filter_map(|name| {
            let material = self.level.materials.get(name)?;
            Some((name, &**material))
        });
        let mut found = Vec::new();
        let mut wrong = None;
        for (name, material) in worn {
            match material.takes(parameter, numbers) {
                Ok(()) => found.push(material),
                Err(why) => wrong = wrong.or(Some(format!("`{name}` has {why}"))),
            }
        }
        match (found.is_empty(), wrong) {
            (false, _) => Ok(found),
            (true, Some(wrong)) => Err(wrong),
            (true, None) => Err(format!(
                "`{}` wears no material of nodes there, so it has no parameters",
                known.name
            )),
        }
    }

    /// Puts a material on a model or on one of its materials. An empty name is for the model's own,
    /// and `None` for what the level has there.
    fn put_on_material(
        &mut self,
        entity: EntityId,
        asset: Option<&str>,
        part: Option<&str>,
        everyone: bool,
    ) -> Result<(), String> {
        let known = self.known(entity)?;
        let model = known.components.model.as_ref();
        let model = model.ok_or_else(|| format!("`{}` has no model", known.name))?;
        if let Some(part) = part {
            self.has_part(&model.asset, part)?;
        }
        if let Some(asset) = asset.filter(|asset| !asset.is_empty())
            && !self.level.materials.contains_key(asset)
        {
            return Err(format!("the level has no material `{asset}`"));
        }
        let part = part.unwrap_or_default();
        let name = |asset: &str| format!("{WEAR}{asset}:{part}");
        let before = self.looks.outfits.get(&entity);
        let before = before.and_then(|outfit| outfit.get(part)).cloned();
        if before.as_deref() == asset {
            return Ok(());
        }
        if let Some(before) = before {
            self.put_on(entity, &name(&before), None, everyone)?;
        }
        match asset {
            Some(asset) => self.put_on(entity, &name(asset), Some(1.0), everyone),
            None => Ok(()),
        }
    }

    /// Gives a parameter of what a thing wears another value, at once or bit by bit.
    fn dye(
        &mut self,
        entity: EntityId,
        part: Option<&str>,
        parameter: &str,
        numbers: Option<&[f32]>,
        seconds: f32,
        everyone: bool,
    ) -> Result<(), String> {
        // Whether it is there matters also for going back.
        let probe = numbers.unwrap_or(&[0.0]);
        let materials = self.wearing(entity, part, parameter, probe)?;
        let usual = materials.iter().find_map(|m| m.usual(parameter));
        let (usual, count) = usual.unwrap_or_default();
        let part = part.unwrap_or_default();
        let mut goal = [None; DYE_FROM];
        match numbers {
            // Gray, and as much alpha as before.
            Some([one]) => goal[..count.min(3)].fill(Some(f64::from(*one))),
            Some(all) => {
                for (goal, value) in goal.iter_mut().zip(all) {
                    *goal = Some(f64::from(*value));
                }
            }
            None => {}
        }
        let old = self.looks.dye(entity, part, parameter);
        let name = |channel: usize| format!("{VALUE}{channel} {parameter}:{part}");
        if seconds > 0.0 {
            // Whoever says it in every step does not begin anew each time.
            if old.0[..DYE_FROM] == goal && old.seconds() > 0.0 {
                return Ok(());
            }
            let clock = self.look_clock();
            let from = old.now(usual, clock).unwrap_or(usual);
            for (i, from) in from.into_iter().enumerate().take(count) {
                let from = Some(f64::from(from));
                self.put_on(entity, &name(DYE_FROM + i), from, everyone)?;
            }
            let seconds = Some(f64::from(seconds));
            self.put_on(entity, &name(DYE_SECONDS), seconds, everyone)?;
            self.put_on(entity, &name(DYE_SINCE), Some(clock), everyone)?;
        } else if old.seconds() > 0.0 {
            self.put_on(entity, &name(DYE_SECONDS), Some(0.0), everyone)?;
        }
        for (i, goal) in goal.into_iter().enumerate().take(count) {
            self.put_on(entity, &name(i), goal, everyone)?;
        }
        Ok(())
    }
}
