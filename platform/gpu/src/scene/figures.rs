//! Figures keep bounced light off what is around them, and that of lamps without shadow maps. For that each is
//! a handful of rods with round ends, which its joints move. `figures.wgsl` works out how much light they hide.

use super::lamps::{CELL_COUNT, CELLS, spread};
use super::light::View;
use super::model::{Model, after, moved, stretch};
use super::{Rows, Vec3, cross, dot, sub};
use bytemuck::{Pod, Zeroable};

/// Rods of one figure at most.
const MOST: usize = 16;
/// Whatever has a smaller share of the skin than this, such as a finger, goes with what is next to it.
const LEAST: f64 = 0.015;
/// The same where light comes from all around, for which the trunk and the limbs are enough.
const FEW: (usize, f64) = (6, 0.05);
/// Figures that count at the same time, which are the nearest.
pub(super) const FIGURES: usize = 32;
/// Metres from the eye to the last of them. In the last quarter of the way they fade.
const FURTHEST: f32 = 40.0;
/// How far around a figure it matters, for each metre that it reaches from its middle.
const AROUND: f32 = 3.0;

/// A part of a figure that is about as thick everywhere, where the vertices of the model are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Rod {
    joint: u32,
    from: Vec3,
    to: Vec3,
    radius: f32,
}

/// As the shader has it: where the rod begins and ends, with its radius in the first.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
struct PackedRod {
    ends: [[f32; 4]; 2],
}

/// Middle of a figure and how far it matters, then its first rod, how many it has, how many follow of the few, and how
/// much it counts. All of it is in the hull, which is a rod too.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
struct PackedFigure {
    ball: [f32; 4],
    rods: [f32; 4],
    hull: PackedRod,
}

/// `Figures` in figures.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub(super) struct Figures {
    /// Factor and offset from the logarithm of the distance to the place in depth, and how many figures there are.
    rule: [f32; 4],
    figures: [PackedFigure; FIGURES],
    rods: [PackedRod; FIGURES * (MOST + FEW.0)],
    /// For each cell of the view, as lamps have them, the figures that matter there.
    cells: [[u32; 4]; CELL_COUNT / 4],
}

impl Default for Figures {
    fn default() -> Self {
        Self::zeroed()
    }
}

/// How skin is spread in space: its area, and the sums of its places and of their products.
#[derive(Clone, Copy, Debug, Default)]
struct Spread {
    joint: u32,
    /// Area of what hangs on that joint. What has joined since hangs on others.
    own: f64,
    area: f64,
    sum: [f64; 3],
    products: [[f64; 3]; 3],
}

impl Spread {
    fn add(&mut self, p: Vec3, area: f64) {
        let p = p.map(f64::from);
        self.area += area;
        self.own += area;
        for r in 0..3 {
            self.sum[r] += p[r] * area;
            for c in 0..3 {
                self.products[r][c] += p[r] * p[c] * area;
            }
        }
    }

    fn with(&self, other: &Self) -> Self {
        let (main, less) = if self.own >= other.own {
            (self, other)
        } else {
            (other, self)
        };
        Self {
            area: main.area + less.area,
            sum: std::array::from_fn(|r| main.sum[r] + less.sum[r]),
            products: std::array::from_fn(|r| {
                std::array::from_fn(|c| main.products[r][c] + less.products[r][c])
            }),
            ..*main
        }
    }

