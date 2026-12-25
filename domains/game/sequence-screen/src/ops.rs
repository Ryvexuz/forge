//! What can be done to a film. Everything here takes a film and changes it at
//! once, so that a drag can begin again from the same film in every frame.

use std::collections::BTreeSet;
use std::sync::Arc;

use sequence::{
    ClipDef, Curve, CutDef, Ease, Fill, Handle, HoldDef, Key, LineDef, MarkDef, NoteDef, Past,
    RoleDef, ShotDef, SoundDef, Then,
};

use crate::film::{Chosen, CurveId, Film, Item, Keys, Kind, Timed, is_switch, list, list_mut};
use crate::time::Clock;

/// Nothing gets shorter than this many frames.
pub(crate) const SHORTEST: f64 = 1.0;

/// Puts things in the order of their times again. Says where each one went.
pub(crate) fn sort<T: Timed>(list: &mut Vec<T>) -> Vec<usize> {
    let mut tagged: Vec<(usize, T)> = std::mem::take(list).into_iter().enumerate().collect();
    tagged.sort_by(|a, b| a.1.at().total_cmp(&b.1.at()));
    let mut places = vec![0; tagged.len()];
    for (now, (before, thing)) in tagged.into_iter().enumerate() {
        places[before] = now;
        list.push(thing);
    }
    places
}

/// The chosen items of each list.
pub(crate) fn groups(chosen: &Chosen) -> impl Iterator<Item = (Kind, usize, Vec<usize>)> {
    let mut groups: Vec<(Kind, usize, Vec<usize>)> = Vec::new();
    for item in &chosen.items {
        match groups.last_mut() {
            Some((kind, role, places)) if (*kind, *role) == (item.kind, item.role) => {
                places.push(item.at);
            }
            _ => groups.push((item.kind, item.role, vec![item.at])),
        }
    }
    groups.into_iter()
}

/// Changes chosen items, puts everything in order and says what is chosen
/// then.
pub fn change_items(
    film: &mut Film,
    chosen: &Chosen,
    mut change: impl FnMut(&mut dyn Timed),
) -> BTreeSet<Item> {
    let mut now = BTreeSet::new();
    for (kind, role, places) in groups(chosen) {
        let sorted = list_mut!(film, kind, role, list => {
            for &at in &places {
                if let Some(item) = list.get_mut(at) {
                    change(item);
                }
            }
            sort(list)
        });
        let sorted = sorted.unwrap_or_default();
        let places = places.iter().filter_map(|&at| sorted.get(at));
        now.extend(places.map(|&at| Item { kind, role, at }));
    }
    now
}

/// Changes chosen keys. One that comes to the time of another takes its place.
pub fn change_keys(film: &mut Film, chosen: &Keys, mut change: impl FnMut(&mut Key)) -> Keys {
    let mut now = Keys::default();
    for (id, places) in chosen.curves() {
        let Some(curve) = film.curve_mut(id) else {
            continue;
        };
        let mut tagged: Vec<(bool, Key)> = curve.0.iter().map(|key| (false, *key)).collect();
        for &at in places {
            if let Some((picked, key)) = tagged.get_mut(at) {
                *picked = true;
                change(key);
            }
        }
        // Of those at the same time, a chosen one comes last and stays.
        tagged.sort_by(|a, b| a.1.at.total_cmp(&b.1.at).then(a.0.cmp(&b.0)));
        let mut keys: Vec<(bool, Key)> = Vec::with_capacity(tagged.len());
        for (picked, key) in tagged {
            match keys.last_mut() {
                Some(last) if last.1.at == key.at => *last = (picked, key),
                _ => keys.push((picked, key)),
            }
        }
        let picked = keys.iter().enumerate().filter(|(_, (picked, _))| *picked);
        now.set(id, picked.map(|(at, _)| at).collect());
        curve.0 = keys.into_iter().map(|(_, key)| key).collect();
    }
    now
}

/// Moves everything chosen in time, but nothing to before the beginning.
pub fn shift(film: &mut Film, chosen: &Chosen, clock: Clock, by: f64) -> Chosen {
    let Some((first, _)) = chosen.span(film) else {
        return chosen.clone();
    };
    let by = by.max(-f64::from(first));
    let moved = |at: f32| clock.tidy(f64::from(at) + by);
    let items = change_items(film, chosen, |item| *item.at_mut() = moved(item.at()));
    let keys = change_keys(film, &chosen.keys, |key| key.at = moved(key.at));
    Chosen { items, keys }
}

