//! Where the flat sides of a model end, so that nodes can wear their edges and put dirt into their
//! corners without a picture for it.
//!
//! Each flat side gets two coordinates that go from -1 to 1 between the ends of the rectangle around it,
//! and the shader finds out how many metres that is from how fast they change. What goes on beyond an
//! end, or goes over into a curve, is no edge: the coordinate only gets as far as 0 there. Four for
//! each end where something rises from the side, as a wall does from a floor, tell corners from edges:
//! 4 for the low end, 8 for the high one.

use std::collections::HashMap;

use scene::gltf::GlbPrimitive;

use super::{Vec3, cross, dot, sub, unit};

/// The cosine of what counts as an edge, 30 degrees.
const SHARP: f32 = 0.866;
/// And of what counts as flat.
const FLAT: f32 = 0.999;
/// Two ends are as good as beside each other if they are this close, as a share of the side.
const NEAR: f32 = 0.02;

/// What is beyond one end.
#[derive(Clone, Copy, Default)]
struct Beyond {
    /// Metres of outline that lie along this end, by what is there: an edge, a corner, and neither.
    along: [f32; 3],
}

impl Beyond {
    fn most(&self) -> usize {
        let [edge, corner, neither] = self.along;
        match () {
            () if edge > corner && edge > neither => 0,
            () if corner > neither => 1,
            () => 2,
        }
    }
}

fn root(of: &mut [u32], mut i: u32) -> u32 {
    while of[i as usize] != i {
        of[i as usize] = of[of[i as usize] as usize];
        i = of[i as usize];
    }
    i
}

/// The lines between corners of triangles, those with the same ends together.
struct Lines {
    /// Both ends, the lower one first, and which line of which triangle it is.
    sorted: Vec<(u64, u32)>,
    /// Where those like each line of each triangle begin.
    first: Vec<u32>,
}

impl Lines {
    fn new(corners: impl ExactSizeIterator<Item = [u32; 3]>) -> Self {
        let mut sorted = Vec::with_capacity(corners.len() * 3);
        for (t, corner) in (0..).zip(corners) {
            for k in 0..3 {
                let [a, b] = [corner[k], corner[(k + 1) % 3]];
                let ends = u64::from(a.min(b)) << 32 | u64::from(a.max(b));
                sorted.push((ends, t * 3 + k as u32));
            }
        }
        sorted.sort_unstable();
        let mut first = vec![0; sorted.len()];
        let mut start = 0;
        for (at, (ends, line)) in sorted.iter().enumerate() {
            if sorted[start].0 != *ends {
                start = at;
            }
            first[*line as usize] = start as u32;
        }
        Self { sorted, first }
    }

    const fn triangle((_, line): (u64, u32)) -> u32 {
        line / 3
    }

    fn all(&self) -> impl Iterator<Item = &[(u64, u32)]> {
        self.sorted.chunk_by(|(a, _), (b, _)| a == b)
    }

    /// Those with the ends of line `k` of triangle `t`, itself too.
    fn at(&self, t: usize, k: usize) -> &[(u64, u32)] {
        let from = &self.sorted[self.first[t * 3 + k] as usize..];
        let count = from.iter().take_while(|line| line.0 == from[0].0).count();
        &from[..count]
    }
}

