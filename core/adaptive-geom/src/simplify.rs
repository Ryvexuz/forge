//! Owned runtime LOD simplification by quadric error metrics.
//!
//! Garland and Heckbert, "Surface Simplification Using Quadric Error Metrics" (1997), with
//! attribute quadrics in the spirit of Hoppe, "New Quadric Metric for Simplifying Meshes with
//! Appearance Attributes" (1999). Collapses keep original vertices: an edge endpoint stays, so
//! UV seams, locked borders and held vertices remain where they were.
//!
//! `meshopt` stays the runtime default and the differential oracle. This module is the in-house
//! replacement under proof.

use crate::quant::{FxHashMap, cross3, dot3, len3, sub3};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

const BORDER_WEIGHT: f64 = 0.5;
const ATTR_SEAM: f32 = 1.0e-4;

/// What a simplification pass produced.
#[derive(Clone, Debug, PartialEq)]
pub struct OwnedSimplifyOutput {
    /// Remaining triangles, indexing the original vertex arrays.
    pub indices: Vec<[u32; 3]>,
    /// How far the result may stray. Relative to the mesh extent unless [`OwnedSimplifyOptions::error_absolute`].
    pub error: f32,
}

/// Controls for [`simplify_owned`].
#[derive(Clone, Copy, Debug)]
pub struct OwnedSimplifyOptions {
    /// Stop once this many triangles remain, if the error budget still allows it.
    pub target_tris: usize,
    /// Collapse budget. Relative to the longest AABB side unless `error_absolute`.
    pub target_error: f32,
    /// Keep every open geometric border vertex.
    pub lock_border: bool,
    /// Drop disconnected parts whose extent is below the error budget.
    pub prune: bool,
    /// Treat `target_error` as a world-space distance.
    pub error_absolute: bool,
}

impl Default for OwnedSimplifyOptions {
    fn default() -> Self {
        Self {
            target_tris: 0,
            target_error: 1.0e-2,
            lock_border: false,
            prune: false,
            error_absolute: false,
        }
    }
}

/// Optional per-vertex attributes and locks.
#[derive(Clone, Copy, Debug, Default)]
pub struct OwnedAttributes<'a> {
    /// Packed attributes, `stride` floats per vertex. Empty if unused.
    pub values: &'a [f32],
    pub stride: usize,
    /// Weight of each attribute channel. Length must equal `stride` when attributes are present.
    pub weights: &'a [f32],
    /// Vertices that must stay. Empty if none.
    pub locked: &'a [bool],
}

/// Position-only Garland-Heckbert simplification.
#[must_use]
pub fn simplify_owned(
    positions: &[[f32; 3]],
    indices: &[[u32; 3]],
    options: OwnedSimplifyOptions,
) -> OwnedSimplifyOutput {
    simplify_owned_with_attributes(positions, indices, OwnedAttributes::default(), options)
}

/// Simplification that also keeps attributes, seams and locked vertices.
#[must_use]
pub fn simplify_owned_with_attributes(
    positions: &[[f32; 3]],
    indices: &[[u32; 3]],
    attributes: OwnedAttributes<'_>,
    options: OwnedSimplifyOptions,
) -> OwnedSimplifyOutput {
    if indices.is_empty() || positions.is_empty() {
        return OwnedSimplifyOutput {
            indices: Vec::new(),
            error: 0.0,
        };
    }
    Engine::new(positions, indices, attributes, options).run()
}

#[derive(Clone, Copy, Default)]
struct Quadric {
    /// Symmetric 4x4: xx, xy, xz, xw, yy, yz, yw, zz, zw, ww.
    a: [f64; 10],
}

impl Quadric {
    fn add_plane(&mut self, n: [f64; 3], d: f64, weight: f64) {
        let nx = n[0] * weight;
        let ny = n[1] * weight;
        let nz = n[2] * weight;
        let nd = d * weight;
        self.a[0] += nx * n[0];
        self.a[1] += nx * n[1];
        self.a[2] += nx * n[2];
        self.a[3] += nx * d;
        self.a[4] += ny * n[1];
        self.a[5] += ny * n[2];
        self.a[6] += ny * d;
        self.a[7] += nz * n[2];
        self.a[8] += nz * d;
        self.a[9] += nd * d;
    }

    fn add(&mut self, other: Self) {
        for i in 0..10 {
            self.a[i] += other.a[i];
        }
    }

    fn evaluate(&self, p: [f32; 3]) -> f64 {
        let x = f64::from(p[0]);
        let y = f64::from(p[1]);
        let z = f64::from(p[2]);
        let q = &self.a;
        let e = q[0] * x * x
            + 2.0 * q[1] * x * y
            + 2.0 * q[2] * x * z
            + 2.0 * q[3] * x
            + q[4] * y * y
            + 2.0 * q[5] * y * z
            + 2.0 * q[6] * y
            + q[7] * z * z
            + 2.0 * q[8] * z
            + q[9];
        e.max(0.0)
    }
}

#[derive(Clone, Copy)]
struct Candidate {
    cost: f32,
    from: u32,
    to: u32,
    gen_from: u32,
    gen_to: u32,
}

