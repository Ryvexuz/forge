//! What became of the polygons that changes of the surface touched.
//!
//! A tile that is built again has new numbers for all its polygons, though most of them are the
//! ones that were there before. Whoever is on the way over them asks here for their new names, and
//! where something really is different, and so whether that concerns them.

use std::collections::{HashMap, VecDeque};

use foundation::vec::{Vec2, Vec3};

use crate::geom::flat;
use crate::mesh::NavMesh;
use crate::path::Step;
use crate::tile::{PolyRef, Spread, TileData};

/// Changes that are remembered. A walker looks at them in every step, so this is more than
/// happen in one.
const MOST: usize = 512;
/// In [`Change::became`]: it is no longer there.
const GONE: u16 = u16::MAX;

/// What one change did to one tile, or to a link.
#[derive(Debug, Clone)]
pub(crate) struct Change {
    /// The one that the surface had afterwards.
    revision: u64,
    /// The tile before it, and for each of its polygons the number of the same one in the tile
    /// that came after it. No tile for a link.
    tile: Option<(usize, u16)>,
    after: u16,
    became: Vec<u16>,
    /// Around all ground that is not what it was. Empty if there is none.
    low: Vec2,
    high: Vec2,
}

impl Change {
    fn is_empty(&self) -> bool {
        self.low.x > self.high.x
    }

    fn widen(&mut self, corners: impl Iterator<Item = Vec3>) {
        for at in corners {
            self.low = self.low.min(flat(at));
            self.high = self.high.max(flat(at));
        }
    }

    /// The least length of a way from one place to another that leads through what is different.
    fn way_through(&self, from: Vec2, to: Vec2) -> f32 {
        if self.is_empty() {
            return f32::MAX;
        }
        // To what is different and on from there, and never less than straight on.
        let away = |at: Vec2| (at.max(self.low).min(self.high) - at).length();
        (away(from) + away(to)).max((to - from).length())
    }
}

#[derive(Debug, Default)]
pub(crate) struct Changes {
    all: VecDeque<Change>,
    /// The last revision of which something was forgotten.
    forgotten: u64,
}

impl Changes {
    fn add(&mut self, change: Change) {
        if self.all.len() == MOST
            && let Some(old) = self.all.pop_front()
        {
            self.forgotten = old.revision;
        }
        self.all.push_back(change);
    }

    /// Notes that the tile in `slot` was replaced, or taken away if there is no `new` one. The
    /// surface will be at `revision` when that is done.
    pub(crate) fn replaced(
        &mut self,
        revision: u64,
        slot: usize,
        versions: [u16; 2],
        old: &TileData,
        new: Option<&TileData>,
    ) {
        let empty = TileData::default();
        let new = new.unwrap_or(&empty);
        if old.polys.is_empty() {
            // Nothing had a name, as where the ground comes in around somebody who travels.
            let ground = new
                .polys
                .iter()
                .flat_map(|poly| &poly.corners[..poly.count()]);
            self.opened(revision, ground.map(|&at| new.vertices[usize::from(at)]));
            return;
        }
        let mut known: HashMap<u64, u16, std::hash::BuildHasherDefault<Spread>> =
            HashMap::with_capacity_and_hasher(new.polys.len(), Default::default());
        for index in 0..new.polys.len() {
            known.insert(sum(new, index), index as u16);
        }
        let mut change = Change {
            revision,
            tile: Some((slot, versions[0])),
            after: versions[1],
            became: Vec::with_capacity(old.polys.len()),
            low: Vec2::splat(f32::MAX),
            high: Vec2::splat(f32::MIN),
        };
        let mut kept = vec![false; new.polys.len()];
        for index in 0..old.polys.len() {
            let now = known.get(&sum(old, index)).copied();
            let now = now.filter(|&now| {
                let (before, after) = (&old.polys[index], &new.polys[usize::from(now)]);
                before.area == after.area && corners(old, index).eq(corners(new, usize::from(now)))
            });
            match now {
                Some(now) => kept[usize::from(now)] = true,
                None => change.widen(corners(old, index)),
            }
            change.became.push(now.unwrap_or(GONE));
        }
        for index in (0..new.polys.len()).filter(|&index| !kept[index]) {
            change.widen(corners(new, index));
        }
        self.add(change);
    }

    /// Notes that something can be gone now that could not before.
    pub(crate) fn opened(&mut self, revision: u64, places: impl Iterator<Item = Vec3>) {
        let mut change = Change {
            revision,
            tile: None,
            after: 0,
            became: Vec::new(),
            low: Vec2::splat(f32::MAX),
            high: Vec2::splat(f32::MIN),
        };
        change.widen(places);
        self.add(change);
    }

    /// What happened since a revision, or `None` if that is not known any more.
    pub(crate) fn since(&self, revision: u64) -> Option<News<'_>> {
        let first = self
            .all
            .partition_point(|change| change.revision <= revision);
        (self.forgotten <= revision).then_some(News {
            all: &self.all,
            first,
        })
    }
}

/// The corners of a polygon, from the lowest number on: the same polygon can begin with another
/// one.
fn corners(data: &TileData, index: usize) -> impl Iterator<Item = Vec3> + '_ {
    let poly = &data.polys[index];
    let at = move |corner: usize| data.vertices[usize::from(poly.corners[corner])];
    let count = poly.count();
    let key = move |corner: usize| {
        let at = at(corner);
        (at.x.to_bits(), at.z.to_bits(), at.y.to_bits())
    };
    let first = (0..count).min_by_key(|&corner| key(corner)).unwrap_or(0);
    (0..count).map(move |corner| at((first + corner) % count))
}

fn sum(data: &TileData, index: usize) -> u64 {
    use std::hash::Hasher;
    let mut sum = Spread::default();
    for at in corners(data, index) {
        for value in at.to_array() {
            sum.write_u64(u64::from(value.to_bits()));
        }
    }
    sum.finish()
}

/// What happened since someone last looked.
pub(crate) struct News<'a> {
    all: &'a VecDeque<Change>,
    first: usize,
}

impl News<'_> {
    fn iter(&self) -> impl Iterator<Item = &Change> {
        self.all.range(self.first..)
    }

    /// The name that a polygon has now, or `None` if it is no longer there.
    pub(crate) fn name(&self, mut poly: PolyRef) -> Option<PolyRef> {
        for change in self.iter() {
            if change.tile == Some((poly.slot(), poly.version())) {
                let now = *change.became.get(poly.poly())?;
                if now == GONE {
                    return None;
                }
                poly = PolyRef::new(poly.slot() as u32, change.after, now);
            }
        }
        Some(poly)
    }

    /// Whether any ground is not what it was.
    pub(crate) fn is_any(&self) -> bool {
        self.iter().any(|change| !change.is_empty())
    }

    /// Whether a way between two places could be shorter than `length` because of it.
    pub(crate) fn may_shorten(&self, from: Vec3, to: Vec3, length: f32) -> bool {
        self.iter()
            .any(|change| change.way_through(flat(from), flat(to)) < length)
    }
}

impl NavMesh {
    /// Gives the polygons of a way that was found at an earlier revision the names they have now.
    /// Those that are gone keep their old ones, which name nothing.
    pub(crate) fn rename(&self, corridor: &mut [Step], revision: u64) {
        if revision == self.revision() {
            return;
        }
        if let Some(news) = self.news(revision) {
            for step in corridor {
                step.poly = news.name(step.poly).unwrap_or(step.poly);
            }
        }
    }
}
