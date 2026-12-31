//! A tree of boxes over triangles, four boxes to a node and four triangles to a leaf.
//!
//! The boxes are `f32` and rounded outwards, so a node is two lines of the cache and a comparison is
//! cheap; a box can only be looked into for nothing, never be missed. The triangles are `f64`, and
//! only they decide. So that `f32` is enough wherever the mesh lies and however large it is, boxes are
//! kept from the middle of the mesh and in a unit in which it is about one long.
//!
//! What it follows: sorting into bins by the cost of a split as in Wald, "On fast Construction of
//! SAH-based Bounding Volume Hierarchies" (2007); rays that cannot slip through between two triangles
//! as in Woop, Benthin and Wald, "Watertight Ray/Triangle Intersection" (2013).

use crate::vec3::Vec3;
use foundation::vec::DVec3;

/// Four numbers that are worked on together.
type Lanes = [f64; 4];

pub(crate) const NONE: u32 = u32::MAX;
/// Set in the number of a child that is a leaf.
const LEAF: u32 = 1 << 31;
/// So deep splits go by cost. Below that a half of the triangles goes each way, so no tree gets deeper
/// than this and the 32 more that halving takes.
const BY_COST: u32 = 32;
/// Up to three children wait at each level.
const STACK: usize = 3 * (BY_COST as usize + 33);
const BINS: usize = 16;
/// Farther than this many sizes of the mesh `f32` can no longer tell the boxes apart.
const FAR: f64 = 64.0;
/// What five operations with `f32` can lose.
const LOSS: f32 = 1.0 + 1e-6;

#[derive(Clone, Copy, Debug)]
#[repr(C, align(64))]
struct Node {
    low: [[f32; 4]; 3],
    high: [[f32; 4]; 3],
    next: [u32; 4],
}

impl Node {
    /// Boxes that nothing meets.
    const EMPTY: Self = Self {
        low: [[f32::INFINITY; 4]; 3],
        high: [[f32::NEG_INFINITY; 4]; 3],
        next: [NONE; 4],
    };
}

/// Four triangles: corner, axis, which one. A place that is not taken is not a number, so whatever is
/// compared with it is false.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Four {
    corners: [[Lanes; 3]; 3],
    ids: [u32; 4],
}

#[derive(Clone, Debug)]
pub(crate) struct Tree {
    nodes: Vec<Node>,
    leaves: Vec<Four>,
    /// For each leaf the boxes of its triangles, with their numbers. Most questions about boxes need
    /// nothing else.
    boxes: Vec<Node>,
    /// A power of two; corners in leaves are multiplied by it, which loses nothing.
    scale: f64,
    middle: Vec3,
    /// In the unit of the leaves.
    low: Vec3,
    high: Vec3,
}

