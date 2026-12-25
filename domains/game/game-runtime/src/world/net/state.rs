//! What a server says about an entity, in as few bits as possible.
//!
//! Both sides know how an entity starts: from the level file or from its prefab. Only what differs
//! from that is in an [`EntityState`], and only what differs from a state that the client has
//! confirmed is sent.

use std::collections::{BTreeMap, BTreeSet};
use std::f32::consts::{FRAC_1_SQRT_2, TAU};
use std::rc::Rc;

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_net::{BitReader, BitWriter, OutOfBits};
use game_physics::{CharacterMotion, VehicleMotion};
use game_script::{EntityId, Pedals, PlayerId, ScriptValue};
use live_link::level_document::FIRST_RUNTIME_ENTITY_ID;

use super::super::entities::Tie;
use super::super::sequences::Told;
use super::apart::Apart;
use super::slack::Slack;

/// Counts fixed steps of the server, over all levels.
pub type Step = u32;

pub type Read<T> = Result<T, OutOfBits>;

/// Places are sent in parts of a metre.
const PER_METRE: f32 = 512.0;
const YAW_BITS: u32 = 12;
const TURN_BITS: u32 = 10;
/// Tables inside tables in a value.
const MAX_DEPTH: usize = 16;

/// Where an entity is next to its parent, rounded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    at: [i32; 3],
    /// The last bit says whether it only turns around the upright axis.
    turn: u64,
    /// As the bits of floats.
    scale: [u32; 3],
}

impl Place {
    pub fn new(local: Transform) -> Self {
        Self {
            at: local
                .translation
                .to_array()
                .map(|x| (x * PER_METRE).round() as i32),
            turn: pack_turn(local.rotation),
            scale: local.scale.to_array().map(f32::to_bits),
        }
    }

    pub fn transform(&self) -> Transform {
        Transform::new(
            Vec3::from_array(self.at.map(|x| x as f32 / PER_METRE)),
            unpack_turn(self.turn),
            Vec3::from_array(self.scale.map(f32::from_bits)),
        )
    }

    pub fn write(&self, out: &mut BitWriter, base: &Self) {
        out.flag(self.at != base.at);
        if self.at != base.at {
            for (now, before) in self.at.into_iter().zip(base.at) {
                out.signed(i64::from(now) - i64::from(before), 5);
            }
        }
        out.flag(self.turn != base.turn);
        if self.turn != base.turn {
            let upright = self.turn & 1 != 0;
            out.flag(upright);
            let bits = if upright { YAW_BITS } else { 3 * TURN_BITS + 2 };
            out.bits(self.turn >> 1, bits);
        }
    }

    pub fn read(input: &mut BitReader<'_>, base: &Self) -> Read<Self> {
        let mut out = *base;
        if input.flag()? {
            for x in &mut out.at {
                let moved = i64::from(*x) + input.signed(5)?;
                *x = i32::try_from(moved).map_err(|_| OutOfBits)?;
            }
        }
        if input.flag()? {
            let upright = input.flag()?;
            let bits = if upright { YAW_BITS } else { 3 * TURN_BITS + 2 };
            out.turn = input.bits(bits)? << 1 | u64::from(upright);
        }
        Ok(out)
    }
}

fn pack_turn(turn: Quat) -> u64 {
    let q = turn.normalize_or_identity(1e-12).to_xyzw();
    let [x, y, z, w] = q;
    if x.abs() < 1e-4 && z.abs() < 1e-4 {
        let part = 2.0 * y.atan2(w) / TAU;
        let steps = (part * (1 << YAW_BITS) as f32).round() as i64;
        return ((steps & ((1 << YAW_BITS) - 1)) as u64) << 1 | 1;
    }
    // The largest part follows from the others.
    let largest = (0..4).max_by(|a, b| q[*a].abs().total_cmp(&q[*b].abs()));
    let largest = largest.unwrap_or(3);
    let sign = q[largest].signum();
    let half = ((1 << (TURN_BITS - 1)) - 1) as f32;
    let mut out = largest as u64;
    for (index, part) in q.into_iter().enumerate() {
        if index != largest {
            let part = (part * sign / FRAC_1_SQRT_2 * half).round() + half;
            out = out << TURN_BITS | part.clamp(0.0, 2.0 * half) as u64;
        }
    }
    out << 1
}

fn unpack_turn(packed: u64) -> Quat {
    let bits = packed >> 1;
    if packed & 1 != 0 {
        let half = bits as f32 / (1 << YAW_BITS) as f32 * TAU / 2.0;
        return Quat::from_xyzw([0.0, half.sin(), 0.0, half.cos()]);
    }
    let largest = (bits >> (3 * TURN_BITS)) as usize & 3;
    let half = ((1 << (TURN_BITS - 1)) - 1) as f32;
    let mut q = [0.0; 4];
    let mut rest = 1.0;
    let others = (0..4).filter(|index| *index != largest);
    for (place, index) in others.enumerate() {
        let shift = (2 - place as u32) * TURN_BITS;
        let part = (bits >> shift) & ((1 << TURN_BITS) - 1);
        q[index] = (part as f32 - half) / half * FRAC_1_SQRT_2;
        rest -= q[index] * q[index];
    }
    q[largest] = rest.max(0.0).sqrt();
    Quat::from_xyzw(q).normalize_or_identity(1e-12)
}

/// An animation that a script started.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clip {
    /// In the [`NameBook`].
    pub name: u16,
    pub looping: bool,
    pub speed: f32,
    pub blend: f32,
    pub start: Step,
    /// `control` started it, so the computer of the owner did so by itself.
    pub steered: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Prop {
    pub owner_only: bool,
    /// `None` if the script took the property away.
    pub value: Option<Rc<ScriptValue>>,
}

