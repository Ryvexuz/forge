//! What a level that says `remember` is like, for the saved game.
//!
//! ```text
//! world "island" {"layers":{"night":false},"next":{"$entity":"1125899906842700"}}
//! gone 12 57 103
//! clear 14.5 -3 0.1 "Pine"
//! mark 7 {"decal":"hole","everyone":true,"fade":1,"on":{"$entity":"21"},"since":2.5,…}
//! group 20 {"at":{"$vec3":[4,0,1]}}
//! missing 22
//! entity 21 {"place":[4,0,1,1,0,0,0,1,1,1],"properties":true}
//! property 21 "open" true
//! script 21 812736418273
//! state 21 "visits" 3
//! broken 21 90af31bc 4253…
//! limp 22 4253…
//! blows 23 3ff6…
//! balance 24 3fec…
//! ```
//!
//! Lines after `world` belong to that level, those after `group` to that group. Numbers are ids of
//! entities, a group has that of its outermost one. Only what differs from the level file is there,
//! so a level that was changed since then still works: what no longer exists is left out.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use animation_core::animator::Moment;
use decals::Mark;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::{
    AnimationRequest, Daylight, EntityId, Goal, GraphValue, KeptScript, Pedals, ScriptValue,
    WalkOptions, WalkTarget,
};

use live_link::level_document::{AtEnd, Clearing, Joint, MAX_CLEARING, RideTurn, Rides};

use super::breaking::BrokenState;
use super::decals::{KeptMark, KeptMarks, Stuck};
use super::entities::Tie;
use super::goals;
use super::joints::KeptJoint;
use super::kept::{Kept, Member};
use super::limp::{KeptLimp, LimpState};
use super::models::{KeptGraph, Mark as Target};
use super::rides::KeptRide;
use super::saves::{line, read_line};
use super::sequences::{KeptPlay, KeptSequence};
use super::sight::Way;
use super::walk::{GoalTo, WalkGoal};

/// Ids in a line, which keeps the lines readable.
const IDS: usize = 1_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Memory {
    /// The id of what is spawned next.
    pub next: EntityId,
    pub layers: BTreeMap<String, bool>,
    pub marks: KeptMarks,
    /// What scripts have made of the sun and the sky.
    pub daylight: Way<Daylight>,
    /// Groups of the level that were destroyed.
    pub gone: BTreeSet<EntityId>,
    /// Where plants were taken away.
    pub felled: Vec<Clearing>,
    pub groups: BTreeMap<EntityId, Arc<Kept>>,
}

impl Memory {
    pub fn write(&self, level: &str, out: &mut String) -> Result<(), String> {
        let layers = self.layers.iter();
        let layers = layers.map(|(name, on)| (name.clone(), ScriptValue::Bool(*on)));
        let times = [self.marks.last as f64, self.marks.now].map(ScriptValue::Number);
        let head = map([
            ("next", Some(ScriptValue::Entity(self.next))),
            ("layers", Some(ScriptValue::Map(layers.collect()))),
            (
                "marks",
                (self.marks.last > 0).then(|| ScriptValue::List(times.to_vec())),
            ),
            (
                "daylight",
                (self.daylight.kept())
                    .map(|parts| ScriptValue::List(parts.iter().map(|p| numbers(p)).collect())),
            ),
        ]);
        let level = ScriptValue::Text(level.to_owned()).to_json()?;
        *out += &format!("world {level} {}\n", head.to_json()?);
        ids("gone", &self.gone, out);
        for Clearing { at, radius, of } in &self.felled {
            *out += &format!("clear {} {} {radius}", at[0], at[1]);
            if let Some(of) = of {
                *out += &format!(" {}", ScriptValue::Text(of.clone()).to_json()?);
            }
            *out += "\n";
        }
        for kept in &self.marks.all {
            *out += &format!("mark {} {}\n", kept.handle, mark(kept).to_json()?);
        }
        for (id, kept) in &self.groups {
            let head = map([
                ("at", Some(ScriptValue::Vec3(kept.at.to_array()))),
                ("prefab", kept.prefab.clone().map(ScriptValue::Text)),
            ]);
            *out += &format!("group {id} {}\n", head.to_json()?);
            ids("missing", &kept.missing, out);
            for (id, one) in &kept.members {
                *out += &format!("entity {id} {}\n", member(one).to_json()?);
                for (name, value) in one.properties.iter().flatten() {
                    *out += &format!("property {id} {}", line(name, value)?);
                }
                if let Some(script) = &one.script {
                    *out += &format!("script {id} {}\n", script.seed);
                    for (name, value) in &script.state {
                        *out += &format!("state {id} {}", line(name, value)?);
                    }
                }
                if let Some(broken) = &one.broken {
                    *out += &format!("broken {id} {} {}\n", broken.recipe, hex(&broken.parts));
                }
                match &one.limp {
                    Some(KeptLimp::Up) => *out += &format!("limp {id} up\n"),
                    Some(KeptLimp::Lying(limbs)) => {
                        *out += &format!("limp {id} {}\n", hex(&limbs.0));
                    }
                    None => {}
                }
                for (word, numbers) in [("blows", &one.blows), ("balance", &one.balance)] {
                    if let Some(numbers) = numbers {
                        let all: Vec<u8> = numbers.iter().flat_map(|v| v.to_be_bytes()).collect();
                        *out += &format!("{word} {id} {}\n", hex(&all));
                    }
                }
            }
        }
        Ok(())
    }

