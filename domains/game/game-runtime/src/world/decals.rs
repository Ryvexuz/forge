//! Marks on the things of a level, and the tracks that wheels and feet leave behind.
//!
//! They only show something. The server keeps those that everybody is to see, also when it shows
//! nothing itself, for players who come later. Tracks are each computer's own.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use decals::{DecalDef, MAX_MARKS, Mark, Spot, Track, TrackPoint, left};
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::{DecalHost, DecalRequest, EntityId, FIRST_LOCAL_ID, TrackRequest};

use super::net::party::NewDecal;
use super::state::{STEP, World};

/// Of all kinds together. The oldest make room for new ones.
const MOST: usize = MAX_MARKS as usize;
/// Seconds in which a mark goes that has to make room.
const MAKES_ROOM: f32 = 0.5;
/// Handles that a server gave have this bit, so that they are none of the own ones.
const THEIRS: u64 = 1 << 62;

/// A decal of the level with what it needs.
#[derive(Debug)]
pub struct LoadedDecal {
    pub def: DecalDef,
    /// Asset names of its pictures: colour, normals, surface and glow.
    pub pictures: [Option<String>; 4],
}

impl LoadedDecal {
    /// Reads a decal file. `picture` finds the asset for a path from the folder of the decal.
    pub fn new(
        bytes: Vec<u8>,
        picture: impl Fn(&str) -> Result<String, String>,
    ) -> Result<Self, String> {
        let text = String::from_utf8(bytes).map_err(|_| "is not UTF-8 text".to_owned())?;
        Self::of(DecalDef::from_json(&text)?, picture)
    }

    pub fn of(
        def: DecalDef,
        picture: impl Fn(&str) -> Result<String, String>,
    ) -> Result<Self, String> {
        let paths = [&def.color, &def.normal, &def.surface, &def.glow];
        let mut pictures = [const { None }; 4];
        for (path, slot) in paths.into_iter().zip(&mut pictures) {
            *slot = path.as_deref().map(&picture).transpose()?;
        }
        Ok(Self { def, pictures })
    }
}

/// A mark as others hear of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Stuck {
    /// Asset name.
    pub decal: String,
    pub entity: Option<EntityId>,
    /// In the space of `entity`, or of the level without one.
    pub mark: Mark,
    pub tint: [f32; 4],
    /// Another time than in the file until it fades.
    pub seconds: Option<f32>,
}

/// All marks for a saved game.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeptMarks {
    /// The last handle that was given. Scripts may have kept those of marks that are gone.
    pub last: u64,
    /// What their times count to. They go on from here, because the seconds that are left would
    /// round otherwise and let one fade a step later.
    pub now: f64,
    pub all: Vec<KeptMark>,
}

/// A mark for a saved game, with its handle, which scripts may still have.
#[derive(Clone, Debug, PartialEq)]
pub struct KeptMark {
    pub handle: u64,
    pub stuck: Stuck,
    /// Since when it has been there, and when it begins to fade, unless it stays.
    pub since: f64,
    pub until: Option<f64>,
    /// How many seconds it takes to fade.
    pub fade: f32,
    pub everyone: bool,
}

#[derive(Debug)]
struct Placed {
    loaded: Arc<LoadedDecal>,
    stuck: Stuck,
    /// When it was made, and when it begins to fade in how many seconds.
    since: f64,
    until: f64,
    fade: f32,
    everyone: bool,
}

#[derive(Debug)]
struct Laid {
    loaded: Arc<LoadedDecal>,
    width: f32,
    tint: [f32; 4],
    track: Track,
    /// When it was removed.
    removed: Option<f64>,
}

/// A mark at the moment of a picture.
#[derive(Clone, Copy, Debug)]
pub struct ShownDecal<'a> {
    pub decal: &'a LoadedDecal,
    /// Puts a cube with sides of 1 around the middle where the mark is. Its X is right in the
    /// picture, its Z down in it, and its Y out of the surface.
    pub place: Transform,
    /// Left, top, width and height of its picture in the file.
    pub part: [f32; 4],
    /// Linear red, green and blue, and opacity.
    pub tint: [f32; 4],
}

/// A stretch of a track at the moment of a picture.
#[derive(Clone, Copy, Debug)]
pub struct ShownTrack<'a> {
    pub decal: &'a LoadedDecal,
    /// The same from picture to picture, and no other stretch has it.
    pub key: (u64, u32),
    /// Only the last one changes, and new ones follow.
    pub points: &'a [TrackPoint],
    pub tint: [f32; 4],
}