/// What a script tells a figure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphKind {
    /// Of its animation graph.
    Value,
    /// Its value is the step in which it was set.
    Trigger,
    /// What its head or a hand follows.
    Goal,
    /// The place in the world that this is at. It goes by itself, as it may change all the time.
    GoalPlace,
}

/// This travels as properties whose names no script would use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphKey<'a> {
    pub name: &'a str,
    pub kind: GraphKind,
    /// As in [`Clip::steered`].
    pub steered: bool,
}

impl<'a> GraphKey<'a> {
    pub fn text(self) -> String {
        let kind = match self.kind {
            GraphKind::Value => 'v',
            GraphKind::Trigger => 't',
            GraphKind::Goal => 'g',
            GraphKind::GoalPlace => 'p',
        };
        let kind = if self.steered {
            kind.to_ascii_uppercase()
        } else {
            kind
        };
        format!("\u{1}{kind}{}", self.name)
    }

    pub fn parse(text: &'a str) -> Option<Self> {
        let rest = text.strip_prefix('\u{1}')?;
        let kind = rest.chars().next()?;
        Some(Self {
            name: rest.get(1..)?,
            kind: match kind.to_ascii_lowercase() {
                't' => GraphKind::Trigger,
                'g' => GraphKind::Goal,
                'p' => GraphKind::GoalPlace,
                _ => GraphKind::Value,
            },
            steered: kind.is_ascii_uppercase(),
        })
    }
}

/// How an entity differs from its start.
#[derive(Clone, Debug, PartialEq)]
pub struct EntityState {
    pub place: Place,
    /// Set for the entity itself, not taken over from its parent.
    pub owner: Option<PlayerId>,
    pub clip: Option<Clip>,
    /// By name in the [`NameBook`].
    pub props: BTreeMap<u16, Prop>,
    /// Only for the outermost entity of a group: what is gone from below it.
    pub missing: BTreeSet<EntityId>,
    /// How it is broken, if it is.
    pub apart: Option<Rc<Apart>>,
    /// Where its limbs are, if it is or was limp.
    pub slack: Option<Rc<Slack>>,
    /// What it moves along with, if that is not as the level has it. `place` is next to that.
    pub tie: Option<Rc<Tie>>,
    /// The cutscene that it plays.
    pub scene: Option<Rc<Told>>,
}

impl EntityState {
    /// The start of an entity that hangs at `local` on its parent.
    pub fn start(local: Transform) -> Self {
        Self {
            place: Place::new(local),
            owner: None,
            clip: None,
            props: BTreeMap::new(),
            missing: BTreeSet::new(),
            apart: None,
            slack: None,
            tie: None,
            scene: None,
        }
    }
}

/// A state as one client gets it.
#[derive(Clone, Copy)]
pub struct Seen<'a> {
    pub state: &'a EntityState,
    /// Whether it gets what is for the owner.
    pub owner: bool,
}

impl Seen<'_> {
    fn prop(&self, name: u16) -> Option<&Prop> {
        let prop = self.state.props.get(&name)?;
        (self.owner || !prop.owner_only).then_some(prop)
    }
}

/// Numbers for the names of properties, animations and prefabs. A name goes along with its number
/// until the client has confirmed it.
#[derive(Debug, Default)]
pub struct NameBook {
    names: Vec<Rc<str>>,
    numbers: BTreeMap<Rc<str>, u16>,
}

impl NameBook {
    pub fn number(&mut self, name: &str) -> u16 {
        if let Some(number) = self.numbers.get(name) {
            return *number;
        }
        // Names come from scripts and levels, which do not have that many. If one makes them up,
        // the last number stands for all of the rest.
        let number = self.names.len().min(usize::from(u16::MAX)) as u16;
        let name: Rc<str> = Rc::from(name);
        self.names.push(name.clone());
        self.numbers.insert(name, number);
        number
    }

    pub fn name(&self, number: u16) -> &str {
        self.names
            .get(usize::from(number))
            .map_or("", |name| &**name)
    }
}

/// Writes the names of one packet to one client.
pub struct NameWriter<'a> {
    pub book: &'a NameBook,
    /// What the client knows for sure.
    pub known: &'a BTreeSet<u16>,
    /// What this packet tells.
    pub told: Vec<u16>,
}

impl NameWriter<'_> {
    pub fn write(&mut self, out: &mut BitWriter, number: u16) {
        out.varint(u64::from(number), 5);
        let known = self.known.contains(&number);
        out.flag(known);
        if !known {
            out.text(self.book.name(number));
            self.told.push(number);
        }
    }
}

/// The names a client has heard of.
pub type Names = BTreeMap<u16, Rc<str>>;

pub fn read_name(input: &mut BitReader<'_>, names: &mut Names) -> Read<u16> {
    let number = u16::try_from(input.varint(5)?).map_err(|_| OutOfBits)?;
    if !input.flag()? {
        let name = input.text()?;
        names.entry(number).or_insert_with(|| Rc::from(name));
    }
    names
        .contains_key(&number)
        .then_some(number)
        .ok_or(OutOfBits)
}

pub fn write_id(out: &mut BitWriter, id: EntityId) {
    let runtime = id.checked_sub(FIRST_RUNTIME_ENTITY_ID);
    out.flag(runtime.is_some());
    out.varint(runtime.unwrap_or(id), 5);
}