    /// The rod whose skin is spread in the same way. Along a rod places vary by a twelfth of the square of its
    /// length, and across it by the square of its radius.
    fn rod(&self) -> Rod {
        let middle = self.sum.map(|v| v / self.area);
        let vary: [[f64; 3]; 3] = std::array::from_fn(|r| {
            std::array::from_fn(|c| self.products[r][c] / self.area - middle[r] * middle[c])
        });
        let whole = vary[0][0] + vary[1][1] + vary[2][2];
        let longest = (0..3).max_by(|a, b| vary[*a][*a].total_cmp(&vary[*b][*b]));
        let mut axis = vary[longest.unwrap_or(1)];
        let mut most = 0.0;
        for _ in 0..48 {
            let long = axis.iter().map(|v| v * v).sum::<f64>().sqrt();
            if long <= 0.0 {
                axis = [0.0, 1.0, 0.0];
                break;
            }
            axis = axis.map(|v| v / long);
            let next = vary.map(|row| (0..3).map(|k| row[k] * axis[k]).sum::<f64>());
            most = (0..3).map(|k| next[k] * axis[k]).sum();
            axis = next;
        }
        let long = axis.iter().map(|v| v * v).sum::<f64>().sqrt().max(1e-30);
        let half = (3.0 * most.max(0.0)).sqrt();
        let end = |side: f64| -> Vec3 {
            std::array::from_fn(|k| (middle[k] + axis[k] / long * half * side) as f32)
        };
        Rod {
            joint: self.joint,
            from: end(-1.0),
            to: end(1.0),
            radius: (whole - most).max(0.0).sqrt() as f32,
        }
    }
}

impl Rod {
    fn volume(&self) -> f32 {
        let along = sub(self.to, self.from);
        self.radius * self.radius * dot(along, along).sqrt()
    }
}

/// The rods of a figure, and a few that are enough for light from all around.
#[derive(Clone, Debug, Default)]
pub(super) struct Rods([Vec<Rod>; 2]);

/// The rods of what bends in a model. None for what hangs on a single joint, for light meets that itself.
pub(super) fn rods(model: &Model) -> Rods {
    if model.flat {
        return Rods::default();
    }
    let mut spreads = vec![Spread::default(); model.rest.len()];
    let bends = |part: &&super::model::Part| part.skinned && part.geometry.joints.len() > 1;
    for part in model.parts.iter().filter(bends) {
        let shape = &part.geometry;
        let own = &model.indices[shape.first_index as usize..][..shape.indices as usize];
        for corners in own.as_chunks::<3>().0 {
            let [a, b, c] = corners.map(|i| model.positions[i as usize]);
            let across = cross(sub(b, a), sub(c, a));
            let area = dot(across, across).sqrt();
            if area.is_nan() || area <= 0.0 {
                continue;
            }
            for (corner, p) in corners.iter().zip([a, b, c]) {
                let [joints @ .., _, _, _, _] = model.skin[*corner as usize];
                let [.., w0, w1, w2, w3] = model.skin[*corner as usize];
                let weights = [w0, w1, w2, w3];
                let main = (0..4).max_by_key(|i| (weights[*i], 3 - i)).unwrap_or(0);
                if let Some(spread) = spreads.get_mut(usize::from(joints[main])) {
                    spread.add(p, f64::from(area));
                }
            }
        }
    }
    for (joint, spread) in spreads.iter_mut().enumerate() {
        spread.joint = joint as u32;
    }
    Rods([joined(spreads.clone(), (MOST, LEAST)), joined(spreads, FEW)])
}

/// The rods of the skin that hangs on each joint.
fn joined(mut spreads: Vec<Spread>, (most, least): (usize, f64)) -> Vec<Rod> {
    spreads.retain(|s| s.area > 0.0);
    let all: f64 = spreads.iter().map(|s| s.area).sum();
    while spreads.len() > 1 {
        let smallest = (0..spreads.len()).min_by(|a, b| {
            let area = |i: usize| spreads[i].area;
            area(*a).total_cmp(&area(*b))
        });
        let small = spreads.swap_remove(smallest.unwrap_or(0));
        if small.area >= least * all && spreads.len() < most {
            spreads.push(small);
            break;
        }
        // It goes with what grows least by it.
        let more = |s: &Spread| s.with(&small).rod().volume() - s.rod().volume();
        let grown = spreads.iter().map(more).enumerate();
        if let Some((to, _)) = grown.min_by(|a, b| a.1.total_cmp(&b.1)) {
            spreads[to] = spreads[to].with(&small);
        }
    }
    spreads.iter().map(Spread::rod).collect()
}

/// A figure as it stands.
pub(super) struct Standing<'a> {
    pub rods: &'a Rods,
    pub transform: &'a Rows,
    pub joints: &'a [Rows],
}