#[derive(Debug, Default)]
pub struct Decals {
    /// Handles never come back, not even in the next level.
    last: u64,
    /// Seconds since the level began.
    now: f64,
    placed: BTreeMap<u64, Placed>,
    /// Those of each kind that do not fade yet, by asset name.
    kinds: BTreeMap<String, BTreeSet<u64>>,
    tracks: BTreeMap<u64, Laid>,
}

impl Decals {
    pub fn restart(&mut self) {
        let last = self.last;
        *self = Self {
            last,
            ..Self::default()
        };
    }

    /// `age` is for how many seconds it has been there already.
    fn stick(
        &mut self,
        handle: u64,
        loaded: &Arc<LoadedDecal>,
        stuck: Stuck,
        age: f64,
        everyone: bool,
    ) {
        let seconds = stuck.seconds.unwrap_or(loaded.def.seconds);
        let since = self.now - age;
        let until = match seconds > 0.0 {
            true => since + f64::from(seconds),
            false => f64::INFINITY,
        };
        let fade = loaded.def.fade;
        let kind = self.kinds.entry(stuck.decal.clone()).or_default();
        kind.insert(handle);
        let placed = Placed {
            loaded: loaded.clone(),
            stuck,
            since,
            until,
            fade,
            everyone,
        };
        let oldest = match kind.len() > loaded.def.most as usize {
            true => kind.first().copied(),
            false => None,
        };
        self.placed.insert(handle, placed);
        if let Some(oldest) = oldest {
            self.fade(oldest);
        }
        while self.placed.len() > MOST {
            let Some((handle, gone)) = self.placed.pop_first() else {
                break;
            };
            self.uncount(handle, &gone.stuck.decal);
        }
    }

    /// It no longer counts among those of its kind.
    fn uncount(&mut self, handle: u64, decal: &str) {
        if let Some(kind) = self.kinds.get_mut(decal) {
            kind.remove(&handle);
        }
    }

    fn fade(&mut self, handle: u64) {
        let now = self.now;
        if let Some(placed) = self.placed.get_mut(&handle)
            && placed.until > now
        {
            placed.until = now;
            placed.fade = placed.fade.min(MAKES_ROOM);
            let decal = placed.stuck.decal.clone();
            self.uncount(handle, &decal);
        }
    }

    pub fn remove(&mut self, handle: u64) {
        self.fade(handle);
        let now = self.now;
        if let Some(laid) = self.tracks.get_mut(&handle) {
            laid.track.finish(now);
            laid.removed.get_or_insert(now);
        }
    }

    /// A mark that the server told of. `age` is for how many seconds it has been there.
    pub fn told(&mut self, handle: u64, loaded: &Arc<LoadedDecal>, stuck: Stuck, age: f64) {
        self.stick(handle | THEIRS, loaded, stuck, age, false);
    }

    pub fn remove_told(&mut self, handle: u64) {
        self.fade(handle | THEIRS);
    }

    /// Marks that everybody is to see, with their age in seconds.
    pub fn for_everyone(&self) -> impl Iterator<Item = (u64, &Stuck, f64)> {
        let placed = self.placed.iter();
        let told = placed.filter(|(_, placed)| placed.everyone && placed.until > self.now);
        told.map(|(handle, placed)| (*handle, &placed.stuck, self.now - placed.since))
    }

    /// The own marks that are still to be seen, for later. `of` says whether an entity will be there
    /// then.
    pub fn kept(&self, of: impl Fn(EntityId) -> bool) -> KeptMarks {
        let own = self.placed.iter().filter(|(handle, placed)| {
            *handle & THEIRS == 0 && placed.stuck.entity.is_none_or(&of)
        });
        let marks = own.map(|(handle, placed)| KeptMark {
            handle: *handle,
            stuck: placed.stuck.clone(),
            since: placed.since,
            until: Some(placed.until).filter(|until| until.is_finite()),
            fade: placed.fade,
            everyone: placed.everyone,
        });
        KeptMarks {
            last: self.last,
            now: self.now,
            all: marks.collect(),
        }
    }

    /// Goes on from there with handles and times, before there are any marks.
    pub fn go_on_from(&mut self, last: u64, now: f64) {
        self.last = self.last.max(last & !THEIRS);
        self.now = now;
    }