/// Which part of a triangle is closest. Edge 0 goes from the first corner to the second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Feature {
    Vertex(usize),
    Edge(usize),
    Face,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Nearest {
    pub triangle: u32,
    pub point: Vec3,
    pub feature: Feature,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sides {
    Both,
    Front,
    Back,
}

fn down(x: f64) -> f32 {
    let y = x as f32;
    if f64::from(y) > x { y.next_down() } else { y }
}

fn up(x: f64) -> f32 {
    let y = x as f32;
    if f64::from(y) < x { y.next_up() } else { y }
}

#[inline(always)]
fn less(a: f32, b: f32) -> f32 {
    if a < b { a } else { b }
}

#[inline(always)]
fn more(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}

pub(crate) fn axes(v: Vec3) -> [f64; 3] {
    [v.x, v.y, v.z]
}

fn from_axes([x, y, z]: [f64; 3]) -> Vec3 {
    Vec3::new(x, y, z)
}

fn finite(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

/// The largest power of two that is not above `x`.
pub(crate) fn power_below(x: f64) -> f64 {
    let bits = x.to_bits() & 0x7ff0_0000_0000_0000;
    if bits == 0 {
        f64::MIN_POSITIVE
    } else {
        f64::from_bits(bits)
    }
}

// ---- How it is made ----

/// The box of a triangle. The fourth number of `low` holds which triangle it is.
#[derive(Clone, Copy)]
struct Item {
    low: [f32; 4],
    high: [f32; 4],
}

#[derive(Clone, Copy)]
struct Span {
    low: [f32; 4],
    high: [f32; 4],
}

impl Span {
    const EMPTY: Self = Self {
        low: [f32::INFINITY; 4],
        high: [f32::NEG_INFINITY; 4],
    };

    #[inline(always)]
    fn add(&mut self, low: &[f32; 4], high: &[f32; 4]) {
        for i in 0..4 {
            self.low[i] = less(self.low[i], low[i]);
            self.high[i] = more(self.high[i], high[i]);
        }
    }

    /// Half of its surface.
    fn cost(&self) -> f32 {
        let [x, y, z] = [0, 1, 2].map(|i| self.high[i] - self.low[i]);
        x * y + y * z + z * x
    }
}

impl Item {
    /// Twice the middle of the box.
    #[inline(always)]
    fn centre(&self) -> [f32; 4] {
        std::array::from_fn(|i| self.low[i] + self.high[i])
    }
}

/// Triangles that lie next to each other in the list, and what is around them.
#[derive(Clone, Copy)]
struct Group {
    from: usize,
    to: usize,
    span: Span,
    centres: Span,
}

impl Group {
    fn of(items: &[Item], from: usize, to: usize) -> Self {
        let (mut span, mut centres) = (Span::EMPTY, Span::EMPTY);
        for item in &items[from..to] {
            span.add(&item.low, &item.high);
            let centre = item.centre();
            centres.add(&centre, &centre);
        }
        Self {
            from,
            to,
            span,
            centres,
        }
    }

    fn count(&self) -> usize {
        self.to - self.from
    }

    fn longest(&self) -> usize {
        let [x, y, z] = [0, 1, 2].map(|i| self.centres.high[i] - self.centres.low[i]);
        if x >= y && x >= z {
            0
        } else if y >= z {
            1
        } else {
            2
        }
    }

    fn split(&self, items: &mut [Item], depth: u32) -> [Self; 2] {
        let axis = self.longest();
        let count = self.count();
        if count > 16
            && depth < BY_COST
            && let Some(two) = self.split_by_cost(items, axis)
        {
            return two;
        }
        // Few are left: fill leaves up to four.
        let half = if count <= 16 {
            (count / 2).div_ceil(4) * 4
        } else {
            count / 2
        };
        let part = &mut items[self.from..self.to];
        let place = |i: &Item| (i.low[axis] + i.high[axis], i.low[3].to_bits());
        part.select_nth_unstable_by(half, |a, b| {
            let (a, b) = (place(a), place(b));
            a.0.total_cmp(&b.0).then(a.1.cmp(&b.1))
        });
        let middle = self.from + half;
        [
            Self::of(items, self.from, middle),
            Self::of(items, middle, self.to),
        ]
    }

    fn split_by_cost(&self, items: &mut [Item], axis: usize) -> Option<[Self; 2]> {
        let low = self.centres.low[axis];
        let wide = self.centres.high[axis] - low;
        if wide <= 0.0 {
            return None;
        }
        let steps = (BINS as f32 * 0.999_99) / wide;
        if !steps.is_finite() {
            return None;
        }
        let bin = |item: &Item| {
            (((item.low[axis] + item.high[axis] - low) * steps) as usize).min(BINS - 1)
        };
        let mut spans = [Span::EMPTY; BINS];
        let mut counts = [0_usize; BINS];
        for item in &items[self.from..self.to] {
            let b = bin(item);
            spans[b].add(&item.low, &item.high);
            counts[b] += 1;
        }
        let mut after = [(Span::EMPTY, 0.0_f32); BINS];
        let (mut span, mut count) = (Span::EMPTY, 0);
        for b in (1..BINS).rev() {
            span.add(&spans[b].low, &spans[b].high);
            count += counts[b];
            after[b] = (
                span,
                if count == 0 {
                    0.0
                } else {
                    span.cost() * count as f32
                },
            );
        }
        let (mut span, mut count) = (Span::EMPTY, 0);
        let mut best: Option<(f32, usize, Span)> = None;
        for b in 1..BINS {
            span.add(&spans[b - 1].low, &spans[b - 1].high);
            count += counts[b - 1];
            if count == 0 || count == self.count() {
                continue;
            }
            let cost = span.cost() * count as f32 + after[b].1;
            if best.is_none_or(|(least, ..)| cost < least) {
                best = Some((cost, b, span));
            }
        }
        let (_, border, before) = best?;
        let (mut left, mut right) = (Span::EMPTY, Span::EMPTY);
        let (mut i, mut j) = (self.from, self.to);
        while i < j {
            let item = items[i];
            let centre = item.centre();
            if bin(&item) < border {
                left.add(&centre, &centre);
                i += 1;
            } else {
                right.add(&centre, &centre);
                j -= 1;
                items.swap(i, j);
            }
        }
        Some([
            Self {
                from: self.from,
                to: i,
                span: before,
                centres: left,
            },
            Self {
                from: i,
                to: self.to,
                span: after[border].0,
                centres: right,
            },
        ])
    }
}

struct Builder<'a> {
    items: &'a mut [Item],
    corners: &'a dyn Fn(usize) -> [Vec3; 3],
    scale: f64,
    nodes: Vec<Node>,
    leaves: Vec<Four>,
    boxes: Vec<Node>,
}

impl Builder<'_> {
    fn node(&mut self, group: Group, depth: u32) -> u32 {
        let mut parts = [group; 4];
        let mut count = 1;
        while count < 4 {
            // The one that a search comes to most often, if there is anything to split.
            let Some(widest) = (0..count)
                .filter(|&i| parts[i].count() > 4)
                .max_by(|&a, &b| parts[a].span.cost().total_cmp(&parts[b].span.cost()))
            else {
                break;
            };
            let [a, b] = parts[widest].split(self.items, depth);
            parts[widest] = a;
            parts[count] = b;
            count += 1;
        }
        let at = self.nodes.len();
        self.nodes.push(Node::EMPTY);
        for (i, part) in parts[..count].iter().enumerate() {
            let next = if part.count() <= 4 {
                self.leaf(part)
            } else {
                self.node(*part, depth + 1)
            };
            let node = &mut self.nodes[at];
            node.next[i] = next;
            for axis in 0..3 {
                node.low[axis][i] = part.span.low[axis];
                node.high[axis][i] = part.span.high[axis];
            }
        }
        at as u32
    }

    fn leaf(&mut self, group: &Group) -> u32 {
        let mut four = Four {
            corners: [[[f64::NAN; 4]; 3]; 3],
            ids: [NONE; 4],
        };
        let mut boxes = Node::EMPTY;
        for (i, item) in self.items[group.from..group.to].iter().enumerate() {
            let id = item.low[3].to_bits();
            four.ids[i] = id;
            boxes.next[i] = id;
            for axis in 0..3 {
                boxes.low[axis][i] = item.low[axis];
                boxes.high[axis][i] = item.high[axis];
            }
            for (corner, place) in (self.corners)(id as usize).into_iter().enumerate() {
                for (axis, x) in axes(place).into_iter().enumerate() {
                    four.corners[corner][axis][i] = x * self.scale;
                }
            }
        }
        self.leaves.push(four);
        self.boxes.push(boxes);
        LEAF | (self.leaves.len() - 1) as u32
    }
}

