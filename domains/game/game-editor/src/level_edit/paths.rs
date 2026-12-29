//! Paths: drawing them, changing their points, the ground with their roads in it, and what they put
//! into the level.

use std::collections::BTreeSet;
use std::sync::{Arc, PoisonError};

use foundation::transform::DTransform;
use foundation::vec::{DVec3, Vec3};
use game_runtime::world::{PathInLevel, ShownPaths};
use live_link::curve::Way;
use live_link::groundwork::{GroundPath, Groundwork};
use live_link::level_document::{
    Bend, ComponentKind, Components, Entity, Lies, Path, PathPoint, Rides, Road, RoadSurface,
    Terrain, Water, WaterKind,
};

use super::{EditError, Has, LevelEditor, refused};

/// Metres between two places that a path is drawn through, and how far lines may be from it.
const LONGEST: f64 = 2.0;
const OFF: f64 = 0.02;
/// Metres at the sides of a new road in which the ground goes back to its own height.
const FADE: f32 = 4.0;
/// Metres from side to side of a new river.
const RIVER: f32 = 6.0;
/// How dark a new road is.
const ASPHALT: [f32; 3] = [0.09, 0.09, 0.1];

/// What a new path is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewPath {
    /// Something to go along or to put things on.
    Plain,
    /// One with a road on it.
    Road,
    /// One that water flows along.
    River,
}

/// The ground as the paths of the level leave it, until something changes.
#[derive(Default)]
pub(super) struct ShownGround {
    /// [`LevelEditor::moment`] that it is of.
    moment: Option<u64>,
    stored: Option<Arc<Terrain>>,
    work: Option<Arc<Groundwork>>,
    shown: Option<Arc<Terrain>>,
}

/// A place of the level in the space of an object.
pub(super) fn into_own(at: DTransform, to: DVec3) -> [f32; 3] {
    let turned = at.rotation.conjugate().rotate_vec(to - at.translation);
    // Nothing can be said along an axis that was squashed to nothing.
    let share = |length: f64, scale: f64| if scale == 0.0 { 0.0 } else { length / scale };
    [
        share(turned.x, at.scale.x) as f32,
        share(turned.y, at.scale.y) as f32,
        share(turned.z, at.scale.z) as f32,
    ]
}

fn plus(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [0, 1, 2].map(|axis| a[axis] + b[axis])
}

/// A handle on the other side of a point: the opposite direction, as long as it was.
fn opposite(handle: [f32; 3], other: [f32; 3]) -> [f32; 3] {
    let (handle, other) = (Vec3::from_array(handle), Vec3::from_array(other));
    let back = (-handle).try_normalize(1e-9);
    back.map_or(other, |back| back * other.length()).to_array()
}

impl LevelEditor {
    pub fn path(&self, id: u64) -> Option<&Path> {
        self.component(id, ComponentKind::Path, |c| c.path.as_ref())
    }

    pub fn rides(&self, id: u64) -> Option<&Rides> {
        self.component(id, ComponentKind::Rides, |c| c.rides.as_ref())
    }

    /// The path of an object where it is in the level.
    pub fn way(&self, id: u64) -> Option<Way> {
        Some(Way::new(self.path(id)?, self.stands(id)))
    }

    /// Where the points of a path are in the level.
    pub fn path_points(&self, id: u64) -> Vec<DVec3> {
        let at = self.world(id);
        let points = self.path(id).into_iter().flat_map(|path| &path.points);
        points
            .map(|point| at.transform_point(DVec3::from_array(point.at.map(f64::from))))
            .collect()
    }

    /// Where the handles next to a point are, if it has them.
    pub fn path_handles(&self, id: u64, point: usize) -> Option<[DVec3; 2]> {
        let point = self.path(id)?.points.get(point)?;
        let Bend::Handles { before, after } = point.bend else {
            return None;
        };
        let at = self.world(id);
        let place = |by| {
            let own = plus(point.at, by).map(f64::from);
            at.transform_point(DVec3::from_array(own))
        };
        Some([before, after].map(place))
    }

    /// Half way between every two points: metres along the path, and the place.
    pub fn path_middles(&self, id: u64) -> Vec<(f64, DVec3)> {
        let Some(way) = self.way(id) else {
            return Vec::new();
        };
        let mut points: Vec<f64> = way.points().collect();
        points.extend(way.is_closed().then(|| way.length()));
        let middles = points.windows(2).map(|pair| (pair[0] + pair[1]) * 0.5);
        middles.map(|along| (along, way.spot(along).at)).collect()
    }