impl PartialEq for Candidate {
    fn eq(&self, other: &Self) -> bool {
        self.cost == other.cost && self.from == other.from && self.to == other.to
    }
}
impl Eq for Candidate {}
impl PartialOrd for Candidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Candidate {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .cost
            .total_cmp(&self.cost)
            .then(self.from.cmp(&other.from))
            .then(self.to.cmp(&other.to))
    }
}

struct Engine<'a> {
    positions: &'a [[f32; 3]],
    attributes: OwnedAttributes<'a>,
    options: OwnedSimplifyOptions,
    extent: f32,
    error_limit: f32,
    tris: Vec<[u32; 3]>,
    /// First usable input triangle, returned if every face collapses.
    first_valid_tri: Option<[u32; 3]>,
    live_tri: Vec<bool>,
    live_count: usize,
    place_of: Vec<u32>,
    place_pos: Vec<[f32; 3]>,
    copies: Vec<Vec<u32>>,
    live_place: Vec<bool>,
    locked_place: Vec<bool>,
    border_place: Vec<bool>,
    seam_place: Vec<bool>,
    quadrics: Vec<Quadric>,
    place_tris: Vec<Vec<u32>>,
    generation: Vec<u32>,
    remap: Vec<u32>,
    max_error: f32,
}

impl<'a> Engine<'a> {
    fn new(
        positions: &'a [[f32; 3]],
        indices: &[[u32; 3]],
        attributes: OwnedAttributes<'a>,
        options: OwnedSimplifyOptions,
    ) -> Self {
        let mut tris = Vec::with_capacity(indices.len());
        for &t in indices {
            if t[0] == t[1] || t[1] == t[2] || t[2] == t[0] {
                continue;
            }
            if t.iter().any(|&i| (i as usize) >= positions.len()) {
                continue;
            }
            let p = t.map(|i| positions[i as usize]);
            if !finite3(p[0]) || !finite3(p[1]) || !finite3(p[2]) {
                continue;
            }
            if triangle_area2(p) <= 1.0e-20 {
                continue;
            }
            tris.push(t);
        }
        let live_count = tris.len();
        let live_tri = vec![true; live_count];
        let (place_of, place_pos, copies) = weld(positions);
        let places = place_pos.len();
        let mut engine = Self {
            positions,
            attributes,
            options,
            extent: aabb_extent(positions).max(1.0e-12),
            error_limit: 0.0,
            first_valid_tri: tris.first().copied(),
            tris,
            live_tri,
            live_count,
            place_of,
            place_pos,
            copies,
            live_place: vec![true; places],
            locked_place: vec![false; places],
            border_place: vec![false; places],
            seam_place: vec![false; places],
            quadrics: vec![Quadric::default(); places],
            place_tris: vec![Vec::new(); places],
            generation: vec![0; places],
            remap: (0..positions.len() as u32).collect(),
            max_error: 0.0,
        };
        engine.error_limit = if options.error_absolute {
            options.target_error.max(0.0)
        } else {
            options.target_error.max(0.0) * engine.extent
        };
        engine.mark_locks();
        engine.rebuild_adjacency();
        engine.accumulate_quadrics();
        engine.mark_borders_and_seams();
        engine
    }

    fn run(mut self) -> OwnedSimplifyOutput {
        if self.live_count == 0 {
            return OwnedSimplifyOutput {
                indices: Vec::new(),
                error: 0.0,
            };
        }
        let target = self.options.target_tris;
        let mut heap = self.build_heap();
        let mut stale = 0usize;
        while self.live_count > target {
            if heap.len() > self.live_count.saturating_mul(8).max(64) && stale > heap.len() / 2 {
                heap = self.build_heap();
                stale = 0;
            }
            let Some(cand) = heap.pop() else {
                break;
            };
            if !self.candidate_fresh(&cand) {
                stale += 1;
                continue;
            }
            if cand.cost > self.error_limit && target == 0 {
                break;
            }
            if cand.cost > self.error_limit && self.live_count <= target {
                break;
            }
            // Honour the error budget even when a triangle target is set: meshopt does the same.
            if cand.cost > self.error_limit {
                break;
            }
            if !self.try_collapse(cand.from, cand.to, cand.cost) {
                stale += 1;
                continue;
            }
            self.max_error = self.max_error.max(cand.cost);
            self.push_neighbors(&mut heap, cand.to);
        }
        if self.options.prune {
            self.prune_small();
        }
        let mut out = Vec::with_capacity(self.live_count);
        for (i, tri) in self.tris.iter().enumerate() {
            if !self.live_tri[i] {
                continue;
            }
            let mapped = tri.map(|v| self.resolve(v));
            if mapped[0] == mapped[1] || mapped[1] == mapped[2] || mapped[2] == mapped[0] {
                continue;
            }
            out.push(mapped);
        }
        if out.is_empty()
            && let Some(tri) = self.first_valid_tri
        {
            out.push(tri);
        }
        let error = if self.options.error_absolute {
            self.max_error
        } else {
            self.max_error / self.extent
        };
        OwnedSimplifyOutput {
            indices: out,
            error,
        }
    }

