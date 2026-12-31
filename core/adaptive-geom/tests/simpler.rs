//! Our own simpler versions of surfaces.
use adaptive_geom::simpler::{Simpler, Unfit, Until, Whole};
use std::collections::HashMap;

type V3 = [f32; 3];

/// Triangles whose vertices have a normal and a place in a picture.
#[derive(Clone, Default)]
struct Mesh {
    positions: Vec<V3>,
    normals: Vec<V3>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
    parts: Vec<u32>,
    held: Vec<bool>,
}

impl Mesh {
    fn vertex(&mut self, p: V3, n: V3, uv: [f32; 2]) -> u32 {
        self.positions.push(p);
        self.normals.push(n);
        self.uvs.push(uv);
        self.positions.len() as u32 - 1
    }

    /// `side * side` squares from 0 to 1, bent by `height`.
    fn sheet(side: u32, height: impl Fn(f32, f32) -> f32) -> Self {
        let mut out = Self::default();
        let step = 1.0 / side as f32;
        for i in 0..=side {
            for j in 0..=side {
                let (x, y) = (i as f32 * step, j as f32 * step);
                let slope = |a: f32, b: f32| (a - b) / 0.002;
                let n = unit([
                    -slope(height(x + 0.001, y), height(x - 0.001, y)),
                    -slope(height(x, y + 0.001), height(x, y - 0.001)),
                    1.0,
                ]);
                out.vertex([x, y, height(x, y)], n, [x, y]);
            }
        }
        for i in 0..side {
            for j in 0..side {
                let a = i * (side + 1) + j;
                let b = a + side + 1;
                out.indices.extend([a, b, b + 1, a, b + 1, a + 1]);
            }
        }
        out
    }

    /// A box whose sides have vertices of their own.
    fn block(&mut self, lo: V3, hi: V3) {
        for axis in 0..3 {
            for (side, sign) in [(lo, -1.0), (hi, 1.0)] {
                let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                let mut n = [0.0; 3];
                n[axis] = sign;
                let [a, b, c, d] =
                    [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]].map(|[a, b]| {
                        let mut p = side;
                        p[u] = lo[u] + a * (hi[u] - lo[u]);
                        p[v] = lo[v] + b * (hi[v] - lo[v]);
                        self.vertex(p, n, [a, b])
                    });
                self.indices.extend(if sign > 0.0 {
                    [a, b, c, a, c, d]
                } else {
                    [c, b, a, d, c, a]
                });
            }
        }
    }

    /// Six sheets blown up to a lumpy ball, each with vertices of its own.
    fn ball(side: u32) -> Self {
        let mut out = Self::default();
        for face in 0..6 {
            let (axis, sign) = (face % 3, if face < 3 { 1.0 } else { -1.0 });
            let first = out.positions.len() as u32;
            for i in 0..=side {
                for j in 0..=side {
                    let mut p = [0.0; 3];
                    p[axis] = sign;
                    // The same numbers for both sides of an edge.
                    p[(axis + 1) % 3] = (2.0 * i as f32 - side as f32) / side as f32;
                    p[(axis + 2) % 3] = (2.0 * j as f32 - side as f32) / side as f32;
                    let way = unit(p);
                    let far = 1.0 + 0.05 * (7.0 * way[0]).sin() * (6.0 * way[1]).cos();
                    let uv = [i as f32 / side as f32, j as f32 / side as f32];
                    out.vertex(way.map(|v| v * far), way, uv);
                }
            }
            for i in 0..side {
                for j in 0..side {
                    let a = first + i * (side + 1) + j;
                    let b = a + side + 1;
                    let mut two = [[a, b, b + 1], [a, b + 1, a + 1]];
                    if sign < 0.0 {
                        two = two.map(|[a, b, c]| [a, c, b]);
                    }
                    out.indices.extend(two.as_flattened());
                }
            }
        }
        out
    }

    /// Small squares all over the place, turned every way. With a back, if they should have one.
    fn leaves(count: u32, back: bool) -> Self {
        let mut out = Self::default();
        let mut state = 7_u32;
        let mut chance = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as f32 / (1 << 24) as f32
        };
        for _ in 0..count {
            let at = [chance(), chance(), chance()];
            let n = unit([chance() - 0.5, chance() - 0.5, chance() - 0.5]);
            let u = unit(cross(n, [0.3, 0.5, 0.8]));
            let v = cross(n, u);
            let corner = |a: f32, b: f32| -> V3 {
                std::array::from_fn(|k| at[k] + 0.01 * (a * u[k] + b * v[k]))
            };
            let square = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
            let c = square.map(|[a, b]| out.vertex(corner(a, b), n, [a, b]));
            out.indices.extend([c[0], c[1], c[2], c[0], c[2], c[3]]);
            if back {
                let c = square.map(|[a, b]| out.vertex(corner(a, b), n.map(|v| -v), [a, b]));
                out.indices.extend([c[2], c[1], c[0], c[3], c[2], c[0]]);
            }
        }
        out
    }

    fn try_simpler(&self, moving: bool, until: &[Until]) -> Result<Vec<Simpler>, Unfit> {
        let lit: Vec<f32> = self.normals.iter().flatten().map(|v| v * 0.2).collect();
        Whole {
            indices: &self.indices,
            positions: &self.positions,
            lit: &lit,
            light: 3,
            slid: self.uvs.as_flattened(),
            far: 2,
            parts: &self.parts,
            held: &self.held,
            moving,
        }
        .simpler(until)
    }

    fn simpler(&self, moving: bool, until: &[Until]) -> Vec<Simpler> {
        self.try_simpler(moving, until).expect("a mesh that fits")
    }

    /// The triangles of a version, by where their corners are.
    fn triangles(&self, of: &Simpler) -> Vec<[V3; 3]> {
        let all = [&self.positions[..], &of.moved.positions].concat();
        let corners = of.indices.as_chunks::<3>().0;
        corners.iter().map(|t| t.map(|i| all[i as usize])).collect()
    }

    fn own(&self) -> Vec<[V3; 3]> {
        let corners = self.indices.as_chunks::<3>().0;
        corners
            .iter()
            .map(|t| t.map(|i| self.positions[i as usize]))
            .collect()
    }
}