    fn begin(text: &str) -> Result<Self, String> {
        let mut head = Fields::new(ScriptValue::from_json(text)?)?;
        let next = match head.take("next") {
            Some(ScriptValue::Entity(id)) => id,
            _ => return Err("it does not say `next`".to_owned()),
        };
        let marks = match head.take("marks") {
            Some(ScriptValue::List(times)) => match times[..] {
                [ScriptValue::Number(last), ScriptValue::Number(now)]
                    if (0.0..9e15).contains(&last) && now.is_finite() =>
                {
                    KeptMarks {
                        last: last as u64,
                        now,
                        all: Vec::new(),
                    }
                }
                _ => return Err("`marks` is no handle and a time".to_owned()),
            },
            None => KeptMarks::default(),
            Some(_) => return Err("`marks` is no handle and a time".to_owned()),
        };
        let layers = match head.take("layers") {
            Some(ScriptValue::Map(layers)) => layers,
            _ => return Err("it does not say `layers`".to_owned()),
        };
        let layers = layers.into_iter().map(|(name, on)| match on {
            ScriptValue::Bool(on) => Ok((name, on)),
            _ => Err(format!("the layer `{name}` is neither on nor off")),
        });
        Ok(Self {
            next,
            layers: layers.collect::<Result<_, String>>()?,
            marks,
            daylight: head.read("daylight", light)?.unwrap_or_default(),
            gone: BTreeSet::new(),
            felled: Vec::new(),
            groups: BTreeMap::new(),
        })
    }
}

fn light(value: ScriptValue) -> Option<Way<Daylight>> {
    let list = |value| match value {
        ScriptValue::List(items) => Some(items),
        _ => None,
    };
    let number = |value| match value {
        ScriptValue::Number(number) => Some(number as f32),
        _ => None,
    };
    let parts = list(value)?.into_iter();
    let parts = parts.map(|part| list(part)?.into_iter().map(number).collect());
    let parts: Vec<Vec<f32>> = parts.collect::<Option<_>>()?;
    Way::of_kept(&parts.try_into().ok()?)
}

/// Puts a level together from its lines.
#[derive(Debug)]
pub struct Reader {
    memory: Memory,
    /// The group that the lines are about.
    group: Option<(EntityId, Kept)>,
}

impl Reader {
    /// From what follows the name of the level.
    pub fn new(text: &str) -> Result<Self, String> {
        Ok(Self {
            memory: Memory::begin(text)?,
            group: None,
        })
    }

    pub fn end(mut self) -> Memory {
        self.close();
        self.memory
    }

    fn close(&mut self) {
        if let Some((id, kept)) = self.group.take() {
            self.memory.groups.insert(id, Arc::new(kept));
        }
    }

    /// Takes in a line that belongs to the level.
    pub fn read(&mut self, line: &str) -> Result<(), String> {
        let (word, rest) = line.split_once(' ').ok_or("there is only one word")?;
        let numbers = |rest: &str| rest.split(' ').map(id).collect::<Result<Vec<_>, _>>();
        if word == "gone" {
            self.memory.gone.extend(numbers(rest)?);
            return Ok(());
        }
        if word == "clear" {
            self.memory
                .felled
                .push(clearing(rest).ok_or("it is damaged")?);
            return Ok(());
        }
        let (number, text) = rest.split_once(' ').unwrap_or((rest, ""));
        let number = id(number)?;
        if word == "mark" {
            let mark = read_mark(number, ScriptValue::from_json(text)?);
            self.memory.marks.all.push(mark.ok_or("it is damaged")?);
            return Ok(());
        }
        if word == "group" {
            self.close();
            let mut fields = Fields::new(ScriptValue::from_json(text)?)?;
            let kept = Kept {
                prefab: fields.read("prefab", text_of)?,
                at: fields.read("at", vector)?.unwrap_or(Vec3::ZERO),
                ..Kept::default()
            };
            self.group = Some((number, kept));
            return Ok(());
        }
        let (_, kept) = self.group.as_mut().ok_or("it belongs to no group")?;
        match word {
            "missing" => kept.missing.extend(numbers(rest)?),
            "entity" => {
                let one = read_member(ScriptValue::from_json(text)?)?;
                kept.members.insert(number, one);
            }
            "property" | "state" | "script" | "broken" | "limp" | "blows" | "balance" => {
                let one = kept.members.get_mut(&number);
                let one = one.ok_or("it belongs to no entity")?;
                if word == "script" {
                    let seed = text.parse().map_err(|_| "it has no number")?;
                    let state = BTreeMap::new();
                    one.script = Some(KeptScript { state, seed });
                    return Ok(());
                }
                if word == "broken" {
                    let (recipe, parts) = text.split_once(' ').ok_or("it has no parts")?;
                    one.broken = Some(BrokenState {
                        recipe: recipe.to_owned(),
                        parts: bytes(parts).ok_or("its parts are damaged")?.into(),
                    });
                    return Ok(());
                }
                if let "blows" | "balance" = word {
                    let numbers = doubles(text).ok_or("its numbers are damaged")?;
                    match word {
                        "blows" => one.blows = Some(numbers),
                        _ => one.balance = Some(numbers),
                    }
                    return Ok(());
                }
                if word == "limp" {
                    one.limp = Some(match text {
                        "up" => KeptLimp::Up,
                        limbs => {
                            let limbs = bytes(limbs).ok_or("its limbs are damaged")?;
                            KeptLimp::Lying(LimpState(limbs.into()))
                        }
                    });
                    return Ok(());
                }
                let values = match word {
                    "state" => one.script.as_mut().map(|script| &mut script.state),
                    _ => one.properties.as_mut(),
                };
                let (name, value) = read_line(text)?;
                values.ok_or("it is not expected")?.insert(name, value);
            }
            _ => return Err(format!("`{word}` is not known")),
        }
        Ok(())
    }
}