    fn mark_locks(&mut self) {
        if self.attributes.locked.len() == self.positions.len() {
            for (v, &locked) in self.attributes.locked.iter().enumerate() {
                if locked {
                    self.locked_place[self.place_of[v] as usize] = true;
                }
            }
        }
    }

    fn rebuild_adjacency(&mut self) {
        for list in &mut self.place_tris {
            list.clear();
        }
        for (ti, tri) in self.tris.iter().enumerate() {
            if !self.live_tri[ti] {
                continue;
            }
            for &v in tri {
                let p = self.place_of[self.resolve(v) as usize];
                self.place_tris[p as usize].push(ti as u32);
            }
        }
        for list in &mut self.place_tris {
            list.sort_unstable();
            list.dedup();
        }
    }

    fn accumulate_quadrics(&mut self) {
        for (ti, tri) in self.tris.iter().enumerate() {
            if !self.live_tri[ti] {
                continue;
            }
            let p = tri.map(|v| self.positions[self.resolve(v) as usize]);
            let n = cross3(sub3(p[1], p[0]), sub3(p[2], p[0]));
            let area = len3(n);
            if area <= 1.0e-20 {
                continue;
            }
            let nn = [
                f64::from(n[0] / area),
                f64::from(n[1] / area),
                f64::from(n[2] / area),
            ];
            let d = -(nn[0] * f64::from(p[0][0])
                + nn[1] * f64::from(p[0][1])
                + nn[2] * f64::from(p[0][2]));
            let weight = f64::from(area);
            for &v in tri {
                let place = self.place_of[self.resolve(v) as usize] as usize;
                self.quadrics[place].add_plane(nn, d, weight);
            }
        }
    }

    fn mark_borders_and_seams(&mut self) {
        let mut edge_use: FxHashMap<(u32, u32), u32> =
            FxHashMap::with_capacity_and_hasher(self.live_count * 2, Default::default());
        for (ti, tri) in self.tris.iter().enumerate() {
            if !self.live_tri[ti] {
                continue;
            }
            let places = tri.map(|v| self.place_of[self.resolve(v) as usize]);
            for k in 0..3 {
                let a = places[k];
                let b = places[(k + 1) % 3];
                if a == b {
                    continue;
                }
                let key = if a < b { (a, b) } else { (b, a) };
                *edge_use.entry(key).or_insert(0) += 1;
            }
        }
        let mut edges: Vec<_> = edge_use.into_iter().collect();
        edges.sort_unstable_by_key(|(k, _)| *k);
        for ((a, b), count) in edges {
            if count != 1 {
                continue;
            }
            self.border_place[a as usize] = true;
            self.border_place[b as usize] = true;
            self.add_border_constraint(a, b);
        }
        if self.options.lock_border {
            for (i, &border) in self.border_place.iter().enumerate() {
                if border {
                    self.locked_place[i] = true;
                }
            }
        }
        if self.attr_stride() > 0 {
            for (place, copies) in self.copies.iter().enumerate() {
                if copies.len() < 2 {
                    continue;
                }
                let first = copies[0] as usize;
                for &other in &copies[1..] {
                    if attr_delta(self.attributes, first, other as usize) > ATTR_SEAM {
                        self.seam_place[place] = true;
                        break;
                    }
                }
            }
        }
    }

    fn add_border_constraint(&mut self, a: u32, b: u32) {
        let pa = self.place_pos[a as usize];
        let pb = self.place_pos[b as usize];
        let edge = sub3(pb, pa);
        // Use any live triangle on this edge to get a stable perpendicular.
        let mut normal = [0.0_f32, 1.0, 0.0];
        for &ti in &self.place_tris[a as usize] {
            if !self.live_tri[ti as usize] {
                continue;
            }
            let tri = self.tris[ti as usize].map(|v| self.place_of[self.resolve(v) as usize]);
            if tri.contains(&b) {
                let p = self.tris[ti as usize].map(|v| self.positions[self.resolve(v) as usize]);
                normal = cross3(sub3(p[1], p[0]), sub3(p[2], p[0]));
                break;
            }
        }
        let perp = cross3(edge, normal);
        let len = len3(perp);
        if len <= 1.0e-20 {
            return;
        }
        let n = [
            f64::from(perp[0] / len),
            f64::from(perp[1] / len),
            f64::from(perp[2] / len),
        ];
        let d = -(n[0] * f64::from(pa[0]) + n[1] * f64::from(pa[1]) + n[2] * f64::from(pa[2]));
        let weight = BORDER_WEIGHT * f64::from(len3(edge).max(1.0e-8));
        self.quadrics[a as usize].add_plane(n, d, weight);
        self.quadrics[b as usize].add_plane(n, d, weight);
    }

    fn build_heap(&self) -> BinaryHeap<Candidate> {
        let mut heap = BinaryHeap::new();
        let mut seen: FxHashMap<(u32, u32), ()> =
            FxHashMap::with_capacity_and_hasher(self.live_count * 2, Default::default());
        for (ti, tri) in self.tris.iter().enumerate() {
            if !self.live_tri[ti] {
                continue;
            }
            let places = tri.map(|v| self.place_of[self.resolve(v) as usize]);
            for k in 0..3 {
                let a = places[k];
                let b = places[(k + 1) % 3];
                if a == b {
                    continue;
                }
                let key = if a < b { (a, b) } else { (b, a) };
                if seen.insert(key, ()).is_some() {
                    continue;
                }
                self.push_edge(&mut heap, a, b);
            }
        }
        heap
    }

