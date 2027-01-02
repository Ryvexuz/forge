//! Fewer triangles for the same surface, over the vertices that it already has.
use crate::quant::FxHashMap;
use meshopt::{
    SimplifyOptions, VertexDataAdapter, optimize_vertex_cache_in_place,
    simplify_with_attributes_and_locks, typed_to_bytes,
};

/// Triangles and what is known of their vertices.
#[derive(Clone, Copy, Debug)]
pub struct Surface<'a> {
    pub indices: &'a [u32],
    pub positions: &'a [[f32; 3]],
    /// Of length one, for every vertex.
    pub normals: &'a [[f32; 3]],
    /// Where each vertex is in pictures, for every vertex.
    pub uvs: &'a [[f32; 2]],
    /// More that a vertex has and that must not stray either, such as how far a pose moves it. As many
    /// numbers for every vertex, in the units of the positions, or none. At most 16 for each.
    pub more: &'a [f32],
    /// Vertices that stay where they are, or none. Those that other surfaces share, so that no gap
    /// opens between them.
    pub held: &'a [bool],
}

/// The same positions, with those no further from each other than half of `near` in one place. Without that the two
/// sides of a seam that a program has rounded differently move apart, and a gap opens.
#[must_use]
pub fn welded(positions: &[[f32; 3]], near: f32) -> Vec<[f32; 3]> {
    if near <= 0.0 || !near.is_finite() {
        return positions.to_vec();
    }
    let inv_near = 1.0 / near;
    let half_near = 0.5 * near;
    let mut kept: FxHashMap<[i64; 3], [f32; 3]> =
        FxHashMap::with_capacity_and_hasher(positions.len(), Default::default());
    let mut out = Vec::with_capacity(positions.len());
    for &p in positions {
        let sx = p[0] * inv_near;
        let sy = p[1] * inv_near;
        let sz = p[2] * inv_near;
        let low = [
            (sx - 0.5).floor() as i64,
            (sy - 0.5).floor() as i64,
            (sz - 0.5).floor() as i64,
        ];
        let high = [
            (sx + 0.5).floor() as i64,
            (sy + 0.5).floor() as i64,
            (sz + 0.5).floor() as i64,
        ];
        let mut found = None;
        for corner in 0..8 {
            let at = [
                if corner & 1 == 0 { low[0] } else { high[0] },
                if corner & 2 == 0 { low[1] } else { high[1] },
                if corner & 4 == 0 { low[2] } else { high[2] },
            ];
            if let Some(&there) = kept.get(&at)
                && (there[0] - p[0]).abs() <= half_near
                && (there[1] - p[1]).abs() <= half_near
                && (there[2] - p[2]).abs() <= half_near
            {
                found = Some(there);
                break;
            }
        }
        if let Some(there) = found {
            out.push(there);
        } else {
            kept.insert(
                [sx.floor() as i64, sy.floor() as i64, sz.floor() as i64],
                p,
            );
            out.push(p);
        }
    }
    out
}

/// How much it counts when normals turn. The simplifier takes the difference between two for a distance and
/// multiplies it by how long the place is where that happens. So the wrong light on something small counts for
/// little, and on a large plate for much.
const TURN: f32 = 0.5;
/// What else a vertex has is a distance already, and must not be multiplied by the length of the place. That
/// is about as long as this many times what may stray, or as an edge if that is longer.
const PLACE: f32 = 16.0;

/// Twice the area of a triangle.
fn double_area([a, b, c]: [[f32; 3]; 3]) -> f64 {
    let (e, f): ([f32; 3], [f32; 3]) = (
        std::array::from_fn(|k| b[k] - a[k]),
        std::array::from_fn(|k| c[k] - a[k]),
    );
    let across = [
        e[1] * f[2] - e[2] * f[1],
        e[2] * f[0] - e[0] * f[2],
        e[0] * f[1] - e[1] * f[0],
    ];
    f64::from(across.iter().map(|v| v * v).sum::<f32>().sqrt())
}

