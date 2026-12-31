//! What is being made: a sequence whose roles are shared between steps, so that
//! a step takes only as much memory as it changes.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use sequence::{
    ClipDef, Curve, CutDef, HoldDef, LineDef, MAX_SECONDS, MarkDef, NoteDef, RoleDef, RoleTrack,
    SequenceDef, ShotDef, SoundDef, Track,
};
use studio_ui::document::Format;

#[derive(Clone, Debug, Default)]
pub struct Film {
    /// Everything but the roles, of which it has none.
    pub own: SequenceDef,
    pub roles: Vec<Arc<RoleDef>>,
}

impl PartialEq for Film {
    fn eq(&self, other: &Self) -> bool {
        let same = |(a, b): (&Arc<RoleDef>, &Arc<RoleDef>)| Arc::ptr_eq(a, b) || a == b;
        self.roles.len() == other.roles.len()
            && self.roles.iter().zip(&other.roles).all(same)
            && self.own == other.own
    }
}

pub struct SequenceFormat;
pub type Document = studio_ui::document::Document<SequenceFormat>;

impl Format for SequenceFormat {
    type Content = Film;
    type Error = String;

    fn read(text: &str) -> Result<Film, String> {
        SequenceDef::from_json(text).map(Film::from)
    }

    fn write(film: &Film) -> Result<String, String> {
        film.def().to_json()
    }

    fn check(film: &Film) -> Result<(), String> {
        film.def().check()
    }

    fn words(error: &String) -> String {
        error.clone()
    }

    fn describe() -> String {
        SequenceDef::describe()
    }
}

/// A curve of the film.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CurveId {
    /// Of position, turn and size of a role: x, y and z of each, one after the
    /// other.
    Move {
        role: usize,
        which: usize,
    },
    Value {
        role: usize,
        value: usize,
        part: usize,
    },
    Fade,
    Bars,
}

impl CurveId {
    pub fn role(self) -> Option<usize> {
        match self {
            Self::Move { role, .. } | Self::Value { role, .. } => Some(role),
            Self::Fade | Self::Bars => None,
        }
    }
}

/// Position, turn and size by the number of the first curve.
pub const MOVES: [RoleTrack; 3] = [RoleTrack::Position, RoleTrack::Turn, RoleTrack::Size];
pub const AXES: [&str; 3] = ["X", "Y", "Z"];

/// A sort of thing that lies on the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Clip,
    Hold,
    Cut,
    Shot,
    Sound,
    Mark,
    Line,
    Note,
}

impl Kind {
    pub const ALL: [Self; 8] = [
        Self::Clip,
        Self::Hold,
        Self::Cut,
        Self::Shot,
        Self::Sound,
        Self::Mark,
        Self::Line,
        Self::Note,
    ];

    pub fn is_of_role(self) -> bool {
        matches!(self, Self::Clip | Self::Hold)
    }

    pub fn word(self) -> &'static str {
        match self {
            Self::Clip => "Clip",
            Self::Hold => "Hold",
            Self::Cut => "Cut",
            Self::Shot => "Shot",
            Self::Sound => "Sound",
            Self::Mark => "Mark",
            Self::Line => "Line",
            Self::Note => "Note",
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Self::Clip => "clips",
            Self::Hold => "holds",
            Self::Cut => "cuts",
            Self::Shot => "shots",
            Self::Sound => "sounds",
            Self::Mark => "marks",
            Self::Line => "lines",
            Self::Note => "notes",
        }
    }
}

/// One thing on the timeline. `role` is 0 for what belongs to nobody.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Item {
    pub kind: Kind,
    pub role: usize,
    pub at: usize,
}

/// Something with a time.
pub trait Timed {
    fn at(&self) -> f32;
    fn at_mut(&mut self) -> &mut f32;
    /// `None` for what is over at once, or lasts as long as it does.
    fn length(&self) -> Option<f32> {
        None
    }
    fn set_length(&mut self, _length: f32) {}
    /// What it plays begins this much later or earlier.
    fn skip(&mut self, _seconds: f64) {}
}