    fn change_path(
        &mut self,
        label: &str,
        token: Option<u64>,
        id: u64,
        change: impl FnOnce(&mut Path),
    ) -> Result<(), EditError> {
        if self.path(id).is_none() {
            return refused(format!("object {id} has no path"));
        }
        let mut change = Some(change);
        self.change_components(label, token, &[id], |_, parts| {
            if let (Some(path), Some(change)) = (&mut parts.path, change.take()) {
                change(path);
            }
        })
    }

    /// Put a new path into the level that leads through these places, and select it.
    pub fn add_path(&mut self, kind: NewPath, through: &[DVec3]) -> Result<u64, EditError> {
        let Some(&first) = through.first() else {
            return refused("a path needs places to lead through");
        };
        let points = through
            .iter()
            .map(|&at| PathPoint::new(Vec3::from(at - first).to_array()));
        let mut path = Path {
            points: points.collect(),
            ..Path::default()
        };
        if kind == NewPath::Road {
            let ground = self.level().terrain.is_some();
            let lies = if ground {
                Lies::Shape(FADE)
            } else {
                Lies::Free
            };
            path.road = Some(Road {
                surface: Some(RoadSurface {
                    color: ASPHALT,
                    ..RoadSurface::default()
                }),
                ..Road::new(lies)
            });
        }
        let name = match kind {
            NewPath::Plain => "Path",
            NewPath::Road => "Road",
            NewPath::River => "River",
        };
        let water = (kind == NewPath::River).then(|| {
            // Without ground there is nothing to dig in.
            let bed = self.level().terrain.is_some().then_some(FADE);
            path.width = RIVER;
            Water {
                flow: [1.0, 0.0],
                ..Water::new(WaterKind::River { bed })
            }
        });
        let parts = Components {
            path: Some(path),
            water,
            ..Components::default()
        };
        let mut entity = Entity::new(name, parts);
        entity.transform.translation = first.into();
        self.edit(&format!("Draw {name}"), |tx| {
            let id = tx.new_id()?;
            tx.put_entity(id, Some(entity));
            tx.select([id]);
            Ok(id)
        })
    }

    /// Lead a path on to a place, from its end.
    pub fn lengthen_path(&mut self, id: u64, to: DVec3) -> Result<(), EditError> {
        let own = into_own(self.world(id), to);
        self.change_path("Add Point", None, id, |path| {
            path.points.push(PathPoint::new(own));
        })
    }

    /// Put a point on a path, so many metres from its beginning. Returns which one it is.
    pub fn insert_path_point(&mut self, id: u64, along: f64) -> Result<usize, EditError> {
        let Some(way) = self.way(id) else {
            return refused(format!("object {id} has no path"));
        };
        let along = way.within(along);
        let places: Vec<f64> = way.points().collect();
        let index = places.partition_point(|&place| place <= along);
        let own = into_own(self.world(id), way.spot(along).at);
        let before = places[index.saturating_sub(1)];
        let after = places.get(index).copied().unwrap_or(way.length());
        let share = ((along - before) / (after - before).max(1e-9)) as f32;
        self.change_path("Add Point", None, id, |path| {
            let count = path.points.len();
            let [from, to] = [index.saturating_sub(1), index].map(|at| path.points[at % count]);
            let mix = |a: f32, b: f32| a + (b - a) * share;
            let width = (from.width.is_some() || to.width.is_some()).then(|| {
                let [a, b] = [from, to].map(|point| point.width.unwrap_or(path.width));
                mix(a, b)
            });
            path.points.insert(
                index,
                PathPoint {
                    width,
                    roll: mix(from.roll, to.roll),
                    ..PathPoint::new(own)
                },
            );
        })?;
        Ok(index)
    }

    /// Take points out of a path.
    pub fn remove_path_points(
        &mut self,
        id: u64,
        points: &BTreeSet<usize>,
    ) -> Result<(), EditError> {
        self.change_path("Remove Point", None, id, |path| {
            let mut index = 0;
            path.points.retain(|_| {
                index += 1;
                !points.contains(&(index - 1))
            });
        })
    }