/// Makes everything chosen longer or shorter, seen from `around`.
pub fn stretch(film: &mut Film, chosen: &Chosen, clock: Clock, around: f64, by: f64) -> Chosen {
    let to = |at: f32| clock.tidy(around + (f64::from(at) - around) * by);
    let items = change_items(film, chosen, |item| {
        if let Some(length) = item.length() {
            let end = to(item.at() + length);
            let least = clock.seconds(SHORTEST) as f32;
            item.set_length((end - to(item.at())).max(least));
        }
        *item.at_mut() = to(item.at());
    });
    let keys = change_keys(film, &chosen.keys, |key| {
        key.at = to(key.at);
        slopes(key, 1.0 / by);
    });
    Chosen { items, keys }
}

/// The handles of a key that has been stretched.
fn slopes(key: &mut Key, by: f64) {
    let scale = |handle: &mut Handle| handle.slope = (f64::from(handle.slope) * by) as f32;
    if let Ease::Free { leave, .. } = &mut key.ease {
        scale(leave);
    }
    if let Some(arrive) = key.ease.arrive_mut() {
        scale(arrive);
    }
}

/// Changes the values of keys to `value · by + plus`.
pub fn reshape(film: &mut Film, keys: &Keys, by: f64, plus: f64) {
    change_keys(film, keys, |key| {
        key.value = (f64::from(key.value) * by + plus) as f32;
        slopes(key, by);
    });
}

pub fn remove(film: &mut Film, chosen: &Chosen) {
    for (kind, role, places) in groups(chosen) {
        list_mut!(film, kind, role, list => {
            let mut at = 0;
            list.retain(|_| {
                at += 1;
                places.binary_search(&(at - 1)).is_err()
            });
        });
    }
    for (id, places) in chosen.keys.curves() {
        if let Some(curve) = film.curve_mut(id) {
            let mut at = 0;
            curve.0.retain(|_| {
                at += 1;
                places.binary_search(&(at - 1)).is_err()
            });
        }
    }
}

/// An end of an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Start,
    End,
}

/// The time where an item ends, if it says so or `until` knows.
pub fn end(film: &Film, item: Item, until: impl Fn(Item) -> Option<f64>) -> Option<f64> {
    let at = f64::from(film.at(item)?);
    match film.length(item) {
        Some(length) => Some(at + f64::from(length)),
        None => until(item),
    }
}

/// Moves one end of every chosen item. What it plays stays at its time.
pub fn trim(
    film: &mut Film,
    chosen: &Chosen,
    clock: Clock,
    side: Side,
    to: impl Fn(f64) -> f64,
    until: impl Fn(Item) -> Option<f64>,
) -> Chosen {
    let least = clock.seconds(SHORTEST);
    let mut now = Chosen::default();
    for (kind, role, places) in groups(chosen) {
        let ends: Vec<(usize, f64)> = (places.iter())
            .filter_map(|&at| Some((at, end(film, Item { kind, role, at }, &until)?)))
            .collect();
        let sorted = list_mut!(film, kind, role, list => {
            for (at, end) in ends {
                let Some(item) = list.get_mut(at) else {
                    continue;
                };
                let start = f64::from(item.at());
                match side {
                    Side::Start => {
                        let to = f64::from(clock.tidy(to(start).min(end - least)));
                        // Nothing can begin before what it plays does.
                        let to = to.max(start - before(item));
                        item.skip(to - start);
                        *item.at_mut() = to as f32;
                        if item.length().is_some() {
                            item.set_length((end - to) as f32);
                        }
                    }
                    Side::End => {
                        let to = f64::from(clock.tidy(to(end).max(start + least)));
                        item.set_length((to - start) as f32);
                    }
                }
            }
            sort(list)
        });
        let sorted = sorted.unwrap_or_default();
        let places = places.iter().filter_map(|&at| sorted.get(at));
        now.items.extend(places.map(|&at| Item { kind, role, at }));
    }
    now
}

/// How much earlier something could begin, because it plays only from the
/// middle of it.
pub(crate) fn before<T: Timed + Early>(item: &T) -> f64 {
    item.early()
}

pub(crate) trait Early {
    fn early(&self) -> f64 {
        f64::INFINITY
    }
}

impl Early for ClipDef {
    fn early(&self) -> f64 {
        // One that loops goes on before its beginning as well.
        f64::from(self.start) / f64::from(self.speed)
    }
}
impl Early for ShotDef {
    fn early(&self) -> f64 {
        f64::from(self.start) / f64::from(self.speed)
    }
}
impl Early for SoundDef {
    fn early(&self) -> f64 {
        self.start.into()
    }
}
impl Early for HoldDef {}
impl Early for LineDef {}
impl Early for CutDef {}
impl Early for MarkDef {}
impl Early for NoteDef {}