impl Tree {
    /// `corners` gives the triangle of each number below `count`; all of them are finite.
    pub fn new(count: usize, corners: &dyn Fn(usize) -> [Vec3; 3]) -> Self {
        let share = 1.0 / count.max(1) as f64;
        let mut middle = DVec3::ZERO;
        let (mut low, mut high) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
        for i in 0..count {
            let triangle = corners(i);
            middle += triangle[0].to_dvec3() * share;
            for corner in triangle {
                for (axis, x) in axes(corner).into_iter().enumerate() {
                    low[axis] = low[axis].min(x);
                    high[axis] = high[axis].max(x);
                }
            }
        }
        let mut middle = Vec3::from_dvec3(middle);
        let reach = |middle: Vec3| {
            axes(middle)
                .into_iter()
                .zip(low.into_iter().zip(high))
                .fold(0.0_f64, |most, (m, (l, h))| most.max(m - l).max(h - m))
        };
        let mut widest = reach(middle);
        if !widest.is_finite() {
            middle = Vec3::default();
            widest = reach(middle);
        }
        // Not so much that the largest coordinate would leave what fits.
        let largest = low
            .iter()
            .chain(&high)
            .fold(0.0_f64, |most, x| most.max(x.abs()));
        let scale = if count == 0 || widest == 0.0 {
            1.0
        } else {
            (0.5 / power_below(widest))
                .min(2.0_f64.powi(500) / power_below(largest))
                // One divided by it has to fit, too.
                .max(f64::MIN_POSITIVE)
        };
        let mut tree = Self {
            nodes: Vec::new(),
            leaves: Vec::new(),
            boxes: Vec::new(),
            scale,
            middle: middle * scale,
            low: from_axes(low) * scale,
            high: from_axes(high) * scale,
        };
        if count == 0 {
            return tree;
        }
        let middle = axes(tree.middle);
        let mut items: Vec<Item> = (0..count)
            .map(|i| {
                let [a, b, c] = corners(i).map(axes);
                let mut item = Item {
                    low: [0.0; 4],
                    high: [0.0; 4],
                };
                for axis in 0..3 {
                    let (a, b, c) = (a[axis], b[axis], c[axis]);
                    item.low[axis] = down(a.min(b).min(c) * scale - middle[axis]);
                    item.high[axis] = up(a.max(b).max(c) * scale - middle[axis]);
                }
                item.low[3] = f32::from_bits(i as u32);
                item
            })
            .collect();
        let all = Group::of(&items, 0, count);
        let mut builder = Builder {
            items: &mut items,
            corners,
            scale,
            nodes: Vec::with_capacity(count / 6 + 1),
            leaves: Vec::with_capacity(count / 3 + 1),
            boxes: Vec::with_capacity(count / 3 + 1),
        };
        builder.node(all, 0);
        (tree.nodes, tree.leaves, tree.boxes) = (builder.nodes, builder.leaves, builder.boxes);
        tree
    }

    /// What coordinates are multiplied by in here: a power of two, so that the mesh is about one long.
    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// The corners of the box around everything.
    pub fn bounds(&self) -> (Vec3, Vec3) {
        (
            self.low * (1.0 / self.scale),
            self.high * (1.0 / self.scale),
        )
    }
}

// ---- The closest point ----

/// The children in the order in which a search looks into them, the last one first.
struct Waiting {
    stack: [(f64, u32); STACK],
    count: usize,
}

impl Waiting {
    fn new() -> Self {
        Self {
            stack: [(0.0, 0); STACK],
            count: 0,
        }
    }

    #[inline(always)]
    fn push_all(&mut self, near: &[f64; 4], next: &[u32; 4], limit: f64) {
        let first = self.count;
        for i in 0..4 {
            if near[i] <= limit && next[i] != NONE {
                let mut at = self.count;
                while at > first && self.stack[at - 1].0 < near[i] {
                    self.stack[at] = self.stack[at - 1];
                    at -= 1;
                }
                self.stack[at] = (near[i], next[i]);
                self.count += 1;
            }
        }
    }

    #[inline(always)]
    fn pop(&mut self) -> Option<(f64, u32)> {
        self.count = self.count.checked_sub(1)?;
        Some(self.stack[self.count])
    }
}