    /// Move points of a path in the level, from where they were in `start`. Steps with the same
    /// `token` are one.
    pub fn move_path_points(
        &mut self,
        id: u64,
        points: &BTreeSet<usize>,
        start: &Path,
        by: DVec3,
        token: u64,
    ) -> Result<(), EditError> {
        let own = into_own(
            DTransform {
                translation: DVec3::ZERO,
                ..self.world(id)
            },
            by,
        );
        self.change_path("Move Point", Some(token), id, |path| {
            for &index in points {
                if let (Some(point), Some(old)) =
                    (path.points.get_mut(index), start.points.get(index))
                {
                    point.at = plus(old.at, own);
                }
            }
        })
    }

    /// Put the handle before or `after` a point somewhere, from where it was in `start`. With
    /// `both` the other one turns along, so that the path has no corner there.
    pub fn set_path_handle(
        &mut self,
        id: u64,
        (index, after): (usize, bool),
        start: &Path,
        to: DVec3,
        both: bool,
        token: u64,
    ) -> Result<(), EditError> {
        let own = into_own(self.world(id), to);
        self.change_path("Bend Path", Some(token), id, |path| {
            let (Some(point), Some(old)) = (path.points.get_mut(index), start.points.get(index))
            else {
                return;
            };
            point.bend = old.bend;
            let Bend::Handles {
                before,
                after: behind,
            } = &mut point.bend
            else {
                return;
            };
            let (held, other) = if after {
                (behind, before)
            } else {
                (before, behind)
            };
            *held = [0, 1, 2].map(|axis| own[axis] - point.at[axis]);
            if both {
                *other = opposite(*held, *other);
            }
        })
    }

    /// Change how a path goes through points. Handles begin where they leave the path as it is.
    pub fn bend_path(
        &mut self,
        id: u64,
        points: &BTreeSet<usize>,
        bend: Bend,
        token: Option<u64>,
    ) -> Result<(), EditError> {
        self.change_path("Bend Path", token, id, |path| {
            for &index in points {
                let usual = live_link::curve::handles_of(path, index);
                if let (Some(point), Some([before, after])) = (path.points.get_mut(index), usual) {
                    point.bend = match bend {
                        Bend::Handles { .. } => Bend::Handles { before, after },
                        other => other,
                    };
                }
            }
        })
    }

    /// Let the last point lead back to the first, or not.
    pub fn close_path(&mut self, id: u64, closed: bool) -> Result<(), EditError> {
        let label = if closed { "Close Path" } else { "Open Path" };
        self.change_path(label, None, id, |path| path.closed = closed)
    }

    /// Let a path begin where it ended.
    pub fn turn_path_around(&mut self, id: u64) -> Result<(), EditError> {
        self.change_path("Turn Path Around", None, id, |path| {
            path.points.reverse();
            for point in &mut path.points {
                point.roll = -point.roll;
                if let Bend::Handles { before, after } = &mut point.bend {
                    std::mem::swap(before, after);
                }
            }
        })
    }

    /// Put points of a path on the ground, as it is without roads.
    pub fn drop_path_points(&mut self, id: u64, points: &BTreeSet<usize>) -> Result<(), EditError> {
        if self.level().terrain.is_none() {
            return refused("the level has no ground");
        }
        let at = self.world(id);
        let all = self.path_points(id);
        let chosen: Vec<(usize, DVec3)> = (points.iter())
            .filter_map(|&index| Some((index, *all.get(index)?)))
            .collect();
        let ground = self.stored_ground_at(chosen.iter().map(|(_, at)| [at.x, at.z]));
        let own: Vec<_> = (chosen.iter().zip(ground))
            .map(|(&(index, _), ground)| (index, into_own(at, ground)))
            .collect();
        self.change_path("Put Points on Ground", None, id, |path| {
            for (index, own) in own {
                path.points[index].at = own;
            }
        })
    }

    // --- What shows --------------------------------------------------------