fn count(triangles: usize) -> Until {
    Until {
        triangles,
        error: f32::MAX,
    }
}

fn error(error: f32) -> Until {
    Until {
        triangles: 0,
        error,
    }
}

fn sub(a: V3, b: V3) -> V3 {
    std::array::from_fn(|k| a[k] - b[k])
}

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn unit(a: V3) -> V3 {
    a.map(|v| v / dot(a, a).sqrt())
}

fn area(all: &[[V3; 3]]) -> f32 {
    let one = |[a, b, c]: &[V3; 3]| {
        let n = cross(sub(*b, *a), sub(*c, *a));
        0.5 * dot(n, n).sqrt()
    };
    all.iter().map(one).sum()
}

/// How many edges have only one side. Places count and not vertices.
fn gaps(all: &[[V3; 3]]) -> usize {
    let mut edges: HashMap<[[u32; 3]; 2], i32> = HashMap::new();
    let bits = |p: V3| p.map(|v| (v + 0.0).to_bits());
    for t in all {
        for k in 0..3 {
            let (a, b) = (bits(t[k]), bits(t[(k + 1) % 3]));
            *edges.entry([a.min(b), a.max(b)]).or_default() += if a < b { 1 } else { -1 };
        }
    }
    edges.values().filter(|sides| **sides != 0).count()
}

