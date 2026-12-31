//! How far two surfaces are from each other, found by asking for the nearest place on the other for many places.
use crate::models::{Chance, V3, Vertex, cross, dot, sub, unit};

/// Triangles in boxes in boxes.
pub struct Tree<'a> {
    vertices: &'a [Vertex],
    indices: &'a [u32],
    /// The order of the triangles in the leaves.
    order: Vec<u32>,
    nodes: Vec<Node>,
}

struct Node {
    lo: V3,
    hi: V3,
    /// The first triangle and how many, or where the second half is and none. The first half comes next.
    first: u32,
    count: u32,
}

pub struct Hit {
    pub squared: f32,
    pub triangle: usize,
    /// How much of each corner.
    pub share: V3,
}

impl<'a> Tree<'a> {
    pub fn new(vertices: &'a [Vertex], indices: &'a [u32]) -> Self {
        let corners = |t: u32| -> [V3; 3] {
            std::array::from_fn(|k| vertices[indices[t as usize * 3 + k] as usize].at)
        };
        let count = indices.len() / 3;
        let middles: Vec<V3> = (0..count as u32)
            .map(|t| {
                let c = corners(t);
                std::array::from_fn(|k| c[0][k] + c[1][k] + c[2][k])
            })
            .collect();
        let mut out = Self {
            vertices,
            indices,
            order: (0..count as u32).collect(),
            nodes: Vec::with_capacity(count),
        };
        let mut order = std::mem::take(&mut out.order);
        if count > 0 {
            out.split(&mut order, 0, &middles, &corners);
        }
        out.order = order;
        out
    }