macro_rules! timed {
    ($type:ident { $($more:item)* }) => {
        impl Timed for $type {
            fn at(&self) -> f32 {
                self.at
            }
            fn at_mut(&mut self) -> &mut f32 {
                &mut self.at
            }
            $($more)*
        }
    };
}

timed!(ClipDef {
    fn length(&self) -> Option<f32> {
        Some(self.length)
    }
    fn set_length(&mut self, length: f32) {
        self.length = length;
    }
    fn skip(&mut self, seconds: f64) {
        self.start = (f64::from(self.start) + seconds * f64::from(self.speed)).max(0.0) as f32;
    }
});
timed!(ShotDef {
    fn length(&self) -> Option<f32> {
        Some(self.length)
    }
    fn set_length(&mut self, length: f32) {
        self.length = length;
    }
    fn skip(&mut self, seconds: f64) {
        self.start = (f64::from(self.start) + seconds * f64::from(self.speed)).max(0.0) as f32;
    }
});
timed!(SoundDef {
    fn length(&self) -> Option<f32> {
        self.length
    }
    fn set_length(&mut self, length: f32) {
        self.length = Some(length);
    }
    fn skip(&mut self, seconds: f64) {
        self.start = (f64::from(self.start) + seconds).max(0.0) as f32;
    }
});
timed!(HoldDef {
    fn length(&self) -> Option<f32> {
        self.length
    }
    fn set_length(&mut self, length: f32) {
        self.length = Some(length);
    }
});
timed!(LineDef {
    fn length(&self) -> Option<f32> {
        Some(self.length)
    }
    fn set_length(&mut self, length: f32) {
        self.length = length;
    }
});
timed!(CutDef {});
timed!(MarkDef {});
timed!(NoteDef {});

/// Does something with the list of a kind, whatever type is in it. `None` if
/// there is no such role.
macro_rules! list {
    ($film:expr, $kind:expr, $role:expr, $list:ident => $body:expr) => {{
        use $crate::film::Kind;
        let film = &$film;
        match $kind {
            Kind::Clip => film.roles.get($role).map(|role| {
                let $list = &role.clips;
                $body
            }),
            Kind::Hold => film.roles.get($role).map(|role| {
                let $list = &role.holds;
                $body
            }),
            Kind::Cut => Some({
                let $list = &film.own.cuts;
                $body
            }),
            Kind::Shot => Some({
                let $list = &film.own.shots;
                $body
            }),
            Kind::Sound => Some({
                let $list = &film.own.sounds;
                $body
            }),
            Kind::Mark => Some({
                let $list = &film.own.marks;
                $body
            }),
            Kind::Line => Some({
                let $list = &film.own.lines;
                $body
            }),
            Kind::Note => Some({
                let $list = &film.own.notes;
                $body
            }),
        }
    }};
}

/// The same to change it.
macro_rules! list_mut {
    ($film:expr, $kind:expr, $role:expr, $list:ident => $body:expr) => {{
        use $crate::film::Kind;
        let film = &mut *$film;
        match $kind {
            Kind::Clip => film.role_mut($role).map(|role| {
                let $list = &mut role.clips;
                $body
            }),
            Kind::Hold => film.role_mut($role).map(|role| {
                let $list = &mut role.holds;
                $body
            }),
            Kind::Cut => Some({
                let $list = &mut film.own.cuts;
                $body
            }),
            Kind::Shot => Some({
                let $list = &mut film.own.shots;
                $body
            }),
            Kind::Sound => Some({
                let $list = &mut film.own.sounds;
                $body
            }),
            Kind::Mark => Some({
                let $list = &mut film.own.marks;
                $body
            }),
            Kind::Line => Some({
                let $list = &mut film.own.lines;
                $body
            }),
            Kind::Note => Some({
                let $list = &mut film.own.notes;
                $body
            }),
        }
    }};
}
pub(crate) use {list, list_mut};