    /// Puts a mark back where it was.
    pub fn put_back(&mut self, loaded: &Arc<LoadedDecal>, kept: KeptMark) {
        let KeptMark {
            handle,
            stuck,
            since,
            until,
            fade,
            everyone,
        } = kept;
        self.last = self.last.max(handle & !THEIRS);
        let until = until.unwrap_or(f64::INFINITY);
        if until > self.now {
            let kind = self.kinds.entry(stuck.decal.clone()).or_default();
            kind.insert(handle);
        }
        let placed = Placed {
            loaded: loaded.clone(),
            since,
            until,
            fade,
            everyone,
            stuck,
        };
        self.placed.insert(handle, placed);
    }

    /// It is gone and never comes back.
    pub fn entity_gone(&mut self, entity: EntityId) {
        let on = |placed: &Placed| placed.stuck.entity == Some(entity);
        let kinds = &mut self.kinds;
        self.placed.retain(|handle, placed| {
            if on(placed)
                && let Some(kind) = kinds.get_mut(&placed.stuck.decal)
            {
                kind.remove(handle);
            }
            !on(placed)
        });
    }

    pub fn step(&mut self, seconds: f64) {
        self.now += seconds;
        let now = self.now;
        let kinds = &mut self.kinds;
        self.placed.retain(|handle, placed| {
            if placed.until <= now
                && let Some(kind) = kinds.get_mut(&placed.stuck.decal)
            {
                kind.remove(handle);
            }
            left(now - placed.until, placed.fade).is_some()
        });
        self.tracks.retain(|_, laid| {
            let def = &laid.loaded.def;
            let removed = laid.removed.map(|at| left(now - at, def.fade));
            laid.track.age(def, now) && removed.is_none_or(|left| left.is_some())
        });
    }

    /// Everything there is. `place` finds where an entity is drawn, unless nobody sees it.
    pub fn shown<'a>(
        &'a self,
        place: impl Fn(EntityId) -> Option<Transform>,
    ) -> (Vec<ShownDecal<'a>>, Vec<ShownTrack<'a>>) {
        let marks = self.placed.values().filter_map(|placed| {
            let Placed { loaded, stuck, .. } = placed;
            let opacity = left(self.now - placed.until, placed.fade)?;
            let on = match stuck.entity {
                Some(entity) => place(entity)?,
                None => Transform::IDENTITY,
            };
            let (def, mark) = (&loaded.def, stuck.mark);
            let [r, g, b, a] = stuck.tint;
            Some(ShownDecal {
                decal: loaded,
                place: Transform {
                    translation: on.transform_point(mark.at),
                    rotation: (on.rotation * mark.rotation).normalize(),
                    scale: def.sides(mark.size),
                },
                part: def.part(mark.picture),
                tint: [r, g, b, a * opacity],
            })
        });
        let tracks = self.tracks.iter().flat_map(|(handle, laid)| {
            let def = &laid.loaded.def;
            let removed = laid.removed.and_then(|at| left(self.now - at, def.fade));
            let rest = match laid.removed {
                Some(_) => removed.unwrap_or(0.0),
                None => 1.0,
            };
            let long = laid.track.pieces.iter().filter(|p| p.points.len() > 1);
            long.filter_map(move |piece| {
                let [r, g, b, a] = laid.tint;
                Some(ShownTrack {
                    decal: &laid.loaded,
                    key: (*handle, piece.number),
                    points: &piece.points,
                    tint: [r, g, b, a * rest * piece.opacity(def, self.now)?],
                })
            })
        });
        (marks.collect(), tracks.collect())
    }
}

/// What a decal of the level shows that is there from the start.
pub fn hung<'a>(
    own: &live_link::level_document::Decal,
    loaded: &'a LoadedDecal,
    at: Transform,
    color: [f32; 3],
) -> ShownDecal<'a> {
    let [r, g, b, a] = own.tint;
    let [x, y, z] = color;
    ShownDecal {
        decal: loaded,
        place: Transform {
            scale: at.scale * loaded.def.sides(own.size),
            ..at
        },
        part: loaded.def.part(own.picture),
        tint: [r * x, g * y, b * z, a],
    }
}

impl World {
    fn decal(&self, name: &str) -> Result<Arc<LoadedDecal>, String> {
        let loaded = self.level.decals.get(name).cloned();
        loaded.ok_or_else(|| format!("the level has no decal `{name}`"))
    }