fn mark(kept: &KeptMark) -> ScriptValue {
    let KeptMark {
        stuck,
        since,
        until,
        fade,
        everyone,
        ..
    } = kept;
    let number = |value: f64| ScriptValue::Number(value);
    let Mark {
        at,
        rotation,
        size,
        picture,
    } = stuck.mark;
    let place = Transform::new(at, rotation, Vec3::ONE * size);
    map([
        ("decal", Some(ScriptValue::Text(stuck.decal.clone()))),
        ("on", stuck.entity.map(ScriptValue::Entity)),
        ("place", Some(numbers(&of_place(place)))),
        ("picture", Some(number(picture.into()))),
        ("tint", Some(numbers(&stuck.tint))),
        (
            "seconds",
            stuck.seconds.map(|seconds| number(seconds.into())),
        ),
        ("since", Some(number(*since))),
        ("until", until.map(number)),
        ("fade", Some(number((*fade).into()))),
        ("everyone", Some(ScriptValue::Bool(*everyone))),
    ])
}

fn read_mark(handle: u64, value: ScriptValue) -> Option<KeptMark> {
    let mut fields = Fields(table(value)?);
    let number = |value| match value {
        ScriptValue::Number(number) if number.is_finite() => Some(number),
        _ => None,
    };
    let entity = |value| match value {
        ScriptValue::Entity(id) => Some(id),
        _ => None,
    };
    let at = place(fields.take("place")?)?;
    Some(KeptMark {
        handle,
        stuck: Stuck {
            decal: text_of(fields.take("decal")?)?,
            entity: fields.read("on", entity).ok()?,
            mark: Mark {
                at: at.translation,
                rotation: at.rotation,
                size: at.scale.x,
                picture: number(fields.take("picture")?)? as u32,
            },
            tint: floats(fields.take("tint")?)?,
            seconds: fields.read("seconds", number).ok()?.map(|v| v as f32),
        },
        since: number(fields.take("since")?)?,
        until: fields.read("until", number).ok()?,
        fade: number(fields.take("fade")?)? as f32,
        everyone: fields.take("everyone")? == ScriptValue::Bool(true),
    })
}

fn clearing(text: &str) -> Option<Clearing> {
    let mut words = text.splitn(4, ' ');
    let mut number = || {
        let number = words.next()?.parse::<f32>().ok()?;
        number.is_finite().then_some(number)
    };
    let (at, radius) = ([number()?, number()?], number()?);
    let of = match words.next().map(ScriptValue::from_json) {
        None => None,
        Some(Ok(ScriptValue::Text(of))) => Some(of),
        Some(_) => return None,
    };
    let sound = radius > 0.0 && radius <= MAX_CLEARING;
    sound.then_some(Clearing { at, radius, of })
}

/// Lines with the ids of entities, if there are any.
fn ids(word: &str, ids: &BTreeSet<EntityId>, out: &mut String) {
    let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
    for ids in ids.chunks(IDS) {
        *out += &format!("{word} {}\n", ids.join(" "));
    }
}

fn hex(bytes: &[u8]) -> String {
    let digit = |half: u8| char::from(b"0123456789abcdef"[usize::from(half)]);
    let digits = bytes.iter().flat_map(|b| [digit(b >> 4), digit(b & 15)]);
    digits.collect()
}

fn bytes(hex: &str) -> Option<Vec<u8>> {
    let half = |c: u8| char::from(c).to_digit(16);
    let pairs = hex.as_bytes().chunks(2);
    let bytes = pairs.map(|pair| match pair {
        [a, b] => Some((half(*a)? * 16 + half(*b)?) as u8),
        _ => None,
    });
    bytes.collect()
}

fn doubles(hex: &str) -> Option<Vec<f64>> {
    let bytes = bytes(hex)?;
    let (all, rest) = bytes.as_chunks::<8>();
    let all = all.iter().map(|v| f64::from_be_bytes(*v));
    rest.is_empty().then(|| all.collect())
}

fn id(text: &str) -> Result<EntityId, String> {
    let number = text.parse();
    number.map_err(|_| format!("`{text}` is not the number of an entity"))
}

fn map<const N: usize>(fields: [(&str, Option<ScriptValue>); N]) -> ScriptValue {
    let fields = fields.into_iter();
    let fields = fields.filter_map(|(name, value)| Some((name.to_owned(), value?)));
    ScriptValue::Map(fields.collect())
}

fn numbers(values: &[f32]) -> ScriptValue {
    let number = |value: &f32| ScriptValue::Number(f64::from(*value));
    ScriptValue::List(values.iter().map(number).collect())
}

fn of_place(at: Transform) -> [f32; 10] {
    let ([x, y, z], turn, [i, j, k]) =
        (at.translation.to_array(), at.rotation, at.scale.to_array());
    [x, y, z, turn.w, turn.x, turn.y, turn.z, i, j, k]
}

fn to_place([x, y, z, a, b, c, d, i, j, k]: [f32; 10]) -> Transform {
    Transform::new(
        Vec3::new(x, y, z),
        Quat::new(a, b, c, d),
        Vec3::new(i, j, k),
    )
}