/// A rod around others.
fn hull(rods: &[PackedRod]) -> PackedRod {
    let ends = || {
        rods.iter()
            .flat_map(|rod| rod.ends.map(|[x, y, z, _]| [x, y, z]))
    };
    let gap = |a: Vec3, b: Vec3| {
        let off = sub(a, b);
        dot(off, off)
    };
    // The end that is furthest from any one, and what is furthest from that.
    let from = |p: Vec3| ends().max_by(|a, b| gap(*a, p).total_cmp(&gap(*b, p)));
    let start = ends().next().and_then(from).unwrap_or_default();
    let end = from(start).unwrap_or_default();
    let along = sub(end, start);
    let whole = dot(along, along).max(1e-12);
    let mut radius = 0.0_f32;
    for rod in rods {
        for [x, y, z, _] in rod.ends {
            let p = [x, y, z];
            let part = (dot(sub(p, start), along) / whole).clamp(0.0, 1.0);
            let on = std::array::from_fn(|k| start[k] + along[k] * part);
            radius = radius.max(gap(p, on).sqrt() + rod.ends[0][3]);
        }
    }
    let ([a, b, c], [d, e, f]) = (start, end);
    PackedRod {
        ends: [[a, b, c, radius], [d, e, f, 0.0]],
    }
}