    /// Marks for the saved game. What players own is not there next time.
    pub(super) fn kept_marks(&self) -> KeptMarks {
        self.decals.kept(|entity| {
            let root = match self.entities.get(entity) {
                Some(_) => self.entities.outermost(entity),
                None => return self.sleeps(entity),
            };
            root < FIRST_LOCAL_ID && !self.party.owners.contains_key(&root)
        })
    }

    /// Puts marks back, except for those of which the level no longer knows the decal or the entity.
    pub(super) fn put_back_marks(&mut self, marks: &KeptMarks) {
        self.decals.go_on_from(marks.last, marks.now);
        for kept in &marks.all {
            let on = kept.stuck.entity;
            if on.is_none_or(|id| self.entities.get(id).is_some() || self.sleeps(id))
                && let Ok(loaded) = self.decal(&kept.stuck.decal)
            {
                self.decals.put_back(&loaded, kept.clone());
            }
        }
    }

    pub(super) fn step_decals(&mut self) {
        self.decals.step(STEP);
    }
}

impl DecalHost for World {
    fn place_decal(&mut self, request: DecalRequest) -> Result<u64, String> {
        let loaded = self.decal(&request.decal)?;
        let on = match request.entity {
            Some(entity) => Some(self.known(entity)?.world()),
            None => None,
        };
        let decals = &mut self.decals;
        decals.last += 1;
        let handle = decals.last;
        let spot = Spot {
            at: request.at,
            normal: request.normal,
            turn: request.turn,
            size: request.size,
        };
        let mut mark = loaded.def.mark(spot, handle as u32);
        if let Some(on) = on {
            let back = on.rotation.conjugate();
            let to = back.rotate_vec(mark.at - on.translation);
            let along = |to: f32, scale: f32| if scale == 0.0 { 0.0 } else { to / scale };
            mark.at = Vec3::new(
                along(to.x, on.scale.x),
                along(to.y, on.scale.y),
                along(to.z, on.scale.z),
            );
            mark.rotation = (back * mark.rotation).normalize();
        }
        let stuck = Stuck {
            decal: request.decal,
            entity: request.entity,
            mark,
            tint: request.tint,
            seconds: request.seconds,
        };
        let tells = self.party.tells() && request.everyone;
        if tells {
            // Whoever steers has seen it on their own computer.
            let except = self.party.guest().filter(|_| self.party.steering);
            self.party.news.decals.push(NewDecal {
                handle,
                stuck: stuck.clone(),
                except,
            });
        }
        if self.party.side.shows || tells {
            self.decals
                .stick(handle, &loaded, stuck, 0.0, request.everyone);
        }
        Ok(handle)
    }

    fn remove_decal(&mut self, handle: u64) {
        if self.party.tells() {
            self.party.news.wiped.push(handle);
        }
        self.decals.remove(handle);
    }

    fn start_track(&mut self, request: TrackRequest) -> Result<u64, String> {
        let loaded = self.decal(&request.decal)?;
        self.decals.last += 1;
        if self.party.side.shows {
            let same = self.decals.tracks.iter();
            let same = same.filter(|(_, laid)| Arc::ptr_eq(&laid.loaded, &loaded));
            let same: Vec<u64> = same.map(|(handle, _)| *handle).collect();
            if same.len() >= loaded.def.most as usize {
                self.decals.tracks.remove(&same[0]);
            }
            let laid = Laid {
                width: request.width.unwrap_or(loaded.def.size[0]),
                loaded,
                tint: request.tint,
                track: Track::default(),
                removed: None,
            };
            self.decals.tracks.insert(self.decals.last, laid);
        }
        Ok(self.decals.last)
    }

    fn extend_track(&mut self, handle: u64, at: Vec3, normal: Vec3, strength: f32) {
        let now = self.decals.now;
        let Some(laid) = self.decals.tracks.get_mut(&handle) else {
            return;
        };
        let point = TrackPoint {
            at,
            normal,
            width: laid.width,
            opacity: strength,
        };
        let def = &laid.loaded.def;
        laid.track.extend(def, point, now);
        let pieces = &mut laid.track.pieces;
        if pieces.len() > def.most as usize {
            pieces.remove(0);
        }
    }

    fn finish_track(&mut self, handle: u64) {
        let now = self.decals.now;
        if let Some(laid) = self.decals.tracks.get_mut(&handle) {
            laid.track.finish(now);
        }
    }
}