impl Node {
    /// Never more than the square of how far each box is from the place.
    #[inline(always)]
    fn squares(&self, low: [f32; 3], high: [f32; 3]) -> [f64; 4] {
        let mut sum = [0.0_f32; 4];
        for axis in 0..3 {
            for i in 0..4 {
                let away = more(
                    self.low[axis][i] - high[axis],
                    low[axis] - self.high[axis][i],
                );
                let away = more(away, 0.0);
                sum[i] += away * away;
            }
        }
        sum.map(|s| f64::from(s / LOSS))
    }

    fn squares_from_far(&self, at: [f64; 3]) -> [f64; 4] {
        let mut sum = [0.0_f64; 4];
        for axis in 0..3 {
            for i in 0..4 {
                let (low, high) = (f64::from(self.low[axis][i]), f64::from(self.high[axis][i]));
                let away = (low - at[axis]).max(at[axis] - high).max(0.0);
                sum[i] += away * away;
            }
        }
        sum.map(|s| s * (1.0 - 1e-14))
    }
}

#[inline(always)]
fn minus(a: &[Lanes; 3], b: &[Lanes; 3]) -> [Lanes; 3] {
    std::array::from_fn(|k| std::array::from_fn(|i| a[k][i] - b[k][i]))
}

#[inline(always)]
fn dot(a: &[Lanes; 3], b: &[Lanes; 3]) -> Lanes {
    std::array::from_fn(|i| a[0][i] * b[0][i] + a[1][i] * b[1][i] + a[2][i] * b[2][i])
}

#[inline(always)]
fn cross(a: &[Lanes; 3], b: &[Lanes; 3]) -> [Lanes; 3] {
    [
        std::array::from_fn(|i| a[1][i] * b[2][i] - a[2][i] * b[1][i]),
        std::array::from_fn(|i| a[2][i] * b[0][i] - a[0][i] * b[2][i]),
        std::array::from_fn(|i| a[0][i] * b[1][i] - a[1][i] * b[0][i]),
    ]
}

/// A triangle thinner than this for its length is as good as its edges, and which way it looks is noise.
const THIN: f64 = 1e-16;

impl Four {
    pub fn triangle(&self, i: usize) -> [Vec3; 3] {
        self.corners.map(|c| Vec3::new(c[0][i], c[1][i], c[2][i]))
    }

    /// The squares of how far the four are from `p`.
    #[inline(always)]
    fn squares(&self, p: [f64; 3]) -> Lanes {
        let p = p.map(|x| [x; 4]);
        let [a, b, c] = &self.corners;
        let sides = [minus(b, a), minus(c, b), minus(a, c)];
        let to = [minus(&p, a), minus(&p, b), minus(&p, c)];
        let ac = minus(c, a);
        let n = cross(&sides[0], &ac);
        let nn = dot(&n, &n);
        let up = dot(&to[0], &n);
        let (long, wide) = (dot(&sides[0], &sides[0]), dot(&ac, &ac));
        let mut best = [f64::INFINITY; 4];
        let mut inside = [true; 4];
        for (side, to) in sides.iter().zip(&to) {
            let (along, whole) = (dot(to, side), dot(side, side));
            let part: Lanes = std::array::from_fn(|i| {
                let t = along[i] / if whole[i] > 0.0 { whole[i] } else { 1.0 };
                let t = if t > 0.0 { t } else { 0.0 };
                if t < 1.0 { t } else { 1.0 }
            });
            let rest: [Lanes; 3] =
                std::array::from_fn(|k| std::array::from_fn(|i| to[k][i] - side[k][i] * part[i]));
            let square = dot(&rest, &rest);
            let within = dot(&cross(side, to), &n);
            for i in 0..4 {
                best[i] = if square[i] < best[i] {
                    square[i]
                } else {
                    best[i]
                };
                inside[i] &= within[i] >= 0.0;
            }
        }
        std::array::from_fn(|i| {
            let flat = up[i] * up[i] / nn[i];
            let face = inside[i] & (nn[i] > THIN * long[i] * wide[i]) & (flat < best[i]);
            if face { flat } else { best[i] }
        })
    }
}

/// The closest point of one triangle, by the same steps as [`Four::squares`].
pub(crate) fn on_triangle(p: Vec3, [a, b, c]: [Vec3; 3]) -> (Vec3, Feature) {
    let ac = c - a;
    let n = (b - a).cross(ac);
    let nn = n.dot(n);
    let mut best = (f64::INFINITY, a, Feature::Vertex(0));
    let mut inside = true;
    for (i, (from, to)) in [(a, b), (b, c), (c, a)].into_iter().enumerate() {
        let (side, away) = (to - from, p - from);
        let whole = side.dot(side);
        let part = (away.dot(side) / if whole > 0.0 { whole } else { 1.0 }).clamp(0.0, 1.0);
        let rest = away - side * part;
        let square = rest.dot(rest);
        if square < best.0 {
            best = if part == 0.0 {
                (square, from, Feature::Vertex(i))
            } else if part == 1.0 {
                (square, to, Feature::Vertex((i + 1) % 3))
            } else {
                (square, from + side * part, Feature::Edge(i))
            };
        }
        inside &= side.cross(away).dot(n) >= 0.0;
    }
    let up = (p - a).dot(n);
    if inside && nn > THIN * (b - a).dot(b - a) * ac.dot(ac) && up * up / nn < best.0 {
        return (p - n * (up / nn), Feature::Face);
    }
    (best.1, best.2)
}