impl From<SequenceDef> for Film {
    fn from(mut def: SequenceDef) -> Self {
        let roles = std::mem::take(&mut def.roles);
        Self {
            own: def,
            roles: roles.into_iter().map(Arc::new).collect(),
        }
    }
}

impl Film {
    pub fn def(&self) -> SequenceDef {
        SequenceDef {
            roles: self.roles.iter().map(|role| (**role).clone()).collect(),
            ..self.own.clone()
        }
    }

    pub fn role_mut(&mut self, role: usize) -> Option<&mut RoleDef> {
        self.roles.get_mut(role).map(Arc::make_mut)
    }

    /// The place of a role by its name.
    pub fn role(&self, name: &str) -> Option<usize> {
        self.roles.iter().position(|role| role.name == name)
    }

    pub fn names(&self) -> Vec<String> {
        self.roles.iter().map(|role| role.name.clone()).collect()
    }

    pub fn curve(&self, id: CurveId) -> Option<&Curve> {
        match id {
            CurveId::Move { role, which } => self.roles.get(role)?.moves.curves().nth(which),
            CurveId::Value { role, value, part } => {
                (self.roles.get(role)?.values.get(value)?.parts).get(part)
            }
            CurveId::Fade => Some(&self.own.fade),
            CurveId::Bars => Some(&self.own.bars),
        }
    }

    pub fn curve_mut(&mut self, id: CurveId) -> Option<&mut Curve> {
        match id {
            CurveId::Move { role, which } => self.role_mut(role)?.moves.curves_mut().nth(which),
            CurveId::Value { role, value, part } => {
                (self.role_mut(role)?.values.get_mut(value)?.parts).get_mut(part)
            }
            CurveId::Fade => Some(&mut self.own.fade),
            CurveId::Bars => Some(&mut self.own.bars),
        }
    }

    /// All curves of a role, whether they have keys or not.
    pub fn curves_of(&self, role: usize) -> Vec<CurveId> {
        let moves = (0..9).map(|which| CurveId::Move { role, which });
        let values = self.roles.get(role).into_iter().flat_map(|r| &r.values);
        let values = values.enumerate().flat_map(|(value, def)| {
            (0..def.parts.len()).map(move |part| CurveId::Value { role, value, part })
        });
        let mut all = Vec::with_capacity(9 + 4);
        all.extend(moves.chain(values));
        all
    }

    pub fn curves(&self) -> impl Iterator<Item = CurveId> {
        (0..self.roles.len())
            .flat_map(|role| self.curves_of(role))
            .chain([CurveId::Fade, CurveId::Bars])
    }

    pub fn count(&self, kind: Kind, role: usize) -> usize {
        list!(self, kind, role, list => list.len()).unwrap_or(0)
    }

    /// Every item of these kinds.
    pub fn items<'a>(&'a self, kinds: &'a [Kind]) -> impl Iterator<Item = Item> + 'a {
        kinds.iter().flat_map(move |&kind| {
            let roles = if kind.is_of_role() {
                self.roles.len()
            } else {
                1
            };
            (0..roles).flat_map(move |role| {
                (0..self.count(kind, role)).map(move |at| Item { kind, role, at })
            })
        })
    }

    pub fn at(&self, item: Item) -> Option<f32> {
        list!(self, item.kind, item.role, list => list.get(item.at).map(Timed::at)).flatten()
    }

    /// How long an item says that it lasts.
    pub fn length(&self, item: Item) -> Option<f32> {
        list!(self, item.kind, item.role, list => list.get(item.at)?.length()).flatten()
    }

    /// The name of what belongs to an item, such as `Clip walk`.
    pub fn title(&self, item: Item) -> String {
        let title = self.words(item).unwrap_or_default();
        format!("{} {title}", item.kind.word())
    }