/// Moves an end of a clip or shot, and makes it faster or slower so that it
/// shows the same.
pub fn retime(film: &mut Film, item: Item, clock: Clock, side: Side, to: f64) -> Chosen {
    fn change<T: Timed>(
        item: &mut T,
        speed: &dyn Fn(&mut T, f64),
        clock: Clock,
        side: Side,
        to: f64,
    ) {
        let (start, length) = (
            f64::from(item.at()),
            f64::from(item.length().unwrap_or(1.0)),
        );
        let end = start + length;
        let least = clock.seconds(SHORTEST);
        let (start, end) = match side {
            Side::Start => (f64::from(clock.tidy(to.min(end - least))), end),
            Side::End => (start, f64::from(clock.tidy(to.max(start + least)))),
        };
        speed(item, length / (end - start));
        *item.at_mut() = start as f32;
        item.set_length((end - start) as f32);
    }
    let faster = |speed: &mut f32, by: f64| {
        *speed = (f64::from(*speed) * by).clamp(0.01, 100.0) as f32;
    };
    let sorted = match item.kind {
        Kind::Clip => film.role_mut(item.role).map(|role| {
            if let Some(clip) = role.clips.get_mut(item.at) {
                change(
                    clip,
                    &|clip, by| faster(&mut clip.speed, by),
                    clock,
                    side,
                    to,
                );
            }
            sort(&mut role.clips)
        }),
        Kind::Shot => {
            if let Some(shot) = film.own.shots.get_mut(item.at) {
                change(
                    shot,
                    &|shot, by| faster(&mut shot.speed, by),
                    clock,
                    side,
                    to,
                );
            }
            Some(sort(&mut film.own.shots))
        }
        _ => None,
    };
    let at = sorted.and_then(|places| places.get(item.at).copied());
    Chosen::item(Item {
        at: at.unwrap_or(item.at),
        ..item
    })
}

/// Cuts items in two at this time. The second parts are chosen.
pub fn split(
    film: &mut Film,
    items: &BTreeSet<Item>,
    clock: Clock,
    time: f64,
    until: impl Fn(Item) -> Option<f64>,
) -> Chosen {
    let chosen = Chosen {
        items: items.clone(),
        keys: Keys::default(),
    };
    let time = f64::from(clock.tidy(time));
    let mut now = Chosen::default();
    for (kind, role, places) in groups(&chosen) {
        let ends: Vec<(usize, f64)> = (places.iter())
            .filter_map(|&at| Some((at, end(film, Item { kind, role, at }, &until)?)))
            .collect();
        let first_new = list!(film, kind, role, list => list.len()).unwrap_or(0);
        let sorted = list_mut!(film, kind, role, list => {
            for (at, end) in ends {
                let start = f64::from(list[at].at());
                if time <= start || time >= end {
                    continue;
                }
                let mut second = list[at].clone();
                second.skip(time - start);
                *second.at_mut() = time as f32;
                let was_open = second.length().is_none();
                if !was_open {
                    second.set_length((end - time) as f32);
                }
                list[at].set_length((time - start) as f32);
                list[at].cut(Side::End);
                second.cut(Side::Start);
                list.push(second);
            }
            sort(list)
        });
        let sorted = sorted.unwrap_or_default();
        now.items
            .extend((sorted.iter().skip(first_new)).map(|&at| Item { kind, role, at }));
    }
    now
}

/// What an item does at an end that somebody cut.
pub(crate) trait Cut {
    fn cut(&mut self, _side: Side) {}
}

impl Cut for ClipDef {
    fn cut(&mut self, side: Side) {
        match side {
            Side::Start => (self.blend_in, self.before) = (0.0, Fill::Nothing),
            Side::End => (self.blend_out, self.after) = (0.0, Fill::Nothing),
        }
    }
}
impl Cut for SoundDef {
    fn cut(&mut self, side: Side) {
        if side == Side::End {
            // The other part goes on at once.
            self.fade = 0.0;
        }
    }
}
impl Cut for ShotDef {}
impl Cut for HoldDef {}
impl Cut for LineDef {}
impl Cut for CutDef {
    fn cut(&mut self, side: Side) {
        if side == Side::Start {
            self.blend = 0.0;
        }
    }
}
impl Cut for MarkDef {}
impl Cut for NoteDef {}

/// Puts a new thing in its place among others and says where that is.
pub fn place<T: Timed>(list: &mut Vec<T>, new: T) -> usize {
    let at = list.partition_point(|item| item.at() <= new.at());
    list.insert(at, new);
    at
}

/// Moves clips to another role.
pub fn hand_over(film: &mut Film, chosen: &Chosen, to: usize) -> Chosen {
    let mut now = Chosen {
        items: BTreeSet::new(),
        keys: chosen.keys.clone(),
    };
    let mut moved = Vec::new();
    for item in &chosen.items {
        match film.roles.get(item.role).and_then(|r| r.clips.get(item.at)) {
            Some(clip) if item.kind == Kind::Clip && item.role != to => moved.push(clip.clone()),
            _ => {
                now.items.insert(*item);
            }
        }
    }
    let gone = Chosen {
        items: chosen.items.difference(&now.items).copied().collect(),
        keys: Keys::default(),
    };
    remove(film, &gone);
    let Some(role) = film.role_mut(to) else {
        return now;
    };
    let first_new = role.clips.len();
    role.clips.extend(moved);
    let sorted = sort(&mut role.clips);
    now.items
        .retain(|item| item.kind != Kind::Clip || item.role != to);
    now.items
        .extend(sorted.iter().skip(first_new).map(|&at| Item {
            kind: Kind::Clip,
            role: to,
            at,
        }));
    now
}