/// How far a point is from a triangle: from its inside, or from the nearest of its edges.
fn away(p: V3, [a, b, c]: &[V3; 3]) -> f32 {
    let edge = |a: V3, b: V3| {
        let (along, own) = (sub(b, a), sub(p, a));
        let long = dot(along, along);
        let share = if long > 0.0 {
            (dot(own, along) / long).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let off: V3 = std::array::from_fn(|k| own[k] - share * along[k]);
        dot(off, off).sqrt()
    };
    let n = cross(sub(*b, *a), sub(*c, *a));
    let inside = [(a, b), (b, c), (c, a)]
        .iter()
        .all(|(a, b)| dot(cross(sub(**b, **a), sub(p, **a)), n) >= 0.0);
    let double = dot(n, n).sqrt();
    if inside && double > 0.0 {
        (dot(sub(p, *a), n) / double).abs()
    } else {
        edge(*a, *b).min(edge(*b, *c)).min(edge(*c, *a))
    }
}

/// How far the furthest corner of one is from the other.
fn furthest(from: &[[V3; 3]], to: &[[V3; 3]]) -> f32 {
    let mut corners: Vec<V3> = from.iter().flatten().copied().collect();
    corners.sort_unstable_by_key(|p| p.map(f32::to_bits));
    corners.dedup();
    let near = |p: &V3| to.iter().map(|t| away(*p, t)).fold(f32::INFINITY, f32::min);
    corners.iter().map(near).fold(0.0, f32::max)
}

#[test]
fn a_flat_sheet_needs_two_triangles() {
    let sheet = Mesh::sheet(40, |_, _| 0.0);
    for moving in [false, true] {
        // Sums of squares cannot tell less than about this from nothing.
        let made = &sheet.simpler(moving, &[error(1e-4)])[0];
        assert_eq!(made.indices.len(), 6, "moving {moving}");
        assert!(made.strays < 1e-5, "{}", made.strays);
        let all = sheet.triangles(made);
        assert!((area(&all) - 1.0).abs() < 1e-4);
    }
}

#[test]
fn it_says_how_far_off_it_is() {
    let wavy = Mesh::sheet(60, |x, y| 0.05 * (9.0 * x).sin() * (7.0 * y).cos());
    for mesh in [wavy, Mesh::ball(20)] {
        let whole = mesh.indices.len() / 3;
        for moving in [false, true] {
            let until = [2, 5, 20, 60].map(|part| count(whole / part));
            for (made, until) in mesh.simpler(moving, &until).iter().zip(until) {
                let left = made.indices.len() / 3;
                assert!(
                    left <= until.triangles && left + 4 > until.triangles,
                    "{left}"
                );
                let (own, all) = (mesh.own(), mesh.triangles(made));
                let truth = furthest(&own, &all).max(furthest(&all, &own));
                let says = made.strays;
                assert!(says >= truth * 0.999, "says {says}, is {truth}");
                assert!(says <= truth * 1.5 + 1e-5, "says {says}, is {truth}");
            }
        }
    }
}

#[test]
fn it_stays_below_the_error_that_is_allowed() {
    let ball = Mesh::ball(30);
    for moving in [false, true] {
        let made = ball.simpler(moving, &[0.001, 0.004, 0.016].map(error));
        for (made, may) in made.iter().zip([0.001, 0.004, 0.016]) {
            // That is what the squares of all planes around are off in the middle, the furthest corner more.
            assert!(made.strays < may * 4.0, "{} of {may}", made.strays);
        }
        assert!(made.is_sorted_by(|a, b| a.indices.len() > b.indices.len()));
    }
}

#[test]
fn no_gap_opens_where_vertices_share_a_place() {
    let ball = Mesh::ball(24);
    assert_eq!(gaps(&ball.own()), 0);
    let whole = ball.indices.len() / 3;
    for moving in [false, true] {
        for made in ball.simpler(moving, &[2, 8, 30].map(|part| count(whole / part))) {
            assert_eq!(gaps(&ball.triangles(&made)), 0);
        }
    }
}

#[test]
fn what_is_held_stays_and_borders_stay_where_they_are() {
    let mut sheet = Mesh::sheet(30, |x, y| 0.1 * (5.0 * x).sin() * (5.0 * y).sin());
    sheet.held = sheet.positions.iter().map(|p| p[0] == 0.0).collect();
    for moving in [false, true] {
        let made = &sheet.simpler(moving, &[count(120)])[0];
        let all: Vec<V3> = sheet.triangles(made).into_iter().flatten().collect();
        for (p, held) in sheet.positions.iter().zip(&sheet.held) {
            assert!(!held || all.contains(p), "{p:?} is gone");
        }
        for k in 0..2 {
            let most = all.iter().map(|p| p[k]).fold(0.0, f32::max);
            assert!((most - 1.0).abs() < 0.005, "{most}");
        }
    }
}

#[test]
fn a_small_part_stays_if_something_of_it_is_held() {
    let mut sheet = Mesh::sheet(30, |x, y| 0.1 * (5.0 * x).sin() * (5.0 * y).sin());
    let whole = sheet.positions.len();
    sheet.block([2.0, 0.0, 0.0], [2.01, 0.01, 0.01]);
    // One side of it, as if something else went on there.
    sheet.held = (sheet.positions.iter().enumerate())
        .map(|(i, p)| i >= whole && p[0] == 2.0)
        .collect();
    for moving in [false, true] {
        let made = &sheet.simpler(moving, &[count(10)])[0];
        let all: Vec<V3> = sheet.triangles(made).into_iter().flatten().collect();
        for (p, held) in sheet.positions.iter().zip(&sheet.held) {
            assert!(!held || all.contains(p), "{p:?} is gone");
        }
    }
}

#[test]
fn two_materials_keep_the_line_between_them() {
    let sheet = Mesh::sheet(32, |_, _| 0.0);
    let middle = |p: &V3| p[0] == 0.5;
    // The second half has vertices of its own on the line.
    let mut both = sheet.clone();
    let mut twin = HashMap::new();
    for (i, p) in sheet
        .positions
        .iter()
        .enumerate()
        .filter(|(_, p)| middle(p))
    {
        twin.insert(i as u32, both.vertex(*p, sheet.normals[i], sheet.uvs[i]));
    }
    both.parts = both
        .positions
        .iter()
        .map(|p| u32::from(p[0] > 0.5))
        .collect();
    for new in twin.values() {
        both.parts[*new as usize] = 1;
    }
    for t in both.indices.as_chunks_mut::<3>().0 {
        if t.iter().any(|i| sheet.positions[*i as usize][0] > 0.5) {
            *t = t.map(|i| twin.get(&i).copied().unwrap_or(i));
        }
    }
    for moving in [false, true] {
        let made = &both.simpler(moving, &[error(1e-4)])[0];
        assert!(made.indices.len() <= 6 * 3, "{}", made.indices.len());
        let part = |i: u32| {
            let was = (i as usize).checked_sub(both.positions.len());
            both.parts[was.map_or(i, |new| made.moved.was[new]) as usize]
        };
        let mut areas = [0.0; 2];
        for (t, i) in both
            .triangles(made)
            .iter()
            .zip(made.indices.as_chunks::<3>().0)
        {
            let own = i.map(part);
            assert!(own[0] == own[1] && own[1] == own[2]);
            areas[own[0] as usize] += area(&[*t]);
        }
        assert!(areas.iter().all(|a| (a - 0.5).abs() < 1e-3), "{areas:?}");
    }
}

/// How much of a picture from the front is covered, on average over three sides.
fn covered(all: &[[V3; 3]]) -> f32 {
    const WIDE: usize = 200;
    let mut count = 0;
    for side in 0..3 {
        let mut seen = vec![false; WIDE * WIDE];
        for t in all {
            let [a, b, c] =
                t.map(|p| [p[(side + 1) % 3], p[(side + 2) % 3]].map(|v| v * WIDE as f32));
            let turn = |a: [f32; 2], b: [f32; 2], x: f32, y: f32| {
                (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0])
            };
            let range = |k: usize| {
                let most = a[k].max(b[k]).max(c[k]).clamp(0.0, WIDE as f32);
                a[k].min(b[k]).min(c[k]).max(0.0) as usize..most.ceil() as usize
            };
            for j in range(1) {
                for i in range(0) {
                    let (x, y) = (i as f32 + 0.5, j as f32 + 0.5);
                    let all = [turn(a, b, x, y), turn(b, c, x, y), turn(c, a, x, y)];
                    seen[j * WIDE + i] |=
                        all.iter().all(|v| *v >= 0.0) || all.iter().all(|v| *v <= 0.0);
                }
            }
        }
        count += seen.iter().filter(|seen| **seen).count();
    }
    count as f32 / (3 * WIDE * WIDE) as f32
}

