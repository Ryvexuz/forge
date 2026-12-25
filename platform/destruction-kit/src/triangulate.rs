//! Triangles for a flat face given by the edges of its outline and of its
//! holes. Every edge of the face ends up on exactly one triangle, so that a
//! closed surface stays closed.

use foundation::vec::DVec3;
use mesh_kernel::predicates::orient2d;
use std::collections::BTreeMap;

type Flat = [f64; 2];

struct Plane<'a> {
    points: &'a [DVec3],
    axes: [usize; 2],
}

impl Plane<'_> {
    fn at(&self, v: u32) -> Flat {
        let p = self.points[v as usize].to_array();
        [p[self.axes[0]], p[self.axes[1]]]
    }

    /// 1 when `a`, `b`, `c` turn counter-clockwise, -1 clockwise, 0 in line.
    fn turn(&self, a: u32, b: u32, c: u32) -> i8 {
        orient2d(self.at(a), self.at(b), self.at(c)).unwrap_or(0)
    }

    /// Twice the enclosed area, positive when counter-clockwise.
    fn area(&self, ring: &[u32]) -> f64 {
        let Some(&first) = ring.first() else {
            return 0.0;
        };
        let o = self.at(first);
        (0..ring.len())
            .map(|i| {
                let (a, b) = (self.at(ring[i]), self.at(ring[(i + 1) % ring.len()]));
                (a[0] - o[0]) * (b[1] - o[1]) - (b[0] - o[0]) * (a[1] - o[1])
            })
            .sum()
    }

    fn contains(&self, ring: &[u32], p: Flat) -> bool {
        let mut inside = false;
        for i in 0..ring.len() {
            let (a, b) = (self.at(ring[i]), self.at(ring[(i + 1) % ring.len()]));
            if (a[1] > p[1]) != (b[1] > p[1])
                && p[0] < a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0])
            {
                inside = !inside;
            }
        }
        inside
    }
}

/// Follows the directed edges round into closed rings.
fn rings(edges: &[[u32; 2]]) -> Vec<Vec<u32>> {
    let mut from: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (i, edge) in edges.iter().enumerate().rev() {
        from.entry(edge[0]).or_default().push(i);
    }
    let mut used = vec![false; edges.len()];
    let mut rings = Vec::new();
    for start in 0..edges.len() {
        if used[start] {
            continue;
        }
        used[start] = true;
        let mut ring = vec![edges[start][0]];
        let mut at = edges[start][1];
        while at != ring[0] {
            let next = from.get_mut(&at).and_then(|out| {
                while let Some(i) = out.pop() {
                    if !used[i] {
                        return Some(i);
                    }
                }
                None
            });
            let Some(next) = next else {
                break;
            };
            used[next] = true;
            ring.push(at);
            at = edges[next][1];
        }
        rings.push(ring);
    }
    rings
}