    fn push_neighbors(&self, heap: &mut BinaryHeap<Candidate>, place: u32) {
        let mut neighbors = Vec::new();
        for &ti in &self.place_tris[place as usize] {
            if !self.live_tri[ti as usize] {
                continue;
            }
            for &v in &self.tris[ti as usize] {
                let p = self.place_of[self.resolve(v) as usize];
                if p != place {
                    neighbors.push(p);
                }
            }
        }
        neighbors.sort_unstable();
        neighbors.dedup();
        for n in neighbors {
            self.push_edge(heap, place, n);
            // Neighbour edges also change cost after the quadric update.
            for &ti in &self.place_tris[n as usize] {
                if !self.live_tri[ti as usize] {
                    continue;
                }
                for &v in &self.tris[ti as usize] {
                    let p = self.place_of[self.resolve(v) as usize];
                    if p != n && p != place {
                        self.push_edge(heap, n, p);
                    }
                }
            }
        }
    }

    fn push_edge(&self, heap: &mut BinaryHeap<Candidate>, a: u32, b: u32) {
        if let Some(c) = self.candidate(a, b) {
            heap.push(c);
        }
        if let Some(c) = self.candidate(b, a) {
            heap.push(c);
        }
    }

    fn candidate(&self, from: u32, to: u32) -> Option<Candidate> {
        if from == to || !self.live_place[from as usize] || !self.live_place[to as usize] {
            return None;
        }
        if self.locked_place[from as usize] {
            return None;
        }
        if self.border_place[from as usize] && !self.border_place[to as usize] {
            return None;
        }
        if self.seam_place[from as usize] && !self.seam_place[to as usize] {
            return None;
        }
        let mut q = self.quadrics[from as usize];
        q.add(self.quadrics[to as usize]);
        let geometric = q.evaluate(self.place_pos[to as usize]).sqrt() as f32;
        let attr = self.attribute_cost(from, to);
        let cost = geometric + attr;
        if !cost.is_finite() {
            return None;
        }
        Some(Candidate {
            cost,
            from,
            to,
            gen_from: self.generation[from as usize],
            gen_to: self.generation[to as usize],
        })
    }

    fn candidate_fresh(&self, cand: &Candidate) -> bool {
        self.live_place[cand.from as usize]
            && self.live_place[cand.to as usize]
            && self.generation[cand.from as usize] == cand.gen_from
            && self.generation[cand.to as usize] == cand.gen_to
    }

    fn try_collapse(&mut self, from: u32, to: u32, cost: f32) -> bool {
        if cost > self.error_limit {
            return false;
        }
        let Some(mapping) = self.match_copies(from, to) else {
            return false;
        };
        if !self.collapse_is_safe(from, to, &mapping) {
            return false;
        }
        // Work out the new faces first, so that a refused collapse leaves nothing changed.
        let rewritten: Vec<(usize, [u32; 3])> = self.place_tris[from as usize]
            .iter()
            .map(|&ti| ti as usize)
            .filter(|&ti| self.live_tri[ti])
            .map(|ti| {
                let mapped = self.tris[ti].map(|v| self.mapped_vertex(v, &mapping));
                (ti, mapped)
            })
            .collect();
        let killed = rewritten.iter().filter(|(_, t)| degenerate(*t)).count();
        if killed == 0 {
            return false;
        }
        for &(src, dst) in &mapping {
            let src = self.resolve_mut(src);
            let dst = self.resolve_mut(dst);
            self.remap[src as usize] = dst;
        }
        for (ti, mapped) in rewritten {
            if degenerate(mapped) {
                self.live_tri[ti] = false;
            } else {
                self.tris[ti] = mapped;
            }
        }
        self.live_count -= killed;
        self.live_place[from as usize] = false;
        let mut q = self.quadrics[from as usize];
        q.add(self.quadrics[to as usize]);
        self.quadrics[to as usize] = q;
        self.locked_place[to as usize] |= self.locked_place[from as usize];
        self.border_place[to as usize] |= self.border_place[from as usize];
        self.seam_place[to as usize] |= self.seam_place[from as usize];
        self.generation[from as usize] = self.generation[from as usize].wrapping_add(1);
        self.generation[to as usize] = self.generation[to as usize].wrapping_add(1);
        // Move surviving triangles onto `to`.
        let mut moved = self.place_tris[from as usize].clone();
        moved.extend_from_slice(&self.place_tris[to as usize]);
        moved.retain(|&ti| self.live_tri[ti as usize]);
        moved.sort_unstable();
        moved.dedup();
        for &ti in &moved {
            for &v in &self.tris[ti as usize] {
                let p = self.place_of[self.resolve(v) as usize];
                if p != from && p != to {
                    self.generation[p as usize] = self.generation[p as usize].wrapping_add(1);
                }
            }
        }
        self.place_tris[to as usize] = moved;
        self.place_tris[from as usize].clear();
        let mut moved_copies = std::mem::take(&mut self.copies[from as usize]);
        self.copies[to as usize].append(&mut moved_copies);
        self.copies[to as usize].sort_unstable();
        self.copies[to as usize].dedup();
        true
    }