pub fn read_id(input: &mut BitReader<'_>) -> Read<EntityId> {
    let runtime = input.flag()?;
    let number = input.varint(5)?;
    let first = if runtime { FIRST_RUNTIME_ENTITY_ID } else { 0 };
    number.checked_add(first).ok_or(OutOfBits)
}

/// Writes how `now` differs from `base`.
pub fn write_state(out: &mut BitWriter, now: Seen<'_>, base: Seen<'_>, names: &mut NameWriter<'_>) {
    let (state, old) = (now.state, base.state);
    state.place.write(out, &old.place);
    let visible = |seen: Seen<'_>| -> Vec<u16> {
        let props = seen.state.props.iter();
        let props = props.filter(|(_, prop)| seen.owner || !prop.owner_only);
        props.map(|(name, _)| *name).collect()
    };
    let changed: Vec<u16> = visible(now)
        .into_iter()
        .filter(|name| base.prop(*name).map(|p| &p.value) != now.prop(*name).map(|p| &p.value))
        .collect();
    let back: Vec<u16> = visible(base)
        .into_iter()
        .filter(|name| now.prop(*name).is_none())
        .collect();
    let rest = state.place.scale != old.place.scale
        || state.owner != old.owner
        || state.clip != old.clip
        || state.missing != old.missing
        || state.apart != old.apart
        || state.slack != old.slack
        || state.tie != old.tie
        || state.scene != old.scene
        || !changed.is_empty()
        || !back.is_empty();
    out.flag(rest);
    if !rest {
        return;
    }
    out.flag(state.place.scale != old.place.scale);
    if state.place.scale != old.place.scale {
        let [x, y, z] = state.place.scale;
        let even = x == y && y == z;
        out.flag(even);
        let parts = if even { 1 } else { 3 };
        for part in &state.place.scale[..parts] {
            out.bits(u64::from(*part), 32);
        }
    }
    out.flag(state.owner != old.owner);
    if state.owner != old.owner {
        out.varint(u64::from(state.owner.unwrap_or(0)), 4);
    }
    out.flag(state.clip != old.clip);
    if state.clip != old.clip {
        out.flag(state.clip.is_some());
        if let Some(clip) = state.clip {
            names.write(out, clip.name);
            out.flag(clip.looping);
            out.flag(clip.steered);
            for number in [clip.speed, clip.blend] {
                out.f32(number);
            }
            out.varint(u64::from(clip.start), 8);
        }
    }
    out.flag(state.missing != old.missing);
    if state.missing != old.missing {
        out.varint(state.missing.len() as u64, 4);
        for id in &state.missing {
            write_id(out, *id);
        }
    }
    out.flag(state.apart != old.apart);
    if state.apart != old.apart {
        out.flag(state.apart.is_some());
        if let Some(apart) = &state.apart {
            apart.write(out, old.apart.as_deref());
        }
    }
    out.flag(state.slack != old.slack);
    if state.slack != old.slack {
        out.flag(state.slack.is_some());
        if let Some(slack) = &state.slack {
            slack.write(out, old.slack.as_deref());
        }
    }
    out.flag(state.tie != old.tie);
    if state.tie != old.tie {
        out.flag(state.tie.is_some());
        if let Some(tie) = &state.tie {
            out.flag(tie.to.is_some());
            if let Some(to) = tie.to {
                write_id(out, to);
            }
            out.flag(tie.joint.is_some());
            if let Some(joint) = &tie.joint {
                out.text(joint);
            }
        }
    }
    out.flag(state.scene != old.scene);
    if state.scene != old.scene {
        out.flag(state.scene.is_some());
        if let Some(told) = &state.scene {
            write_scene(out, told);
        }
    }
    for name in changed {
        out.flag(true);
        names.write(out, name);
        out.flag(true);
        let value = now.prop(name).and_then(|prop| prop.value.as_ref());
        out.flag(value.is_some());
        if let Some(value) = value {
            write_value(out, value);
        }
    }
    for name in back {
        out.flag(true);
        names.write(out, name);
        out.flag(false);
    }
    out.flag(false);
}

fn write_scene(out: &mut BitWriter, told: &Told) {
    out.text(&told.sequence);
    out.varint(u64::from(told.step), 8);
    out.f64(told.time);
    out.f64(told.speed);
    out.flag(told.over);
    out.varint(told.roles.len() as u64, 4);
    for (role, id) in &told.roles {
        out.text(role);
        write_id(out, *id);
    }
}

fn read_scene(input: &mut BitReader<'_>) -> Read<Told> {
    let sequence = input.text()?;
    let step = read_step(input)?;
    let mut number =
        || Ok(input.f64()?).and_then(|x: f64| x.is_finite().then_some(x).ok_or(OutOfBits));
    let (time, speed) = (number()?, number()?);
    let over = input.flag()?;
    let mut roles = BTreeMap::new();
    for _ in 0..input.varint(4)? {
        roles.insert(input.text()?, read_id(input)?);
    }
    Ok(Told {
        sequence,
        step,
        time,
        speed,
        over,
        roles,
    })
}

