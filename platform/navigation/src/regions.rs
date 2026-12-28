//! Which polygons hang together, and how much ground each tile has of each
//! such stretch. Kept so that picking a point does not walk over the surface
//! every time: a game asks for hundreds of points in one step.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use crate::geom::{flat, side};
use crate::mesh::NavMesh;
use crate::tile::{PolyRef, Tile};
use crate::types::Filter;

const NONE: u32 = u32::MAX;

/// The polygons of one region in one tile.
pub(crate) struct Patch {
    pub region: u32,
    /// Each with the area of the patch up to and including it.
    pub polys: Vec<(PolyRef, f64)>,
}

impl Patch {
    pub(crate) fn area(&self) -> f64 {
        self.polys.last().map_or(0.0, |&(_, area)| area)
    }
}

pub(crate) struct Regions {
    revision: u64,
    allowed: u64,
    /// By tile slot, then polygon.
    of: Vec<Vec<u32>>,
    /// The regions a link leads to from each region.
    ways: Vec<Vec<u32>>,
    pub tiles: BTreeMap<(i32, i32), Vec<Patch>>,
}

impl Regions {
    pub(crate) fn of(&self, poly: PolyRef) -> Option<u32> {
        let region = *self.of.get(poly.slot())?.get(poly.poly())?;
        (region != NONE).then_some(region)
    }

    /// The regions that can be walked to from `region`, itself among them, in
    /// ascending order.
    pub(crate) fn reach(&self, region: u32) -> Vec<u32> {
        let mut reached = vec![region];
        let mut next = 0;
        while next < reached.len() {
            for &to in &self.ways[reached[next] as usize] {
                if !reached.contains(&to) {
                    reached.push(to);
                }
            }
            next += 1;
        }
        reached.sort_unstable();
        reached
    }
}

/// The regions of a mesh, built when first asked for and again once the mesh or
/// what the filter allows has changed.
#[derive(Default)]
pub(crate) struct Cache(Mutex<Option<Arc<Regions>>>);

impl NavMesh {
    /// Works out which parts of the surface hang together, unless that is known. The first random
    /// point after a change of the surface waits for this otherwise, which on a large one takes
    /// some milliseconds.
    pub fn connect(&self, filter: &Filter) {
        let _ = self.regions(filter);
    }

    pub(crate) fn regions(&self, filter: &Filter) -> Arc<Regions> {
        let mut kept = self
            .regions
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match &*kept {
            Some(regions)
                if regions.revision == self.revision() && regions.allowed == filter.allowed() =>
            {
                regions.clone()
            }
            _ => {
                let built = Arc::new(self.find_regions(filter));
                *kept = Some(built.clone());
                built
            }
        }
    }

    fn find_regions(&self, filter: &Filter) -> Regions {
        let tiles: Vec<(u32, &Tile)> = self
            .coords
            .values()
            .filter_map(|&slot| Some((slot, self.slots[slot as usize].tile.as_ref()?)))
            .collect();
        // Every polygon gets a number, then neighbours are joined.
        let mut first = vec![NONE; self.slots.len()];
        let mut count = 0;
        for &(slot, tile) in &tiles {
            first[slot as usize] = count;
            count += tile.data.polys.len() as u32;
        }
        let mut joined: Vec<u32> = (0..count).collect();
        let open = |tile: &Tile, poly: usize| -> bool { filter.allows(tile.data.polys[poly].area) };
        let number = |poly: PolyRef| {
            let (tile, index) = self.poly(poly)?;
            open(tile, index).then(|| first[poly.slot()] + index as u32)
        };
        for &(slot, tile) in &tiles {
            for poly in (0..tile.data.polys.len()).filter(|&poly| open(tile, poly)) {
                for portal in tile.portals(poly) {
                    if let Some(to) = number(portal.to) {
                        let a = root(&mut joined, first[slot as usize] + poly as u32);
                        let b = root(&mut joined, to);
                        joined[a.max(b) as usize] = a.min(b);
                    }
                }
            }
        }

        let mut of = vec![Vec::new(); self.slots.len()];
        let mut named = vec![NONE; count as usize];
        let mut regions = 0;
        let mut patches = BTreeMap::new();
        for &(slot, tile) in &tiles {
            let mut here: BTreeMap<u32, Vec<(PolyRef, f64)>> = BTreeMap::new();
            let found = &mut of[slot as usize];
            for poly in 0..tile.data.polys.len() {
                if !open(tile, poly) {
                    found.push(NONE);
                    continue;
                }
                let top = root(&mut joined, first[slot as usize] + poly as u32) as usize;
                if named[top] == NONE {
                    named[top] = regions;
                    regions += 1;
                }
                found.push(named[top]);
                let polys = here.entry(named[top]).or_default();
                let so_far = polys.last().map_or(0.0, |&(_, area)| area);
                polys.push((self.reference(slot, poly), so_far + area_of(tile, poly)));
            }
            let here: Vec<Patch> = here
                .into_iter()
                .map(|(region, polys)| Patch { region, polys })
                .collect();
            patches.insert(tile.coord, here);
        }

        let mut ways = vec![Vec::new(); regions as usize];
        let region = |poly: PolyRef| {
            let region = *of.get(poly.slot())?.get(poly.poly())?;
            (region != NONE).then_some(region)
        };
        // The order of the links does not matter: each list is sorted below.
        for (&from, ends) in &self.poly_links {
            for end in ends {
                let Some(state) = self.links.get(&end.id) else {
                    continue;
                };
                let far = state.ends[usize::from(end.forward)];
                if !state.enabled || !filter.allows(state.link.area) {
                    continue;
                }
                if let (Some(from), Some(to)) = (region(from), far.and_then(|far| region(far.0))) {
                    ways[from as usize].push(to);
                }
            }
        }
        for to in &mut ways {
            to.sort_unstable();
            to.dedup();
        }
        Regions {
            revision: self.revision(),
            allowed: filter.allowed(),
            of,
            ways,
            tiles: patches,
        }
    }
}

fn root(joined: &mut [u32], mut at: u32) -> u32 {
    while joined[at as usize] != at {
        joined[at as usize] = joined[joined[at as usize] as usize];
        at = joined[at as usize];
    }
    at
}

/// The area of a polygon seen from above.
pub(crate) fn area_of(tile: &Tile, poly: usize) -> f64 {
    (2..tile.data.polys[poly].count())
        .map(|i| {
            let corner = |i| flat(tile.corner(poly, i));
            f64::from(side(corner(0), corner(i - 1), corner(i)).max(0.0))
        })
        .sum()
}
