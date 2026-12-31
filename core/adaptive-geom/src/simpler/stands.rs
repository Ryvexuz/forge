//! What a part of a model is to the whole: how far it stands free, and how thick it is.
use super::nearest::Grid;
use super::wider::thickness;
use super::{CROWD, LEAF, NONE, V3, is_sheet};
use crate::quant::{cross3, dot3, sub3};

/// What is known of a part of a model that hangs together.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Stand {
    /// How far it reaches away from all larger ones, from nought to one. Not known of leaves.
    pub free: Option<f32>,
    /// As [`thickness`], in the units of the model.
    pub thick: f32,
    pub bar: bool,
}

/// What somebody else has found out already of what is made simpler, or nothing.
#[derive(Clone, Copy, Default)]
pub(crate) struct Known<'a> {
    /// The place of each vertex, numbered in the order in which the indices come to them.
    pub places: &'a [u32],
    /// To which part of the whole model each place belongs, and those.
    pub parts: &'a [u32],
    pub stands: &'a [Stand],
}

impl Known<'_> {
    pub(super) fn stand(&self, place: u32) -> Option<Stand> {
        let part = self.parts.get(place as usize)?;
        self.stands.get(*part as usize).copied()
    }
}

/// How far each part that `counts` reaches away from all larger ones, from nought to one. One that lies on another, such as a
/// pane on a wall, leaves less behind when it goes than a trunk or a beam that stands free. Of each part there are its
/// triangles and half of the way across it, and `at` says where the corners of a triangle are, between nought and one.
pub(super) fn free<T: Copy + Sync>(
    parts: &[(&[T], f32)],
    at: impl Fn(T) -> [V3; 3],
    counts: impl Fn(usize) -> bool + Sync,
) -> Vec<f32> {
    let count = parts.len();
    if count < 2 || !(0..count).any(&counts) {
        return vec![1.0; count];
    }
    // The largest first, so that all that are larger than one come before it.
    let mut order: Vec<u32> = (0..count as u32).collect();
    order.sort_unstable_by(|i, j| {
        let [x, y] = [i, j].map(|i| parts[*i as usize].1);
        y.total_cmp(&x).then(j.cmp(i))
    });
    let mut first = vec![0; count];
    let mut triangles: Vec<[V3; 3]> = Vec::with_capacity(parts.iter().map(|p| p.0.len()).sum());
    for i in order {
        first[i as usize] = triangles.len();
        triangles.extend(parts[i as usize].0.iter().map(|t| at(*t)));
    }
    let grid = Grid::new(triangles.iter().copied());
    threads::each(count, |i| {
        if !counts(i) {
            return 1.0;
        }
        let (own, reach) = parts[i];
        // From a few of its corners. As far as half of its size is all that counts.
        let (most, mut far) = (reach * reach, 0.0);
        for t in (0..own.len()).step_by(own.len() / 8 + 1) {
            let [p, ..] = triangles[first[i] + t];
            far = grid.nearest(p, most, far, first[i] as u32).0.max(far);
            if far >= most {
                break;
            }
        }
        (far / most).sqrt()
    })
}

/// Finds the parts of a model, and what each is to it. `places` says for each vertex the first that is in the same place, and
/// what comes back is for each vertex of those the part it belongs to.
pub(crate) fn stands(positions: &[V3], places: &[u32], indices: &[u32]) -> (Vec<u32>, Vec<Stand>) {
    let mut root: Vec<u32> = (0..positions.len() as u32).collect();
    fn find(root: &mut [u32], mut i: u32) -> u32 {
        while root[i as usize] != i {
            root[i as usize] = root[root[i as usize] as usize];
            i = root[i as usize];
        }
        i
    }
    let triangles = indices.as_chunks::<3>().0.iter();
    let triangles: Vec<[u32; 3]> = triangles.map(|t| t.map(|i| places[i as usize])).collect();
    for [a, b, c] in &triangles {
        for other in [b, c] {
            let (x, y) = (find(&mut root, *a), find(&mut root, *other));
            root[x.max(y) as usize] = x.min(y);
        }
    }
    // The root is the first place of each part, so those before any place know theirs already.
    let mut part = vec![NONE; positions.len()];
    let mut starts: Vec<u32> = Vec::new();
    for t in &triangles {
        let first = find(&mut root, t[0]) as usize;
        if part[first] == NONE {
            part[first] = starts.len() as u32;
            starts.push(0);
        }
        for a in t {
            part[*a as usize] = part[first];
        }
        starts[part[first] as usize] += 1;
    }
    let mut begin = 0;
    for start in &mut starts {
        begin += std::mem::replace(start, begin);
    }
    let mut next = starts.clone();
    let mut sorted = vec![[0; 3]; triangles.len()];
    for t in &triangles {
        let next = &mut next[part[t[0] as usize] as usize];
        sorted[*next as usize] = *t;
        *next += 1;
    }
    let ends = starts
        .iter()
        .skip(1)
        .copied()
        .chain([triangles.len() as u32]);
    let ranges: Vec<(u32, u32)> = starts.iter().copied().zip(ends).collect();
    let of = |(first, end): (u32, u32)| &sorted[first as usize..end as usize];
    let (low, over) =
        crate::tree::frame(triangles.iter().flatten().map(|a| positions[*a as usize]));
    let small = over[0];
    // How far across, whether it is as flat as a leaf and has as few triangles, and how thick.
    let known = threads::each(ranges.len(), |i| {
        let own = of(ranges[i]);
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        let (mut faces, mut area) = ([0.0; 3], 0.0);
        for t in own {
            let p = t.map(|a| positions[a as usize]);
            for (k, v) in p.iter().flat_map(|p| p.iter().enumerate()) {
                lo[k] = f32::min(lo[k], *v);
                hi[k] = f32::max(hi[k], *v);
            }
            let across = cross3(sub3(p[1], p[0]), sub3(p[2], p[0]));
            area += 0.5 * dot3(across, across).sqrt();
            // Backs count as fronts.
            let side = 0.5_f32.copysign(dot3(faces, across));
            faces = std::array::from_fn(|k| faces[k] + side * across[k]);
        }
        let across = sub3(hi, lo);
        let reach = 0.5 * dot3(across, across).sqrt();
        let leaf = own.len() <= LEAF && is_sheet(faces, area, reach);
        (reach * small, leaf, thickness(own, positions, area))
    });
    let crowd = known.iter().filter(|(_, leaf, _)| *leaf).count() >= CROWD;
    let place = |a: u32| {
        let p = positions[a as usize];
        std::array::from_fn(|k| (p[k] - low[k]) * small)
    };
    let parts = ranges.iter().zip(&known);
    let parts: Vec<_> = parts
        .map(|(range, (reach, ..))| (of(*range), *reach))
        .collect();
    let counts = |i: usize| !(crowd && known[i].1);
    let free = free(&parts, |t: [u32; 3]| t.map(place), counts);
    let stand = |(i, (_, _, (thick, bar))): (usize, &(f32, bool, (f32, bool)))| Stand {
        free: counts(i).then_some(free[i]),
        thick: *thick,
        bar: *bar,
    };
    (part, known.iter().enumerate().map(stand).collect())
}