/// Reads a state that was written against `base`.
pub fn read_state(
    input: &mut BitReader<'_>,
    base: &EntityState,
    names: &mut Names,
) -> Read<EntityState> {
    let mut out = base.clone();
    out.place = Place::read(input, &base.place)?;
    if !input.flag()? {
        return Ok(out);
    }
    if input.flag()? {
        if input.flag()? {
            out.place.scale = [input.bits(32)? as u32; 3];
        } else {
            for part in &mut out.place.scale {
                *part = input.bits(32)? as u32;
            }
        }
        if out
            .place
            .scale
            .iter()
            .any(|x| !f32::from_bits(*x).is_finite())
        {
            return Err(OutOfBits);
        }
    }
    if input.flag()? {
        let owner = PlayerId::try_from(input.varint(4)?).map_err(|_| OutOfBits)?;
        out.owner = (owner != 0).then_some(owner);
    }
    if input.flag()? {
        out.clip = None;
        if input.flag()? {
            out.clip = Some(Clip {
                name: read_name(input, names)?,
                looping: input.flag()?,
                steered: input.flag()?,
                speed: finite(input.f32()?)?,
                blend: finite(input.f32()?)?,
                start: read_step(input)?,
            });
        }
    }
    if input.flag()? {
        out.missing.clear();
        for _ in 0..input.varint(4)? {
            out.missing.insert(read_id(input)?);
        }
    }
    if input.flag()? {
        out.apart = match input.flag()? {
            true => Some(Rc::new(Apart::read(input, base.apart.as_deref())?)),
            false => None,
        };
    }
    if input.flag()? {
        out.slack = match input.flag()? {
            true => Some(Rc::new(Slack::read(input, base.slack.as_deref())?)),
            false => None,
        };
    }
    if input.flag()? {
        out.tie = match input.flag()? {
            true => {
                let to = if input.flag()? {
                    Some(read_id(input)?)
                } else {
                    None
                };
                let joint = if input.flag()? {
                    Some(input.text()?)
                } else {
                    None
                };
                Some(Rc::new(Tie { to, joint }))
            }
            false => None,
        };
    }
    if input.flag()? {
        out.scene = match input.flag()? {
            true => Some(Rc::new(read_scene(input)?)),
            false => None,
        };
    }
    while input.flag()? {
        let name = read_name(input, names)?;
        if input.flag()? {
            let value = if input.flag()? {
                Some(Rc::new(read_value(input, 0)?))
            } else {
                None
            };
            let owner_only = false;
            out.props.insert(name, Prop { owner_only, value });
        } else {
            out.props.remove(&name);
        }
    }
    Ok(out)
}

pub fn read_step(input: &mut BitReader<'_>) -> Read<Step> {
    Step::try_from(input.varint(8)?).map_err(|_| OutOfBits)
}

pub fn finite(x: f32) -> Read<f32> {
    if x.is_finite() { Ok(x) } else { Err(OutOfBits) }
}

pub fn write_vec(out: &mut BitWriter, v: Vec3) {
    for x in v.to_array() {
        out.f32(x);
    }
}

pub fn read_vec(input: &mut BitReader<'_>) -> Read<Vec3> {
    Ok(Vec3::new(
        finite(input.f32()?)?,
        finite(input.f32()?)?,
        finite(input.f32()?)?,
    ))
}

/// Values keep every bit. Whole numbers and numbers that fit into 32 bits are shorter.
pub fn write_value(out: &mut BitWriter, value: &ScriptValue) {
    let mut tag = |tag: u64| out.bits(tag, 4);
    match value {
        ScriptValue::Bool(false) => tag(0),
        ScriptValue::Bool(true) => tag(1),
        ScriptValue::Number(v) => {
            let whole = *v as i64;
            if whole as f64 == *v && whole.abs() < 1 << 40 && !(*v == 0.0 && v.is_sign_negative()) {
                tag(2);
                out.signed(whole, 6);
            } else if f64::from(*v as f32).to_bits() == v.to_bits() {
                tag(3);
                out.f32(*v as f32);
            } else {
                tag(4);
                out.f64(*v);
            }
        }
        ScriptValue::Text(v) => {
            tag(5);
            out.text(v);
        }
        ScriptValue::Vec3(v) => {
            tag(6);
            for x in v {
                out.f32(*x);
            }
        }
        ScriptValue::Entity(v) => {
            tag(7);
            out.varint(*v, 6);
        }
        ScriptValue::List(items) => {
            tag(8);
            out.varint(items.len() as u64, 5);
            for item in items {
                write_value(out, item);
            }
        }
        ScriptValue::Map(map) => {
            tag(9);
            out.varint(map.len() as u64, 5);
            for (key, item) in map {
                out.text(key);
                write_value(out, item);
            }
        }
    }
}

pub fn read_value(input: &mut BitReader<'_>, depth: usize) -> Read<ScriptValue> {
    if depth > MAX_DEPTH {
        return Err(OutOfBits);
    }
    Ok(match input.bits(4)? {
        0 => ScriptValue::Bool(false),
        1 => ScriptValue::Bool(true),
        2 => ScriptValue::Number(input.signed(6)? as f64),
        3 => ScriptValue::Number(f64::from(input.f32()?)),
        4 => ScriptValue::Number(input.f64()?),
        5 => ScriptValue::Text(input.text()?),
        6 => ScriptValue::Vec3([input.f32()?, input.f32()?, input.f32()?]),
        7 => ScriptValue::Entity(input.varint(6)?),
        // Every item takes bits, so a wrong count ends where the packet does.
        8 => {
            let mut items = Vec::new();
            for _ in 0..input.varint(5)? {
                items.push(read_value(input, depth + 1)?);
            }
            ScriptValue::List(items)
        }
        9 => {
            let mut map = BTreeMap::new();
            for _ in 0..input.varint(5)? {
                map.insert(input.text()?, read_value(input, depth + 1)?);
            }
            ScriptValue::Map(map)
        }
        _ => return Err(OutOfBits),
    })
}