impl Tree {
    /// The triangle closest to `p`, if one is closer than `reach`. Of several as close it is the one with
    /// the lowest number. `None` for a place that is not finite.
    pub fn nearest(&self, p: Vec3, reach: f64) -> Option<Nearest> {
        if self.nodes.is_empty() || !finite(p) {
            return None;
        }
        let place = p * self.scale;
        let from_middle = axes(place - self.middle);
        let most = from_middle
            .into_iter()
            .fold(0.0_f64, |most, x| most.max(x.abs()));
        if most > 1e150 {
            return self.nearest_beyond(p, reach);
        }
        let far = most > FAR;
        let (low, high) = (from_middle.map(down), from_middle.map(up));
        let at = axes(place);
        let reach_here = reach * self.scale;
        // What is as far as `reach` is sorted out at the end, where nothing is squared.
        let mut limit = reach_here * reach_here * (1.0 + 1e-12);
        let mut best = (NONE, 0, 0);
        let mut waiting = Waiting::new();
        let mut next = 0;
        loop {
            if next & LEAF == 0 {
                let node = &self.nodes[next as usize];
                let near = if far {
                    node.squares_from_far(from_middle)
                } else {
                    node.squares(low, high)
                };
                waiting.push_all(&near, &node.next, limit);
            } else {
                let leaf = (next & !LEAF) as usize;
                let four = &self.leaves[leaf];
                let squares = four.squares(at);
                for i in 0..4 {
                    if squares[i] < limit || (squares[i] == limit && four.ids[i] < best.0) {
                        limit = squares[i];
                        best = (four.ids[i], leaf, i);
                    }
                }
            }
            next = loop {
                match waiting.pop() {
                    Some((near, child)) if near <= limit => break child,
                    Some(_) => {}
                    None => return self.found(place, best, p, reach),
                }
            };
        }
    }

    fn found(
        &self,
        place: Vec3,
        (id, leaf, i): (u32, usize, usize),
        p: Vec3,
        reach: f64,
    ) -> Option<Nearest> {
        if id == NONE {
            return None;
        }
        let (point, feature) = on_triangle(place, self.leaves[leaf].triangle(i));
        let point = point * (1.0 / self.scale);
        ((p - point).length() < reach).then_some(Nearest {
            triangle: id,
            point,
            feature,
        })
    }

    /// So far away that squares do not fit: every triangle, in a unit in which they do.
    fn nearest_beyond(&self, p: Vec3, reach: f64) -> Option<Nearest> {
        let small = 2.0_f64.powi(-600);
        let place = p * small;
        let mut best: Option<(f64, Nearest)> = None;
        for four in &self.leaves {
            for (i, &id) in four.ids.iter().enumerate().filter(|(_, id)| **id != NONE) {
                let triangle = four.triangle(i).map(|c| c * (1.0 / self.scale) * small);
                let (point, feature) = on_triangle(place, triangle);
                let away = (place - point).length();
                if best.is_none_or(|(least, b)| away < least || (away == least && id < b.triangle))
                {
                    let point = point * (1.0 / small);
                    best = Some((
                        away,
                        Nearest {
                            triangle: id,
                            point,
                            feature,
                        },
                    ));
                }
            }
        }
        best.map(|(_, b)| b)
            .filter(|b| (p - b.point).length() < reach)
    }
}

// ---- Rays ----

/// A ray that starts at the box around the mesh and goes along its longest axis by one for each step.
struct Line {
    from: [f64; 3],
    /// Which axis comes last, and the two others so that a triangle keeps the side it shows.
    order: [usize; 3],
    shear: [f64; 2],
    low: [f32; 3],
    high: [f32; 3],
    /// One divided by how far it goes along each axis.
    steps: [f32; 3],
}

impl Node {
    /// When the line comes into each box; endless for those it does not meet before `limit`.
    #[inline(always)]
    fn meets(&self, line: &Line, limit: f32) -> [f64; 4] {
        let (mut enter, mut leave) = ([0.0_f32; 4], [limit; 4]);
        for axis in 0..3 {
            let step = line.steps[axis];
            let (first, last, a, b) = if step >= 0.0 {
                (
                    &self.low[axis],
                    &self.high[axis],
                    line.high[axis],
                    line.low[axis],
                )
            } else {
                (
                    &self.high[axis],
                    &self.low[axis],
                    line.low[axis],
                    line.high[axis],
                )
            };
            for i in 0..4 {
                enter[i] = more((first[i] - a) * step, enter[i]);
                leave[i] = less((last[i] - b) * step, leave[i]);
            }
        }
        std::array::from_fn(|i| {
            let enter = enter[i] / LOSS;
            if enter <= leave[i] * LOSS {
                f64::from(enter)
            } else {
                f64::INFINITY
            }
        })
    }
}