fn member(one: &Member) -> ScriptValue {
    let place = one.place.map(|at| numbers(&of_place(at)));
    let clip = one.clip.as_ref().map(|clip| {
        map([
            ("clip", clip.clip.clone().map(ScriptValue::Text)),
            ("looping", Some(ScriptValue::Bool(clip.looping))),
            ("speed", Some(ScriptValue::Number(f64::from(clip.speed)))),
        ])
    });
    let velocity = one.velocity.map(|v| ScriptValue::Vec3(v.to_array()));
    let spin = one.spin.map(|v| ScriptValue::Vec3(v.to_array()));
    let values = one.graph_values.iter().filter_map(|(name, value)| {
        let value = match value {
            GraphValue::Number(value) => ScriptValue::Number(*value),
            GraphValue::Switch(value) => ScriptValue::Bool(*value),
            GraphValue::Trigger => return None,
        };
        Some((name.clone(), value))
    });
    let values: BTreeMap<_, _> = values.collect();
    map([
        ("place", place),
        ("velocity", velocity),
        ("spin", spin),
        ("pedals", one.pedals.as_ref().map(pedals)),
        ("clip", clip),
        (
            "clip_time",
            one.clip_time.as_ref().map(|(clip, time)| {
                let clip = ScriptValue::Text(clip.clone());
                ScriptValue::List(vec![clip, ScriptValue::Number(*time)])
            }),
        ),
        (
            "graph",
            (!values.is_empty()).then_some(ScriptValue::Map(values)),
        ),
        ("moment", one.graph.as_ref().map(moment)),
        (
            "life",
            one.life.map(|steps| ScriptValue::Number(f64::from(steps))),
        ),
        ("goals", goals_of(&one.goals)),
        // They follow, and they are all there are.
        (
            "properties",
            one.properties.as_ref().map(|_| ScriptValue::Bool(true)),
        ),
        ("walk", one.walk.as_ref().map(walk)),
        ("joint", one.joint.as_ref().map(joint)),
        ("tie", one.tie.as_ref().map(tie)),
        ("sequence", one.sequence.as_ref().map(sequence)),
        ("ride", one.ride.as_ref().map(ride)),
    ])
}

fn moment(kept: &KeptGraph) -> ScriptValue {
    let number = ScriptValue::Number;
    let states = kept.moment.states.iter().map(|(machine, (state, phase))| {
        let now = vec![ScriptValue::Text(state.clone()), number(*phase)];
        (machine.clone(), ScriptValue::List(now))
    });
    let values = kept.moment.values.iter();
    let values = values.map(|(name, (value, speed))| {
        (
            name.clone(),
            ScriptValue::List([*value, *speed].map(number).to_vec()),
        )
    });
    let values: BTreeMap<_, _> = values.collect();
    let marks = kept.marks.iter().map(|(name, Target { place, facing })| {
        let mut all = place.to_array().to_vec();
        all.extend(*facing);
        (name.clone(), numbers(&all))
    });
    let marks: BTreeMap<_, _> = marks.collect();
    map([
        ("states", Some(ScriptValue::Map(states.collect()))),
        (
            "values",
            (!values.is_empty()).then_some(ScriptValue::Map(values)),
        ),
        (
            "marks",
            (!marks.is_empty()).then_some(ScriptValue::Map(marks)),
        ),
    ])
}

fn read_moment(value: ScriptValue) -> Option<KeptGraph> {
    let mut fields = Fields(table(value)?);
    let number = |value: &ScriptValue| match value {
        ScriptValue::Number(number) if number.is_finite() => Some(*number),
        _ => None,
    };
    let states = table(fields.take("states")?)?.into_iter();
    let states = states.map(|(machine, now)| match now {
        ScriptValue::List(now) => match &now[..] {
            [ScriptValue::Text(state), phase] => Some((machine, (state.clone(), number(phase)?))),
            _ => None,
        },
        _ => None,
    });
    let values = fields.read("values", table).ok()?.into_iter().flatten();
    let values = values.map(|(name, now)| match now {
        ScriptValue::List(now) => match &now[..] {
            [value, speed] => Some((name, (number(value)?, number(speed)?))),
            _ => None,
        },
        _ => None,
    });
    let marks = fields.read("marks", table).ok()?.into_iter().flatten();
    let marks = marks.map(|(name, at)| {
        let (at, facing) = match floats::<4>(at.clone()) {
            Some([x, y, z, facing]) => ([x, y, z], Some(facing)),
            None => (floats::<3>(at)?, None),
        };
        let place = Vec3::from_array(at);
        Some((name, Target { place, facing }))
    });
    Some(KeptGraph {
        moment: Moment {
            states: states.collect::<Option<_>>()?,
            values: values.collect::<Option<_>>()?,
        },
        marks: marks.collect::<Option<_>>()?,
    })
}

/// The gear is the last one, if the driver has it.
fn pedals(pedals: &Pedals) -> ScriptValue {
    let Pedals {
        throttle,
        steer,
        brake,
        hand_brake,
        gear,
    } = *pedals;
    let mut all = vec![throttle, steer, brake, hand_brake];
    all.extend(gear.map(f32::from));
    numbers(&all)
}

fn read_pedals(value: ScriptValue) -> Option<Pedals> {
    let ScriptValue::List(mut all) = value else {
        return None;
    };
    let gear = match all.len() {
        5 => Some(floats::<1>(ScriptValue::List(all.split_off(4)))?),
        _ => None,
    };
    let [throttle, steer, brake, hand_brake] = floats(ScriptValue::List(all))?;
    Some(Pedals {
        throttle,
        steer,
        brake,
        hand_brake,
        gear: gear.map(|[gear]| gear as i8),
    })
}

/// Each with the place in the world that it is at, if it is at one.
fn goals_of(goals: &[Goal]) -> Option<ScriptValue> {
    let one = |goal: &Goal| {
        let place = goals::place_of(goal);
        ScriptValue::List(
            std::iter::once(goals::to_value(goal))
                .chain(place)
                .collect(),
        )
    };
    (!goals.is_empty()).then(|| ScriptValue::List(goals.iter().map(one).collect()))
}