/// The chosen things and nothing else, with the roles that they belong to.
pub fn copy(film: &Film, chosen: &Chosen) -> Film {
    let mut out = Film::default();
    (out.own.length, out.own.frames) = (film.own.length, film.own.frames);
    out.own.fade_color = film.own.fade_color;
    let mut roles: BTreeSet<usize> = chosen
        .items
        .iter()
        .filter(|item| item.kind.is_of_role())
        .map(|item| item.role)
        .collect();
    roles.extend(chosen.keys.curves().filter_map(|(curve, _)| curve.role()));
    let mut place_of = std::collections::BTreeMap::new();
    for role in roles {
        let Some(old) = film.roles.get(role) else {
            continue;
        };
        place_of.insert(role, out.roles.len());
        let new = RoleDef {
            name: old.name.clone(),
            values: (old.values.iter())
                .map(|value| sequence::ValueDef {
                    of: value.of.clone(),
                    parts: vec![Curve::default(); value.parts.len()],
                    ..Default::default()
                })
                .collect(),
            ..RoleDef::default()
        };
        out.roles.push(Arc::new(new));
    }
    macro_rules! pick {
        ($list:ident) => {
            |places: &[usize]| {
                let list = &film.own.$list;
                places
                    .iter()
                    .filter_map(|&at| list.get(at).cloned())
                    .collect()
            }
        };
    }
    for (kind, role, places) in groups(chosen) {
        let own = &mut out.own;
        match kind {
            Kind::Cut => own.cuts = pick!(cuts)(&places),
            Kind::Shot => own.shots = pick!(shots)(&places),
            Kind::Sound => own.sounds = pick!(sounds)(&places),
            Kind::Mark => own.marks = pick!(marks)(&places),
            Kind::Line => own.lines = pick!(lines)(&places),
            Kind::Note => own.notes = pick!(notes)(&places),
            Kind::Clip | Kind::Hold => {
                let (Some(old), Some(&to)) = (film.roles.get(role), place_of.get(&role)) else {
                    continue;
                };
                let Some(new) = out.role_mut(to) else {
                    continue;
                };
                for at in places {
                    match kind {
                        Kind::Clip => new.clips.extend(old.clips.get(at).cloned()),
                        _ => new.holds.extend(old.holds.get(at).cloned()),
                    }
                }
            }
        }
    }
    for (id, places) in chosen.keys.curves() {
        let to = match (id, id.role().and_then(|role| place_of.get(&role))) {
            (CurveId::Move { which, .. }, Some(&role)) => CurveId::Move { role, which },
            (CurveId::Value { value, part, .. }, Some(&role)) => {
                CurveId::Value { role, value, part }
            }
            (id, _) => id,
        };
        let keys = film.curve(id).map(|curve| {
            let keys = places.iter().filter_map(|&at| curve.0.get(at).copied());
            keys.collect::<Vec<_>>()
        });
        if let (Some(keys), Some(curve)) = (keys, out.curve_mut(to)) {
            curve.0 = keys;
        }
    }
    for role in &mut out.roles {
        let empty = |value: &sequence::ValueDef| value.parts.iter().all(|part| part.0.is_empty());
        Arc::make_mut(role).values.retain(|value| !empty(value));
    }
    out
}

/// Everything in a film, chosen.
pub fn everything(film: &Film) -> Chosen {
    let mut all = Chosen::default();
    all.items.extend(film.items(&Kind::ALL));
    for id in film.curves() {
        let count = film.curve(id).map_or(0, |curve| curve.0.len());
        all.keys.set(id, (0..count).collect());
    }
    all
}

