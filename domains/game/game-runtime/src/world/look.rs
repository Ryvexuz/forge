//! What scripts change about how entities look: lights, colours, effects, and whether they are seen.
//!
//! Each change is a number under a name of its own among the values that an entity's animation graph
//! gets. So it goes the same ways as those: to the other players, also those who come later, into
//! saved games, and along with a thing whose part of the world is put away.

use std::collections::BTreeMap;

use game_script::{EffectChange, EntityId, GraphValue, LightNow, Look, LookHost};
use live_link::level_document::{Effect, Light, LightKind};
use vfx::Tuning;

use super::effects::tuning_of;
use super::entities::Entity;
use super::state::World;

/// Names of looks begin with this, and no graph has such names.
pub(super) const LOOK: &str = "\u{3}";

const NAMES: [&str; 21] = [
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
];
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

/// What cutscenes change by keys: the name in their files, the place in [`NAMES`], and how many
/// numbers it has.
const SCENE_NAMES: [(&str, usize, usize); 13] = [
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
];

/// A look that a cutscene can change by its name there.
#[derive(Clone, Copy, Debug)]
pub(super) struct SceneLook {
    place: usize,
    count: usize,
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
    pub tint: [f32; 3],
    pub glow: [f32; 3],
    pub effect: Option<Tuning>,
}

impl SceneDress {
    /// `light` and `effect` are those of the level. Values that are no looks change nothing here.
    pub fn new<'a>(
        light: Option<&Light>,
        effect: Option<&Effect>,
        values: impl IntoIterator<Item = (&'a str, &'a [f32])>,
    ) -> Self {
        let mut worn = Worn::default();
        for (name, value) in values {
            if let Some(look) = SceneLook::named(name).filter(|look| look.count == value.len()) {
                worn.follow(look, Some(value));
            }
        }
        Self {
            visible: worn.is_on(VISIBLE),
            light: light.and_then(|light| lit(Some(worn), light)),
            tint: worn.color(TINT, [1.0; 3]),
            glow: worn.color(GLOW, [0.0; 3]),
            effect: effect.map(|effect| worn.tune(tuning_of(effect))),
        }
    }
}

impl SceneLook {
    pub fn named(name: &str) -> Option<Self> {
        let known = SCENE_NAMES.iter().find(|(known, ..)| *known == name);
        known.map(|&(_, place, count)| Self { place, count })
    }
}

/// What was changed about one entity, by the place in [`NAMES`].
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Worn([Option<f32>; NAMES.len()]);

impl Worn {
    /// Does what a cutscene says of a look, or with `None` takes it back.
    fn follow(&mut self, SceneLook { place, count }: SceneLook, value: Option<&[f32]>) {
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
}

impl Looks {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn forget(&mut self, entity: EntityId) {
        self.worn.remove(&entity);
        self.scenes.remove(&entity);
    }

    pub fn get(&self, entity: EntityId) -> Option<Worn> {
        match (self.scenes.get(&entity), self.worn.get(&entity)) {
            (Some(scene), Some(worn)) => Some(scene.over(worn)),
            (scene, worn) => scene.or(worn).copied(),
        }
    }

    /// Factors for the colours of a model, and what it glows with.
    pub fn colors(&self, entity: EntityId) -> ([f32; 3], [f32; 3]) {
        self.get(entity).map_or(([1.0; 3], [0.0; 3]), |worn| {
            (worn.color(TINT, [1.0; 3]), worn.color(GLOW, [0.0; 3]))
        })
    }

    pub fn is_hidden(&self, entity: EntityId) -> bool {
        self.get(entity).is_some_and(|worn| !worn.is_on(VISIBLE))
    }
}

impl World {
    /// Whether the entity or something that it hangs on is not to be seen.
    pub(super) fn is_hidden(&self, entity: EntityId) -> bool {
        if self.looks.worn.is_empty() && self.looks.scenes.is_empty() {
            return false;
        }
        let mut next = Some(entity);
        while let Some(id) = next {
            if self.looks.is_hidden(id) {
                return true;
            }
            next = self.entities.get(id).and_then(Entity::base);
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
        if place >= EFFECT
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
        let SceneLook { place, count } = look;
        if let Some(value) = value {
            let known = self.known(entity)?;
            let parts = &known.components;
            let missing = match place {
                VISIBLE => None,
                LIGHT..=RANGE => parts.light.is_none().then_some("light"),
                TINT..EFFECT => parts.model.is_none().then_some("model"),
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
        worn.follow(look, value);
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
        let places = look.place..look.place + look.count;
        let scene = self.looks.scenes.get(&entity).copied().unwrap_or_default();
        self.set_scene_look(entity, look, None)?;
        match stays {
            true => {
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
        // What a script does not say stays as it is.
        let said = |place: usize, value: Option<f32>| value.map(|value| (place, Some(value)));
        let mut changes = Vec::new();
        match look {
            Look::Visible(visible) => {
                // As the level has it.
                changes.push((VISIBLE, on(visible).filter(|_| !visible)));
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
            Look::Tint(color) | Look::Glow(color) => {
                if parts.model.is_none() {
                    return Err(lacks("model"));
                }
                let first = if matches!(look, Look::Tint(_)) {
                    TINT
                } else {
                    GLOW
                };
                changes.extend(numbers(first, color));
            }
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
        self.known(entity)?;
        Ok(!self.looks.is_hidden(entity))
    }

    fn light(&self, entity: EntityId) -> Result<Option<LightNow>, String> {
        let light = self.known(entity)?.components.light.as_ref();
        let worn = self.looks.get(entity).unwrap_or_default();
        Ok(light.map(|light| worn.light(light)))
    }

    fn change_effect(&mut self, handle: u64, change: EffectChange, everyone: bool) {
        self.effects.tune(handle, &change);
        if self.party.tells() && everyone {
            self.party.news.tuned.push((handle, change));
        }
    }
}

impl World {
    fn dress(
        &mut self,
        entity: EntityId,
        changes: Vec<(usize, Option<f32>)>,
        everyone: bool,
    ) -> Result<(), String> {
        for (place, value) in changes {
            let value = value.map_or(GraphValue::Switch(false), |v| GraphValue::Number(v.into()));
            let name = format!("{LOOK}{}", NAMES[place]);
            game_script::GameHost::set_graph_value(self, entity, &name, value, everyone)?;
        }
        Ok(())
    }
}
