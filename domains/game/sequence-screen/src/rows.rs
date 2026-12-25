//! The tracks as a list from top to bottom: what belongs to the sequence
//! itself, then the roles with everything that belongs to them.

use std::collections::BTreeSet;

use sequence::{RoleTrack, Track};
use studio_ui::Icon;

use crate::film::{AXES, CurveId, Film, Item, Kind, MOVES, part_name};

/// Which track.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RowId {
    Own(Track),
    /// By its whole name, such as `Crowd/Left`.
    Folder(String),
    Role(usize),
    /// Position, turn or size, by the number of its first curve.
    Move(usize, usize),
    Curve(CurveId),
    Clips(usize),
    Holds(usize),
    Value(usize, usize),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: RowId,
    pub name: String,
    pub icon: Icon,
    pub depth: usize,
    /// Whether it shows what is in it, if there is something in it.
    pub open: Option<bool>,
    /// From the top of the list, in points.
    pub top: f32,
    /// How many items lie below each other, because they are at the same time.
    pub lanes: usize,
}

/// Height of a track, and of each more row of items in it.
pub const HEIGHT: f32 = 24.0;

impl Row {
    pub fn height(&self) -> f32 {
        self.lanes.max(1) as f32 * HEIGHT
    }

    pub fn bottom(&self) -> f32 {
        self.top + self.height()
    }
}

impl RowId {
    pub fn role(&self) -> Option<usize> {
        match self {
            Self::Role(role)
            | Self::Move(role, _)
            | Self::Clips(role)
            | Self::Holds(role)
            | Self::Value(role, _) => Some(*role),
            Self::Curve(curve) => curve.role(),
            Self::Own(_) | Self::Folder(_) => None,
        }
    }

    /// The kind of items that lie on it.
    pub fn kind(&self) -> Option<Kind> {
        Some(match self {
            Self::Own(Track::Cuts) => Kind::Cut,
            Self::Own(Track::Shots) => Kind::Shot,
            Self::Own(Track::Sounds) => Kind::Sound,
            Self::Own(Track::Marks) => Kind::Mark,
            Self::Own(Track::Lines) => Kind::Line,
            Self::Clips(_) => Kind::Clip,
            Self::Holds(_) => Kind::Hold,
            _ => return None,
        })
    }

    pub fn items<'a>(&'a self, film: &'a Film) -> impl Iterator<Item = Item> + 'a {
        let role = self.role().unwrap_or(0);
        self.kind().into_iter().flat_map(move |kind| {
            (0..film.count(kind, role)).map(move |at| Item { kind, role, at })
        })
    }

    /// The curves whose keys it shows. A folder has those of all its roles.
    pub fn curves(&self, film: &Film) -> Vec<CurveId> {
        match self {
            Self::Own(Track::Fade) => vec![CurveId::Fade],
            Self::Own(Track::Bars) => vec![CurveId::Bars],
            Self::Own(_) | Self::Clips(_) | Self::Holds(_) => Vec::new(),
            Self::Folder(folder) => (roles_in(film, folder).into_iter())
                .flat_map(|role| film.curves_of(role))
                .collect(),
            Self::Role(role) => film.curves_of(*role),
            Self::Move(role, first) => (*first..first + 3)
                .map(|which| CurveId::Move { role: *role, which })
                .collect(),
            Self::Curve(curve) => vec![*curve],
            Self::Value(role, value) => {
                let def = film.roles.get(*role).and_then(|r| r.values.get(*value));
                let count = def.map_or(0, |value| value.parts.len());
                (0..count)
                    .map(|part| CurveId::Value {
                        role: *role,
                        value: *value,
                        part,
                    })
                    .collect()
            }
        }
    }

    /// Whether it plays, if that can be turned off.
    pub fn is_off(&self, film: &Film) -> Option<bool> {
        let role = |role: usize, track| film.roles.get(role).map(|r| r.off.contains(&track));
        match self {
            Self::Own(track) => Some(film.own.off.contains(track)),
            Self::Role(at) => role(*at, RoleTrack::All),
            Self::Move(at, first) => role(*at, MOVES[first / 3]),
            Self::Clips(at) => role(*at, RoleTrack::Clips),
            Self::Holds(at) => role(*at, RoleTrack::Holds),
            Self::Value(at, value) => Some(film.roles.get(*at)?.values.get(*value)?.off),
            Self::Folder(folder) => all(film, folder, |r| r.off.contains(&RoleTrack::All)),
            Self::Curve(_) => None,
        }
    }

    pub fn is_locked(&self, film: &Film) -> Option<bool> {
        let role = |role: usize, track| film.roles.get(role).map(|r| r.locked.contains(&track));
        match self {
            Self::Own(track) => Some(film.own.locked.contains(track)),
            Self::Role(at) => role(*at, RoleTrack::All),
            Self::Move(at, first) => role(*at, MOVES[first / 3]),
            Self::Clips(at) => role(*at, RoleTrack::Clips),
            Self::Holds(at) => role(*at, RoleTrack::Holds),
            Self::Value(at, value) => Some(film.roles.get(*at)?.values.get(*value)?.locked),
            Self::Folder(folder) => all(film, folder, |r| r.locked.contains(&RoleTrack::All)),
            Self::Curve(_) => None,
        }
    }

