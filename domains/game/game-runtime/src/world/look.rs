//! What scripts change about how entities look: lights, colours, effects, and whether they are seen.
//!
//! Each change is a number under a name of its own among the values that an entity's animation graph
//! gets. So it goes the same ways as those: to the other players, also those who come later, into
//! saved games, and along with a thing whose part of the world is put away.

use std::collections::BTreeMap;

use game_script::{EffectChange, EntityId, GraphValue, LightNow, Look, LookHost};
use live_link::level_document::{Light, LightKind};
use vfx::Tuning;

use super::effects::tuning_of;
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

/// What scripts changed about one entity, by the place in [`NAMES`].
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Worn([Option<f32>; NAMES.len()]);

impl Worn {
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
pub(super) fn lit(worn: Option<&Worn>, light: &Light) -> Option<Light> {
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
pub(super) struct Looks(BTreeMap<EntityId, Worn>);

impl Looks {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn forget(&mut self, entity: EntityId) {
        self.0.remove(&entity);
    }

    pub fn get(&self, entity: EntityId) -> Option<&Worn> {
        self.0.get(&entity)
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
        if self.looks.0.is_empty() {
            return false;
        }
        let mut next = Some(entity);
        while let Some(id) = next {
            if self.looks.is_hidden(id) {
                return true;
            }
            next = self.entities.get(id).and_then(|entity| entity.parent);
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
        let worn = self.looks.0.entry(entity).or_default();
        worn.0[place] = match value {
            GraphValue::Number(value) => Some(value as f32),
            _ => None,
        };
        let worn = *worn;
        if place >= EFFECT
            && let Some(effect) = self.known(entity)?.components.effect.as_ref()
        {
            self.effects.tune_own(entity, worn.tune(tuning_of(effect)));
        }
        Ok(())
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
        let worn = self.looks.get(entity).copied().unwrap_or_default();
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