    /// What an item says of itself.
    pub fn words(&self, item: Item) -> Option<Cow<'_, str>> {
        let role = self.roles.get(item.role);
        Some(match item.kind {
            Kind::Clip => Cow::from(&role?.clips.get(item.at)?.clip),
            Kind::Hold => {
                let hold = role?.holds.get(item.at)?;
                match &hold.joint {
                    Some(joint) => format!("{} · {joint}", hold.to).into(),
                    None => Cow::from(&hold.to),
                }
            }
            Kind::Cut => {
                let camera = self.own.cuts.get(item.at)?.camera.as_deref();
                camera.unwrap_or("the game's camera").into()
            }
            Kind::Shot => stem(&self.own.shots.get(item.at)?.sequence).into(),
            Kind::Sound => {
                let sound = self.own.sounds.get(item.at)?;
                match &sound.event {
                    Some(event) => Cow::from(event),
                    None => stem(&sound.sound).into(),
                }
            }
            Kind::Mark => Cow::from(&self.own.marks.get(item.at)?.name),
            // One in the files of the languages shows its key.
            Kind::Line => {
                let text = &self.own.lines.get(item.at)?.text;
                words::taken_apart(text).map_or(Cow::from(text), |(key, _)| key.into())
            }
            Kind::Note => Cow::from(&self.own.notes.get(item.at)?.text),
        })
    }

    /// Whether nobody may change what is on this track.
    pub fn is_item_locked(&self, item: Item) -> bool {
        let track = match item.kind {
            Kind::Clip | Kind::Hold => {
                let track = match item.kind {
                    Kind::Clip => RoleTrack::Clips,
                    _ => RoleTrack::Holds,
                };
                return self.is_locked(item.role, track);
            }
            Kind::Cut => Track::Cuts,
            Kind::Shot => Track::Shots,
            Kind::Sound => Track::Sounds,
            Kind::Mark => Track::Marks,
            Kind::Line => Track::Lines,
            Kind::Note => return false,
        };
        self.own.locked.contains(&track)
    }

    fn is_locked(&self, role: usize, track: RoleTrack) -> bool {
        self.roles.get(role).is_some_and(|role| {
            role.locked.contains(&RoleTrack::All) || role.locked.contains(&track)
        })
    }

    pub fn is_curve_locked(&self, id: CurveId) -> bool {
        match id {
            CurveId::Move { role, which } => self.is_locked(role, MOVES[which / 3]),
            CurveId::Value { role, value, .. } => self.roles.get(role).is_some_and(|role| {
                role.locked.contains(&RoleTrack::All)
                    || role.values.get(value).is_some_and(|value| value.locked)
            }),
            CurveId::Fade => self.own.locked.contains(&Track::Fade),
            CurveId::Bars => self.own.locked.contains(&Track::Bars),
        }
    }

    /// The value that a curve is a part of.
    pub fn value_of(&self, id: CurveId) -> Option<&sequence::ValueDef> {
        match id {
            CurveId::Value { role, value, .. } => self.roles.get(role)?.values.get(value),
            _ => None,
        }
    }

    /// Whether what this curve says counts when the sequence plays.
    pub fn is_curve_off(&self, id: CurveId) -> bool {
        let off = |role: usize, track| {
            let role = self.roles.get(role);
            role.is_some_and(|r| r.off.contains(&RoleTrack::All) || r.off.contains(&track))
        };
        match id {
            CurveId::Move { role, which } => off(role, MOVES[which / 3]),
            CurveId::Value { role, value, .. } => {
                let own = self.roles.get(role).and_then(|r| r.values.get(value));
                off(role, RoleTrack::All) || own.is_some_and(|value| value.off)
            }
            CurveId::Fade => self.own.off.contains(&Track::Fade),
            CurveId::Bars => self.own.off.contains(&Track::Bars),
        }
    }

    pub fn curve_name(&self, id: CurveId) -> String {
        let name = |role: usize| self.roles.get(role).map_or("", |role| role.name.as_str());
        match id {
            CurveId::Move { role, which } => {
                let track = ["Position", "Turn", "Size"][which / 3];
                format!("{} {track} {}", name(role), AXES[which % 3])
            }
            CurveId::Value { role, value, part } => {
                let def = self.roles.get(role).and_then(|r| r.values.get(value));
                let of = def.map_or("", |value| value.of.as_str());
                match def.map_or(1, |value| value.parts.len()) {
                    1 => format!("{} {of}", name(role)),
                    count => format!("{} {of} {}", name(role), part_name(of, count, part)),
                }
            }
            CurveId::Fade => "Fade".to_owned(),
            CurveId::Bars => "Black Bars".to_owned(),
        }
    }

    pub fn keys(&self) -> usize {
        self.curves()
            .filter_map(|id| self.curve(id))
            .map(|curve| curve.0.len())
            .sum()
    }
}