/// Puts what was copied into a film, the first of it at `time`. What belongs to
/// a role goes to the one with its name, or all of it to `onto` if it is from
/// one role only.
pub fn paste(
    film: &mut Film,
    copied: &Film,
    clock: Clock,
    time: f64,
    onto: Option<usize>,
) -> Result<Chosen, String> {
    let all = everything(copied);
    let Some((first, _)) = all.span(copied) else {
        return Err("there is nothing to paste".to_owned());
    };
    let by = time - f64::from(first);
    let moved = |at: f32| clock.tidy(f64::from(at) + by);
    let mut now = Chosen::default();
    macro_rules! put {
        ($kind:ident, $role:expr, $from:expr, $into:expr) => {{
            let old = $into.len();
            for thing in &$from {
                let mut thing = thing.clone();
                *thing.at_mut() = moved(thing.at());
                $into.push(thing);
            }
            let places = sort(&mut $into).into_iter().skip(old);
            now.items.extend(places.map(|at| Item {
                kind: Kind::$kind,
                role: $role,
                at,
            }));
        }};
    }
    put!(Cut, 0, copied.own.cuts, film.own.cuts);
    put!(Shot, 0, copied.own.shots, film.own.shots);
    put!(Sound, 0, copied.own.sounds, film.own.sounds);
    put!(Mark, 0, copied.own.marks, film.own.marks);
    put!(Line, 0, copied.own.lines, film.own.lines);
    put!(Note, 0, copied.own.notes, film.own.notes);
    let onto = onto.filter(|_| copied.roles.len() == 1);
    for (from, role) in copied.roles.iter().enumerate() {
        let to = match onto.or_else(|| film.role(&role.name)) {
            Some(to) => to,
            None => {
                film.roles.push(Arc::new(RoleDef {
                    name: role.name.clone(),
                    spawn: role.spawn.clone(),
                    ..RoleDef::default()
                }));
                film.roles.len() - 1
            }
        };
        let Some(into) = film.role_mut(to) else {
            continue;
        };
        put!(Clip, to, role.clips, into.clips);
        put!(Hold, to, role.holds, into.holds);
        for value in &role.values {
            let known = into.values.iter_mut().find(|own| own.of == value.of);
            match known {
                Some(own) if own.parts.len() != value.parts.len() => {
                    return Err(format!("`{}` is something else there", value.of));
                }
                Some(_) => {}
                None => into.values.push(sequence::ValueDef {
                    of: value.of.clone(),
                    parts: vec![Curve::default(); value.parts.len()],
                    ..Default::default()
                }),
            }
        }
        for id in copied.curves_of(from) {
            let target = match id {
                CurveId::Move { which, .. } => CurveId::Move { role: to, which },
                CurveId::Value { value, part, .. } => {
                    let of = &role.values[value].of;
                    let values = film.roles[to].values.iter();
                    let Some(value) = values.map(|own| &own.of).position(|own| own == of) else {
                        continue;
                    };
                    CurveId::Value {
                        role: to,
                        value,
                        part,
                    }
                }
                CurveId::Fade | CurveId::Bars => continue,
            };
            paste_keys(film, copied, id, target, &moved, &mut now.keys);
        }
    }
    for id in [CurveId::Fade, CurveId::Bars] {
        paste_keys(film, copied, id, id, &moved, &mut now.keys);
    }
    Ok(now)
}

fn paste_keys(
    film: &mut Film,
    copied: &Film,
    from: CurveId,
    to: CurveId,
    moved: &dyn Fn(f32) -> f32,
    chosen: &mut Keys,
) {
    let (Some(new), Some(curve)) = (copied.curve(from), film.curve_mut(to)) else {
        return;
    };
    let mut times = Vec::new();
    for key in &new.0 {
        let key = Key {
            at: moved(key.at),
            ..*key
        };
        times.push(key.at);
        let place = curve.0.partition_point(|old| old.at < key.at);
        match curve.0.get_mut(place) {
            Some(old) if old.at == key.at => *old = key,
            _ => curve.0.insert(place, key),
        }
    }
    let mut places: Vec<usize> = (times.iter())
        .map(|at| curve.0.partition_point(|key| key.at < *at))
        .collect();
    places.dedup();
    chosen.set(to, places);
}

/// A key at this time with this value. One that is there keeps how it goes on. New ones of what is
/// only on or off hold, for there is nothing in between.
pub fn set_key(film: &mut Film, id: CurveId, at: f32, value: f32) -> Option<usize> {
    let holds = film.value_of(id).is_some_and(|value| is_switch(&value.of));
    let curve = film.curve_mut(id)?;
    let place = curve.0.partition_point(|key| key.at < at);
    let known = curve.0.get(place).is_some_and(|key| key.at == at);
    curve.set(at, value);
    if holds && !known {
        curve.0[place].ease = Ease::Hold;
    }
    Some(place)
}

/// The way to say a turn that is nearest to another one. Each turn can be said
/// in two ways, and a whole round more or less makes no difference.
pub fn turn_near(before: [f32; 3], now: [f32; 3]) -> [f32; 3] {
    let near = |turn: [f32; 3]| {
        std::array::from_fn::<f32, 3, _>(|axis| nearest_turn(before[axis], turn[axis]))
    };
    let far =
        |turn: &[f32; 3]| -> f32 { (0..3).map(|axis| (turn[axis] - before[axis]).abs()).sum() };
    let [x, y, z] = now;
    let (one, other) = (near(now), near([x + 180.0, 180.0 - y, z + 180.0]));
    if far(&other) + 1e-3 < far(&one) {
        other
    } else {
        one
    }
}