impl Four {
    /// When the line goes through each triangle; not a number if it does not.
    #[inline(always)]
    fn meets(&self, line: &Line, sides: Sides) -> Lanes {
        let [x, y, z] = line.order;
        let [a, b, c]: [[Lanes; 3]; 3] = std::array::from_fn(|corner| {
            let c = &self.corners[corner];
            let deep: Lanes = std::array::from_fn(|i| c[z][i] - line.from[z]);
            [
                std::array::from_fn(|i| c[x][i] - line.from[x] - line.shear[0] * deep[i]),
                std::array::from_fn(|i| c[y][i] - line.from[y] - line.shear[1] * deep[i]),
                deep,
            ]
        });
        std::array::from_fn(|i| {
            let u = c[0][i] * b[1][i] - c[1][i] * b[0][i];
            let v = a[0][i] * c[1][i] - a[1][i] * c[0][i];
            let w = b[0][i] * a[1][i] - b[1][i] * a[0][i];
            let front = (u >= 0.0) & (v >= 0.0) & (w >= 0.0) & (sides != Sides::Back);
            let back = (u <= 0.0) & (v <= 0.0) & (w <= 0.0) & (sides != Sides::Front);
            let whole = u + v + w;
            let deep = (u * a[2][i] + v * b[2][i] + w * c[2][i]) / whole;
            if (front | back) & (whole != 0.0) {
                deep
            } else {
                f64::NAN
            }
        })
    }
}

impl Tree {
    /// The first triangle that a ray meets before `limit`, and when. Everything is finite but `limit`,
    /// and the ray goes somewhere.
    pub fn ray(&self, from: Vec3, way: Vec3, limit: f64, sides: Sides) -> Option<(u32, f64)> {
        if self.nodes.is_empty() {
            return None;
        }
        let size = axes(way)
            .into_iter()
            .fold(0.0_f64, |most, x| most.max(x.abs()));
        let way = Vec3::new(way.x / size, way.y / size, way.z / size);
        // From here on time is how far the ray went along its longest axis, in the unit of the leaves.
        let unit = size * self.scale;
        let start = from * self.scale;
        let (enter, leave) = self.clip(start, way, limit * unit)?;
        let start = if enter > 0.0 {
            start + way * enter
        } else {
            start
        };
        let directions = axes(way);
        let last = if directions[0].abs() == 1.0 {
            0
        } else if directions[1].abs() == 1.0 {
            1
        } else {
            2
        };
        let (mut x, mut y) = ((last + 1) % 3, (last + 2) % 3);
        let along = directions[last];
        if along < 0.0 {
            (x, y) = (y, x);
        }
        let from_middle = axes(start - self.middle);
        let line = Line {
            from: axes(start),
            order: [x, y, last],
            shear: [directions[x] / along, directions[y] / along],
            low: from_middle.map(down),
            high: from_middle.map(up),
            steps: directions.map(|d| {
                if d.abs() < 1e-30 {
                    1e30
                } else {
                    (1.0 / d) as f32
                }
            }),
        };
        // `limit` is asked again at the end: here it may have been rounded.
        let end = (leave - enter).max(0.0) * (1.0 + 1e-9) + 1e-9;
        let mut best = (NONE, end);
        let mut quick = up(end);
        let mut waiting = Waiting::new();
        let mut next = 0;
        loop {
            if next & LEAF == 0 {
                let node = &self.nodes[next as usize];
                waiting.push_all(&node.meets(&line, quick), &node.next, f64::MAX);
            } else {
                let four = &self.leaves[(next & !LEAF) as usize];
                let times = four.meets(&line, sides);
                for (i, time) in times.into_iter().enumerate() {
                    let time = time * along;
                    if time >= 0.0
                        && (time < best.1 || (time == best.1 && four.ids[i] < best.0))
                        && (enter + time) / unit < limit
                    {
                        best = (four.ids[i], time);
                        quick = up(time);
                    }
                }
            }
            next = loop {
                match waiting.pop() {
                    Some((near, child)) if near <= f64::from(quick) => break child,
                    Some(_) => {}
                    None => return (best.0 != NONE).then(|| (best.0, (enter + best.1) / unit)),
                }
            };
        }
    }

    /// When the ray is in the box around everything, made a little larger.
    fn clip(&self, from: Vec3, way: Vec3, limit: f64) -> Option<(f64, f64)> {
        let (low, high, from, way) = (axes(self.low), axes(self.high), axes(from), axes(way));
        let (mut enter, mut leave) = (0.0_f64, limit);
        for axis in 0..3 {
            let more = 1e-9 + 1e-15 * low[axis].abs().max(high[axis].abs()).max(from[axis].abs());
            let (a, b) = (
                low[axis] - more - from[axis],
                high[axis] + more - from[axis],
            );
            if way[axis] == 0.0 {
                if a > 0.0 || b < 0.0 {
                    return None;
                }
                continue;
            }
            let (a, b) = (a / way[axis], b / way[axis]);
            enter = enter.max(a.min(b));
            leave = leave.min(a.max(b));
        }
        (enter <= leave).then_some((enter, leave))
    }
}

// ---- Boxes ----

impl Four {
    #[inline(always)]
    fn bounds(&self) -> [[Lanes; 3]; 2] {
        let [a, b, c] = &self.corners;
        let pick = |low: bool| -> [Lanes; 3] {
            std::array::from_fn(|k| {
                std::array::from_fn(|i| {
                    let (x, y, z) = (a[k][i], b[k][i], c[k][i]);
                    let first = if (x < y) == low { x } else { y };
                    if (first < z) == low { first } else { z }
                })
            })
        };
        [pick(true), pick(false)]
    }

    /// The box of one of the four.
    fn box_of(&self, i: usize) -> [[f64; 3]; 2] {
        let [a, b, c] = self.triangle(i).map(axes);
        [
            std::array::from_fn(|k| a[k].min(b[k]).min(c[k])),
            std::array::from_fn(|k| a[k].max(b[k]).max(c[k])),
        ]
    }