fn read_goals(value: ScriptValue) -> Option<Vec<Goal>> {
    let ScriptValue::List(all) = value else {
        return None;
    };
    let one = |goal: &ScriptValue| match goal {
        ScriptValue::List(parts) => goals::from_value(parts.first()?, parts.get(1)),
        _ => None,
    };
    all.iter().map(one).collect()
}

/// An empty one is over.
fn sequence(kept: &KeptSequence) -> ScriptValue {
    let KeptSequence::Playing(kept) = kept else {
        return map([]);
    };
    let roles = kept.roles.iter();
    let roles = roles.map(|(role, id)| (role.clone(), ScriptValue::Entity(*id)));
    let places = kept.places.iter().map(|(id, (at, usual))| {
        map([
            ("of", Some(ScriptValue::Entity(*id))),
            ("at", Some(numbers(&of_place(*at)))),
            ("tie", usual.as_ref().map(tie)),
        ])
    });
    let made = kept.made.iter().map(|id| ScriptValue::Entity(*id));
    let values = kept.values.iter().map(|((id, name), value)| {
        map([
            ("of", Some(ScriptValue::Entity(*id))),
            ("name", Some(ScriptValue::Text(name.clone()))),
            ("was", value.as_deref().map(numbers)),
        ])
    });
    map([
        ("name", Some(ScriptValue::Text(kept.sequence.clone()))),
        ("time", Some(ScriptValue::Number(kept.time))),
        ("speed", Some(ScriptValue::Number(kept.speed))),
        ("over", Some(ScriptValue::Bool(kept.over))),
        ("roles", Some(ScriptValue::Map(roles.collect()))),
        ("made", Some(ScriptValue::List(made.collect()))),
        ("places", Some(ScriptValue::List(places.collect()))),
        ("values", Some(ScriptValue::List(values.collect()))),
    ])
}

fn read_sequence(value: ScriptValue) -> Option<KeptSequence> {
    let fields = table(value)?;
    if fields.is_empty() {
        return Some(KeptSequence::Ended);
    }
    let mut fields = Fields(fields);
    let number = |value| match value {
        ScriptValue::Number(number) if number.is_finite() => Some(number),
        _ => None,
    };
    let entity = |value| match value {
        ScriptValue::Entity(id) => Some(id),
        _ => None,
    };
    let list = |value| match value {
        ScriptValue::List(list) => Some(list.into_iter()),
        _ => None,
    };
    let roles = table(fields.take("roles")?)?.into_iter();
    let places = list(fields.take("places")?)?.map(|one| {
        let mut one = Fields(table(one)?);
        let at = place(one.take("at")?)?;
        let usual = one.read("tie", read_tie).ok()?;
        Some((entity(one.take("of")?)?, (at, usual)))
    });
    let values = list(fields.take("values")?)?.map(|one| {
        let mut one = Fields(table(one)?);
        let was = |value| list(value)?.map(|v| Some(number(v)? as f32)).collect();
        let was: Option<Vec<f32>> = one.read("was", was).ok()?;
        Some(((entity(one.take("of")?)?, text_of(one.take("name")?)?), was))
    });
    Some(KeptSequence::Playing(Box::new(KeptPlay {
        sequence: text_of(fields.take("name")?)?,
        time: number(fields.take("time")?)?,
        speed: number(fields.take("speed")?)?,
        over: fields.take("over")? == ScriptValue::Bool(true),
        roles: (roles.map(|(role, id)| Some((role, entity(id)?)))).collect::<Option<_>>()?,
        made: (list(fields.take("made")?)?.map(entity)).collect::<Option<_>>()?,
        places: places.collect::<Option<_>>()?,
        values: values.collect::<Option<_>>()?,
    })))
}

/// How it ends and turns are the words of a level.
fn ride(kept: &KeptRide) -> ScriptValue {
    let KeptRide::On {
        rides,
        along,
        returns,
        over,
    } = kept
    else {
        return map([]);
    };
    let number = |value: f64| Some(ScriptValue::Number(value));
    let word = |word: &str| Some(ScriptValue::Text(word.to_owned()));
    let end = match rides.end {
        AtEnd::Stop => None,
        AtEnd::Again => word("again"),
        AtEnd::Back => word("back"),
    };
    let turns = match rides.turns {
        RideTurn::No => None,
        RideTurn::Along => word("turned"),
        RideTurn::Near => word("facing"),
    };
    map([
        ("path", Some(ScriptValue::Entity(rides.path))),
        ("speed", number(f64::from(rides.speed))),
        ("end", end),
        ("near", rides.near.clone().map(ScriptValue::Text)),
        ("turns", turns),
        ("along", number(*along)),
        ("returns", Some(ScriptValue::Bool(*returns))),
        ("over", Some(ScriptValue::Bool(*over))),
    ])
}

fn read_ride(value: ScriptValue) -> Option<KeptRide> {
    let fields = table(value)?;
    if fields.is_empty() {
        return Some(KeptRide::Ended);
    }
    let mut fields = Fields(fields);
    let number = |value| match value {
        ScriptValue::Number(number) if number.is_finite() => Some(number),
        _ => None,
    };
    let ScriptValue::Entity(path) = fields.take("path")? else {
        return None;
    };
    let mut rides = Rides::new(path, number(fields.take("speed")?)? as f32);
    rides.near = fields.read("near", text_of).ok()?;
    rides.end = match fields.read("end", text_of).ok()?.as_deref() {
        None => AtEnd::Stop,
        Some("again") => AtEnd::Again,
        Some("back") => AtEnd::Back,
        Some(_) => return None,
    };
    rides.turns = match fields.read("turns", text_of).ok()?.as_deref() {
        None => RideTurn::No,
        Some("turned") => RideTurn::Along,
        Some("facing") => RideTurn::Near,
        Some(_) => return None,
    };
    Some(KeptRide::On {
        rides: Box::new(rides),
        along: number(fields.take("along")?)?,
        returns: fields.take("returns")? == ScriptValue::Bool(true),
        over: fields.take("over")? == ScriptValue::Bool(true),
    })
}

