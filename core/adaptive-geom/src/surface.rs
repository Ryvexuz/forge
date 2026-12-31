//! Triangles with what their vertices have, which [`crate::tree`] and [`crate::simpler`] make simpler.
use crate::quant::FxHashMap;
/// Triangles and what is known of their vertices.
#[derive(Clone, Copy, Debug)]
pub struct Surface<'a> {
    pub indices: &'a [u32],
    pub positions: &'a [[f32; 3]],
    /// Of length one, for every vertex.
    pub normals: &'a [[f32; 3]],
    /// Where each vertex is in pictures, for every vertex.
    pub uvs: &'a [[f32; 2]],
    /// What each vertex is painted with, from nought to one, or none.
    pub colors: &'a [[f32; 4]],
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
            kept.insert([sx.floor() as i64, sy.floor() as i64, sz.floor() as i64], p);
            out.push(p);
        }
    }
    out
}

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

    /// The longest side of the box around it.
    #[must_use]
    pub fn extent(&self) -> f32 {
        let side = |k: usize| {
            let along = self.positions.iter().map(|p| p[k]);
            let (lo, hi) = along.fold((f32::MAX, f32::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)));
            hi - lo
        };
        (0..3).map(side).fold(0.0, f32::max)
    }

    /// How long one unit of the pictures is on the surface.
    #[must_use]
    pub fn length_of_uv(&self) -> f32 {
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