#[test]
fn a_tenth_of_the_leaves_still_makes_a_crown() {
    for back in [false, true] {
        let tree = Mesh::leaves(6000, back);
        let whole = tree.indices.len() / 3;
        let own = covered(&tree.own());
        let made = tree.simpler(true, &[2, 4, 10].map(|part| count(whole / part)));
        for (made, least) in made.iter().zip([0.8, 0.6, 0.4]) {
            assert!(made.indices.len() * 4 >= tree.indices.len() / 10);
            let left = covered(&tree.triangles(made)) / own;
            assert!(
                (least..1.05).contains(&left),
                "{left} of {own} is left, back {back}"
            );
            assert!(made.thinned == 0.0 || made.thinned >= 0.02);
        }
    }
}

/// A long flat bar has eight corners. When it has become a sheet, that sheet must not become narrower for nothing.
#[test]
fn a_flat_bar_keeps_its_width() {
    let mut bar = Mesh::default();
    bar.block([0.0; 3], [1.0, 0.1, 0.01]);
    assert_eq!(gaps(&bar.own()), 0);
    let made = &bar.simpler(true, &[error(0.012)])[0];
    let all = bar.triangles(made);
    let wide = |k: usize| {
        let all = all.iter().flatten().map(|p| p[k]);
        all.clone().fold(f32::MIN, f32::max) - all.fold(f32::MAX, f32::min)
    };
    assert!(wide(0) > 0.95 && wide(1) > 0.09, "{} {}", wide(0), wide(1));
}