/// Without `to` it hangs on nothing.
fn tie(tie: &Tie) -> ScriptValue {
    map([
        ("to", tie.to.map(ScriptValue::Entity)),
        ("joint", tie.joint.clone().map(ScriptValue::Text)),
    ])
}

fn read_tie(value: ScriptValue) -> Option<Tie> {
    let mut fields = Fields(table(value)?);
    let entity = |value| match value {
        ScriptValue::Entity(id) => Some(id),
        _ => None,
    };
    Some(Tie {
        to: fields.read("to", entity).ok()?,
        joint: fields.read("joint", text_of).ok()?,
    })
}

/// As in a level, with the places where it is at rest. An empty one is gone.
fn joint(kept: &KeptJoint) -> ScriptValue {
    let KeptJoint::Other(made) = kept else {
        return map([]);
    };
    let (joint, rest) = &**made;
    let rest = rest.map(|rest| numbers(rest.map(of_place).as_flattened()));
    map([
        ("is", Some(ScriptValue::Text(joint.write()))),
        ("rest", rest),
    ])
}

fn read_joint(value: ScriptValue) -> Option<KeptJoint> {
    let mut fields = Fields(table(value)?);
    let Some(text) = fields.read("is", text_of).ok()? else {
        return Some(KeptJoint::Gone);
    };
    let joint = Joint::from_text(&text).ok()?;
    let rest = fields.read("rest", |value| {
        let all = floats::<30>(value)?;
        let (rest, _) = all.as_chunks::<10>();
        let rest: Vec<_> = rest.iter().map(|at| to_place(*at)).collect();
        rest.try_into().ok()
    });
    Some(KeptJoint::Other(Box::new((joint, rest.ok()?))))
}

fn walk(goal: &WalkGoal) -> ScriptValue {
    let (to, away) = match goal.to {
        GoalTo::Target(WalkTarget::Point(at)) => (ScriptValue::Vec3(at.to_array()), None),
        GoalTo::Target(WalkTarget::Entity(id)) => (ScriptValue::Entity(id), None),
        GoalTo::Follow(id, away) => (ScriptValue::Entity(id), Some(away)),
    };
    let number = |value: f32| ScriptValue::Number(f64::from(value));
    map([
        ("to", Some(to)),
        ("follow", away.map(number)),
        ("speed", goal.options.speed.map(number)),
        ("arrive", goal.options.arrive.map(number)),
        ("size", goal.options.size.clone().map(ScriptValue::Text)),
    ])
}

fn goal(value: ScriptValue) -> Option<WalkGoal> {
    let mut fields = Fields(table(value)?);
    let number = |value| match value {
        ScriptValue::Number(number) if number.is_finite() => Some(number as f32),
        _ => None,
    };
    let away = fields.read("follow", number).ok()?;
    let to = match (fields.take("to")?, away) {
        (ScriptValue::Entity(id), Some(away)) => GoalTo::Follow(id, away),
        (ScriptValue::Entity(id), None) => GoalTo::Target(WalkTarget::Entity(id)),
        (value, None) => GoalTo::Target(WalkTarget::Point(vector(value)?)),
        _ => return None,
    };
    Some(WalkGoal {
        to,
        options: WalkOptions {
            speed: fields.read("speed", number).ok()?,
            arrive: fields.read("arrive", number).ok()?,
            size: fields.read("size", text_of).ok()?,
        },
    })
}

/// The entries of a map, taken one by one.
struct Fields(BTreeMap<String, ScriptValue>);

impl Fields {
    fn new(value: ScriptValue) -> Result<Self, String> {
        match value {
            ScriptValue::Map(fields) => Ok(Self(fields)),
            other => Err(format!("{} where a table belongs", other.type_name())),
        }
    }

    fn take(&mut self, name: &str) -> Option<ScriptValue> {
        self.0.remove(name)
    }

    /// Like [`Self::take`], and turns the value into something else.
    fn read<T>(
        &mut self,
        name: &str,
        turn: impl FnOnce(ScriptValue) -> Option<T>,
    ) -> Result<Option<T>, String> {
        let value = self.take(name);
        let turned = value.map(|value| turn(value).ok_or_else(|| format!("`{name}` is damaged")));
        turned.transpose()
    }
}

fn text_of(value: ScriptValue) -> Option<String> {
    match value {
        ScriptValue::Text(text) => Some(text),
        _ => None,
    }
}

fn table(value: ScriptValue) -> Option<BTreeMap<String, ScriptValue>> {
    match value {
        ScriptValue::Map(map) => Some(map),
        _ => None,
    }
}

fn vector(value: ScriptValue) -> Option<Vec3> {
    match value {
        ScriptValue::Vec3(v) => Some(Vec3::from_array(v)).filter(|v| v.is_finite()),
        _ => None,
    }
}