impl Figures {
    /// The nearest to the eye.
    pub(super) fn around<'a>(view: &View, all: impl Iterator<Item = Standing<'a>>) -> Self {
        let mut near: Vec<_> = all
            .filter_map(|figure| {
                let away = sub(moved(figure.transform, [0.0; 3]), view.eye);
                let away = dot(away, away).sqrt();
                (away < FURTHEST && !figure.rods.0[0].is_empty()).then_some((away, figure))
            })
            .collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut out = Self::default();
        let mut next = 0;
        let mut balls = Vec::new();
        for (away, figure) in near.iter().take(FIGURES) {
            let first = next;
            let (mut low, mut high) = ([f32::MAX; 3], [f32::MIN; 3]);
            let mut fine = 0;
            for (few, rod) in (figure.rods.0.iter().enumerate())
                .flat_map(|(few, rods)| rods.iter().map(move |rod| (few, rod)))
            {
                let Some(joint) = figure.joints.get(rod.joint as usize) else {
                    continue;
                };
                let place = after(figure.transform, joint);
                let ends = [rod.from, rod.to].map(|p| moved(&place, p));
                let radius = rod.radius * stretch(&place);
                if !radius.is_finite() || ends.iter().flatten().any(|v| !v.is_finite()) {
                    continue;
                }
                for k in 0..3 {
                    low[k] = low[k].min(ends[0][k].min(ends[1][k]) - radius);
                    high[k] = high[k].max(ends[0][k].max(ends[1][k]) + radius);
                }
                let [[a, b, c], [d, e, f]] = ends;
                out.rods[next].ends = [[a, b, c, radius], [d, e, f, 0.0]];
                next += 1;
                fine += 1 - few;
            }
            if next == first {
                continue;
            }
            let half: Vec3 = std::array::from_fn(|k| 0.5 * (high[k] - low[k]));
            let size = dot(half, half).sqrt();
            let counts = ((FURTHEST - away) / (0.25 * FURTHEST)).min(1.0);
            let [x, y, z] = std::array::from_fn(|k| 0.5 * (low[k] + high[k]));
            out.figures[balls.len()] = PackedFigure {
                ball: [x, y, z, size * AROUND],
                rods: [
                    first as f32,
                    fine as f32,
                    (next - first - fine) as f32,
                    counts,
                ],
                hull: hull(&out.rods[first..next]),
            };
            balls.push(([x, y, z], size * AROUND));
        }
        let [steep, offset] = spread(view, CELLS, &balls, |cell, i| {
            out.cells[cell / 4][cell % 4] |= 1 << i;
        });
        out.rule = [steep, offset, balls.len() as f32, 0.0];
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The skin of a rod along `axis` from `from`.
    fn skin(joint: u32, from: Vec3, axis: usize, long: f32, radius: f32) -> Spread {
        let mut out = Spread {
            joint,
            ..Spread::default()
        };
        for (i, k) in (0..200).flat_map(|i| (0..24).map(move |k| (i, k))) {
            let (s, c) = (std::f32::consts::TAU * k as f32 / 24.0).sin_cos();
            let mut p = from;
            p[axis] += long * (i as f32 + 0.5) / 200.0;
            p[(axis + 1) % 3] += radius * s;
            p[(axis + 2) % 3] += radius * c;
            out.add(p, f64::from(radius * long));
        }
        out
    }

    fn close(a: Vec3, b: Vec3) -> bool {
        let gap = sub(a, b);
        dot(gap, gap).sqrt() < 0.01
    }

    #[test]
    fn a_rod_is_where_its_skin_is() {
        let rod = skin(3, [1.0, 0.5, -2.0], 0, 0.6, 0.1).rod();
        let (from, to) = ([1.0, 0.5, -2.0], [1.6, 0.5, -2.0]);
        assert_eq!(rod.joint, 3);
        assert!((rod.radius - 0.1).abs() < 0.002, "{rod:?}");
        assert!(
            close(rod.from, from) && close(rod.to, to)
                || close(rod.from, to) && close(rod.to, from),
            "{rod:?}"
        );
    }

    #[test]
    fn small_parts_go_with_what_is_next_to_them() {
        // An arm with two fingers, and a leg.
        let arm = || skin(0, [0.0, 1.0, 0.0], 0, 0.6, 0.05);
        let leg = || skin(1, [0.0, -1.0, 0.0], 1, 0.8, 0.08);
        let finger = |joint, z| skin(joint, [0.62, 1.0, z], 0, 0.06, 0.008);
        let all = vec![finger(2, 0.02), leg(), finger(3, -0.02), arm()];
        let rods = joined(all, (MOST, LEAST));
        assert_eq!(rods.len(), 2, "{rods:?}");
        let arms = rods.iter().find(|rod| rod.joint == 0).expect("an arm");
        assert!(arms.from[0].max(arms.to[0]) > 0.6 && arms.radius < 0.055);
        assert_eq!(
            rods.iter().find(|rod| rod.joint == 1),
            Some(&leg().rod()),
            "nothing has joined the leg"
        );

        // No more than there is room for, however even they are.
        let many = (0..40).map(|i| skin(i, [i as f32, 0.0, 0.0], 1, 0.5, 0.1));
        assert_eq!(joined(many.collect(), (MOST, LEAST)).len(), MOST);
    }

    #[test]
    fn only_the_nearest_figures_count_and_far_ones_fade() {
        let rod = skin(0, [0.0; 3], 1, 1.6, 0.2).rod();
        let rods = Rods([vec![rod], vec![rod]]);
        let joints = [super::super::model::IDENTITY];
        let at = |z: f32| {
            let mut place = super::super::model::IDENTITY;
            place[2][3] = -z;
            place
        };
        let view = View::new(
            &super::super::Camera::look_at([0.0; 3], [0.0, 0.0, -1.0], 1.0),
            1.0,
        );
        let places: Vec<Rows> = (1..60).rev().map(|i| at(i as f32)).collect();
        let standing = |place| Standing {
            rods: &rods,
            transform: place,
            joints: &joints,
        };
        let found = Figures::around(&view, places.iter().map(standing));
        assert_eq!(found.rule[2], FIGURES as f32);
        assert_eq!(found.figures[0].ball[2], -1.0);
        assert_eq!(found.figures[FIGURES - 1].ball[2], -(FIGURES as f32));
        let counts = |i: usize| found.figures[i].rods[3];
        assert!(counts(0) == 1.0 && counts(FIGURES - 1) < 1.0 && counts(FIGURES - 1) > 0.5);
        let alone = Figures::around(&view, [at(45.0)].iter().map(standing));
        assert_eq!(alone.rule[2], 0.0);
        assert!(alone.cells.iter().flatten().all(|bits| *bits == 0));
    }
}