/// Everything that decides how an entity that a player steers goes on, without any rounding. The
/// computer of the player compares it with what it expected.
#[derive(Clone, Debug, PartialEq)]
pub struct Motion {
    /// Next to the parent.
    pub local: Transform,
    pub body: MotionBody,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MotionBody {
    Character {
        motion: CharacterMotion,
        /// Where it is as seen from the ground it stands on, if that can move.
        ride: Option<Vec3>,
    },
    Kinematic {
        velocity: Vec3,
    },
    /// It falls by itself, and a player pushes it or may do so soon.
    Loose {
        velocity: Vec3,
        /// In radians per second.
        spin: Vec3,
        /// What the driver of a vehicle does, until they do something else.
        pedals: Option<Pedals>,
        /// How the wheels and the gears of a vehicle go on. Only its driver hears of the wheels.
        rolls: Option<VehicleMotion>,
    },
    None,
}

/// Steps of a speed that are told of a loose body, in one metre or radian per second. What it does
/// here and at the server differs by more than this.
const PER_SPEED: f32 = 256.0;
const SPEED_BITS: u32 = 6;
const GEAR_BITS: u32 = 4;
/// Steps of the time that a change of gear takes, in one second.
const PER_SHIFT: f32 = 60.0;
/// More than any level has on one vehicle.
const MOST_WHEELS: u64 = 256;

fn write_pedals(out: &mut BitWriter, pedals: Option<Pedals>) {
    out.flag(pedals.is_some());
    let Some(pedals) = pedals else {
        return;
    };
    let Pedals {
        throttle,
        steer,
        brake,
        hand_brake,
        gear,
    } = pedals;
    for part in [throttle, steer, brake, hand_brake] {
        // Most of the time a pedal is up or all the way down.
        out.flag(part == 0.0);
        if part != 0.0 {
            out.flag(part == 1.0);
            if part != 1.0 {
                out.f32(part);
            }
        }
    }
    out.flag(gear.is_some());
    if let Some(gear) = gear {
        out.signed(gear.into(), GEAR_BITS);
    }
}

fn read_gear(input: &mut BitReader<'_>) -> Read<i8> {
    i8::try_from(input.signed(GEAR_BITS)?).map_err(|_| OutOfBits)
}

fn write_rolls(out: &mut BitWriter, rolls: Option<&VehicleMotion>) {
    out.flag(rolls.is_some());
    let Some(rolls) = rolls else {
        return;
    };
    out.varint(rolls.wheels.len() as u64, 3);
    let rests = rolls.wheels.iter().all(|speed| *speed == 0.0);
    out.flag(rests);
    if !rests {
        for speed in &rolls.wheels {
            out.f32(*speed);
        }
    }
    out.signed(rolls.gear.into(), GEAR_BITS);
    out.flag(rolls.shift != 0.0);
    if rolls.shift != 0.0 {
        out.f32(rolls.shift);
    }
}

fn read_rolls(input: &mut BitReader<'_>) -> Read<Option<VehicleMotion>> {
    if !input.flag()? {
        return Ok(None);
    }
    let count = input.varint(3)?;
    let rests = input.flag()?;
    let mut wheels = Vec::new();
    for _ in 0..count.min(MOST_WHEELS) {
        wheels.push(if rests { 0.0 } else { finite(input.f32()?)? });
    }
    if count > MOST_WHEELS {
        return Err(OutOfBits);
    }
    let gear = read_gear(input)?;
    let shift = if input.flag()? {
        finite(input.f32()?)?
    } else {
        0.0
    };
    Ok(Some(VehicleMotion {
        wheels,
        gear,
        shift,
    }))
}

fn read_pedals(input: &mut BitReader<'_>) -> Read<Option<Pedals>> {
    if !input.flag()? {
        return Ok(None);
    }
    let mut parts = [0.0; 4];
    for part in &mut parts {
        if !input.flag()? {
            *part = if input.flag()? {
                1.0
            } else {
                finite(input.f32()?)?
            };
        }
    }
    let [throttle, steer, brake, hand_brake] = parts;
    let gear = match input.flag()? {
        true => Some(read_gear(input)?),
        false => None,
    };
    Ok(Some(Pedals {
        throttle,
        steer,
        brake,
        hand_brake,
        gear,
    }))
}

/// A loose body is rounded, and its place is left out, because the state next to it says as much.
/// `exact` is for one that the player steers.
pub fn write_motion(out: &mut BitWriter, motion: &Motion, exact: bool) {
    let loose = matches!(motion.body, MotionBody::Loose { .. });
    let plain = !exact && matches!(motion.body, MotionBody::Loose { pedals: None, .. });
    out.flag(plain);
    if !plain {
        out.flag(loose);
    }
    if let MotionBody::Loose {
        velocity,
        spin,
        pedals,
        rolls,
    } = &motion.body
    {
        let (velocity, spin, pedals) = (*velocity, *spin, *pedals);
        if !plain {
            write_pedals(out, pedals);
            out.flag(exact);
        }
        let rests = velocity == Vec3::ZERO && spin == Vec3::ZERO;
        out.flag(rests);
        if !rests && !exact {
            for speed in velocity.to_array().into_iter().chain(spin.to_array()) {
                out.signed((speed * PER_SPEED).round() as i64, SPEED_BITS);
            }
        }
        if !rests && exact {
            write_vec(out, velocity);
            write_vec(out, spin);
        }
        if exact {
            write_vec(out, motion.local.translation);
            for part in motion.local.rotation.to_xyzw() {
                out.f32(part);
            }
            write_rolls(out, rolls.as_ref());
        } else if !plain {
            // Its wheels turn as fast as it goes, more or less.
            let gears = rolls.as_ref().filter(|rolls| rolls.gear != 0);
            out.flag(gears.is_some());
            if let Some(gears) = gears {
                out.signed(gears.gear.into(), GEAR_BITS);
                out.varint((gears.shift * PER_SHIFT).round() as u64, GEAR_BITS);
            }
        }
        return;
    }
    let Transform {
        translation,
        rotation: turn,
        scale,
    } = motion.local;
    let upright = turn.x == 0.0 && turn.z == 0.0;
    out.flag(upright);
    let [x, y, z, w] = turn.to_xyzw();
    if !upright {
        out.f32(x);
        out.f32(z);
    }
    out.f32(y);
    out.f32(w);
    out.flag(scale != Vec3::ONE);
    if scale != Vec3::ONE {
        write_vec(out, scale);
    }
    let some = |out: &mut BitWriter, v: Vec3| {
        out.flag(v != Vec3::ZERO);
        if v != Vec3::ZERO {
            write_vec(out, v);
        }
    };
    write_vec(out, translation);
    match &motion.body {
        MotionBody::None | MotionBody::Loose { .. } => out.bits(0, 2),
        MotionBody::Kinematic { velocity } => {
            out.bits(1, 2);
            some(out, *velocity);
        }
        MotionBody::Character { motion, ride } => {
            out.bits(2, 2);
            // The place in the world, which is the same for a character that hangs on nothing.
            out.flag(motion.position != translation);
            if motion.position != translation {
                write_vec(out, motion.position);
            }
            some(out, motion.walk);
            out.flag(motion.own == motion.walk);
            if motion.own != motion.walk {
                some(out, motion.own);
            }
            for speed in [
                (motion.rise != 0.0).then_some(motion.rise),
                motion.vertical,
                motion.jump,
            ] {
                out.flag(speed.is_some());
                if let Some(speed) = speed {
                    out.f32(speed);
                }
            }
            out.flag(motion.grounded);
            out.flag(motion.ground.is_some());
            if let Some(ground) = motion.ground {
                write_id(out, ground);
            }
            out.flag(ride.is_some());
            if let Some(ride) = ride {
                write_vec(out, *ride);
            }
        }
    }
}

/// `place` is where the state that came along has it.
pub fn read_motion(input: &mut BitReader<'_>, place: &Place) -> Read<Motion> {
    let plain = input.flag()?;
    if plain || input.flag()? {
        let (pedals, exact) = match plain {
            true => (None, false),
            false => (read_pedals(input)?, input.flag()?),
        };
        let mut speeds = [Vec3::ZERO; 2];
        if !input.flag()? {
            for speed in &mut speeds {
                *speed = if exact {
                    read_vec(input)?
                } else {
                    let mut part = || Ok(input.signed(SPEED_BITS)? as f32 / PER_SPEED);
                    Vec3::new(part()?, part()?, part()?)
                };
            }
        }
        let [velocity, spin] = speeds;
        let mut local = place.transform();
        let mut rolls = None;
        if exact {
            local.translation = read_vec(input)?;
            let mut turn = [0.0; 4];
            for part in &mut turn {
                *part = finite(input.f32()?)?;
            }
            local.rotation = Quat::from_xyzw(turn);
            rolls = read_rolls(input)?;
        } else if !plain && input.flag()? {
            rolls = Some(VehicleMotion {
                wheels: Vec::new(),
                gear: read_gear(input)?,
                shift: input.varint(GEAR_BITS)?.min(PER_SHIFT as u64) as f32 / PER_SHIFT,
            });
        }
        return Ok(Motion {
            local,
            body: MotionBody::Loose {
                velocity,
                spin,
                pedals,
                rolls,
            },
        });
    }
    let upright = input.flag()?;
    let (mut x, mut z) = (0.0, 0.0);
    if !upright {
        x = finite(input.f32()?)?;
        z = finite(input.f32()?)?;
    }
    let y = finite(input.f32()?)?;
    let rotation = Quat::from_xyzw([x, y, z, finite(input.f32()?)?]);
    let scale = if input.flag()? {
        read_vec(input)?
    } else {
        Vec3::ONE
    };
    let some = |input: &mut BitReader<'_>| -> Read<Vec3> {
        if input.flag()? {
            read_vec(input)
        } else {
            Ok(Vec3::ZERO)
        }
    };
    let translation = read_vec(input)?;
    let body = match input.bits(2)? {
        0 => MotionBody::None,
        1 => MotionBody::Kinematic {
            velocity: some(input)?,
        },
        2 => {
            let position = if input.flag()? {
                read_vec(input)?
            } else {
                translation
            };
            let walk = some(input)?;
            let own = if input.flag()? { walk } else { some(input)? };
            let mut speeds = [None; 3];
            for speed in &mut speeds {
                if input.flag()? {
                    *speed = Some(finite(input.f32()?)?);
                }
            }
            let [rise, vertical, jump] = speeds;
            let grounded = input.flag()?;
            let ground = if input.flag()? {
                Some(read_id(input)?)
            } else {
                None
            };
            let ride = if input.flag()? {
                Some(read_vec(input)?)
            } else {
                None
            };
            MotionBody::Character {
                motion: CharacterMotion {
                    position,
                    walk,
                    own,
                    rise: rise.unwrap_or(0.0),
                    vertical,
                    jump,
                    grounded,
                    ground,
                },
                ride,
            }
        }
        _ => return Err(OutOfBits),
    };
    Ok(Motion {
        local: Transform::new(translation, rotation, scale),
        body,
    })
}