    fn split(
        &mut self,
        order: &mut [u32],
        first: u32,
        middles: &[V3],
        corners: &impl Fn(u32) -> [V3; 3],
    ) {
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        let (mut from, mut to) = (lo, hi);
        for t in order.iter() {
            for p in corners(*t) {
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
            for k in 0..3 {
                from[k] = from[k].min(middles[*t as usize][k]);
                to[k] = to[k].max(middles[*t as usize][k]);
            }
        }
        let at = self.nodes.len();
        let few = order.len() <= 4;
        self.nodes.push(Node {
            lo,
            hi,
            first,
            count: if few { order.len() as u32 } else { 0 },
        });
        if few {
            return;
        }
        let long = |k: &usize| to[*k] - from[*k];
        let axis = (0..3)
            .max_by(|a, b| long(a).total_cmp(&long(b)))
            .unwrap_or(0);
        let half = order.len() / 2;
        order.select_nth_unstable_by(half, |a, b| {
            let of = |t: &u32| middles[*t as usize][axis];
            of(a).total_cmp(&of(b)).then(a.cmp(b))
        });
        let (one, two) = order.split_at_mut(half);
        self.split(one, first, middles, corners);
        self.nodes[at].first = self.nodes.len() as u32;
        self.split(two, first + half as u32, middles, corners);
    }

    /// The nearest place that is closer than `within`, on the triangles for which `counts` holds.
    pub fn nearest(&self, p: V3, within: f32, counts: impl Fn(usize) -> bool) -> Option<Hit> {
        let mut best = Hit {
            squared: within * within,
            triangle: usize::MAX,
            share: [0.0; 3],
        };
        let away = |n: &Node| -> f32 {
            (0..3)
                .map(|k| (n.lo[k] - p[k]).max(p[k] - n.hi[k]).max(0.0).powi(2))
                .sum()
        };
        let mut stack = Vec::with_capacity(64);
        if let Some(root) = self.nodes.first() {
            stack.push((away(root), 0));
        }
        while let Some((far, at)) = stack.pop() {
            if far > best.squared {
                continue;
            }
            let node = &self.nodes[at];
            if node.count == 0 {
                let two = [at + 1, node.first as usize].map(|i| (away(&self.nodes[i]), i));
                let [near, other] = if two[0].0 <= two[1].0 {
                    two
                } else {
                    [two[1], two[0]]
                };
                stack.push(other);
                stack.push(near);
                continue;
            }
            for t in &self.order[node.first as usize..][..node.count as usize] {
                let t = *t as usize;
                let (squared, share) = to_triangle(p, self.corners(t).map(|v| v.at));
                let closer = squared < best.squared || squared == best.squared && t < best.triangle;
                if closer && counts(t) {
                    best = Hit {
                        squared,
                        triangle: t,
                        share,
                    };
                }
            }
        }
        (best.triangle != usize::MAX).then_some(best)
    }

    pub fn corners(&self, t: usize) -> [&'a Vertex; 3] {
        std::array::from_fn(|k| &self.vertices[self.indices[t * 3 + k] as usize])
    }
}

/// The square of how far a place is from a triangle, and how much each corner has of the nearest point
/// (Ericson, Real-Time Collision Detection, 5.1.5). In double precision, because of thin triangles.
pub fn to_triangle(p: V3, corners: [V3; 3]) -> (f32, V3) {
    type Wide = [f64; 3];
    let sub = |a: Wide, b: Wide| -> Wide { std::array::from_fn(|k| a[k] - b[k]) };
    let dot = |a: Wide, b: Wide| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let (p, [a, b, c]) = (p.map(f64::from), corners.map(|c| c.map(f64::from)));
    let (ab, ac, ap) = (sub(b, a), sub(c, a), sub(p, a));
    let share = 'share: {
        let (d1, d2) = (dot(ab, ap), dot(ac, ap));
        if d1 <= 0.0 && d2 <= 0.0 {
            break 'share [1.0, 0.0, 0.0];
        }
        let bp = sub(p, b);
        let (d3, d4) = (dot(ab, bp), dot(ac, bp));
        if d3 >= 0.0 && d4 <= d3 {
            break 'share [0.0, 1.0, 0.0];
        }
        let vc = d1 * d4 - d3 * d2;
        if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
            let v = d1 / (d1 - d3);
            break 'share [1.0 - v, v, 0.0];
        }
        let cp = sub(p, c);
        let (d5, d6) = (dot(ab, cp), dot(ac, cp));
        if d6 >= 0.0 && d5 <= d6 {
            break 'share [0.0, 0.0, 1.0];
        }
        let vb = d5 * d2 - d1 * d6;
        if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
            let w = d2 / (d2 - d6);
            break 'share [1.0 - w, 0.0, w];
        }
        let va = d3 * d6 - d5 * d4;
        if va <= 0.0 && d4 - d3 >= 0.0 && d5 - d6 >= 0.0 {
            let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
            break 'share [0.0, 1.0 - w, w];
        }
        let sum = 1.0 / (va + vb + vc);
        let (v, w) = (vb * sum, vc * sum);
        break 'share [1.0 - v - w, v, w];
    };
    let at: Wide = std::array::from_fn(|k| a[k] * share[0] + b[k] * share[1] + c[k] * share[2]);
    let away = sub(p, at);
    let squared = dot(away, away);
    // A triangle without surface can give no number at all. Its corners do.
    if squared.is_finite() {
        return (squared as f32, share.map(|s| s as f32));
    }
    let corner = |k: usize| {
        let away = sub(p, [a, b, c][k]);
        (
            dot(away, away) as f32,
            std::array::from_fn(|i| f32::from(u8::from(i == k))),
        )
    };
    let all = [corner(0), corner(1), corner(2)];
    all.into_iter()
        .min_by(|x, y| x.0.total_cmp(&y.0))
        .expect("three")
}

/// Somewhere on a surface.
#[derive(Clone, Copy)]
pub struct Place {
    at: V3,
    normal: V3,
    uv: [f32; 2],
    part: u32,
    /// The way its triangle faces.
    face: V3,
}

fn at(corners: [&Vertex; 3], share: V3) -> Place {
    let mix = |of: fn(&Vertex) -> V3| -> V3 {
        std::array::from_fn(|k| (0..3).map(|i| of(corners[i])[k] * share[i]).sum())
    };
    Place {
        at: mix(|v| v.at),
        normal: unit(mix(|v| v.normal)),
        uv: std::array::from_fn(|k| (0..3).map(|i| corners[i].uv[k] * share[i]).sum()),
        part: corners[0].part,
        face: unit(cross(
            sub(corners[1].at, corners[0].at),
            sub(corners[2].at, corners[0].at),
        )),
    }
}