/// A turn of `degrees` that is nearest to `before`. Things stand the same way
/// after a whole turn, but do not go there the same way.
pub fn nearest_turn(before: f32, degrees: f32) -> f32 {
    let off = f64::from(degrees) - f64::from(before);
    (f64::from(degrees) - (off / 360.0).round() * 360.0) as f32
}

/// How keys go on, as someone picks it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    Smooth,
    Linear,
    Hold,
    /// By hand, with handles as they are at the moment.
    Hand,
}

impl Way {
    pub fn of(ease: Ease) -> Self {
        match ease {
            Ease::Smooth => Self::Smooth,
            Ease::Free { .. } => Self::Hand,
            Ease::Linear | Ease::Hold | Ease::Into { .. } => match ease.then() {
                Some(Then::Hold) => Self::Hold,
                _ => Self::Linear,
            },
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Smooth => "Smooth",
            Self::Linear => "Linear",
            Self::Hold => "Hold",
            Self::Hand => "By Hand",
        }
    }
}

/// Calls something for every chosen key together with its curve and place.
pub fn each_key(film: &mut Film, keys: &Keys, mut change: impl FnMut(&mut Curve, usize)) {
    for (id, places) in keys.curves() {
        if let Some(curve) = film.curve_mut(id) {
            for &at in places
                .iter()
                .filter(|at| **at < curve.0.len())
                .collect::<Vec<_>>()
            {
                change(curve, at);
            }
        }
    }
}

pub fn set_way(film: &mut Film, keys: &Keys, way: Way) {
    for (id, places) in keys.curves() {
        let Some(curve) = film.curve_mut(id) else {
            continue;
        };
        // Handles as they are now, before those beside them change.
        let eases: Vec<Ease> = (places.iter())
            .map(|&at| match way {
                Way::Smooth => Ease::Smooth,
                Way::Linear => Ease::Linear,
                Way::Hold => Ease::Hold,
                Way::Hand => by_hand(curve, at),
            })
            .collect();
        for (&at, ease) in places.iter().zip(eases) {
            if let Some(key) = curve.0.get_mut(at) {
                key.ease = ease;
            }
        }
    }
}

/// The handles that a key has now. Lines stay lines.
pub fn by_hand(curve: &Curve, at: usize) -> Ease {
    if at >= curve.0.len() {
        return Ease::Smooth;
    }
    let line = |from: usize| {
        let (a, b) = (curve.0.get(from)?, curve.0.get(from + 1)?);
        (a.ease.then() == Some(Then::Linear))
            .then(|| Handle::new((b.value - a.value) / (b.at - a.at)))
    };
    let [arrive, leave] = curve.handles(at);
    Ease::Free {
        arrive: at.checked_sub(1).and_then(line).unwrap_or(arrive),
        leave: line(at).unwrap_or(leave),
    }
}

/// Turns the handles of keys level, or both into one line.
pub fn level(film: &mut Film, keys: &Keys) {
    each_key(film, keys, |curve, at| {
        if let Ease::Free {
            mut arrive,
            mut leave,
        } = by_hand(curve, at)
        {
            (arrive.slope, leave.slope) = (0.0, 0.0);
            curve.0[at].ease = Ease::Free { arrive, leave };
        }
    });
}

pub fn straighten(film: &mut Film, keys: &Keys) {
    each_key(film, keys, |curve, at| {
        if let Ease::Free {
            mut arrive,
            mut leave,
        } = by_hand(curve, at)
        {
            let middle = (arrive.slope + leave.slope) / 2.0;
            (arrive.slope, leave.slope) = (middle, middle);
            curve.0[at].ease = Ease::Free { arrive, leave };
        }
    });
}

/// Takes out chosen keys as long as the curve stays within `room` of where it
/// was. The first and the last key of a curve stay.
pub fn thin_out(film: &mut Film, keys: &Keys, clock: Clock, room: f32) -> Keys {
    let mut now = Keys::default();
    for (id, places) in keys.curves() {
        let Some(curve) = film.curve_mut(id) else {
            continue;
        };
        let before = curve.clone();
        let mut left = vec![false; curve.0.len()];
        for &at in places {
            if let Some(may_go) = left.get_mut(at) {
                *may_go = true;
            }
        }
        // One after the other, each time from the curve as it was.
        let mut at = 1;
        while at + 1 < curve.0.len() {
            if !left[at] {
                at += 1;
                continue;
            }
            // Smooth keys look at their neighbours, so those beside this one change
            // as well, and need theirs.
            let last = curve.0.len() - 1;
            let (first, end) = (at.saturating_sub(3), (at + 3).min(last));
            let mut without = Curve::new(curve.0[first..=end].to_vec());
            without.0.remove(at - first);
            if first == 0 {
                without.1[0] = curve.1[0];
            }
            if end == last {
                without.1[1] = curve.1[1];
            }
            let from = curve.0[at.saturating_sub(2)].at;
            let to = curve.0[(at + 2).min(last)].at;
            if (samples(from, to, clock))
                .all(|time| off(&before, &without, time).is_some_and(|off| off <= room))
            {
                curve.0.remove(at);
                left.remove(at);
            } else {
                at += 1;
            }
        }
        let still = left.iter().enumerate().filter(|(_, picked)| **picked);
        now.set(id, still.map(|(at, _)| at).collect());
    }
    now
}