    fn meets_box(&self, i: usize, low: [f64; 3], high: [f64; 3]) -> bool {
        let [from, to] = self.box_of(i);
        (0..3).all(|k| from[k] <= high[k] && to[k] >= low[k])
    }
}

/// Numbers up to zero for the boxes that meet.
#[inline(always)]
fn apart<T: Copy + std::ops::Sub<Output = T>>(
    low: &[[T; 4]; 3],
    high: &[[T; 4]; 3],
    from: [T; 3],
    to: [T; 3],
    more: impl Fn(T, T) -> T,
) -> [T; 4] {
    let gap = |k: usize, i: usize| more(low[k][i] - to[k], from[k] - high[k][i]);
    std::array::from_fn(|i| more(more(gap(0, i), gap(1, i)), gap(2, i)))
}

/// Puts different numbers in order: by a bit for each if they lie close together, which is much faster.
pub(crate) fn sort_numbers(ids: &mut Vec<u32>) {
    let (Some(&low), Some(&high)) = (ids.iter().min(), ids.iter().max()) else {
        return;
    };
    let words = ((high - low) / 64 + 1) as usize;
    if ids.len() < 32 || words > 4 * ids.len() {
        ids.sort_unstable();
        return;
    }
    let mut there = vec![0_u64; words];
    for &id in ids.iter() {
        there[((id - low) / 64) as usize] |= 1 << ((id - low) % 64);
    }
    ids.clear();
    for (word, mut bits) in (0_u32..).zip(there) {
        while bits != 0 {
            ids.push(low + word * 64 + bits.trailing_zeros());
            bits &= bits - 1;
        }
    }
}

impl Tree {
    /// The triangles below a child. Its leaves lie next to each other.
    fn all_below(&self, child: u32, out: &mut Vec<u32>) {
        let end = |mut child: u32, last: bool| {
            while child & LEAF == 0 {
                let next = &self.nodes[child as usize].next;
                let taken = next.iter().take_while(|n| **n != NONE).count();
                child = next[if last { taken - 1 } else { 0 }];
            }
            (child & !LEAF) as usize
        };
        for own in &self.boxes[end(child, false)..=end(child, true)] {
            out.extend(own.next.iter().filter(|id| **id != NONE));
        }
    }

    /// Every triangle whose box meets the one from `low` to `high`, in no order.
    pub fn in_box(&self, low: Vec3, high: Vec3, out: &mut Vec<u32>) {
        if self.nodes.is_empty()
            || [low, high]
                .iter()
                .any(|v| axes(*v).iter().any(|x| x.is_nan()))
        {
            return;
        }
        let (low, high) = (low * self.scale, high * self.scale);
        let (from, to) = (axes(low - self.middle), axes(high - self.middle));
        let (quick_low, quick_high) = (from.map(down), to.map(up));
        // What is between these is inside for certain: two steps in, because both that and the corners
        // were rounded.
        let sure_low = from.map(|x| up(x).next_up().next_up());
        let sure_high = to.map(|x| down(x).next_down().next_down());
        let (low, high) = (axes(low), axes(high));
        let mut stack = [0_u32; STACK + 1];
        let mut count = 1;
        while count > 0 {
            count -= 1;
            let next = stack[count];
            if next & LEAF == 0 {
                let node = &self.nodes[next as usize];
                let gaps = apart(&node.low, &node.high, quick_low, quick_high, more);
                for i in 0..4 {
                    stack[count] = node.next[i];
                    let meets = gaps[i] <= 0.0;
                    count += usize::from(meets);
                    if meets
                        && (0..3).all(|k| {
                            node.low[k][i] >= sure_low[k] && node.high[k][i] <= sure_high[k]
                        })
                    {
                        count -= 1;
                        self.all_below(node.next[i], out);
                    }
                }
            } else {
                let leaf = (next & !LEAF) as usize;
                let own = &self.boxes[leaf];
                let gaps = apart(&own.low, &own.high, quick_low, quick_high, more);
                let sure = apart(&own.low, &own.high, sure_low, sure_high, more);
                for i in 0..4 {
                    let meets = || self.leaves[leaf].meets_box(i, low, high);
                    if gaps[i] <= 0.0 && (sure[i] <= 0.0 || meets()) {
                        out.push(own.next[i]);
                    }
                }
            }
        }
    }
}

// ---- Shapes that touch it ----

/// Never more than the gap between anything in a box and anything in the one that is asked for, from how
/// far they are apart along each axis. In each other, a shape gets out along the axis where that is least.
#[inline(always)]
fn least_gap(apart: [f64; 3]) -> f64 {
    let most = apart[0].max(apart[1]).max(apart[2]);
    if most <= 0.0 {
        return most;
    }
    apart
        .iter()
        .map(|x| x.max(0.0) * x.max(0.0))
        .sum::<f64>()
        .sqrt()
}