/// Joins a hole to the outline around it by a pair of edges there and back.
fn bridge(plane: &Plane, outline: &mut Vec<u32>, mut hole: Vec<u32>) {
    let right = (0..hole.len())
        .max_by(|&a, &b| {
            let (a, b) = (plane.at(hole[a]), plane.at(hole[b]));
            a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1]))
        })
        .unwrap_or(0);
    hole.rotate_left(right);
    let m = plane.at(hole[0]);
    let n = outline.len();

    // The nearest edge to the right of the hole's rightmost corner.
    let mut hit: Option<(f64, usize)> = None;
    for i in 0..n {
        let (a, b) = (plane.at(outline[i]), plane.at(outline[(i + 1) % n]));
        if a[1] == b[1] || a[1].min(b[1]) > m[1] || a[1].max(b[1]) < m[1] {
            continue;
        }
        let x = a[0] + (m[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
        if x >= m[0] && hit.is_none_or(|(best, _)| x < best) {
            let end = if a[0] > b[0] { i } else { (i + 1) % n };
            hit = Some((x, end));
        }
    }
    let mut seen = hit.map_or(0, |(_, end)| end);
    if let Some((x, end)) = hit {
        // A corner inside the triangle (m, hit, end) would hide `end`: take
        // the one nearest the ray instead.
        let p = plane.at(outline[end]);
        let corner = [m, [x, m[1]], p];
        let side = |a: Flat, b: Flat, c: Flat| orient2d(a, b, c).unwrap_or(0);
        let way = side(corner[0], corner[1], corner[2]);
        let mut best = (f64::INFINITY, f64::INFINITY);
        for i in 0..n {
            let q = plane.at(outline[i]);
            if q[0] < m[0]
                || outline[i] == outline[end]
                || way == 0
                || (0..3).any(|k| side(corner[k], corner[(k + 1) % 3], q) == -way)
            {
                continue;
            }
            let score = (
                (q[1] - m[1]).abs() / (q[0] - m[0]).max(f64::MIN_POSITIVE),
                q[0] - m[0],
            );
            if score < best {
                best = score;
                seen = i;
            }
        }
    }
    // Among the places where the outline passes that corner, the one that
    // opens towards the hole.
    let target = outline[seen];
    let opens = |i: usize| {
        let (p, v, q) = (outline[(i + n - 1) % n], outline[i], outline[(i + 1) % n]);
        let side = |a: Flat, b: Flat| orient2d(a, b, m).unwrap_or(0);
        let (before, after) = (
            side(plane.at(p), plane.at(v)),
            side(plane.at(v), plane.at(q)),
        );
        if plane.turn(p, v, q) >= 0 {
            before >= 0 && after >= 0
        } else {
            before >= 0 || after >= 0
        }
    };
    let seen = (0..n)
        .find(|&i| outline[i] == target && opens(i))
        .unwrap_or(seen);
    let mut joined = Vec::with_capacity(n + hole.len() + 2);
    joined.extend_from_slice(&outline[..=seen]);
    joined.extend_from_slice(&hole);
    joined.push(hole[0]);
    joined.extend_from_slice(&outline[seen..]);
    *outline = joined;
}

/// Cuts corners off a ring until nothing is left.
fn clip_ears(plane: &Plane, mut ring: Vec<u32>, out: &mut Vec<[u32; 3]>) {
    // How picky to be: corners that turn the right way and hold nothing, then
    // flat ones, then anything, which only rounding can require.
    let mut pass = 0;
    let mut start = 0;
    while ring.len() > 2 {
        let n = ring.len();
        let found = (0..n).map(|k| (start + k) % n).find(|&i| {
            let (a, b, c) = (ring[(i + n - 1) % n], ring[i], ring[(i + 1) % n]);
            if a == c {
                return true;
            }
            if a == b || b == c {
                return false;
            }
            if pass == 2 {
                return true;
            }
            let turn = plane.turn(a, b, c);
            if turn < 0 || (pass == 0 && turn == 0) {
                return false;
            }
            !(0..n).any(|j| {
                let v = ring[j];
                if v == a || v == b || v == c {
                    return false;
                }
                // Only a corner that does not bulge out can be inside.
                if plane.turn(ring[(j + n - 1) % n], v, ring[(j + 1) % n]) > 0 {
                    return false;
                }
                let sides = [
                    plane.turn(a, b, v),
                    plane.turn(b, c, v),
                    plane.turn(c, a, v),
                ];
                if pass == 0 {
                    sides.iter().all(|&s| s >= 0)
                } else {
                    sides.iter().all(|&s| s > 0)
                }
            })
        });
        let Some(i) = found else {
            pass += 1;
            continue;
        };
        let (a, b, c) = (ring[(i + n - 1) % n], ring[i], ring[(i + 1) % n]);
        if a != c {
            out.push([a, b, c]);
            ring.remove(i);
        } else {
            // There and back along one edge: it bounds nothing.
            ring.remove(i);
            let same = (i + ring.len() - 1) % ring.len();
            ring.remove(same);
        }
        pass = 0;
        start = i.saturating_sub(1);
    }
}

/// Triangulates the face bounded by `edges`, which run counter-clockwise round
/// it and clockwise round its holes as seen from where `normal` points.
pub(crate) fn triangulate(points: &[DVec3], edges: &[[u32; 2]], normal: DVec3) -> Vec<[u32; 3]> {
    let n = normal.to_array();
    let k = (0..3)
        .max_by(|&a, &b| n[a].abs().total_cmp(&n[b].abs()))
        .unwrap_or(2);
    let (a, b) = ((k + 1) % 3, (k + 2) % 3);
    let plane = Plane {
        points,
        axes: if n[k] >= 0.0 { [a, b] } else { [b, a] },
    };
    let mut out = Vec::new();
    let mut outlines: Vec<(f64, Vec<u32>, Vec<Vec<u32>>)> = Vec::new();
    let mut holes = Vec::new();
    for ring in rings(edges) {
        let area = plane.area(&ring);
        if area > 0.0 {
            outlines.push((area, ring, Vec::new()));
        } else {
            holes.push(ring);
        }
    }
    // Smallest first, so a hole goes to the outline closest around it.
    outlines.sort_by(|a, b| a.0.total_cmp(&b.0));
    for hole in holes {
        let (p, q) = (plane.at(hole[0]), plane.at(hole[1 % hole.len()]));
        let probe = [(p[0] + q[0]) / 2.0, (p[1] + q[1]) / 2.0];
        match outlines
            .iter_mut()
            .find(|(_, ring, _)| plane.contains(ring, probe))
        {
            Some((_, _, inner)) => inner.push(hole),
            // A sliver with no area of its own.
            None => clip_ears(&plane, hole, &mut out),
        }
    }
    for (_, mut ring, mut inner) in outlines {
        let right = |hole: &Vec<u32>| {
            hole.iter()
                .map(|&v| plane.at(v)[0])
                .fold(f64::NEG_INFINITY, f64::max)
        };
        inner.sort_by(|a, b| right(b).total_cmp(&right(a)));
        for hole in inner {
            bridge(&plane, &mut ring, hole);
        }
        clip_ears(&plane, ring, &mut out);
    }
    out
}