    fn match_copies(&self, from: u32, to: u32) -> Option<Vec<(u32, u32)>> {
        let src = &self.copies[from as usize];
        let dst = &self.copies[to as usize];
        if src.is_empty() || dst.is_empty() {
            return None;
        }
        let mut mapping = Vec::with_capacity(src.len());
        for &s in src {
            let s_live = self.resolve(s);
            if self.place_of[s_live as usize] != from && s_live != s {
                // Copy already remapped away.
            }
            let mut best = dst[0];
            let mut best_d = f32::INFINITY;
            for &d in dst {
                let d_live = self.resolve(d);
                let dist = if self.attr_stride() == 0 {
                    0.0
                } else {
                    attr_delta(self.attributes, s_live as usize, d_live as usize)
                };
                if dist < best_d || (dist == best_d && d_live < best) {
                    best_d = dist;
                    best = d_live;
                }
            }
            mapping.push((s_live, best));
        }
        mapping.sort_unstable();
        mapping.dedup();
        Some(mapping)
    }

    fn mapped_vertex(&self, v: u32, mapping: &[(u32, u32)]) -> u32 {
        let live = self.resolve(v);
        mapping
            .iter()
            .find(|(s, _)| *s == live)
            .map_or(live, |(_, d)| *d)
    }

    fn face_places(&self, ti: u32) -> [u32; 3] {
        self.tris[ti as usize].map(|v| self.place_of[self.resolve(v) as usize])
    }

    /// Whether every locked place that loses a face to this collapse still has one.
    fn locked_places_stay_used(&self, from: u32, to: u32) -> bool {
        let dies = |places: [u32; 3]| places.contains(&from) && places.contains(&to);
        let stays = |ti: &u32| self.live_tri[*ti as usize] && !dies(self.face_places(*ti));
        for &ti in &self.place_tris[from as usize] {
            if !self.live_tri[ti as usize] || !dies(self.face_places(ti)) {
                continue;
            }
            for p in self.face_places(ti) {
                if p == from || !self.locked_place[p as usize] {
                    continue;
                }
                // Faces of `from` that survive move onto `to`.
                let kept = self.place_tris[p as usize].iter().any(stays)
                    || (p == to && self.place_tris[from as usize].iter().any(stays));
                if !kept {
                    return false;
                }
            }
        }
        true
    }

    fn collapse_is_safe(&self, from: u32, to: u32, mapping: &[(u32, u32)]) -> bool {
        if !self.locked_places_stay_used(from, to) {
            return false;
        }
        // Faces already at `to` that the collapse leaves alone. No rewritten face may land on one.
        let mut seen_new: Vec<[u32; 3]> = self.place_tris[to as usize]
            .iter()
            .filter(|&&ti| self.live_tri[ti as usize])
            .map(|&ti| self.face_places(ti))
            .filter(|places| !places.contains(&from))
            .map(|mut places| {
                places.sort_unstable();
                places
            })
            .collect();
        for &ti in &self.place_tris[from as usize] {
            if !self.live_tri[ti as usize] {
                continue;
            }
            let old = self.tris[ti as usize].map(|v| self.resolve(v));
            let new = old.map(|v| self.mapped_vertex(v, mapping));
            if degenerate(new) {
                continue;
            }
            let p_old = old.map(|v| self.positions[v as usize]);
            let p_new = new.map(|v| self.positions[v as usize]);
            if triangle_area2(p_new) <= 1.0e-20 {
                return false;
            }
            let n_old = cross3(sub3(p_old[1], p_old[0]), sub3(p_old[2], p_old[0]));
            let n_new = cross3(sub3(p_new[1], p_new[0]), sub3(p_new[2], p_new[0]));
            if dot3(n_old, n_new) <= 0.0 {
                // Open cards and foliage often invert when a thin triangle folds onto
                // its neighbour. Keep the strict test on closed interior faces.
                let open = old.iter().any(|&v| {
                    self.border_place[self.place_of[v as usize] as usize]
                        || self.border_place[self.place_of[self.resolve(v) as usize] as usize]
                });
                if !open {
                    return false;
                }
            }
            // Duplicate face check, against untouched faces and rewritten ones.
            let mut key = new.map(|v| self.place_of[v as usize]);
            key.sort_unstable();
            if seen_new.contains(&key) {
                return false;
            }
            seen_new.push(key);
        }
        // Link condition: common neighbouring places must be the opposite corners of shared faces.
        let mut from_n = self.neighbor_places(from);
        let mut to_n = self.neighbor_places(to);
        from_n.retain(|p| *p != to);
        to_n.retain(|p| *p != from);
        let mut common: Vec<u32> = from_n
            .iter()
            .copied()
            .filter(|p| to_n.contains(p))
            .collect();
        common.sort_unstable();
        common.dedup();
        let mut opposite = Vec::new();
        for &ti in &self.place_tris[from as usize] {
            if !self.live_tri[ti as usize] {
                continue;
            }
            let places = self.tris[ti as usize].map(|v| self.place_of[self.resolve(v) as usize]);
            if places.contains(&to) {
                for p in places {
                    if p != from && p != to {
                        opposite.push(p);
                    }
                }
            }
        }
        opposite.sort_unstable();
        opposite.dedup();
        if opposite.is_empty() {
            return false;
        }
        common == opposite
    }