/// The name of a file without folder and ending.
pub fn stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.')
        .map_or(name, |(stem, _)| if stem.is_empty() { name } else { stem })
}

/// Whether the numbers of a value are a colour.
pub fn is_color(of: &str, count: usize) -> bool {
    // Of what a material has only its colours have four numbers.
    count == 4 && of.starts_with("material.")
        || count == 3 && (of.contains("color") || matches!(of, "tint" | "glow"))
}

/// Whether a value is only on or off. It is on from the middle between 0 and 1.
pub fn is_switch(of: &str) -> bool {
    matches!(of, "visible" | "light" | "effect")
}

/// What a part of a value with several is called.
pub fn part_name(of: &str, count: usize, part: usize) -> &'static str {
    let letters = if is_color(of, count) {
        ["R", "G", "B", "A"]
    } else {
        ["X", "Y", "Z", "W"]
    };
    letters[part.min(3)]
}

/// Keys that are chosen, by their places in their curves.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keys(BTreeMap<CurveId, Vec<usize>>);

impl Keys {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.values().map(Vec::len).sum()
    }

    pub fn contains(&self, curve: CurveId, at: usize) -> bool {
        self.of(curve).binary_search(&at).is_ok()
    }

    /// The chosen ones of a curve, rising.
    pub fn of(&self, curve: CurveId) -> &[usize] {
        self.0.get(&curve).map_or(&[], Vec::as_slice)
    }

    pub fn curves(&self) -> impl Iterator<Item = (CurveId, &[usize])> {
        self.0.iter().map(|(curve, keys)| (*curve, &**keys))
    }

    pub fn iter(&self) -> impl Iterator<Item = (CurveId, usize)> {
        self.curves()
            .flat_map(|(curve, keys)| keys.iter().map(move |&at| (curve, at)))
    }

    pub fn insert(&mut self, curve: CurveId, at: usize) {
        let keys = self.0.entry(curve).or_default();
        if let Err(place) = keys.binary_search(&at) {
            keys.insert(place, at);
        }
    }

    pub fn remove(&mut self, curve: CurveId, at: usize) {
        if let Some(keys) = self.0.get_mut(&curve) {
            keys.retain(|key| *key != at);
            if keys.is_empty() {
                self.0.remove(&curve);
            }
        }
    }

    /// `keys` have to rise.
    pub fn set(&mut self, curve: CurveId, keys: Vec<usize>) {
        if keys.is_empty() {
            self.0.remove(&curve);
        } else {
            self.0.insert(curve, keys);
        }
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

/// What is chosen on the timeline.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Chosen {
    pub items: BTreeSet<Item>,
    pub keys: Keys,
}