/// Two numbers for each vertex, or nothing if there is no flat side with an edge.
pub(super) fn sides(of: &GlbPrimitive) -> Option<Vec<[f32; 2]>> {
    let points = &of.positions;
    let corners = of.indices.as_chunks::<3>().0;
    let normals: Vec<Vec3> = (corners.iter())
        .map(|&[a, b, c]| {
            let [a, b, c] = [a, b, c].map(|i| points[i as usize]);
            cross(sub(b, a), sub(c, a))
        })
        .collect();
    let faces: Vec<Vec3> = normals.iter().map(|n| unit(*n, [0.0; 3])).collect();
    // A side is flat if light says so too. Triangles of something round are not.
    let flat = |t: usize| {
        let mut own = corners[t].iter().map(|&i| of.normals.get(i as usize));
        own.all(|n| n.is_none_or(|n| dot(*n, faces[t]) > FLAT))
    };
    let flat: Vec<bool> = (0..corners.len()).map(flat).collect();
    if !flat.contains(&true) {
        return None;
    }

    // Vertices at the same place are one.
    let mut same = HashMap::with_capacity(points.len());
    let place: Vec<u32> = (points.iter().enumerate())
        .map(|(i, p)| {
            *same
                .entry(p.map(|v| (v + 0.0).to_bits()))
                .or_insert(i as u32)
        })
        .collect();
    let shared = Lines::new(
        corners
            .iter()
            .map(|corner| corner.map(|i| place[i as usize])),
    );
    let mut group: Vec<u32> = (0..corners.len() as u32).collect();
    for all in shared.all() {
        for pair in all.windows(2) {
            let pair = [pair[0], pair[1]].map(Lines::triangle);
            let [a, b] = pair.map(|t| t as usize);
            if flat[a] && flat[b] && dot(faces[a], faces[b]) > FLAT {
                let (a, b) = (root(&mut group, pair[0]), root(&mut group, pair[1]));
                group[b.max(a) as usize] = a.min(b);
            }
        }
    }
    let mut groups: Vec<(u32, usize)> = (0..corners.len())
        .filter(|t| flat[*t])
        .map(|t| (root(&mut group, t as u32), t))
        .collect();
    groups.sort_unstable();

    let mut out = vec![[0.0; 2]; points.len()];
    let mut largest = vec![0.0_f32; points.len()];
    let mut any = false;
    let mut triangles: Vec<usize> = Vec::new();
    for all in groups.chunk_by(|(a, _), (b, _)| a == b) {
        triangles.clear();
        triangles.extend(all.iter().map(|(_, t)| *t));
        // The outline: what is beyond each line of it.
        let mut outline = Vec::new();
        for &t in &triangles {
            for k in 0..3 {
                let [a, b] = [corners[t][k], corners[t][(k + 1) % 3]].map(|i| place[i as usize]);
                let others = (shared.at(t, k).iter())
                    .map(|line| Lines::triangle(*line) as usize)
                    .filter(|other| *other != t);
                let mut kind = 2;
                let mut inside = false;
                for other in others {
                    if flat[other] && root(&mut group, other as u32) == root(&mut group, t as u32) {
                        inside = true;
                    } else if dot(faces[other], faces[t]) < SHARP {
                        let mut far = corners[other].iter().map(|&i| place[i as usize]);
                        let far = far.rfind(|i| *i != a && *i != b).unwrap_or(a);
                        let rises = dot(sub(points[far as usize], points[a as usize]), faces[t]);
                        kind = usize::from(rises > 0.0);
                    }
                }
                if !inside {
                    outline.push((points[a as usize], points[b as usize], kind));
                }
            }
        }
        let long = |(a, b, _): &(Vec3, Vec3, usize)| {
            let way = sub(*b, *a);
            dot(way, way)
        };
        let Some(first) = outline.iter().max_by(|a, b| long(a).total_cmp(&long(b))) else {
            continue;
        };
        let up = faces[triangles[0]];
        let right = unit(sub(first.1, first.0), [0.0; 3]);
        let ways = [right, cross(up, right)];
        let area: f32 = triangles.iter().map(|&t| dot(normals[t], up)).sum();
        for (k, way) in ways.into_iter().enumerate() {
            let at = |p: Vec3| dot(p, way);
            let ends = outline.iter().flat_map(|(a, b, _)| [at(*a), at(*b)]);
            let (low, high) = ends.fold((f32::MAX, f32::MIN), |(l, h), v| (l.min(v), h.max(v)));
            let size = high - low;
            if size <= 0.0 {
                continue;
            }
            let mut beyond = [Beyond::default(); 2];
            for (a, b, kind) in &outline {
                let long = long(&(*a, *b, *kind)).sqrt();
                for (end, limit) in [low, high].into_iter().enumerate() {
                    if [a, b].iter().all(|p| (at(**p) - limit).abs() < NEAR * size) {
                        beyond[end].along[*kind] += long;
                    }
                }
            }
            let [before, after] = beyond.map(|beyond| beyond.most());
            let from = if before == 2 { 0.0 } else { -1.0 };
            let to = if after == 2 { 0.0 } else { 1.0 };
            let more = 4.0 * f32::from(before == 1) + 8.0 * f32::from(after == 1);
            any |= from != to;
            for &i in triangles.iter().flat_map(|&t| &corners[t]) {
                let i = i as usize;
                // A corner that several sides share goes with the largest.
                if area >= largest[i] {
                    let share = (at(points[i]) - low) / size;
                    out[i][k] = from + (to - from) * share + more;
                }
            }
        }
        for &i in triangles.iter().flat_map(|&t| &corners[t]) {
            largest[i as usize] = largest[i as usize].max(area);
        }
    }
    any.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Flat squares, each with corners of its own.
    fn squares(all: &[[Vec3; 4]]) -> GlbPrimitive {
        let mut out = GlbPrimitive {
            positions: Vec::new(),
            normals: Vec::new(),
            texcoords: Vec::new(),
            texcoords_1: Vec::new(),
            colors: Vec::new(),
            tangents: Vec::new(),
            joints: Vec::new(),
            weights: Vec::new(),
            indices: Vec::new(),
            material: None,
            morph_targets: Vec::new(),
        };
        for square in all {
            let first = out.positions.len() as u32;
            let [a, b, _, d] = *square;
            let normal = unit(cross(sub(b, a), sub(d, a)), [0.0; 3]);
            out.positions.extend(square);
            out.normals.extend([normal; 4]);
            let corners = [0, 1, 2, 0, 2, 3];
            out.indices.extend(corners.map(|corner| first + corner));
        }
        out
    }

    /// The six sides of a block of 4 by 2 by 1 metres.
    fn block() -> Vec<[Vec3; 4]> {
        let mut out = Vec::new();
        for axis in 0..3 {
            let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
            for side in [0.0, 1.0] {
                let mut square = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]].map(|[a, b]| {
                    let mut p = [0.0; 3];
                    (p[axis], p[u], p[v]) = (side, a, b);
                    [p[0] * 4.0, p[1] * 2.0, p[2]]
                });
                if side == 0.0 {
                    square.reverse();
                }
                out.push(square);
            }
        }
        out
    }

    #[test]
    fn a_block_has_edges_all_around() {
        let sides = sides(&squares(&block())).unwrap();
        assert_eq!(sides.len(), 24);
        for corner in &sides {
            assert!(
                corner.iter().all(|v| (v.abs() - 1.0).abs() < 1e-5),
                "{corner:?}"
            );
        }
        for square in sides.as_chunks::<4>().0 {
            let sum = |k: usize| square.iter().map(|corner| corner[k]).sum::<f32>();
            assert!(sum(0).abs() + sum(1).abs() < 1e-5, "{square:?}");
        }
    }

    #[test]
    fn a_wall_on_a_floor_makes_a_corner_and_open_ends_are_nothing() {
        // The floor ends at x = 0, where a wall rises from it. Beyond the other ends there is nothing.
        let floor = [
            [0.0, 0.0, 3.0],
            [5.0, 0.0, 3.0],
            [5.0, 0.0, 0.0],
            [0.0, 0.0, 0.0],
        ];
        let wall = [
            [0.0, 0.0, 0.0],
            [0.0, 2.0, 0.0],
            [0.0, 2.0, 3.0],
            [0.0, 0.0, 3.0],
        ];
        let wall = [wall[0], wall[1], wall[2], wall[3]];
        let made = squares(&[floor, wall]);
        assert!(made.normals[0][1] > 0.9 && made.normals[4][0] > 0.9);
        let sides = sides(&made).unwrap();
        for (i, corner) in sides.iter().enumerate() {
            let at = made.positions[i];
            let far = if i < 4 { at[0] / 5.0 } else { at[1] / 2.0 };
            // One coordinate leads from the corner to nothing, and the other one from nothing to nothing.
            let found = corner.iter().filter(|v| v.abs() > 1e-5).collect::<Vec<_>>();
            assert_eq!(found.len(), 1, "{corner:?}");
            let place = found[0] - 4.0 * (found[0] / 4.0).round();
            assert!(*found[0] > 2.0, "{corner:?}");
            assert!(
                (place.abs() - (1.0 - far)).abs() < 1e-5,
                "{corner:?} at {far}"
            );
        }
    }

    #[test]
    fn what_is_round_or_goes_on_has_no_edges() {
        // Two squares beside each other are one side, and it has no end that is an edge.
        let near = [
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 1.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, 0.0],
        ];
        let next = near.map(|[x, y, z]| [x + 1.0, y, z]);
        assert_eq!(sides(&squares(&[near, next])), None);
        // The normals of a block that light takes for round.
        let mut soft = squares(&block());
        for (normal, p) in soft.normals.iter_mut().zip(&soft.positions) {
            *normal = unit(sub(*p, [2.0, 1.0, 0.5]), [0.0; 3]);
        }
        assert_eq!(sides(&soft), None);
    }
}