fn read_member(value: ScriptValue) -> Result<Member, String> {
    let mut fields = Fields::new(value)?;
    let clip = fields.read("clip", |value| {
        let mut fields = Fields(table(value)?);
        let number = |value| match value {
            ScriptValue::Number(number) => Some(number as f32),
            _ => None,
        };
        Some(AnimationRequest {
            clip: Some(text_of(fields.take("clip")?)?),
            looping: fields.take("looping")? == ScriptValue::Bool(true),
            speed: number(fields.take("speed")?)?,
            blend: 0.0,
            everyone: true,
        })
    })?;
    let values = fields.read("graph", |value| {
        let values = table(value)?.into_iter().map(|(name, value)| match value {
            ScriptValue::Number(value) => Some((name, GraphValue::Number(value))),
            ScriptValue::Bool(value) => Some((name, GraphValue::Switch(value))),
            _ => None,
        });
        values.collect::<Option<_>>()
    })?;
    Ok(Member {
        place: fields.read("place", place)?,
        velocity: fields.read("velocity", vector)?,
        spin: fields.read("spin", vector)?,
        pedals: fields.read("pedals", read_pedals)?,
        properties: fields.take("properties").map(|_| BTreeMap::new()),
        script: None,
        clip,
        clip_time: fields.read("clip_time", |value| match value {
            ScriptValue::List(all) => match &all[..] {
                [ScriptValue::Text(clip), ScriptValue::Number(time)] if time.is_finite() => {
                    Some((clip.clone(), *time))
                }
                _ => None,
            },
            _ => None,
        })?,
        graph_values: values.unwrap_or_default(),
        graph: fields.read("moment", read_moment)?,
        blows: None,
        balance: None,
        goals: fields.read("goals", read_goals)?.unwrap_or_default(),
        owner: None,
        rules: None,
        life: fields.read("life", |value| match value {
            ScriptValue::Number(steps) => Some(steps as u32),
            _ => None,
        })?,
        walk: fields.read("walk", goal)?,
        broken: None,
        limp: None,
        joint: fields.read("joint", read_joint)?,
        tie: fields.read("tie", read_tie)?,
        sequence: fields.read("sequence", read_sequence)?,
        ride: fields.read("ride", read_ride)?,
    })
}

fn place(value: ScriptValue) -> Option<Transform> {
    floats(value).map(to_place)
}

fn floats<const N: usize>(value: ScriptValue) -> Option<[f32; N]> {
    let ScriptValue::List(list) = value else {
        return None;
    };
    let mut all = [0.0; N];
    if list.len() != all.len() {
        return None;
    }
    for (slot, value) in all.iter_mut().zip(list) {
        match value {
            ScriptValue::Number(number) if number.is_finite() => *slot = number as f32,
            _ => return None,
        }
    }
    Some(all)
}

#[cfg(test)]
mod tests {
    use game_script::{How, Mark};

    use super::*;