impl Chosen {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.keys.is_empty()
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.keys.clear();
    }

    pub fn item(item: Item) -> Self {
        Self {
            items: [item].into(),
            keys: Keys::default(),
        }
    }

    pub fn add(&mut self, other: &Self) {
        self.items.extend(&other.items);
        for (curve, at) in other.keys.iter() {
            self.keys.insert(curve, at);
        }
    }

    pub fn take_away(&mut self, other: &Self) {
        self.items.retain(|item| !other.items.contains(item));
        for (curve, at) in other.keys.iter() {
            self.keys.remove(curve, at);
        }
    }

    /// Whether all of `other` is in this.
    pub fn holds(&self, other: &Self) -> bool {
        other.items.is_subset(&self.items)
            && other
                .keys
                .iter()
                .all(|(curve, at)| self.keys.contains(curve, at))
    }

    /// Only what is there and may be changed.
    pub fn keep(&mut self, film: &Film) {
        self.items.retain(|&item| {
            item.at < film.count(item.kind, item.role) && !film.is_item_locked(item)
        });
        self.keys.0.retain(|&curve, keys| {
            let count = film.curve(curve).map_or(0, |curve| curve.0.len());
            keys.retain(|at| *at < count);
            !keys.is_empty() && !film.is_curve_locked(curve)
        });
    }

    /// The first and the last time of what is chosen.
    pub fn span(&self, film: &Film) -> Option<(f32, f32)> {
        let items = self.items.iter().filter_map(|&item| {
            let at = film.at(item)?;
            Some((at, at + film.length(item).unwrap_or(0.0)))
        });
        let keys = self.keys.curves().filter_map(|(curve, keys)| {
            let curve = film.curve(curve)?;
            Some((
                curve.0.get(*keys.first()?)?.at,
                curve.0.get(*keys.last()?)?.at,
            ))
        });
        items
            .chain(keys)
            .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
    }

    /// What is in `now` and was not in `before`. After a step was undone these
    /// are the things that it was about.
    pub fn of_changed(before: &Film, now: &Film) -> Self {
        let mut found = Self::default();
        let mut add = |kind, role, places: Vec<usize>| {
            let items = places.into_iter().map(|at| Item { kind, role, at });
            found.items.extend(items);
        };
        let nobody = Arc::default();
        for (role, new) in now.roles.iter().enumerate() {
            let old = before.roles.get(role).unwrap_or(&nobody);
            if !Arc::ptr_eq(old, new) {
                add(Kind::Clip, role, others(&old.clips, &new.clips));
                add(Kind::Hold, role, others(&old.holds, &new.holds));
            }
        }
        let (old, new) = (&before.own, &now.own);
        add(Kind::Cut, 0, others(&old.cuts, &new.cuts));
        add(Kind::Shot, 0, others(&old.shots, &new.shots));
        add(Kind::Sound, 0, others(&old.sounds, &new.sounds));
        add(Kind::Mark, 0, others(&old.marks, &new.marks));
        add(Kind::Line, 0, others(&old.lines, &new.lines));
        add(Kind::Note, 0, others(&old.notes, &new.notes));
        for id in now.curves() {
            let same = id.role().is_some_and(|role| {
                let pair = before.roles.get(role).zip(now.roles.get(role));
                pair.is_some_and(|(a, b)| Arc::ptr_eq(a, b))
            });
            let Some(curve) = now.curve(id).filter(|_| !same) else {
                continue;
            };
            let old = before.curve(id).map_or(&[][..], |curve| &curve.0);
            let mut rest = old.iter().peekable();
            let new = curve.0.iter().enumerate().filter(|(_, key)| {
                while rest.next_if(|old| old.at < key.at).is_some() {}
                rest.next_if(|old| old == key).is_none()
            });
            found.keys.set(id, new.map(|(at, _)| at).collect());
        }
        found
    }
}

/// The places of what is in `new` but not in `old`. Both are in the order of
/// their times.
fn others<T: Timed + PartialEq>(old: &[T], new: &[T]) -> Vec<usize> {
    let there = |item: &T| {
        let from = old.partition_point(|old| old.at() < item.at());
        let same = old[from..].iter().take_while(|old| old.at() <= item.at());
        same.into_iter().any(|old| old == item)
    };
    let places = new.iter().enumerate().filter(|(_, item)| !there(item));
    places.map(|(at, _)| at).collect()
}

/// A time that a film can have.
pub fn within(seconds: f64) -> f64 {
    seconds.clamp(0.0, f64::from(MAX_SECONDS))
}