fn off(a: &Curve, b: &Curve, time: f64) -> Option<f32> {
    Some((a.at(time)? - b.at(time)?).abs())
}

/// Times on frames and between them.
fn samples(from: f32, to: f32, clock: Clock) -> impl Iterator<Item = f64> {
    let (from, to) = (clock.frame(from.into()), clock.frame(to.into()));
    let steps = ((to - from) * 2.0).ceil().clamp(1.0, 100_000.0) as u32;
    (0..=steps).map(move |i| clock.seconds(from + (to - from) * f64::from(i) / f64::from(steps)))
}

/// Takes some of the unrest out of recorded movement: every chosen key goes
/// half of the way to the middle of the two beside it.
pub fn soften(film: &mut Film, keys: &Keys) {
    for (id, places) in keys.curves() {
        let Some(curve) = film.curve_mut(id) else {
            continue;
        };
        let before = curve.0.clone();
        for &at in places {
            // The first and the last one stay, or it would get shorter each time.
            let sides = at
                .checked_sub(1)
                .and_then(|a| before.get(a))
                .zip(before.get(at + 1));
            let (Some((a, b)), Some(key)) = (sides, curve.0.get_mut(at)) else {
                continue;
            };
            // Keys need not be equally far apart.
            let share = (key.at - a.at) / (b.at - a.at);
            let middle = a.value + (b.value - a.value) * share;
            key.value = (key.value + middle) / 2.0;
        }
    }
}

/// Says the turns of chosen keys so that none goes around the long way from the
/// one before.
pub fn unwind(film: &mut Film, keys: &Keys) {
    for (id, places) in keys.curves() {
        if !matches!(id, CurveId::Move { which: 3..=5, .. }) {
            continue;
        }
        let Some(curve) = film.curve_mut(id) else {
            continue;
        };
        for &at in places {
            if let Some(before) = at.checked_sub(1).and_then(|at| curve.0.get(at)).copied()
                && let Some(key) = curve.0.get_mut(at)
            {
                key.value = nearest_turn(before.value, key.value);
            }
        }
    }
}

/// A key on every frame between the first and the last chosen one.
pub fn bake(film: &mut Film, keys: &Keys, clock: Clock) -> Keys {
    let mut now = Keys::default();
    for (id, places) in keys.curves() {
        let ends = places.first().zip(places.last());
        let Some((curve, (&first, &last))) = film.curve_mut(id).zip(ends) else {
            continue;
        };
        let (Some(from), Some(to)) = (curve.0.get(first).copied(), curve.0.get(last).copied())
        else {
            continue;
        };
        let start = clock.frame(from.at.into()).ceil() as i64;
        let end = clock.frame(to.at.into()).floor() as i64;
        let frames = (start..=end).map(|frame| clock.tidy(clock.seconds(frame as f64)));
        let new: Vec<Key> = frames
            .filter(|at| *at > from.at && *at < to.at)
            .filter_map(|at| {
                Some(Key {
                    ease: Ease::Linear,
                    ..Key::new(at, curve.at(at.into())?)
                })
            })
            .collect();
        let count = new.len();
        curve.go_on(first, Then::Linear);
        if last > first {
            curve.0.splice(first + 1..last, new);
            now.set(id, (first..=first + count + 1).collect());
        } else {
            now.set(id, vec![first]);
        }
    }
    now
}

/// What curves do past their keys.
pub fn set_past(film: &mut Film, curves: &[CurveId], side: Side, past: Past) {
    for &id in curves {
        if let Some(curve) = film.curve_mut(id) {
            curve.1[usize::from(side == Side::End)] = past;
        }
    }
}

/// Everything that is over or begins before `time`, or the rest.
pub fn beside(film: &Film, time: f64, after: bool) -> Chosen {
    let is = |at: f32| match after {
        true => f64::from(at) >= time,
        false => f64::from(at) < time,
    };
    let mut found = Chosen::default();
    let items = film.items(&Kind::ALL);
    (found.items).extend(items.filter(|&item| film.at(item).is_some_and(is)));
    for id in film.curves() {
        let keys = film.curve(id).map_or(&[][..], |curve| &curve.0);
        let places = keys.iter().enumerate().filter(|(_, key)| is(key.at));
        found.keys.set(id, places.map(|(at, _)| at).collect());
    }
    found.keep(film);
    found
}