    /// Turns the track off or on, or locks it.
    pub fn set(&self, film: &mut Film, lock: bool, on: bool) {
        use crate::ops::toggle;
        let role = |film: &mut Film, role: usize, track| {
            if let Some(role) = film.role_mut(role) {
                let list = if lock {
                    &mut role.locked
                } else {
                    &mut role.off
                };
                toggle(list, track, on);
            }
        };
        match self {
            Self::Own(track) => {
                let own = &mut film.own;
                let list = if lock { &mut own.locked } else { &mut own.off };
                toggle(list, *track, on);
            }
            Self::Role(at) => role(film, *at, RoleTrack::All),
            Self::Move(at, first) => role(film, *at, MOVES[first / 3]),
            Self::Clips(at) => role(film, *at, RoleTrack::Clips),
            Self::Holds(at) => role(film, *at, RoleTrack::Holds),
            Self::Value(at, value) => {
                let role = film.role_mut(*at);
                if let Some(value) = role.and_then(|role| role.values.get_mut(*value)) {
                    *(if lock {
                        &mut value.locked
                    } else {
                        &mut value.off
                    }) = on;
                }
            }
            Self::Folder(folder) => {
                for at in roles_in(film, folder) {
                    role(film, at, RoleTrack::All);
                }
            }
            Self::Curve(_) => {}
        }
    }

    /// Whether something above it is turned off as well, so that it does not
    /// play in any case.
    pub fn plays(&self, film: &Film) -> bool {
        let role_plays = |role: usize| {
            let role = film.roles.get(role);
            role.is_none_or(|role| !role.off.contains(&RoleTrack::All))
        };
        match self {
            Self::Curve(curve) => !film.is_curve_off(*curve),
            _ => self.role().is_none_or(role_plays) && !self.is_off(film).unwrap_or(false),
        }
    }

    /// What the state of the list remembers it by. Roles can change places.
    pub fn key(&self, film: &Film) -> String {
        let name = |role: usize| film.roles.get(role).map_or("", |role| role.name.as_str());
        match self {
            Self::Own(track) => format!("{track:?}"),
            Self::Folder(folder) => format!("folder {folder}"),
            Self::Role(role) => format!("role {}", name(*role)),
            Self::Move(role, first) => format!("move {first} {}", name(*role)),
            Self::Clips(role) => format!("clips {}", name(*role)),
            Self::Holds(role) => format!("holds {}", name(*role)),
            Self::Value(role, value) => format!("value {value} {}", name(*role)),
            Self::Curve(curve) => format!("curve {}", film.curve_name(*curve)),
        }
    }
}

/// The roles in a folder and in those inside it.
pub fn roles_in(film: &Film, folder: &str) -> Vec<usize> {
    let inside = |name: &str| {
        name.strip_prefix(folder)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    let roles = film.roles.iter().enumerate();
    roles
        .filter(|(_, role)| inside(&role.folder))
        .map(|(at, _)| at)
        .collect()
}

fn all(film: &Film, folder: &str, is: impl Fn(&sequence::RoleDef) -> bool) -> Option<bool> {
    let roles = roles_in(film, folder);
    (!roles.is_empty()).then(|| roles.iter().all(|&role| is(&film.roles[role])))
}

/// Which tracks show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filter {
    /// Only roles and tracks whose name has this in it.
    pub text: String,
    /// Only tracks with something on them.
    pub used: bool,
}

pub const OWN: [(Track, &str, Icon); 7] = [
    (Track::Cuts, "Camera Cuts", Icon::Camera),
    (Track::Shots, "Shots", Icon::Play),
    (Track::Sounds, "Sounds", Icon::Sound),
    (Track::Lines, "Lines", Icon::Letter),
    (Track::Marks, "Marks", Icon::Flag),
    (Track::Fade, "Fade", Icon::Hidden),
    (Track::Bars, "Black Bars", Icon::Minus),
];

/// Builds the list. `open` has the keys of the tracks that show what is in
/// them, and `lanes` says how many items lie below each other on a track.
pub fn build(
    film: &Film,
    open: &BTreeSet<String>,
    filter: &Filter,
    lanes: impl Fn(&RowId) -> usize,
) -> Vec<Row> {
    let mut list = List {
        film,
        open,
        filter,
        lanes: &lanes,
        rows: Vec::new(),
        top: 0.0,
        words: filter.text.to_lowercase(),
    };
    for (track, name, icon) in OWN {
        let id = RowId::Own(track);
        let fits = list.fits(name);
        if fits && (!filter.used || list.is_used(&id)) {
            list.put(id, name, icon, 0, None);
        }
    }
    // Folders come where their first role is.
    let mut done: BTreeSet<usize> = BTreeSet::new();
    list.folder("", 0, &mut done);
    list.rows
}

