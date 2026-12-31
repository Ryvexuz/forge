//! Which polygons hang together, and how much ground each tile has of each
//! such stretch. Kept so that picking a point does not walk over the surface
//! every time: a game asks for hundreds of points in one step.
//!
//! Each tile knows by itself which of its polygons hang together, and with what beside it. Only
//! that of the tiles that changed is worked out again. Joining the parts of all tiles is quick
//! then, for most have only one or two.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::geom::{flat, side};
use crate::mesh::NavMesh;
use crate::tile::{PolyRef, Tile};
use crate::types::Filter;

const NONE: u16 = u16::MAX;

/// Polygons of one tile that hang together within it.
pub(crate) struct Patch {
    slot: u32,
    /// Each with the area of the patch up to and including it.
    pub polys: Vec<(u16, f64)>,
}

impl Patch {
    pub(crate) fn area(&self) -> f64 {
        self.polys.last().map_or(0.0, |&(_, area)| area)
    }

    pub(crate) fn slot(&self) -> u32 {
        self.slot
    }
}

#[derive(Default)]
struct Parts {
    /// Of which patch each polygon is.
    of: Vec<u16>,
    patches: Vec<Patch>,
    /// Which patch leads to which one of another tile.
    exits: Vec<(u16, u32, u16)>,
}

/// The regions of a mesh, worked out when first asked for and again once the mesh or
/// what the filter allows has changed.
#[derive(Default)]
pub(crate) struct Regions {
    /// Of which revision this is and for which areas, if it was worked out.
    known: Option<(u64, u64)>,
    /// Tiles that are not what they were then, or what is beside them.
    stale: BTreeSet<(i32, i32)>,
    tiles: BTreeMap<(i32, i32), (u32, Parts)>,
    /// By slot: the number of the first patch of its tile.
    first: Vec<u32>,
    /// By number of a patch: its region.
    region: Vec<u32>,
    /// The regions a link leads to from each region.
    ways: BTreeMap<u32, Vec<u32>>,
}

impl Regions {
    fn number(&self, slot: u32, patch: usize) -> usize {
        self.first[slot as usize] as usize + patch
    }

    fn region(&self, mesh: &NavMesh, poly: PolyRef) -> Option<u32> {
        let (tile, index) = mesh.poly(poly)?;
        let (slot, parts) = self.tiles.get(&tile.coord)?;
        let patch = *parts.of.get(index)?;
        (patch != NONE).then(|| self.region[self.number(*slot, usize::from(patch))])
    }

    /// The regions that can be walked to from the one of `poly`, itself among them, in
    /// ascending order.
    fn reach(&self, mesh: &NavMesh, poly: PolyRef) -> Vec<u32> {
        let mut reached: Vec<u32> = self.region(mesh, poly).into_iter().collect();
        let mut next = 0;
        while next < reached.len() {
            for &to in self.ways.get(&reached[next]).into_iter().flatten() {
                if !reached.contains(&to) {
                    reached.push(to);
                }
            }
            next += 1;
        }
        reached.sort_unstable();
        reached
    }

    /// All patches, tile by tile.
    pub(crate) fn patches(&self) -> Vec<&Patch> {
        let tiles = self.tiles.values();
        tiles.flat_map(|(_, parts)| &parts.patches).collect()
    }

    /// The patches of the tiles from `first` to `last` that can be walked to from `poly`.
    pub(crate) fn patches_from(
        &self,
        mesh: &NavMesh,
        poly: PolyRef,
        first: (i32, i32),
        last: (i32, i32),
    ) -> Vec<&Patch> {
        let reach = self.reach(mesh, poly);
        let mut found = Vec::new();
        for (&(_, z), (slot, parts)) in self.tiles.range((first.0, i32::MIN)..=(last.0, i32::MAX)) {
            if !(first.1..=last.1).contains(&z) {
                continue;
            }
            for (index, patch) in parts.patches.iter().enumerate() {
                let region = self.region[self.number(*slot, index)];
                if reach.binary_search(&region).is_ok() {
                    found.push(patch);
                }
            }
        }
        found
    }

    fn update(&mut self, mesh: &NavMesh, filter: &Filter) {
        if self
            .known
            .is_none_or(|(_, allowed)| allowed != filter.allowed())
        {
            self.tiles.clear();
            self.stale = mesh.coords.keys().copied().collect();
        }
        self.known = Some((mesh.revision(), filter.allowed()));
        let stale = std::mem::take(&mut self.stale);
        for &coord in &stale {
            match (mesh.coords.get(&coord), mesh.tile(coord)) {
                (Some(&slot), Some(tile)) => {
                    self.tiles
                        .insert(coord, (slot, parts_of(slot, tile, filter)));
                }
                _ => {
                    self.tiles.remove(&coord);
                }
            }
        }
        // Only when all of them know their patches.
        for &coord in &stale {
            if let Some(tile) = mesh.tile(coord) {
                let exits = self.exits_of(mesh, tile);
                if let Some((_, parts)) = self.tiles.get_mut(&coord) {
                    parts.exits = exits;
                }
            }
        }
        self.join(mesh, filter);
    }