/// `count` places, as many on each piece of surface as it is large.
pub fn places(vertices: &[Vertex], indices: &[u32], count: usize) -> Vec<Place> {
    let corners = |t: &[u32; 3]| t.map(|i| &vertices[i as usize]);
    let mut sum = 0.0_f64;
    let sums: Vec<f64> = (indices.as_chunks::<3>().0.iter())
        .map(|t| {
            let [a, b, c] = corners(t).map(|v| v.at);
            let across = cross(sub(b, a), sub(c, a));
            sum += f64::from(dot(across, across).sqrt());
            sum
        })
        .collect();
    let mut chance = Chance(11);
    let one = |i: usize| {
        let goal = (i as f64 + 0.5) / count as f64 * sum;
        let t = sums.partition_point(|s| *s < goal).min(sums.len() - 1);
        let (mut u, mut v) = (chance.next(), chance.next());
        if u + v > 1.0 {
            (u, v) = (1.0 - u, 1.0 - v);
        }
        at(corners(&indices.as_chunks::<3>().0[t]), [1.0 - u - v, u, v])
    };
    if sums.is_empty() {
        Vec::new()
    } else {
        (0..count).map(one).collect()
    }
}

/// What one surface is off from another. Lengths in thousandths of the radius of the model.
#[derive(Clone, Copy, Debug, Default)]
pub struct Off {
    pub most: f32,
    pub mean: f32,
    /// In degrees.
    pub turned: f32,
    /// How far what is painted there has moved.
    pub slid: f32,
}

/// The corners of all triangles, each once. Something small can lie between all places, but not between these.
pub fn tips(vertices: &[Vertex], indices: &[u32]) -> Vec<V3> {
    let mut used = vec![false; vertices.len()];
    for i in indices {
        used[*i as usize] = true;
    }
    let all = vertices.iter().zip(used);
    all.filter(|(_, used)| *used).map(|(v, _)| v.at).collect()
}

/// From places on one surface to the other, and from its corners for the greatest distance. `length` is how long one unit of the pictures is for each material.
pub fn off(from: &[Place], tips: &[V3], to: &Tree, length: &[f32]) -> Off {
    const TOO_FAR: f32 = 0.1;
    let parts = threads::each(from.len().div_ceil(2000), |i| {
        let mut sum = [0.0_f64; 4];
        for p in from[i * 2000..].iter().take(2000) {
            let Some(hit) = to.nearest(p.at, f32::MAX, |_| true) else {
                return [f64::from(f32::MAX), 0.0, 0.0, 0.0];
            };
            let far = hit.squared.sqrt();
            // What is painted there and how it is lit counts where the same side of the same material is.
            let same = |t: usize| {
                let c = to.corners(t);
                let face = cross(sub(c[1].at, c[0].at), sub(c[2].at, c[0].at));
                c[0].part == p.part && dot(face, p.face) > 0.0
            };
            let fair = to.nearest(p.at, far * 2.0 + 0.002, same).unwrap_or(hit);
            let there = at(to.corners(fair.triangle), fair.share);
            let turned = dot(there.normal, p.normal)
                .clamp(-1.0, 1.0)
                .acos()
                .to_degrees();
            let slid = (0..2)
                .map(|k| (there.uv[k] - p.uv[k]).powi(2))
                .sum::<f32>()
                .sqrt();
            let slid = (slid * length[p.part as usize]).min(TOO_FAR);
            sum[0] = sum[0].max(f64::from(far));
            sum[1] += f64::from(far);
            sum[2] += f64::from(turned);
            sum[3] += f64::from(slid);
        }
        sum
    });
    let tips = threads::each(tips.len().div_ceil(2000), |i| {
        let far = |p: &V3| {
            to.nearest(*p, f32::MAX, |_| true)
                .map_or(f32::MAX, |hit| hit.squared)
        };
        let all = tips[i * 2000..].iter().take(2000).map(far);
        f64::from(all.fold(0.0, f32::max).sqrt())
    });
    let count = from.len().max(1) as f64;
    let total = |k: usize| parts.iter().map(|p| p[k]).sum::<f64>() / count;
    Off {
        most: parts.iter().map(|p| p[0]).chain(tips).fold(0.0, f64::max) as f32 * 1e3,
        mean: total(1) as f32 * 1e3,
        turned: total(2) as f32,
        slid: total(3) as f32 * 1e3,
    }
}