/// With three or four sides a tube lies inside of what it was, and must not look thinner for that, seen from all around.
#[test]
fn a_tube_with_fewer_sides_looks_as_wide() {
    for open in [false, true] {
        a_tube(open);
    }
}

fn a_tube(open: bool) {
    const SIDES: u32 = 24;
    let mut tube = Mesh::default();
    for ring in 0..=20 {
        for side in 0..SIDES {
            let turn = side as f32 / SIDES as f32 * std::f32::consts::TAU;
            let n = [0.0, turn.cos(), turn.sin()];
            let p = [ring as f32 / 20.0, 0.5 + 0.06 * n[1], 0.5 + 0.06 * n[2]];
            tube.vertex(p, n, [0.0; 2]);
        }
    }
    for side in 0..SIDES {
        let next = (side + 1) % SIDES;
        for ring in (0..20).map(|r| r * SIDES) {
            let [a, b] = [side, next].map(|s| ring + s);
            (tube.indices).extend([a, b, b + SIDES, a, b + SIDES, a + SIDES]);
        }
        if side > 0 && next > 0 && !open {
            let end = 20 * SIDES;
            (tube.indices).extend([0, next, side, end, end + side, end + next]);
        }
    }
    assert_eq!(gaps(&tube.own()) > 0, open);
    let seen = |all: &[[V3; 3]]| -> f32 {
        let from = |turn: usize| {
            let (sin, cos) = (turn as f32 / 12.0 * std::f32::consts::PI).sin_cos();
            let turned = all.iter().map(|t| {
                t.map(|[x, y, z]| {
                    let (y, z) = (y - 0.5, z - 0.5);
                    [x, 0.5 + y * cos - z * sin, 0.5 + y * sin + z * cos]
                })
            });
            covered(&turned.collect::<Vec<_>>())
        };
        (0..12).map(from).sum()
    };
    let whole = seen(&tube.own());
    for most in [16, 8] {
        let made = &tube.simpler(true, &[count(most)])[0];
        assert!(made.indices.len() / 3 <= most && !made.indices.is_empty());
        let left = seen(&tube.triangles(made)) / whole;
        println!("{} triangles: {left}", made.indices.len() / 3);
        assert!((0.92..1.08).contains(&left), "{left}");
    }
}