    fn exits_of(&self, mesh: &NavMesh, tile: &Tile) -> Vec<(u16, u32, u16)> {
        let mut exits = Vec::new();
        let Some((slot, parts)) = self.tiles.get(&tile.coord) else {
            return exits;
        };
        let mut beside: Option<(u32, &Parts)> = None;
        for (index, &patch) in parts.of.iter().enumerate() {
            if patch == NONE {
                continue;
            }
            for portal in tile.portals(index) {
                let to = portal.to.slot() as u32;
                if to == *slot {
                    continue;
                }
                if beside.is_none_or(|(known, _)| known != to) {
                    beside = mesh
                        .poly(portal.to)
                        .and_then(|(other, _)| self.tiles.get(&other.coord))
                        .map(|(_, parts)| (to, parts));
                }
                let theirs = beside.and_then(|(_, parts)| parts.of.get(portal.to.poly()));
                if let Some(&theirs) = theirs
                    && theirs != NONE
                {
                    exits.push((patch, to, theirs));
                }
            }
        }
        exits.sort_unstable();
        exits.dedup();
        exits
    }

    /// Finds which patches hang together over the borders of tiles and over links.
    fn join(&mut self, mesh: &NavMesh, filter: &Filter) {
        self.first.clear();
        self.first.resize(mesh.slots.len(), 0);
        let mut count = 0;
        for (slot, parts) in self.tiles.values() {
            self.first[*slot as usize] = count;
            count += parts.patches.len() as u32;
        }
        let mut joined: Vec<u32> = (0..count).collect();
        for (slot, parts) in self.tiles.values() {
            for &(patch, to, theirs) in &parts.exits {
                let a = root(&mut joined, self.first[*slot as usize] + u32::from(patch));
                let b = root(&mut joined, self.first[to as usize] + u32::from(theirs));
                joined[a.max(b) as usize] = a.min(b);
            }
        }
        // The lowest number of any patch in it names a region.
        self.region = (0..count).map(|number| root(&mut joined, number)).collect();

        let mut ways: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        // The order of the links does not matter: each list is sorted below.
        for (&from, ends) in &mesh.poly_links {
            for end in ends {
                let Some(state) = mesh.links.get(&end.id) else {
                    continue;
                };
                let far = state.ends[usize::from(end.forward)];
                if !state.enabled || !filter.allows(state.link.area) {
                    continue;
                }
                let to = far.and_then(|far| self.region(mesh, far.0));
                if let (Some(from), Some(to)) = (self.region(mesh, from), to) {
                    ways.entry(from).or_default().push(to);
                }
            }
        }
        for to in ways.values_mut() {
            to.sort_unstable();
            to.dedup();
        }
        self.ways = ways;
    }
}

fn parts_of(slot: u32, tile: &Tile, filter: &Filter) -> Parts {
    let polys = &tile.data.polys;
    let mut joined: Vec<u32> = (0..polys.len() as u32).collect();
    let open = |poly: usize| filter.allows(polys[poly].area);
    for poly in (0..polys.len()).filter(|&poly| open(poly)) {
        for portal in tile.portals(poly) {
            let to = portal.to.poly();
            if portal.to.slot() == slot as usize && open(to) {
                let a = root(&mut joined, poly as u32);
                let b = root(&mut joined, to as u32);
                joined[a.max(b) as usize] = a.min(b);
            }
        }
    }
    let mut parts = Parts::default();
    for poly in 0..polys.len() {
        if !open(poly) {
            parts.of.push(NONE);
            continue;
        }
        let top = root(&mut joined, poly as u32) as usize;
        // The first of them has the lowest number.
        let patch = if top == poly {
            parts.patches.push(Patch {
                slot,
                polys: Vec::new(),
            });
            (parts.patches.len() - 1) as u16
        } else {
            parts.of[top]
        };
        parts.of.push(patch);
        let patch = &mut parts.patches[usize::from(patch)];
        let area = patch.area() + area_of(tile, poly);
        patch.polys.push((poly as u16, area));
    }
    parts
}

#[derive(Default)]
pub(crate) struct Cache(Mutex<Regions>);

impl Cache {
    /// Notes that a tile or what is beside it has changed.
    pub(crate) fn touch(&mut self, coord: (i32, i32)) {
        let regions = self.0.get_mut().unwrap_or_else(PoisonError::into_inner);
        regions.stale.insert(coord);
    }
}

impl NavMesh {
    /// Works out which parts of the surface hang together, unless that is known. The first random
    /// point after a change of the surface waits for this otherwise. For all of a large one that
    /// takes some milliseconds, and after a change much less.
    pub fn connect(&self, filter: &Filter) {
        drop(self.regions(filter));
    }

    pub(crate) fn regions(&self, filter: &Filter) -> MutexGuard<'_, Regions> {
        let regions = self.regions.0.lock();
        let mut regions = regions.unwrap_or_else(PoisonError::into_inner);
        if regions.known != Some((self.revision(), filter.allowed())) {
            regions.update(self, filter);
        }
        regions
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