    /// The roads of the level where they are.
    fn roads(&self) -> Vec<GroundPath<'_>> {
        let roll = self.roll();
        let paths = roll.with(Has::PATH);
        let paths = paths.filter_map(|one| Some((one.id, self.path(one.id)?)));
        paths
            .map(|(id, path)| (id, path, self.water(id).filter(|water| water.is_river())))
            .filter(|(_, path, water)| path.road.is_some() || water.is_some())
            .map(|(id, path, water)| GroundPath {
                path,
                water,
                place: self.stands(id),
            })
            .collect()
    }

    /// The ground with the roads of the level in it, as the game has it. The same one comes again
    /// for as long as nothing about it changed.
    pub fn shown_ground(&self) -> Option<Arc<Terrain>> {
        let mut known = (self.ground_shown.lock()).unwrap_or_else(PoisonError::into_inner);
        if known.moment == Some(self.moment) {
            return known.shown.clone();
        }
        let Some(terrain) = &self.level().terrain else {
            *known = ShownGround {
                moment: Some(self.moment),
                ..ShownGround::default()
            };
            return None;
        };
        known.moment = Some(self.moment);
        let same_ground = known.stored.as_deref() == Some(terrain);
        let roads = self.roads();
        let work = (!roads.is_empty())
            .then(|| Groundwork::new(terrain, roads))
            .flatten();
        let same_roads = known.work.as_deref() == work.as_ref();
        if same_ground && same_roads {
            return known.shown.clone();
        }
        let old = known.work.take();
        known.work = match same_roads {
            true => old.clone(),
            false => work.map(Arc::new),
        };
        let stored = match &known.stored {
            Some(stored) if same_ground => stored.clone(),
            _ => Arc::new(terrain.clone()),
        };
        let shown = match (&known.work, &old, &known.shown) {
            (Some(work), Some(old), Some(shown)) if same_ground => {
                Arc::new(work.lay_again(terrain, old, shown))
            }
            (Some(work), ..) => Arc::new(work.lay(terrain)),
            (None, ..) => stored.clone(),
        };
        known.stored = Some(stored);
        known.shown = Some(shown.clone());
        Some(shown)
    }

    fn with_path(&self) -> impl Iterator<Item = u64> + use<> {
        let roll = self.roll();
        let all: Vec<u64> = roll.with(Has::PATH).map(|one| one.id).collect();
        all.into_iter()
    }

    /// The paths that put something into the level.
    pub(crate) fn laying_paths(&self) -> impl Iterator<Item = PathInLevel> + '_ {
        self.with_path().filter_map(|id| {
            let path = self.path(id).filter(|path| path.lays())?;
            Some(PathInLevel {
                owner: id,
                name: self.name(id).unwrap_or_default().to_owned(),
                path: path.clone(),
                place: self.stands(id),
            })
        })
    }

    /// The names of the pictures that roads need.
    pub(crate) fn pictures_of_roads(&self) -> impl Iterator<Item = &String> {
        let roads = self
            .with_path()
            .filter_map(|id| self.path(id)?.road.as_ref());
        let surfaces = roads.filter_map(|road| road.surface.as_ref());
        surfaces.flat_map(|surface| surface.texture.iter().chain(&surface.normal))
    }

    /// Say what the paths of the level put into it, which takes a while to make.
    pub fn set_laid(&mut self, laid: Arc<ShownPaths>) {
        self.laid = laid;
        self.around += 1;
    }

    /// What the paths put into the level, as far as it is made.
    pub fn laid(&self) -> &Arc<ShownPaths> {
        &self.laid
    }

    /// The line of the path of an object, and its sides.
    pub(super) fn path_lines(&self, id: u64) -> Vec<[DVec3; 2]> {
        let Some(way) = self.way(id) else {
            return Vec::new();
        };
        let spots = way.spots(0.0, way.length(), LONGEST, OFF);
        let road = self.path(id).is_some_and(|path| path.road.is_some());
        let sided = road || self.water(id).is_some_and(Water::is_river);
        let sides: &[f64] = if sided { &[-0.5, 0.0, 0.5] } else { &[0.0] };
        let mut lines = Vec::new();
        for side in sides {
            let at = spots.iter().map(|s| s.at + s.right * (s.width * side));
            let at: Vec<DVec3> = at.collect();
            lines.extend(at.windows(2).map(|pair| [pair[0], pair[1]]));
        }
        // Which way it goes, in the middle.
        let middle = way.spot(way.length() * 0.5);
        let size = (way.length() * 0.05).clamp(0.1, 0.6);
        for side in [middle.right, -middle.right] {
            let back = middle.at - middle.forward * size + side * (size * 0.5);
            lines.push([middle.at, back]);
        }
        lines
    }
}