#[test]
fn a_pane_half_in_a_wall_stays_in_front_of_it() {
    let mut house = Mesh::default();
    house.block([-10.0, 0.0, -5.0], [10.0, 8.0, 5.0]);
    for i in 0..8 {
        let x = 2.4 * i as f32 - 9.4;
        for z in [-5.0, 5.0] {
            house.block([x, 1.3, z - 0.04], [x + 1.3, 3.5, z + 0.04]);
        }
    }
    // Enough to make them flat, and not to lose them.
    let made = &house.simpler(true, &[error(0.1)])[0];
    assert!(
        made.indices.len() <= 3 * (12 + 16 * 4),
        "{}",
        made.indices.len()
    );
    let all = house.triangles(made);
    let front = |t: &&[V3; 3]| t.iter().all(|p| (p[2].abs() - 5.04).abs() < 0.001);
    let wide = |t: &[V3; 3]| {
        let [a, b] = [1, 2].map(|k| [t[k][0] - t[0][0], t[k][1] - t[0][1]]);
        0.5 * (a[0] * b[1] - a[1] * b[0]).abs()
    };
    // Each has a front and a back.
    let seen: f32 = all.iter().filter(front).map(wide).sum::<f32>() / 2.0;
    assert!((seen / (16.0 * 1.3 * 2.2) - 1.0).abs() < 0.02, "{seen}");
}

#[test]
fn what_stands_free_outlasts_what_lies_on_something() {
    let mut yard = Mesh::default();
    yard.block([0.0, 0.0, 0.0], [10.0, 8.0, 1.0]);
    // As large as each other, one flat on the wall and one away from it.
    yard.block([2.0, 2.0, 0.98], [2.4, 5.0, 1.02]);
    yard.block([20.0, 2.0, 0.98], [20.4, 5.0, 1.02]);
    let made = &yard.simpler(true, &[count(14)])[0];
    let all = yard.triangles(made);
    let post = all.iter().flatten().filter(|p| p[0] > 15.0).count();
    let laid = |p: &&V3| p[0] > 1.0 && p[0] < 3.0;
    assert!(post > 0);
    assert_eq!(all.iter().flatten().filter(laid).count(), 0);
}

#[test]
fn broken_input_is_an_error_or_does_no_harm() {
    let sheet = Mesh::sheet(8, |x, y| x * y);
    let mut wrong = sheet.clone();
    wrong.indices[5] = 1000;
    assert_eq!(
        wrong.try_simpler(true, &[count(2)]),
        Err(Unfit::Index(1000))
    );
    let mut short = sheet.clone();
    short.uvs.pop();
    assert_eq!(short.try_simpler(true, &[count(2)]), Err(Unfit::Lists));
    assert_eq!(Mesh::default().simpler(true, &[count(0)])[0].indices, []);

    // Numbers that are none, triangles that are lines or points, the same ones twice and turned over.
    let mut odd = sheet.clone();
    odd.positions[10] = [f32::NAN, 0.0, 0.0];
    odd.positions[20] = [f32::INFINITY, 0.0, 0.0];
    odd.normals[30] = [f32::NAN; 3];
    let again = odd.indices.clone();
    odd.indices.extend(&again);
    odd.indices.extend(again.iter().rev());
    odd.indices.extend([0, 0, 1, 3, 3, 3, 0, 1, 2]);
    // Lines and points where nothing else is.
    let mut bare = sheet.clone();
    bare.indices.truncate(3 * 20);
    let last = bare.positions.len() as u32 - 1;
    bare.indices.extend([last; 3]);
    bare.indices.extend([last - 1, last, last]);
    for mesh in [&odd, &bare, &sheet] {
        for moving in [false, true] {
            for made in mesh.simpler(moving, &[count(60), error(0.01), count(0)]) {
                let vertices = mesh.positions.len() + made.moved.positions.len();
                assert!(made.indices.iter().all(|i| (*i as usize) < vertices));
            }
        }
    }
}

#[test]
fn any_number_of_threads_makes_the_same() {
    let ball = Mesh::ball(48);
    let tree = Mesh::leaves(3000, true);
    for mesh in [ball, tree] {
        let until = [3, 10, 40].map(|part| count(mesh.indices.len() / 3 / part));
        let one = threads::Pool::new(1).run(|| mesh.simpler(true, &until));
        for size in [2, 5] {
            assert!(threads::Pool::new(size).run(|| mesh.simpler(true, &until)) == one);
        }
    }
}