#[cfg(test)]
mod tests {
    use foundation::rng::{Rng, SplitMix64};

    use super::*;

    fn turn(rng: &mut Rng, upright: bool) -> Quat {
        let mut part = || rng.next_f32_unit() * 2.0 - 1.0;
        let (x, z) = if upright {
            (0.0, 0.0)
        } else {
            (part(), part())
        };
        Quat::from_xyzw([x, part(), z, part()]).normalize_or_identity(1e-9)
    }

    #[test]
    fn places_are_rounded_a_little() {
        let mut rng = Rng::from_seed(SplitMix64::new(3).next_u64());
        let mut worst = 0.0_f32;
        for round in 0..20_000 {
            let position = Vec3::new(
                rng.next_f32_unit() * 900.0 - 450.0,
                rng.next_f32_unit() * 50.0,
                rng.next_f32_unit() * 900.0 - 450.0,
            );
            let exact = Transform::new(position, turn(&mut rng, round % 2 == 0), Vec3::ONE);
            let place = Place::new(exact);
            let back = place.transform();
            assert!((back.translation - position).length() < 0.002, "{back:?}");
            let angle = back.rotation.angular_distance(exact.rotation);
            worst = worst.max(angle.to_degrees());
            // Rounding again changes nothing, so a state that comes back is the same state.
            assert_eq!(Place::new(back).at, place.at);
        }
        assert!(worst < 0.25, "{worst} degrees");
        assert_eq!(
            Place::new(Transform::IDENTITY).transform(),
            Transform::IDENTITY
        );
    }