    fn neighbor_places(&self, place: u32) -> Vec<u32> {
        let mut out = Vec::new();
        for &ti in &self.place_tris[place as usize] {
            if !self.live_tri[ti as usize] {
                continue;
            }
            for &v in &self.tris[ti as usize] {
                let p = self.place_of[self.resolve(v) as usize];
                if p != place {
                    out.push(p);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    fn prune_small(&mut self) {
        let limit = self.error_limit.max(self.extent * 1.0e-4);
        let mut parent: Vec<u32> = (0..self.place_pos.len() as u32).collect();
        fn find(parent: &mut [u32], mut x: u32) -> u32 {
            while parent[x as usize] != x {
                parent[x as usize] = parent[parent[x as usize] as usize];
                x = parent[x as usize];
            }
            x
        }
        for (ti, tri) in self.tris.iter().enumerate() {
            if !self.live_tri[ti] {
                continue;
            }
            let p = tri.map(|v| self.place_of[self.resolve(v) as usize]);
            let a = find(&mut parent, p[0]);
            let b = find(&mut parent, p[1]);
            let c = find(&mut parent, p[2]);
            parent[b as usize] = a;
            parent[c as usize] = a;
        }
        let mut extent_of: FxHashMap<u32, ([f32; 3], [f32; 3])> =
            FxHashMap::with_capacity_and_hasher(32, Default::default());
        let mut locked_roots = Vec::new();
        for (ti, tri) in self.tris.iter().enumerate() {
            if !self.live_tri[ti] {
                continue;
            }
            let root = find(&mut parent, self.place_of[self.resolve(tri[0]) as usize]);
            if tri
                .iter()
                .any(|&v| self.locked_place[self.place_of[self.resolve(v) as usize] as usize])
            {
                locked_roots.push(root);
            }
            let entry = extent_of
                .entry(root)
                .or_insert(([f32::MAX; 3], [f32::MIN; 3]));
            for &v in tri {
                let p = self.positions[self.resolve(v) as usize];
                for k in 0..3 {
                    entry.0[k] = entry.0[k].min(p[k]);
                    entry.1[k] = entry.1[k].max(p[k]);
                }
            }
        }
        let mut drop_root = Vec::new();
        let mut roots: Vec<_> = extent_of.iter().map(|(&r, _)| r).collect();
        roots.sort_unstable();
        if roots.len() <= 1 {
            return;
        }
        for root in roots {
            let (lo, hi) = extent_of[&root];
            let ext = (0..3).map(|k| hi[k] - lo[k]).fold(0.0, f32::max);
            // Locked vertices are shared with other surfaces; dropping them opens gaps.
            if ext < limit && !locked_roots.contains(&root) {
                drop_root.push(root);
            }
        }
        if drop_root.is_empty() || drop_root.len() == extent_of.len() {
            return;
        }
        for (ti, tri) in self.tris.iter().enumerate() {
            if !self.live_tri[ti] {
                continue;
            }
            let root = find(&mut parent, self.place_of[self.resolve(tri[0]) as usize]);
            if drop_root.contains(&root) {
                self.live_tri[ti] = false;
                self.live_count -= 1;
            }
        }
    }

    fn attribute_cost(&self, from: u32, to: u32) -> f32 {
        let stride = self.attr_stride();
        if stride == 0 {
            return 0.0;
        }
        let Some(mapping) = self.match_copies(from, to) else {
            return f32::INFINITY;
        };
        let mut worst = 0.0_f32;
        for (src, dst) in mapping {
            let mut sum = 0.0_f32;
            let base_s = src as usize * stride;
            let base_d = dst as usize * stride;
            for k in 0..stride {
                let w = self.attributes.weights.get(k).copied().unwrap_or(1.0);
                let d = self.attributes.values[base_s + k] - self.attributes.values[base_d + k];
                sum += (w * d) * (w * d);
            }
            worst = worst.max(sum.sqrt());
        }
        // Surviving vertices keep their attributes, so endpoint deltas are a crease/paint
        // hint rather than a world-space displacement. Scale by the collapsed edge so a
        // dense UV grid can still coarsen, while a seam mismatch stays expensive.
        let edge = len3(sub3(
            self.place_pos[from as usize],
            self.place_pos[to as usize],
        ));
        (worst * edge * 0.25).min(edge)
    }

    fn attr_stride(&self) -> usize {
        if self.attributes.stride == 0
            || self.attributes.values.len() != self.positions.len() * self.attributes.stride
        {
            0
        } else {
            self.attributes.stride
        }
    }

    fn resolve(&self, mut v: u32) -> u32 {
        let mut guard = 0;
        while self.remap[v as usize] != v {
            v = self.remap[v as usize];
            guard += 1;
            if guard > self.remap.len() {
                break;
            }
        }
        v
    }

    fn resolve_mut(&mut self, v: u32) -> u32 {
        let root = self.resolve(v);
        let mut cur = v;
        while self.remap[cur as usize] != root {
            let next = self.remap[cur as usize];
            self.remap[cur as usize] = root;
            cur = next;
        }
        root
    }
}

fn weld(positions: &[[f32; 3]]) -> (Vec<u32>, Vec<[f32; 3]>, Vec<Vec<u32>>) {
    let mut map: FxHashMap<[u32; 3], u32> =
        FxHashMap::with_capacity_and_hasher(positions.len(), Default::default());
    let mut place_of = vec![0; positions.len()];
    let mut place_pos = Vec::new();
    let mut copies: Vec<Vec<u32>> = Vec::new();
    for (i, p) in positions.iter().enumerate() {
        let key = [
            (p[0] + 0.0).to_bits(),
            (p[1] + 0.0).to_bits(),
            (p[2] + 0.0).to_bits(),
        ];
        let place = if let Some(&existing) = map.get(&key) {
            existing
        } else {
            let id = place_pos.len() as u32;
            map.insert(key, id);
            place_pos.push(*p);
            copies.push(Vec::new());
            id
        };
        place_of[i] = place;
        copies[place as usize].push(i as u32);
    }
    (place_of, place_pos, copies)
}

fn attr_delta(attributes: OwnedAttributes<'_>, a: usize, b: usize) -> f32 {
    if attributes.stride == 0 {
        return 0.0;
    }
    let mut sum = 0.0_f32;
    let ba = a * attributes.stride;
    let bb = b * attributes.stride;
    if ba + attributes.stride > attributes.values.len()
        || bb + attributes.stride > attributes.values.len()
    {
        return 0.0;
    }
    for k in 0..attributes.stride {
        let d = attributes.values[ba + k] - attributes.values[bb + k];
        sum += d * d;
    }
    sum.sqrt()
}

fn degenerate(t: [u32; 3]) -> bool {
    t[0] == t[1] || t[1] == t[2] || t[2] == t[0]
}

fn triangle_area2(p: [[f32; 3]; 3]) -> f32 {
    len3(cross3(sub3(p[1], p[0]), sub3(p[2], p[0])))
}

fn finite3(p: [f32; 3]) -> bool {
    p[0].is_finite() && p[1].is_finite() && p[2].is_finite()
}

fn aabb_extent(positions: &[[f32; 3]]) -> f32 {
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in positions {
        if !finite3(*p) {
            continue;
        }
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    (0..3).map(|k| hi[k] - lo[k]).fold(0.0, f32::max)
}

/// Sampled two-sided distance from `src` vertices to `dst` triangles, and back.
#[must_use]
pub fn sampled_hausdorff(positions: &[[f32; 3]], src: &[[u32; 3]], dst: &[[u32; 3]]) -> f32 {
    let a = max_vertex_distance(positions, src, dst);
    let b = max_vertex_distance(positions, dst, src);
    a.max(b)
}

fn max_vertex_distance(positions: &[[f32; 3]], from: &[[u32; 3]], to: &[[u32; 3]]) -> f32 {
    if from.is_empty() || to.is_empty() {
        return 0.0;
    }
    let mut worst = 0.0_f32;
    let step = (from.len() / 512).max(1);
    for tri in from.iter().step_by(step) {
        for &vi in tri {
            let p = positions[vi as usize];
            let mut best = f32::INFINITY;
            for other in to {
                let d = point_triangle_distance(
                    p,
                    positions[other[0] as usize],
                    positions[other[1] as usize],
                    positions[other[2] as usize],
                );
                if d < best {
                    best = d;
                }
            }
            worst = worst.max(best);
        }
    }
    worst
}

fn point_triangle_distance(p: [f32; 3], a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> f32 {
    let ab = sub3(b, a);
    let ac = sub3(c, a);
    let ap = sub3(p, a);
    let d1 = dot3(ab, ap);
    let d2 = dot3(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return len3(ap);
    }
    let bp = sub3(p, b);
    let d3 = dot3(ab, bp);
    let d4 = dot3(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return len3(bp);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return len3(sub3(
            p,
            [a[0] + ab[0] * v, a[1] + ab[1] * v, a[2] + ab[2] * v],
        ));
    }
    let cp = sub3(p, c);
    let d5 = dot3(ab, cp);
    let d6 = dot3(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return len3(cp);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return len3(sub3(
            p,
            [a[0] + ac[0] * w, a[1] + ac[1] * w, a[2] + ac[2] * w],
        ));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let bc = sub3(c, b);
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return len3(sub3(
            p,
            [b[0] + bc[0] * w, b[1] + bc[1] * w, b[2] + bc[2] * w],
        ));
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    len3(sub3(
        p,
        [
            a[0] + ab[0] * v + ac[0] * w,
            a[1] + ab[1] * v + ac[1] * w,
            a[2] + ab[2] * v + ac[2] * w,
        ],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(n: u32) -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
        let mut positions = Vec::new();
        let mut indices = Vec::new();
        for z in 0..=n {
            for x in 0..=n {
                positions.push([x as f32, 0.0, z as f32]);
            }
        }
        for z in 0..n {
            for x in 0..n {
                let i = z * (n + 1) + x;
                indices.push([i, i + n + 1, i + 1]);
                indices.push([i + 1, i + n + 1, i + n + 2]);
            }
        }
        (positions, indices)
    }

    #[test]
    fn grid_simplifies_and_is_deterministic() {
        let (positions, indices) = grid(8);
        let opts = OwnedSimplifyOptions {
            target_tris: indices.len() / 2,
            target_error: 0.5,
            lock_border: true,
            prune: false,
            error_absolute: false,
        };
        let a = simplify_owned(&positions, &indices, opts);
        let b = simplify_owned(&positions, &indices, opts);
        assert_eq!(a, b);
        assert!(a.indices.len() < indices.len());
        assert!(a.indices.len() <= opts.target_tris + 8);

        let sheet_pos = positions.clone();
        let sheet_idx = indices.clone();
        let coarse = simplify_owned(
            &sheet_pos,
            &sheet_idx,
            OwnedSimplifyOptions {
                target_tris: 0,
                target_error: 0.05,
                lock_border: false,
                prune: false,
                error_absolute: true,
            },
        );
        assert!(
            coarse.indices.len() < sheet_idx.len(),
            "absolute-error simplify kept every triangle"
        );
        // Border of the grid stays.
        let border = |p: [f32; 3]| p[0] == 0.0 || p[2] == 0.0 || p[0] == 8.0 || p[2] == 8.0;
        let used: Vec<_> = a.indices.iter().flatten().copied().collect();
        for (i, p) in positions.iter().enumerate() {
            if border(*p) {
                assert!(used.contains(&(i as u32)), "lost border vertex {i}");
            }
        }
    }

    fn collapse_all(target_error: f32) -> OwnedSimplifyOptions {
        OwnedSimplifyOptions {
            target_tris: 0,
            target_error,
            ..OwnedSimplifyOptions::default()
        }
    }

    #[test]
    fn full_collapse_fallback_is_not_degenerate() {
        let (positions, indices) = grid(1);
        let out = simplify_owned(&positions, &indices, collapse_all(100.0));
        assert!(!out.indices.is_empty());
        for &t in &out.indices {
            assert!(!degenerate(t), "degenerate triangle {t:?}");
        }
    }

    #[test]
    fn closed_shell_does_not_fold_onto_itself() {
        let positions = [
            [1.0, 1.0, 1.0],
            [1.0, -1.0, -1.0],
            [-1.0, 1.0, -1.0],
            [-1.0, -1.0, 1.0],
        ];
        let indices = [[0, 1, 2], [0, 3, 1], [0, 2, 3], [1, 3, 2]];
        let out = simplify_owned(&positions, &indices, collapse_all(100.0));
        let mut faces = out.indices.clone();
        for face in &mut faces {
            face.sort_unstable();
        }
        faces.sort_unstable();
        faces.dedup();
        assert_eq!(
            out.indices.len(),
            4,
            "tetrahedron folded: {:?}",
            out.indices
        );
        assert_eq!(faces.len(), 4, "coincident faces: {:?}", out.indices);
    }

    /// A large triangle, then two small ones far from it. Vertex 3 belongs to the first small one.
    fn islands() -> ([[f32; 3]; 9], [[u32; 3]; 3]) {
        let positions = [
            [0.0, 0.0, 0.0],
            [10.0, 0.0, 0.0],
            [0.0, 10.0, 0.0],
            [20.0, 0.0, 0.0],
            [20.1, 0.0, 0.0],
            [20.0, 0.1, 0.0],
            [30.0, 0.0, 0.0],
            [30.1, 0.0, 0.0],
            [30.0, 0.1, 0.0],
        ];
        (positions, [[0, 1, 2], [3, 4, 5], [6, 7, 8]])
    }

    #[test]
    fn prune_keeps_components_with_locked_vertices() {
        let (positions, indices) = islands();
        let mut locked = [false; 9];
        locked[3] = true;
        let out = simplify_owned_with_attributes(
            &positions,
            &indices,
            OwnedAttributes {
                locked: &locked,
                ..OwnedAttributes::default()
            },
            OwnedSimplifyOptions {
                // No collapses, so that only pruning acts.
                target_tris: indices.len(),
                target_error: 1.0,
                prune: true,
                error_absolute: true,
                ..OwnedSimplifyOptions::default()
            },
        );
        assert_eq!(out.indices, vec![[0, 1, 2], [3, 4, 5]]);
    }

    #[test]
    fn collapses_keep_a_face_on_locked_vertices() {
        let (positions, indices) = islands();
        let mut locked = [false; 9];
        locked[3] = true;
        let out = simplify_owned_with_attributes(
            &positions,
            &indices,
            OwnedAttributes {
                locked: &locked,
                ..OwnedAttributes::default()
            },
            OwnedSimplifyOptions {
                prune: true,
                ..collapse_all(100.0)
            },
        );
        assert!(
            out.indices.iter().flatten().any(|&v| v == 3),
            "locked vertex lost: {:?}",
            out.indices
        );
    }
}