    #[test]
    fn a_world_comes_back_from_its_lines() {
        let at = Transform::new(Vec3::X, Quat::new(0.6, 0.0, 0.8, 0.0), Vec3::ONE);
        let made = Joint::from_text("hinge to 5 axis 0 1 0 motor 30 5").unwrap();
        let member = Member {
            joint: Some(KeptJoint::Other(Box::new((made, Some([at; 3]))))),
            place: Some(Transform::new(
                Vec3::new(0.1, -2.0, 1e-7),
                Quat::new(0.0, 0.6, 0.0, 0.8),
                Vec3::ONE,
            )),
            velocity: Some(Vec3::new(1.0, 2.0, 3.0)),
            spin: Some(Vec3::new(0.5, -6.0, 0.0)),
            pedals: Some(Pedals {
                throttle: 0.1,
                steer: -1.0,
                brake: 0.0,
                hand_brake: 1.0,
                gear: Some(-1),
            }),
            properties: Some(BTreeMap::from([(
                "$odd \"name\"".to_owned(),
                ScriptValue::Entity(7),
            )])),
            script: Some(KeptScript {
                state: BTreeMap::from([("a".to_owned(), ScriptValue::Number(0.1))]),
                seed: u64::MAX - 1,
            }),
            clip: Some(AnimationRequest {
                clip: Some("open".to_owned()),
                looping: false,
                speed: 1.5,
                blend: 0.0,
                everyone: true,
            }),
            clip_time: Some(("idle".to_owned(), 1.0 / 3.0)),
            graph: Some(KeptGraph {
                moment: Moment {
                    states: BTreeMap::from([(
                        "legs".to_owned(),
                        ("walk \"on\"".to_owned(), 7.375),
                    )]),
                    values: BTreeMap::from([("speed".to_owned(), (0.1, -2.5e-9))]),
                },
                marks: [("ledge", None), ("handle", Some(-1.5))]
                    .map(|(name, facing)| {
                        let place = Vec3::new(1.0, 2.5, -0.1);
                        (name.to_owned(), Target { place, facing })
                    })
                    .into(),
            }),
            blows: Some(vec![1.0 / 3.0, -0.0, 5e-324]),
            balance: Some(vec![std::f64::consts::PI]),
            graph_values: BTreeMap::from([
                ("speed".to_owned(), GraphValue::Number(0.1)),
                ("sits".to_owned(), GraphValue::Switch(true)),
            ]),
            goals: vec![
                Goal {
                    how: How::Aim {
                        joints: vec!["neck".to_owned(), "head".to_owned()],
                        limit: 1.25,
                    },
                    mark: Mark::Place(Vec3::new(1.0, 2.5, -3.0)),
                    front: Vec3::Z,
                    seconds: 0.25,
                },
                Goal {
                    how: How::Reach {
                        joint: "hand.l".to_owned(),
                        turn: Some(Quat::new(0.6, 0.8, 0.0, 0.0)),
                    },
                    mark: Mark::Thing {
                        entity: 12,
                        joint: Some("grip".to_owned()),
                        at: Vec3::new(0.0, 0.1, 0.0),
                    },
                    front: Vec3::X,
                    seconds: 0.0,
                },
            ],
            owner: None,
            rules: None,
            life: Some(90),
            walk: Some(WalkGoal {
                to: GoalTo::Follow(9, 2.5),
                options: WalkOptions {
                    speed: Some(1.5),
                    arrive: None,
                    size: Some("giant".to_owned()),
                },
            }),
            broken: Some(BrokenState {
                recipe: "90af".to_owned(),
                parts: (0..=255).collect(),
            }),
            limp: Some(KeptLimp::Lying(LimpState([7, 0, 255].into()))),
            tie: Some(Tie {
                to: Some(9),
                joint: Some("hand \"r\"".to_owned()),
            }),
            sequence: Some(KeptSequence::Playing(Box::new(KeptPlay {
                sequence: "arrival".to_owned(),
                time: 2.1,
                speed: 0.5,
                over: false,
                roles: BTreeMap::from([("Guard 1".to_owned(), 7), ("Boat".to_owned(), 1 << 50)]),
                made: BTreeSet::from([1 << 50]),
                places: BTreeMap::from([(7, (at, Some(Tie::default()))), (8, (at, None))]),
                values: BTreeMap::from([
                    ((7, "property.heat".to_owned()), Some(vec![0.1])),
                    ((8, "property.new".to_owned()), None),
                ]),
            }))),
            ride: Some(KeptRide::On {
                rides: Box::new(Rides {
                    end: AtEnd::Back,
                    near: Some("player".to_owned()),
                    turns: RideTurn::Near,
                    ..Rides::new(12, -0.3)
                }),
                along: 17.3,
                returns: true,
                over: false,
            }),
        };
        let up = Member {
            limp: Some(KeptLimp::Up),
            tie: Some(Tie::default()),
            sequence: Some(KeptSequence::Ended),
            ride: Some(KeptRide::Ended),
            ..Member::default()
        };
        let kept = Kept {
            prefab: Some("sack".to_owned()),
            at: Vec3::new(1.0, 0.0, -9000.5),
            members: BTreeMap::from([(1 << 50, member), (2, up)]),
            missing: BTreeSet::from([5, 6]),
        };
        let memory = Memory {
            next: (1 << 50) + 9,
            layers: BTreeMap::from([("night".to_owned(), true)]),
            daylight: Way::of_kept(&[
                vec![0.3, 2.5],
                Vec::new(),
                vec![
                    -0.7, 0.1, 0.0, 1.0, 0.9, 0.3, 4.2, 0.4, 1.0, 0.6, 0.0, 1.5, 7.3, 0.4, 0.3,
                    0.2, 0.1,
                ],
            ])
            .unwrap(),
            marks: KeptMarks {
                last: 12,
                now: 0.1 + 0.2,
                all: [(3, None, None), (11, Some(1 << 50), Some(-0.25))]
                    .map(|(handle, entity, until)| KeptMark {
                        handle,
                        stuck: Stuck {
                            decal: "hole".to_owned(),
                            entity,
                            mark: decals::Mark {
                                at: Vec3::new(0.1, 0.2, 1e6),
                                rotation: Quat::new(0.5, -0.5, 0.5, 0.5),
                                size: 1.1,
                                picture: 3,
                            },
                            tint: [1.0, 0.3, 0.0, 0.7],
                            seconds: entity.map(|_| 0.3),
                        },
                        since: 1.0 / 7.0,
                        until,
                        fade: 0.5,
                        everyone: entity.is_none(),
                    })
                    .to_vec(),
            },
            gone: (1..2_500).collect(),
            felled: [(0.1, Some("Dead \"Pine\"")), (4.0, None)]
                .map(|(radius, of)| Clearing {
                    at: [12.625, -0.3],
                    radius,
                    of: of.map(str::to_owned),
                })
                .to_vec(),
            groups: BTreeMap::from([(1 << 50, Arc::new(kept)), (3, Arc::default())]),
        };
        let mut lines = String::new();
        memory.write("a \"b\"", &mut lines).unwrap();
        let mut lines = lines.lines();
        let head = lines.next().unwrap();
        let head = head.strip_prefix("world \"a \\\"b\\\"\" ").unwrap();
        let mut again = Reader::new(head).unwrap();
        for line in lines {
            again.read(line).unwrap();
        }
        assert_eq!(again.end(), memory);

        // As saved before there was a moon.
        let light = "\"daylight\":[[0,1],[],[1,0,0,1,1,1,1,1,1,1,1]]";
        let head =
            |light: &str| format!("{{\"layers\":{{}},\"next\":{{\"$entity\":\"9\"}},{light}}}");
        assert!(Reader::new(&head(light)).is_ok());
        for bad in ["[1,0,0,1", "[0,0,0,1", "[1,0,1"] {
            assert!(
                Reader::new(&head(&light.replace("[1,0,0,1", bad))).is_err() == (bad != "[1,0,0,1")
            );
        }
        let head = head(light);

        let mut damaged = Reader::new(&head).unwrap();
        for line in [
            "gone x",
            "clear 1 2",
            "clear 1 2 0",
            "clear 1 2 3 Pine",
            "clear 1 NaN 3",
            "missing 4",
            "group 3",
            "group 3 {\"at\":4}",
            "group 3 {}",
            "property 3 \"a\" 1",
            "entity 3 {\"place\":[1]}",
            "entity 3 {}",
            "state 3 \"a\" 1",
            "script 3 x",
            "broken 3 90af",
            "broken 3 90af 4",
            "broken 3 90af 4x",
            "limp 3 4",
            "limp 3 down",
            "blows 3 3ff0",
            "balance 3 3ff000000000000x",
            "mark 3 {}",
            "other 3",
        ] {
            let fine = ["group 3 {}", "entity 3 {}"].contains(&line);
            assert_eq!(damaged.read(line).is_ok(), fine, "{line}");
        }
    }
}