    fn values() -> Vec<ScriptValue> {
        let list = vec![ScriptValue::Number(1.5), ScriptValue::Text("Tür".into())];
        let map = [("a b".to_owned(), ScriptValue::List(list.clone()))];
        vec![
            ScriptValue::Bool(true),
            ScriptValue::Number(-0.0),
            ScriptValue::Number(-12.0),
            ScriptValue::Number(0.1),
            ScriptValue::Number(0.25),
            ScriptValue::Number(1e300),
            ScriptValue::Number(f64::INFINITY),
            ScriptValue::Entity(FIRST_RUNTIME_ENTITY_ID + 7),
            ScriptValue::Vec3([1.0, -2.5, 1e-9]),
            ScriptValue::List(list),
            ScriptValue::Map(BTreeMap::from(map)),
        ]
    }

    #[test]
    fn values_arrive_unchanged() {
        for value in values() {
            let mut out = BitWriter::new();
            write_value(&mut out, &value);
            let bytes = out.into_bytes();
            let back = read_value(&mut BitReader::new(&bytes), 0).unwrap();
            assert_eq!(back.to_json(), value.to_json());
        }
        let mut deep = ScriptValue::Bool(true);
        for _ in 0..40 {
            deep = ScriptValue::List(vec![deep]);
        }
        let mut out = BitWriter::new();
        write_value(&mut out, &deep);
        assert!(read_value(&mut BitReader::new(out.as_bytes()), 0).is_err());
    }

    fn state(book: &mut NameBook, seed: u64) -> EntityState {
        let mut rng = Rng::from_seed(seed);
        let position = Vec3::new(
            rng.next_f32_unit() * 9.0,
            rng.next_f32_unit(),
            rng.next_f32_unit(),
        );
        let mut state = EntityState::start(Transform::new(
            position,
            turn(&mut rng, false),
            Vec3::ONE * (1.0 + (seed % 3) as f32),
        ));
        state.owner = seed.is_multiple_of(2).then_some(seed as PlayerId + 1);
        state.clip = (!seed.is_multiple_of(3)).then(|| Clip {
            name: book.number("walk"),
            looping: seed.is_multiple_of(4),
            speed: 1.5,
            blend: 0.25,
            start: seed as Step * 100,
            steered: true,
        });
        for (index, value) in values().into_iter().enumerate() {
            if rng.next_f32_unit() < 0.5 {
                let owner_only = index % 3 == 0;
                let value = (index % 4 != 0).then(|| Rc::new(value));
                let name = book.number(&format!("value {index}"));
                state.props.insert(name, Prop { owner_only, value });
            }
        }
        state.missing = (0..seed % 4).collect();
        state.scene = seed.is_multiple_of(3).then(|| {
            Rc::new(Told {
                sequence: "arrival".to_owned(),
                step: seed as Step,
                time: 0.1 * seed as f64,
                speed: -1.0,
                over: seed == 6,
                roles: [("Guard \"1\"".to_owned(), 5 + seed)].into(),
            })
        });
        state
    }

    #[test]
    fn a_state_arrives_whatever_it_is_compared_with() {
        let mut book = NameBook::default();
        let states: Vec<_> = (0..12).map(|seed| state(&mut book, seed)).collect();
        let mut names = Names::new();
        let mut known = BTreeSet::new();
        for (index, now) in states.iter().enumerate() {
            for base in &states {
                for (owner, was_owner) in
                    [(true, true), (false, false), (true, false), (false, true)]
                {
                    // What a client has of a state.
                    let of = |state: &EntityState, owner: bool| {
                        let mut state = state.clone();
                        state.props.retain(|_, prop| owner || !prop.owner_only);
                        for prop in state.props.values_mut() {
                            prop.owner_only = false;
                        }
                        state
                    };
                    let mut writer = NameWriter {
                        book: &book,
                        known: &known,
                        told: Vec::new(),
                    };
                    let mut out = BitWriter::new();
                    let seen = |state, owner| Seen { state, owner };
                    write_state(
                        &mut out,
                        seen(now, owner),
                        seen(base, was_owner),
                        &mut writer,
                    );
                    let told = writer.told;
                    let bytes = out.into_bytes();
                    let mut input = BitReader::new(&bytes);
                    let back = read_state(&mut input, &of(base, was_owner), &mut names).unwrap();
                    assert_eq!(back, of(now, owner));
                    assert!(input.left() < 8);
                    if index > 5 {
                        known.extend(told);
                    }
                    // Whatever is cut off or changed is an error or another state, no panic.
                    for cut in 0..bytes.len() {
                        let _ = read_state(&mut BitReader::new(&bytes[..cut]), base, &mut names);
                    }
                }
            }
        }
    }