struct List<'a> {
    film: &'a Film,
    open: &'a BTreeSet<String>,
    filter: &'a Filter,
    lanes: &'a dyn Fn(&RowId) -> usize,
    rows: Vec<Row>,
    top: f32,
    words: String,
}

impl List<'_> {
    fn fits(&self, name: &str) -> bool {
        self.words.is_empty() || name.to_lowercase().contains(&self.words)
    }

    fn is_used(&self, id: &RowId) -> bool {
        let keys = |curve| {
            let curve = self.film.curve(curve);
            curve.is_some_and(|curve| !curve.0.is_empty())
        };
        id.items(self.film).next().is_some() || id.curves(self.film).into_iter().any(keys)
    }

    fn put(&mut self, id: RowId, name: &str, icon: Icon, depth: usize, open: Option<bool>) {
        let lanes = (self.lanes)(&id).max(1);
        let row = Row {
            name: name.to_owned(),
            icon,
            depth,
            open,
            top: self.top,
            lanes,
            id,
        };
        self.top = row.bottom();
        self.rows.push(row);
    }

    fn folder(&mut self, folder: &str, depth: usize, done: &mut BTreeSet<usize>) {
        let film = self.film;
        for (at, role) in film.roles.iter().enumerate() {
            if done.contains(&at) {
                continue;
            }
            let rest = if folder.is_empty() {
                Some(role.folder.as_str())
            } else {
                (role.folder.strip_prefix(folder))
                    .and_then(|rest| rest.is_empty().then_some("").or(rest.strip_prefix('/')))
            };
            let Some(rest) = rest else {
                continue;
            };
            let next = rest.split('/').next().unwrap_or_default();
            if next.is_empty() {
                done.insert(at);
                self.role(at, depth);
                continue;
            }
            let path = match folder {
                "" => next.to_owned(),
                folder => format!("{folder}/{next}"),
            };
            let id = RowId::Folder(path.clone());
            // While something is searched, everything that was found shows.
            let open = !self.words.is_empty() || self.open.contains(&id.key(film));
            let before = self.rows.len();
            self.put(id, next, Icon::Folder, depth, Some(open));
            let head = self.rows.len();
            let mut inside = done.clone();
            self.folder(&path, depth + 1, &mut inside);
            *done = inside;
            let found = self.rows.len() > head;
            if !found || !open {
                let keep = if found { head } else { before };
                self.rows.truncate(keep);
                self.top = self.rows.last().map_or(0.0, Row::bottom);
            }
        }
    }

    fn role(&mut self, at: usize, depth: usize) {
        let film = self.film;
        let role = &film.roles[at];
        let id = RowId::Role(at);
        let whole = self.fits(&role.name) || self.fits(&role.folder) && !role.folder.is_empty();
        let mut inside: Vec<(RowId, String, Icon)> = vec![
            (RowId::Move(at, 0), "Position".to_owned(), Icon::Move),
            (RowId::Move(at, 3), "Turn".to_owned(), Icon::Rotate),
            (RowId::Move(at, 6), "Size".to_owned(), Icon::Scale),
            (RowId::Clips(at), "Clips".to_owned(), Icon::Play),
            (RowId::Holds(at), "Holds On To".to_owned(), Icon::Link),
        ];
        let values = role.values.iter().enumerate();
        inside.extend(
            values.map(|(value, def)| (RowId::Value(at, value), def.of.clone(), Icon::Curve)),
        );
        inside.retain(|(id, name, _)| {
            (whole || self.fits(name)) && (!self.filter.used || self.is_used(id))
        });
        if !whole && inside.is_empty() {
            return;
        }
        let searched = !self.words.is_empty() && !self.fits(&role.name);
        let open = searched || self.open.contains(&id.key(film));
        self.put(id, &role.name, Icon::Object, depth, Some(open));
        if !open {
            return;
        }
        for (id, name, icon) in inside {
            let curves = id.curves(film);
            let several = curves.len() > 1;
            let open = several && self.open.contains(&id.key(film));
            self.put(id, &name, icon, depth + 1, several.then_some(open));
            if !open {
                continue;
            }
            let count = curves.len();
            for (part, curve) in curves.into_iter().enumerate() {
                let name = match curve {
                    CurveId::Move { which, .. } => AXES[which % 3],
                    _ => part_name(&name, count, part),
                };
                self.put(RowId::Curve(curve), name, Icon::Curve, depth + 2, None);
            }
        }
    }
}

/// Which of the lanes of a track each item lies on, when `ends` says from when
/// to when each one lasts, and how many lanes there are.
pub fn lanes(ends: &[(f64, f64)]) -> (Vec<usize>, usize) {
    // When each lane is free again.
    let mut free: Vec<f64> = Vec::new();
    let mut places = Vec::with_capacity(ends.len());
    for &(start, end) in ends {
        // What touches may be a little inside each other after rounding.
        let lane = free.iter().position(|free| *free <= start + 1e-4);
        let lane = lane.unwrap_or_else(|| {
            free.push(0.0);
            free.len() - 1
        });
        free[lane] = end;
        places.push(lane);
    }
    (places, free.len().max(1))
}