impl Surface<'_> {
    /// Triangles that are nowhere further than about `error` from these, in the units of the
    /// positions. What is painted on them moves no further than that either, and light falls on
    /// them alike. There may be as many as before.
    ///
    /// # Panics
    /// If an index has no vertex, or the lists of what vertices have differ in length.
    #[must_use]
    pub fn coarser(&self, error: f32) -> Vec<u32> {
        self.check();
        let count = self.positions.len();
        let extent = self.extent();
        if self.indices.len() < 6 || extent <= 0.0 || !extent.is_finite() || error <= 0.0 {
            return self.indices.to_vec();
        }
        let place = self.edge().max(PLACE * error);
        let slid = self.length_of_uv() / place;
        let mut weights = vec![TURN, TURN, TURN, slid, slid];
        weights.resize(5 + self.more(), 1.0 / place);
        let attributes = self.attributes();
        let none;
        let held = if self.held.is_empty() {
            none = vec![false; count];
            &none
        } else {
            self.held
        };
        let adapter = VertexDataAdapter::new(typed_to_bytes(self.positions), 12, 0)
            .expect("positions follow each other");
        let mut out = simplify_with_attributes_and_locks(
            self.indices,
            &adapter,
            &attributes,
            &weights,
            weights.len() * size_of::<f32>(),
            held,
            0,
            error,
            SimplifyOptions::ErrorAbsolute | SimplifyOptions::Permissive | SimplifyOptions::Prune,
            None,
        );
        optimize_vertex_cache_in_place(&mut out, count);
        out
    }

    /// The same job as [`Self::coarser`], using the owned quadric simplifier.
    ///
    /// Runtime LOD still defaults to `meshopt` until the differential harness shows parity.
    ///
    /// # Panics
    /// If an index has no vertex, or the lists of what vertices have differ in length.
    #[must_use]
    pub fn coarser_owned(&self, error: f32) -> Vec<u32> {
        self.check();
        let count = self.positions.len();
        let extent = self.extent();
        if self.indices.len() < 6 || extent <= 0.0 || !extent.is_finite() || error <= 0.0 {
            return self.indices.to_vec();
        }
        let place = self.edge().max(PLACE * error);
        let slid = self.length_of_uv() / place;
        let mut weights = vec![TURN, TURN, TURN, slid, slid];
        weights.resize(5 + self.more(), 1.0 / place);
        let attributes = self.attributes();
        let none;
        let held = if self.held.is_empty() {
            none = vec![false; count];
            &none
        } else {
            self.held
        };
        let tris = self.indices.as_chunks::<3>().0;
        let out = crate::simplify::simplify_owned_with_attributes(
            self.positions,
            tris,
            crate::simplify::OwnedAttributes {
                values: &attributes,
                stride: weights.len(),
                weights: &weights,
                locked: held,
            },
            crate::simplify::OwnedSimplifyOptions {
                target_tris: 0,
                target_error: error,
                lock_border: false,
                prune: true,
                error_absolute: true,
            },
        );
        out.indices.into_iter().flatten().collect()
    }

    /// # Panics
    /// If an index has no vertex, or the lists of what vertices have differ in length.
    pub(crate) fn check(&self) {
        let count = self.positions.len();
        assert!(self.normals.len() == count && self.uvs.len() == count);
        let more = self.more();
        assert!(self.more.len() == more * count && more <= 16);
        assert!(self.held.is_empty() || self.held.len() == count);
        assert!(self.indices.iter().all(|i| (*i as usize) < count));
    }

    /// What part of the surface is left with these triangles, by area. Leaves and needles vanish one by one
    /// although nothing strays far, and a tree that has lost all of them is another thing.
    ///
    /// # Panics
    /// If an index has no vertex.
    #[must_use]
    pub fn left(&self, coarser: &[u32]) -> f32 {
        let area = |indices: &[u32]| {
            let triangles = indices.as_chunks::<3>().0.iter();
            let areas = triangles.map(|t| double_area(t.map(|i| self.positions[i as usize])));
            areas.sum::<f64>()
        };
        let whole = area(self.indices);
        if whole > 0.0 {
            (area(coarser) / whole) as f32
        } else {
            1.0
        }
    }

    /// How many numbers more each vertex has.
    fn more(&self) -> usize {
        self.more.len() / self.positions.len().max(1)
    }

    /// Normals, places in pictures and the rest, for one vertex after the other.
    pub(crate) fn attributes(&self) -> Vec<f32> {
        let more = self.more();
        let mut attributes = Vec::with_capacity(self.positions.len() * (5 + more));
        for (i, ([x, y, z], [u, v])) in self.normals.iter().zip(self.uvs).enumerate() {
            attributes.extend([x, y, z, u, v]);
            attributes.extend(&self.more[i * more..][..more]);
        }
        attributes
    }

    /// How long the edges of its triangles are, more or less.
    pub(crate) fn edge(&self) -> f32 {
        let (area, _) = self.areas();
        (area / (self.indices.len() / 3).max(1) as f64).sqrt() as f32
    }

    /// The longest side of the box around it.
    pub(crate) fn extent(&self) -> f32 {
        let side = |k: usize| {
            let along = self.positions.iter().map(|p| p[k]);
            let (lo, hi) = along.fold((f32::MAX, f32::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)));
            hi - lo
        };
        (0..3).map(side).fold(0.0, f32::max)
    }

    /// How long one unit of the pictures is on the surface.
    pub(crate) fn length_of_uv(&self) -> f32 {
        let (area, painted) = self.areas();
        let length = (area / painted).sqrt();
        if painted > 0.0 && length.is_finite() {
            length as f32
        } else {
            0.0
        }
    }

    /// Twice the area of its triangles, on the surface and in the pictures.
    fn areas(&self) -> (f64, f64) {
        let (mut area, mut painted) = (0.0_f64, 0.0_f64);
        for corners in self.indices.as_chunks::<3>().0 {
            area += double_area(corners.map(|i| self.positions[i as usize]));
            let [a, b, c] = corners.map(|i| self.uvs[i as usize]);
            let turned = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
            painted += f64::from(turned.abs());
        }
        (area, painted)
    }
}