    #[test]
    fn a_motion_arrives_bit_for_bit() {
        let motion = CharacterMotion {
            position: Vec3::new(1.1, 2.2, -3.3),
            walk: Vec3::new(3.0, 0.0, 0.1),
            own: Vec3::new(2.9, 0.0, 0.1),
            rise: -0.7,
            vertical: Some(4.0),
            jump: None,
            grounded: true,
            ground: Some(17),
        };
        let bodies = [
            MotionBody::None,
            MotionBody::Kinematic {
                velocity: Vec3::new(0.0, 0.1, 0.0),
            },
            MotionBody::Character { motion, ride: None },
            MotionBody::Character {
                motion: CharacterMotion {
                    own: motion.walk,
                    rise: 0.0,
                    ground: None,
                    ..motion
                },
                ride: Some(Vec3::new(0.2, 0.3, 0.4)),
            },
            // A player drives it.
            MotionBody::Loose {
                velocity: Vec3::new(0.1, -20.3, 7.7),
                spin: Vec3::new(1e-3, 0.7, -0.2),
                pedals: Some(Pedals {
                    throttle: 1.0,
                    steer: -0.37,
                    brake: 0.0,
                    hand_brake: 1.0,
                    gear: Some(-1),
                }),
                rolls: Some(VehicleMotion {
                    wheels: vec![22.5, 22.25, -3.0, 0.0],
                    gear: 3,
                    shift: 0.125,
                }),
            },
            // It stands, with whoever drives it in charge of nothing but the brake.
            MotionBody::Loose {
                velocity: Vec3::ZERO,
                spin: Vec3::ZERO,
                pedals: Some(Pedals {
                    brake: 0.5,
                    ..Pedals::default()
                }),
                rolls: Some(VehicleMotion {
                    wheels: vec![0.0; 6],
                    ..VehicleMotion::default()
                }),
            },
        ];
        for body in bodies {
            for turn in [Quat::IDENTITY, Quat::from_xyzw([0.5, 0.5, -0.5, 0.5])] {
                let local = Transform::new(motion.position, turn, Vec3::ONE);
                let motion = Motion {
                    local,
                    body: body.clone(),
                };
                let mut out = BitWriter::new();
                write_motion(&mut out, &motion, true);
                let bytes = out.into_bytes();
                let place = Place::new(motion.local);
                assert_eq!(read_motion(&mut BitReader::new(&bytes), &place), Ok(motion));
            }
        }
    }

    #[test]
    fn who_drives_next_to_others_is_told_with_pedals_and_gear() {
        let local = Transform::new(Vec3::new(3.0, 0.75, -20.0), Quat::IDENTITY, Vec3::ONE);
        let body = |wheels| MotionBody::Loose {
            velocity: Vec3::new(0.0, 0.0, -20.5),
            spin: Vec3::ZERO,
            pedals: Some(Pedals {
                throttle: 1.0,
                ..Pedals::default()
            }),
            rolls: Some(VehicleMotion {
                wheels,
                gear: 3,
                shift: 0.05,
            }),
        };
        let motion = |wheels| Motion {
            local,
            body: body(wheels),
        };
        let mut out = BitWriter::new();
        write_motion(&mut out, &motion(vec![58.0; 4]), false);
        let bytes = out.into_bytes();
        assert!(bytes.len() <= 10, "{}", bytes.len());
        let back = read_motion(&mut BitReader::new(&bytes), &Place::new(local));
        assert_eq!(back, Ok(motion(Vec::new())));
    }

    #[test]
    fn a_loose_body_is_told_as_precisely_as_it_needs() {
        let mut rng = Rng::from_seed(SplitMix64::new(9).next_u64());
        for round in 0..2_000 {
            let mut part = |most: f32| (rng.next_f32_unit() * 2.0 - 1.0) * most;
            let velocity = Vec3::new(part(40.0), part(40.0), part(40.0));
            let spin = Vec3::new(part(20.0), part(20.0), part(20.0));
            let rests = round % 3 == 0;
            let (velocity, spin) = if rests {
                (Vec3::ZERO, Vec3::ZERO)
            } else {
                (velocity, spin)
            };
            let at = Vec3::new(part(300.0), part(20.0), part(300.0));
            let local = Transform::new(at, Quat::IDENTITY, Vec3::ONE);
            let pedals = None;
            let body = MotionBody::Loose {
                velocity,
                spin,
                pedals,
                rolls: None,
            };
            let mut out = BitWriter::new();
            write_motion(&mut out, &Motion { local, body }, false);
            let bytes = out.into_bytes();
            assert!(bytes.len() <= if rests { 1 } else { 16 }, "{}", bytes.len());
            let place = Place::new(local);
            let back = read_motion(&mut BitReader::new(&bytes), &place).unwrap();
            assert_eq!(back.local, place.transform());
            let MotionBody::Loose {
                velocity: v,
                spin: s,
                pedals: None,
                rolls: None,
            } = back.body
            else {
                panic!("{back:?}");
            };
            assert!((v - velocity).length() < 0.004 && (s - spin).length() < 0.004);
        }
    }
}
