//! What scripts change about how entities look: lights, colours, effects, and whether they are seen.
//!
//! Each change is a number under a name of its own among the values that an entity's animation graph
//! gets. So it goes the same ways as those: to the other players, also those who come later, into
//! saved games, and along with a thing whose part of the world is put away.
//!
//! Tint and glow are of the whole model or of one of its materials, and can take their time. Every
//! computer works out for itself how far they are, from the step in which they began.

use std::collections::{BTreeMap, BTreeSet};

use game_script::{Coloring, EffectChange, EntityId, GraphValue, LightNow, Look, LookHost};
use gpu::scene::Paint;
use live_link::level_document::{Effect, Light, LightKind};
use vfx::Tuning;

use super::effects::tuning_of;
use super::entities::Entity;
use super::models::Model;
use super::state::{STEP, World};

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

/// The numbers of a colour, after `tint ` or `glow `. The name of a material can follow after a colon.
const CHANNELS: [&str; 8] = [
    "r", "g", "b", "from r", "from g", "from b", "seconds", "since",
];
const SECONDS: usize = 6;
const SINCE: usize = 7;

/// Whether a name with [`LOOK`] says how a colour gets to where it goes. Nothing keeps that.
pub(super) fn is_on_the_way(name: &str) -> bool {
    let look = name.strip_prefix(LOOK);
    look.and_then(channel_of)
        .is_some_and(|(_, channel, _)| channel >= 3)
}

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

    /// `clock` is in steps.
    fn now(&self, usual: [f32; 3], clock: f64) -> [f32; 3] {
        let goal = self.goal();
        let goal: [f32; 3] = std::array::from_fn(|i| goal[i].unwrap_or(usual[i]));
        let passed = (clock - self.0[SINCE].unwrap_or(f64::MIN)) * STEP;
        if self.seconds() <= 0.0 || passed >= self.seconds() {
            return goal;
        }
        let part = (passed / self.seconds()).max(0.0) as f32;
        std::array::from_fn(|i| {
            let from = self.0[3 + i].map_or(usual[i], |value| value as f32);
            from + (goal[i] - from) * part
        })
    }
}

/// What was changed about one entity, by the place in [`NAMES`]. Colours of models that scripts
/// change are in [`Coat`] instead.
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
    /// Tints and glows by scripts, for each material or for all, which is `""`.
    coats: BTreeMap<EntityId, BTreeMap<(usize, String), Coat>>,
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

    pub fn is_hidden(&self, entity: EntityId) -> bool {
        self.get(entity).is_some_and(|worn| !worn.is_on(VISIBLE))
    }
}

impl World {
    fn look_clock(&self) -> f64 {
        match self.party.tells() {
            true => self.party.step.into(),
            false => self.looks.clock,
        }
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
        if let Some((what, channel, material)) = channel_of(name) {
            let coats = self.looks.coats.entry(entity).or_default();
            let coat = coats.entry((what, material.to_owned())).or_default();
            coat.0[channel] = match value {
                GraphValue::Number(value) => Some(value),
                _ => None,
            };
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
                if let TINT | GLOW = look.place {
                    // It is there at once.
                    self.stop_fading(entity, look.place, "", true)?;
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
                let name = &model.asset;
                let model = self.assets.model(name);
                let model = model.ok_or_else(|| format!("model `{name}` is not loaded"))?;
                if materials_named(model, material).next().is_none() {
                    let known = names_of(model);
                    return Err(format!(
                        "model `{name}` has no material `{material}`, {known}"
                    ));
                }
            }
            let what = if matches!(look, Look::Tint(_)) {
                TINT
            } else {
                GLOW
            };
            return self.paint(entity, what, coloring, everyone);
        }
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
            // These are done.
            Look::Tint(_) | Look::Glow(_) => {}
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

/// Its materials of this name, which several can have.
fn materials_named<'a>(model: &'a Model, name: &'a str) -> impl Iterator<Item = u32> + 'a {
    let all = (0..).zip(&model.document.materials);
    all.filter(move |(_, material)| material.name.as_deref() == Some(name))
        .map(|(index, _)| index)
}

/// For messages.
fn names_of(model: &Model) -> String {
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