impl Tree {
    /// Goes through the triangles that may be nearer than `limit` to a shape in the box from `low` to
    /// `high`, or deeper in it, the most promising first. `ask` gives the new limit. All of it, triangles
    /// too, is in the unit of [`Self::scale`].
    pub fn nearest_to_box(
        &self,
        low: Vec3,
        high: Vec3,
        mut limit: f64,
        mut ask: impl FnMut(u32, [Vec3; 3], f64) -> f64,
    ) {
        if self.nodes.is_empty() {
            return;
        }
        let quick_low = axes(low - self.middle).map(|x| f64::from(down(x)));
        let quick_high = axes(high - self.middle).map(|x| f64::from(up(x)));
        let (low, high) = (axes(low), axes(high));
        let mut waiting = Waiting::new();
        let mut next = 0;
        loop {
            if next & LEAF == 0 {
                let node = &self.nodes[next as usize];
                let near = std::array::from_fn(|i| {
                    least_gap(std::array::from_fn(|k| {
                        (f64::from(node.low[k][i]) - quick_high[k])
                            .max(quick_low[k] - f64::from(node.high[k][i]))
                    })) - 1e-15
                });
                waiting.push_all(&near, &node.next, limit);
            } else {
                let four = &self.leaves[(next & !LEAF) as usize];
                let [from, to] = four.bounds();
                for i in (0..4).filter(|&i| four.ids[i] != NONE) {
                    let gap = least_gap(std::array::from_fn(|k| {
                        (from[k][i] - high[k]).max(low[k] - to[k][i])
                    }));
                    if gap < limit {
                        limit = ask(four.ids[i], four.triangle(i), limit);
                    }
                }
            }
            next = loop {
                match waiting.pop() {
                    Some((near, child)) if near < limit => break child,
                    Some(_) => {}
                    None => return,
                }
            };
        }
    }

    /// The four boxes to look at next: those in a node, or the one around a leaf.
    fn boxes_of(&self, next: u32) -> Node {
        if next & LEAF == 0 {
            return self.nodes[next as usize];
        }
        let own = &self.boxes[(next & !LEAF) as usize];
        let mut one = Node::EMPTY;
        one.next[0] = next;
        for k in 0..3 {
            one.low[k][0] = own.low[k].into_iter().fold(f32::INFINITY, less);
            one.high[k][0] = own.high[k].into_iter().fold(f32::NEG_INFINITY, more);
        }
        one
    }

    /// Every pair of a triangle here and one there whose boxes meet, in order.
    pub fn pairs(&self, other: &Self) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        if self.nodes.is_empty() || other.nodes.is_empty() {
            return out;
        }
        // From the numbers of the other tree to those of this one, for all but the triangles.
        let unit = self.scale / other.scale;
        let shift = axes(other.middle * unit - self.middle);
        // Where that does not fit, everything is looked at.
        let fits = unit.is_normal() && shift.iter().all(|x| x.is_finite());
        let place = |x: f32, k: usize| f64::from(x) * unit + shift[k];
        // Boxes that are deeper in each other than all that was rounded meet for certain.
        let far = shift.iter().fold(1.0 + unit, |m, x| m.max(x.abs()));
        let sure = -1e-6 * far as f32;
        let world = |tree: &Self, leaf: u32, i: usize| {
            let [low, high] = tree.leaves[(leaf & !LEAF) as usize].box_of(i);
            [low, high].map(|v| v.map(|x| x * (1.0 / tree.scale)))
        };
        let mut waiting = vec![(0_u32, 0_u32)];
        while let Some((here, there)) = waiting.pop() {
            let leaves = here & there & LEAF != 0;
            let (mine, theirs) = if leaves {
                (
                    self.boxes[(here & !LEAF) as usize],
                    other.boxes[(there & !LEAF) as usize],
                )
            } else {
                (self.boxes_of(here), other.boxes_of(there))
            };
            for j in (0..4).filter(|&j| theirs.next[j] != NONE) {
                let low = std::array::from_fn(|k| down(place(theirs.low[k][j], k)));
                let high = std::array::from_fn(|k| up(place(theirs.high[k][j], k)));
                let gaps = apart(&mine.low, &mine.high, low, high, more);
                for (i, gap) in gaps.into_iter().enumerate() {
                    if mine.next[i] == NONE || (gap > 0.0 && fits) {
                        continue;
                    }
                    let pair = (mine.next[i], theirs.next[j]);
                    if !leaves {
                        waiting.push(pair);
                        continue;
                    }
                    let meets = || {
                        let ([a, b], [from, to]) = (world(self, here, i), world(other, there, j));
                        (0..3).all(|k| a[k] <= to[k] && b[k] >= from[k])
                    };
                    if (gap < sure && fits) || meets() {
                        out.push(pair);
                    }
                }
            }
        }
        in_order(out, self.leaves.len() * 4)
    }
}

/// Puts pairs in order. Many of them are first sorted into one group for each first number, all of
/// which are below `most`.
fn in_order(mut pairs: Vec<(u32, u32)>, most: usize) -> Vec<(u32, u32)> {
    if pairs.len() < most / 8 {
        pairs.sort_unstable();
        return pairs;
    }
    let mut begins = vec![0_usize; most + 1];
    for &(first, _) in &pairs {
        begins[first as usize + 1] += 1;
    }
    for i in 0..most {
        begins[i + 1] += begins[i];
    }
    let mut sorted = vec![(0, 0); pairs.len()];
    let mut next = begins.clone();
    for pair in pairs {
        let at = &mut next[pair.0 as usize];
        sorted[*at] = pair;
        *at += 1;
    }
    for group in begins.windows(2).filter(|g| g[1] - g[0] > 1) {
        sorted[group[0]..group[1]].sort_unstable();
    }
    sorted
}