/// A name that no role has yet.
pub fn free_name(film: &Film, name: &str) -> String {
    let name = name.trim();
    let name = if name.is_empty() { "Role" } else { name };
    if film.role(name).is_none() {
        return name.to_owned();
    }
    let stem = name
        .trim_end_matches(|c: char| c.is_ascii_digit())
        .trim_end();
    let mut names = (2..).map(|number| format!("{stem} {number}"));
    names
        .find(|name| film.role(name).is_none())
        .unwrap_or_default()
}

/// Gives a role another name, wherever it is named.
pub fn rename(film: &mut Film, role: usize, to: &str) -> Result<(), String> {
    let to = to.trim();
    if to.is_empty() {
        return Err("a role needs a name".to_owned());
    }
    let Some(old) = film.roles.get(role).map(|role| role.name.clone()) else {
        return Ok(());
    };
    if old == to {
        return Ok(());
    }
    if film.role(to).is_some() {
        return Err(format!("there is a role called `{to}` already"));
    }
    let change = |name: &mut Option<String>| {
        if name.as_ref() == Some(&old) {
            *name = Some(to.to_owned());
        }
    };
    let own = &mut film.own;
    own.cuts.iter_mut().for_each(|cut| change(&mut cut.camera));
    own.sounds
        .iter_mut()
        .for_each(|sound| change(&mut sound.from));
    own.marks.iter_mut().for_each(|mark| change(&mut mark.to));
    own.lines.iter_mut().for_each(|line| change(&mut line.who));
    for at in 0..film.roles.len() {
        // Only those that name it are copied.
        if film.roles[at].holds.iter().any(|hold| hold.to == old) {
            let holds = Arc::make_mut(&mut film.roles[at]).holds.iter_mut();
            for hold in holds.filter(|hold| hold.to == old) {
                hold.to = to.to_owned();
            }
        }
    }
    if let Some(role) = film.role_mut(role) {
        role.name = to.to_owned();
    }
    Ok(())
}

/// Takes roles out, and all that names them.
pub fn remove_roles(film: &mut Film, roles: &BTreeSet<usize>) {
    let names: BTreeSet<String> = (roles.iter())
        .filter_map(|&role| Some(film.roles.get(role)?.name.clone()))
        .collect();
    let mut at = 0;
    film.roles.retain(|_| {
        at += 1;
        !roles.contains(&(at - 1))
    });
    let gone = |name: &Option<String>| name.as_ref().is_some_and(|name| names.contains(name));
    let own = &mut film.own;
    own.cuts.retain(|cut| !gone(&cut.camera));
    for name in (own.sounds.iter_mut().map(|sound| &mut sound.from))
        .chain(own.marks.iter_mut().map(|mark| &mut mark.to))
        .chain(own.lines.iter_mut().map(|line| &mut line.who))
    {
        if gone(name) {
            *name = None;
        }
    }
    for at in 0..film.roles.len() {
        if film.roles[at]
            .holds
            .iter()
            .any(|hold| names.contains(&hold.to))
        {
            let role = Arc::make_mut(&mut film.roles[at]);
            role.holds.retain(|hold| !names.contains(&hold.to));
        }
    }
}

/// Copies of roles right after them. Says which those are.
pub fn duplicate_roles(film: &mut Film, roles: &BTreeSet<usize>) -> BTreeSet<usize> {
    let mut new = BTreeSet::new();
    for (done, &role) in roles.iter().enumerate() {
        let at = role + done;
        let Some(old) = film.roles.get(at).cloned() else {
            continue;
        };
        let mut copy = (*old).clone();
        copy.name = free_name(film, &copy.name);
        film.roles.insert(at + 1, Arc::new(copy));
        new.insert(at + 1);
    }
    new
}

/// Puts roles before another one, or at the end, and into its folder. Says
/// where they are then.
pub fn move_roles(
    film: &mut Film,
    roles: &BTreeSet<usize>,
    before: Option<usize>,
    folder: &str,
) -> BTreeSet<usize> {
    let mut moved = Vec::new();
    let mut rest = Vec::new();
    let mut to = None;
    for (at, role) in std::mem::take(&mut film.roles).into_iter().enumerate() {
        if before == Some(at) {
            to = Some(rest.len());
        }
        match roles.contains(&at) {
            true => moved.push(role),
            false => rest.push(role),
        }
    }
    let to = to.unwrap_or(rest.len());
    let count = moved.len();
    for role in &mut moved {
        if role.folder != folder {
            folder.clone_into(&mut Arc::make_mut(role).folder);
        }
    }
    rest.splice(to..to, moved);
    film.roles = rest;
    (to..to + count).collect()
}

/// Turns a word on or off in a list of tracks.
pub fn toggle<T: Copy + Ord>(list: &mut Vec<T>, track: T, on: bool) {
    list.retain(|other| *other != track);
    if on {
        let at = list.partition_point(|other| *other < track);
        list.insert(at, track);
    }
}

#[cfg(test)]
#[path = "ops_tests.rs"]
mod tests;
