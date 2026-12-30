//! Boxes in a tree, to find what is near without looking at everything.
//!
//! After Box3D's `dynamic_tree.c` (MIT, © Erin Catto): two children always lie next to each other, so
//! one read brings both, and what moved is marked up to the root, so that only marked branches are
//! searched for new pairs and built again.

use crate::NONE;
use crate::math::{Aabb, Vec3};

const LEAF: u32 = 1 << 31;
/// It moved, or something below it did, since [`Tree::rebuild`] or [`Tree::forget_moves`].
const MOVED: u32 = 1 << 30;
const INDEX: u32 = MOVED - 1;
/// A place without a node. It counts as a leaf, and its box overlaps nothing.
const EMPTY: Node = Node {
    min: Vec3::splat(f32::INFINITY),
    link: LEAF | INDEX,
    max: Vec3::splat(f32::NEG_INFINITY),
    item: NONE,
};

#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C, align(32))]
pub(crate) struct Node {
    min: Vec3,
    /// The number of a leaf, or where the first of the two children is; and the two marks.
    link: u32,
    max: Vec3,
    /// Of a leaf: what it stands for.
    pub item: u32,
}

const _: () = assert!(size_of::<Node>() == 32);

impl Node {
    #[inline]
    fn leaf(area: Aabb, leaf: u32, item: u32, moved: bool) -> Self {
        Self {
            min: area.min,
            link: leaf | LEAF | if moved { MOVED } else { 0 },
            max: area.max,
            item,
        }
    }

    /// What is above the two at `pair`.
    #[inline]
    fn above(nodes: &[Self], pair: u32) -> Self {
        let (a, b) = (&nodes[pair as usize], &nodes[pair as usize + 1]);
        Self {
            min: low(a.min, b.min),
            link: pair | (a.link | b.link) & MOVED,
            max: high(a.max, b.max),
            item: NONE,
        }
    }

    #[inline]
    pub fn area(&self) -> Aabb {
        Aabb::new(self.min, self.max)
    }

    #[inline]
    pub fn is_leaf(&self) -> bool {
        self.link & LEAF != 0
    }

    #[inline]
    pub fn moved(&self) -> bool {
        self.link & MOVED != 0
    }

    #[inline]
    pub fn index(&self) -> u32 {
        self.link & INDEX
    }

    fn is_empty(&self) -> bool {
        self.link | MOVED == EMPTY.link | MOVED
    }

    /// All six comparisons at once: which of them fails cannot be guessed, so jumps would cost more.
    #[inline(always)]
    pub fn overlaps(&self, o: &Aabb) -> bool {
        (self.min.x <= o.max.x)
            & (self.min.y <= o.max.y)
            & (self.min.z <= o.max.z)
            & (self.max.x >= o.min.x)
            & (self.max.y >= o.min.y)
            & (self.max.z >= o.min.z)
    }
}

/// The smaller of each. `f32::min` has to care for what is not a number and is slower.
#[inline(always)]
fn low(a: Vec3, b: Vec3) -> Vec3 {
    let f = |a, b| if a < b { a } else { b };
    Vec3::new(f(a.x, b.x), f(a.y, b.y), f(a.z, b.z))
}

#[inline(always)]
fn high(a: Vec3, b: Vec3) -> Vec3 {
    let f = |a, b| if a > b { a } else { b };
    Vec3::new(f(a.x, b.x), f(a.y, b.y), f(a.z, b.z))
}

/// Half of the surface of a box, or anything else that grows with how often it is met.
#[inline]
fn size(area: &Aabb) -> f32 {
    let d = area.max - area.min;
    d.x * d.y + d.y * d.z + d.z * d.x
}

#[inline]
fn around(a: &Aabb, b: &Aabb) -> Aabb {
    Aabb::new(low(a.min, b.min), high(a.max, b.max))
}

#[inline]
pub(crate) fn within(inner: &Aabb, outer: &Aabb) -> bool {
    outer.min.x <= inner.min.x
        && outer.min.y <= inner.min.y
        && outer.min.z <= inner.min.z
        && inner.max.x <= outer.max.x
        && inner.max.y <= outer.max.y
        && inner.max.z <= outer.max.z
}

/// What is left to visit. A tree however crooked fits: beyond the first 64 it goes on in memory of its
/// own.
pub(crate) struct Stack<T> {
    near: [T; 64],
    count: usize,
    more: Vec<T>,
}

impl<T: Copy> Stack<T> {
    #[inline]
    pub fn new(any: T) -> Self {
        Self {
            near: [any; 64],
            count: 0,
            more: Vec::new(),
        }
    }

    #[inline]
    pub fn push(&mut self, item: T) {
        if let Some(place) = self.near.get_mut(self.count) {
            *place = item;
            self.count += 1;
        } else {
            self.more.push(item);
        }
    }

    #[inline]
    pub fn pop(&mut self) -> Option<T> {
        if let Some(item) = self.more.pop() {
            return Some(item);
        }
        self.count = self.count.checked_sub(1)?;
        Some(self.near[self.count])
    }
}

/// A line that boxes are tested against.
#[derive(Debug, Clone, Copy)]
pub struct Line {
    from: Vec3,
    /// One divided by each part of its direction.
    per: Vec3,
    /// How far around it things are met.
    reach: Vec3,
}

impl Line {
    /// Points of it are `from + way * t`. Boxes are met as if they were larger by `reach` on each side.
    pub fn new(from: Vec3, way: Vec3, reach: Vec3) -> Self {
        // Infinity times zero is not a number, so what runs along a box gets something merely huge.
        let per = |d: f32| {
            if d.abs() > 1e-30 {
                1.0 / d
            } else {
                1e30f32.copysign(d)
            }
        };
        Self {
            from,
            per: Vec3::new(per(way.x), per(way.y), per(way.z)),
            // As much more as is lost by rounding, so that what runs right along a side meets it.
            reach: reach + from.abs() * (2.0 * f32::EPSILON) + Vec3::splat(1e-9),
        }
    }

    /// Where it enters the box, if it does before `most`. Zero if it begins inside.
    #[inline(always)]
    pub fn enters(&self, min: Vec3, max: Vec3, most: f32) -> Option<f32> {
        let a = (min - self.reach - self.from) * self.per;
        let b = (max + self.reach - self.from) * self.per;
        let (near, far) = (low(a, b), high(a, b));
        let larger = |a, b| if a > b { a } else { b };
        let smaller = |a, b| if a < b { a } else { b };
        let enter = larger(larger(near.x, near.y), larger(near.z, 0.0));
        // A little more than it is, because each of the numbers is rounded.
        let leave = smaller(smaller(far.x, far.y), far.z) * (1.0 + 4.0 * f32::EPSILON);
        (enter <= smaller(leave, most)).then_some(enter)
    }
}

/// See the top of the file. A leaf keeps its number however the tree changes.
#[derive(Debug, Clone, Default)]
pub struct Tree {
    /// The root is the first, the second is always empty, and then come pairs of children.
    nodes: Vec<Node>,
    /// For each node the one above. The first of a free pair has the next free pair instead.
    parents: Vec<u32>,
    free_pair: Option<u32>,
    /// Which node each leaf is, or [`NONE`].
    places: Vec<u32>,
    free_leaves: Vec<u32>,
    count: usize,
    /// Whether all children come after their parents, so that one pass from the back serves for
    /// everything that has to go from below to above.
    ordered: bool,
    spare: Vec<Node>,
    kept: Vec<Node>,
    middles: Vec<(Vec3, u32)>,
    made: Vec<u32>,
}

impl Tree {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many leaves it has.
    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The box around everything.
    pub fn area(&self) -> Option<Aabb> {
        (self.count > 0).then(|| self.nodes[0].area())
    }

    pub fn has_moved(&self) -> bool {
        self.count > 0 && self.nodes[0].moved()
    }

    pub(crate) fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    fn place(&self, leaf: u32) -> usize {
        let place = self.places[leaf as usize];
        debug_assert!(place != NONE, "leaf {leaf} was removed");
        place as usize
    }

    pub fn item(&self, leaf: u32) -> u32 {
        self.nodes[self.place(leaf)].item
    }

    pub fn area_of(&self, leaf: u32) -> Aabb {
        self.nodes[self.place(leaf)].area()
    }

    /// Adds a box that stands for `item` and gives the number of its leaf.
    pub fn insert(&mut self, area: Aabb, item: u32, moved: bool) -> u32 {
        let leaf = self.free_leaves.pop().unwrap_or_else(|| {
            self.places.push(NONE);
            self.places.len() as u32 - 1
        });
        self.hang(Node::leaf(area, leaf, item, moved), true);
        self.count += 1;
        leaf
    }

    pub fn remove(&mut self, leaf: u32) {
        self.unhang(leaf);
        self.places[leaf as usize] = NONE;
        self.free_leaves.push(leaf);
        self.count -= 1;
    }

    /// Takes the leaf out and puts it in again where it belongs now. Keeps the tree good, for what is
    /// seldom moved.
    pub fn replace(&mut self, leaf: u32, area: Aabb, moved: bool) {
        let item = self.item(leaf);
        self.unhang(leaf);
        self.hang(Node::leaf(area, leaf, item, moved), true);
    }

    /// Gives the leaf another box where it is, and marks it. Quick, but boxes above only ever grow until
    /// [`Tree::rebuild`].
    pub fn enlarge(&mut self, leaf: u32, area: Aabb) {
        let mut at = self.place(leaf);
        let node = &mut self.nodes[at];
        (node.min, node.max) = (area.min, area.max);
        node.link |= MOVED;
        let mut fits = false;
        while self.parents[at] != NONE {
            at = self.parents[at] as usize;
            let node = &mut self.nodes[at];
            fits = fits || within(&area, &node.area());
            if fits && node.moved() {
                break;
            }
            if !fits {
                (node.min, node.max) = (low(node.min, area.min), high(node.max, area.max));
            }
            node.link |= MOVED;
        }
    }

    /// [`Tree::enlarge`] for many at once.
    pub fn enlarge_all(&mut self, all: impl ExactSizeIterator<Item = (u32, Aabb)>) {
        // One pass over the whole tree is cheaper than many ways up.
        if !self.ordered || all.len() * 8 < self.count {
            return all.for_each(|(leaf, area)| self.enlarge(leaf, area));
        }
        for (leaf, area) in all {
            let at = self.place(leaf);
            let node = &mut self.nodes[at];
            (node.min, node.max) = (area.min, area.max);
            node.link |= MOVED;
        }
        for at in (0..self.nodes.len()).rev() {
            let node = self.nodes[at];
            if node.is_leaf() {
                continue;
            }
            let pair = node.index() as usize;
            if (self.nodes[pair].link | self.nodes[pair + 1].link) & MOVED != 0 {
                self.nodes[at] = Node::above(&self.nodes, node.index());
            }
        }
    }

    /// Marks a leaf as if it had moved.
    pub fn mark(&mut self, leaf: u32) {
        let mut at = self.place(leaf);
        while !self.nodes[at].moved() {
            self.nodes[at].link |= MOVED;
            if self.parents[at] == NONE {
                break;
            }
            at = self.parents[at] as usize;
        }
    }

    /// Takes all marks away.
    pub fn forget_moves(&mut self) {
        if !self.has_moved() {
            return;
        }
        let mut left = Stack::new(0);
        left.push(0);
        while let Some(at) = left.pop() {
            let node = &mut self.nodes[at];
            if node.moved() {
                node.link &= !MOVED;
                if !node.is_leaf() {
                    let pair = node.index() as usize;
                    left.push(pair + 1);
                    left.push(pair);
                }
            }
        }
    }

    fn free_or_new_pair(&mut self) -> u32 {
        if let Some(pair) = self.free_pair {
            let next = self.parents[pair as usize];
            self.free_pair = (next != NONE).then_some(next);
            return pair;
        }
        let pair = self.nodes.len() as u32;
        self.nodes.extend([EMPTY; 2]);
        self.parents.extend([NONE; 2]);
        pair
    }

    /// The node at `at` is new there: tells what is below it.
    fn link_below(&mut self, at: u32) {
        let node = self.nodes[at as usize];
        if node.is_empty() {
        } else if node.is_leaf() {
            self.places[node.index() as usize] = at;
        } else {
            let pair = node.index() as usize;
            self.parents[pair] = at;
            self.parents[pair + 1] = at;
            self.ordered &= at < node.index();
        }
    }

    fn hang(&mut self, leaf: Node, rotate: bool) {
        if self.nodes.is_empty() {
            self.nodes.extend([EMPTY; 2]);
            self.parents.extend([NONE; 2]);
            self.ordered = true;
        }
        if self.nodes[0].is_empty() {
            self.nodes[0] = leaf;
            self.link_below(0);
            return;
        }
        let beside = self.best_place(&leaf.area());
        // What was there moves down beside the new leaf, and their parent takes its place.
        let pair = self.free_or_new_pair();
        self.nodes[pair as usize] = self.nodes[beside as usize];
        self.nodes[pair as usize + 1] = leaf;
        self.link_below(pair);
        self.link_below(pair + 1);
        self.nodes[beside as usize] = Node::above(&self.nodes, pair);
        self.link_below(beside);
        self.mend(beside, rotate);
    }

    fn unhang(&mut self, leaf: u32) {
        let at = self.place(leaf) as u32;
        if at == 0 {
            self.nodes[0] = EMPTY;
            return;
        }
        // The other of the two takes the place of their parent.
        let up = self.parents[at as usize];
        self.nodes[up as usize] = self.nodes[(at ^ 1) as usize];
        self.link_below(up);
        let pair = at & !1;
        for i in [pair, pair + 1] {
            self.nodes[i as usize] = EMPTY;
            self.parents[i as usize] = NONE;
        }
        self.parents[pair as usize] = self.free_pair.unwrap_or(NONE);
        self.free_pair = Some(pair);
        let above = self.parents[up as usize];
        if above != NONE {
            self.mend(above, false);
        }
    }

    /// Makes the boxes from here up to the root fit again.
    fn mend(&mut self, mut at: u32, rotate: bool) {
        while at != NONE {
            if rotate {
                self.rotate(at);
            }
            let pair = self.nodes[at as usize].index();
            self.nodes[at as usize] = Node::above(&self.nodes, pair);
            at = self.parents[at as usize];
        }
    }

    /// The node next to which a new leaf makes the boxes grow least, found on one way down.
    fn best_place(&self, area: &Aabb) -> u32 {
        let own = size(area);
        let mut at = 0u32;
        let mut now = self.nodes[0].area();
        let mut joined = size(&around(&now, area));
        // What all the boxes above grow by.
        let mut above = 0.0;
        let (mut best, mut least) = (0, joined);
        loop {
            let node = &self.nodes[at as usize];
            if joined + above < least {
                (best, least) = (at, joined + above);
            }
            if node.is_leaf() {
                return best;
            }
            above += joined - size(&now);
            let pair = node.index();
            let ways = [pair, pair + 1].map(|child| {
                let node = &self.nodes[child as usize];
                let joined = size(&around(&node.area(), area));
                if node.is_leaf() {
                    return (child, joined, f32::INFINITY, joined + above);
                }
                // At best the leaf fits somewhere below without any other box growing.
                let bound = above + joined + (own - size(&node.area())).min(0.0);
                (child, joined, bound, f32::INFINITY)
            });
            for (child, _, _, cost) in ways {
                if cost < least {
                    (best, least) = (child, cost);
                }
            }
            let [a, b] = ways;
            if least <= a.2 && least <= b.2 {
                return best;
            }
            let first = if a.2 == b.2 {
                // Both have it inside: then to the nearer one.
                let middle = area.min + area.max;
                let far = |child: u32| {
                    let node = &self.nodes[child as usize];
                    (node.min + node.max - middle).length_sq()
                };
                far(a.0) < far(b.0)
            } else {
                a.2 < b.2
            };
            let next = if first { a } else { b };
            (at, joined) = (next.0, next.1);
            now = self.nodes[at as usize].area();
        }
    }

    /// Swaps a child of `at` with a grandchild on the other side, if that makes a box smaller.
    fn rotate(&mut self, at: u32) {
        let pair = self.nodes[at as usize].index();
        let mut best = (0.0, 0, 0);
        for (lone, other) in [(pair, pair + 1), (pair + 1, pair)] {
            let node = &self.nodes[other as usize];
            if node.is_leaf() {
                continue;
            }
            let (now, down) = (size(&node.area()), self.nodes[lone as usize].area());
            for up in [node.index(), node.index() + 1] {
                let stays = self.nodes[(up ^ 1) as usize].area();
                let change = size(&around(&down, &stays)) - now;
                if change < best.0 {
                    best = (change, lone, up);
                }
            }
        }
        let (change, down, up) = best;
        if change < 0.0 {
            self.nodes.swap(down as usize, up as usize);
            self.link_below(down);
            self.link_below(up);
            let other = (down ^ 1) as usize;
            self.nodes[other] = Node::above(&self.nodes, self.nodes[other].index());
        }
    }

    /// Builds again whatever has something marked below it, or `all`. What did not move stays together.
    /// Takes the marks away and puts the nodes in the order in which they are visited.
    pub fn rebuild(&mut self, all: bool) {
        if self.count == 0 || !(all || self.has_moved() || !self.ordered) {
            return;
        }
        self.kept.clear();
        self.middles.clear();
        self.made.clear();
        let mut left = Stack::new(0);
        left.push(0);
        while let Some(at) = left.pop() {
            let mut node = self.nodes[at as usize];
            if !node.is_leaf() && (all || node.moved()) {
                left.push(node.index() + 1);
                left.push(node.index());
                continue;
            }
            node.link &= !MOVED;
            self.middles
                .push((node.min + node.max, self.kept.len() as u32));
            self.kept.push(node);
        }

        self.spare.clear();
        self.parents.clear();
        self.spare.extend([EMPTY; 2]);
        self.parents.extend([NONE; 2]);
        let mut left = Stack::new((0, 0, 0));
        left.push((0, 0, self.kept.len()));
        while let Some((at, start, end)) = left.pop() {
            if end - start == 1 {
                let node = self.kept[self.middles[start].1 as usize];
                self.carry_over(node, at);
                continue;
            }
            let split = start + split(&mut self.middles[start..end]);
            let pair = self.next_pair(at);
            self.spare[at as usize].link = pair;
            self.made.push(at);
            left.push((pair + 1, split, end));
            left.push((pair, start, split));
        }
        for &at in self.made.iter().rev() {
            let pair = self.spare[at as usize].link;
            self.spare[at as usize] = Node::above(&self.spare, pair);
        }
        std::mem::swap(&mut self.nodes, &mut self.spare);
        self.free_pair = None;
        self.ordered = true;
        if all {
            self.forget_moves();
        }
    }

    fn next_pair(&mut self, parent: u32) -> u32 {
        let pair = self.spare.len() as u32;
        self.spare.extend([EMPTY; 2]);
        self.parents.extend([parent; 2]);
        pair
    }

    /// Puts a branch of the old tree into the new one as it is.
    fn carry_over(&mut self, node: Node, at: u32) {
        let mut left = Stack::new((node, at));
        left.push((node, at));
        while let Some((mut node, at)) = left.pop() {
            if node.is_leaf() {
                self.places[node.index() as usize] = at;
            } else {
                let old = node.index() as usize;
                let pair = self.next_pair(at);
                node.link = pair;
                left.push((self.nodes[old + 1], pair + 1));
                left.push((self.nodes[old], pair));
            }
            self.spare[at as usize] = node;
        }
    }

    /// Calls `each` with every item whose box overlaps `area`, until it says no. Says whether it went
    /// through all of them.
    #[inline]
    pub fn overlapping(&self, area: &Aabb, mut each: impl FnMut(u32) -> bool) -> bool {
        if self.count == 0 {
            return true;
        }
        let root = &self.nodes[0];
        let mut left = Stack::new(0);
        left.push(if root.is_leaf() { 0 } else { root.index() });
        while let Some(pair) = left.pop() {
            for node in &self.nodes[pair as usize..][..2] {
                if !node.overlaps(area) {
                } else if !node.is_leaf() {
                    left.push(node.index());
                } else if !each(node.item) {
                    return false;
                }
            }
        }
        true
    }

    /// Calls `each` with the items whose boxes the line enters before `most`, roughly the nearest first,
    /// and how far it still has to look. `each` gives back the new end: the same number to go on, a
    /// smaller one once it met something, a negative one to stop.
    #[inline]
    pub fn along(&self, line: &Line, mut most: f32, mut each: impl FnMut(u32, f32) -> f32) {
        if self.count == 0 {
            return;
        }
        let root = &self.nodes[0];
        if root.is_leaf() {
            // Next to it is nothing, and the box of nothing would meet every line.
            if line.enters(root.min, root.max, most).is_some() {
                each(root.item, most);
            }
            return;
        }
        let mut left = Stack::new((0, 0.0));
        left.push((root.index(), 0.0));
        while let Some((pair, enters)) = left.pop() {
            if enters > most {
                continue;
            }
            let both = &self.nodes[pair as usize..][..2];
            let at = [0, 1].map(|i| line.enters(both[i].min, both[i].max, most));
            let later = at[0] > at[1];
            // The nearer first: leaves at once, branches as the last that is put aside.
            for i in [usize::from(later), usize::from(!later)] {
                if let Some(enters) = at[i]
                    && both[i].is_leaf()
                    && enters <= most
                {
                    most = each(both[i].item, most);
                    if most < 0.0 {
                        return;
                    }
                }
            }
            for i in [usize::from(!later), usize::from(later)] {
                if let Some(enters) = at[i]
                    && !both[i].is_leaf()
                {
                    left.push((both[i].index(), enters));
                }
            }
        }
    }

    /// Calls `each` with the items whose boxes are nearer to `area` than `most`, the nearest boxes first
    /// within a branch, and how far it still has to look. `each` gives back the new `most`, or a negative
    /// one to stop.
    pub fn near(&self, area: &Aabb, mut most: f32, mut each: impl FnMut(u32, f32) -> f32) {
        if self.count == 0 {
            return;
        }
        let gap = |node: &Node| {
            let d = high(
                high(node.min - area.max, area.min - node.max),
                Vec3::splat(0.0),
            );
            d.length_sq()
        };
        let mut left = Stack::new((0, 0.0));
        left.push((0, gap(&self.nodes[0])));
        while let Some((at, gap_sq)) = left.pop() {
            if gap_sq > most * most {
                continue;
            }
            let node = &self.nodes[at as usize];
            if node.is_leaf() {
                most = each(node.item, most);
                if most < 0.0 {
                    return;
                }
                continue;
            }
            let pair = node.index();
            let [a, b] = [pair, pair + 1].map(|i| (i, gap(&self.nodes[i as usize])));
            let (first, second) = if b.1 < a.1 { (b, a) } else { (a, b) };
            left.push(second);
            left.push(first);
        }
    }

    /// How much there is to visit: the surface of all boxes that have others inside, as a part of that of
    /// the outermost. Lower is better.
    pub fn cost(&self) -> f32 {
        let Some(root) = self.area() else { return 0.0 };
        let inner = self.nodes.iter().skip(2).filter(|node| !node.is_leaf());
        inner.map(|node| size(&node.area())).sum::<f32>() / size(&root).max(f32::MIN_POSITIVE)
    }
}

/// Puts those on the lower side of the middle of their longest extent first and says how many they are;
/// half of them if that would leave one side without any.
fn split(middles: &mut [(Vec3, u32)]) -> usize {
    let count = middles.len();
    if count <= 2 {
        return count / 2;
    }
    let first = middles[0].0;
    let (min, max) = (middles.iter()).fold((first, first), |(min, max), (m, _)| {
        (low(min, *m), high(max, *m))
    });
    let (d, c) = (max - min, (min + max) * 0.5);
    let at = if d.x >= d.y && d.x >= d.z {
        divide(middles, |m| m.x < c.x)
    } else if d.y >= d.z {
        divide(middles, |m| m.y < c.y)
    } else {
        divide(middles, |m| m.z < c.z)
    };
    if at == 0 || at == count {
        count / 2
    } else {
        at
    }
}

#[inline(always)]
fn divide(items: &mut [(Vec3, u32)], below: impl Fn(Vec3) -> bool) -> usize {
    let (mut a, mut b) = (0, items.len());
    loop {
        while a < b && below(items[a].0) {
            a += 1;
        }
        while a < b && !below(items[b - 1].0) {
            b -= 1;
        }
        if a >= b {
            return a;
        }
        items.swap(a, b - 1);
        a += 1;
        b -= 1;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Numbers that look random and are the same every time.
    pub struct Dice(u64);

    impl Dice {
        pub fn new(seed: u64) -> Self {
            Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
        }

        pub fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32
        }

        pub fn below(&mut self, end: usize) -> usize {
            self.next() as usize % end
        }

        pub fn range(&mut self, from: f32, to: f32) -> f32 {
            from + (to - from) * (self.next() >> 8) as f32 / (1 << 24) as f32
        }

        pub fn vec(&mut self, size: f32) -> Vec3 {
            Vec3::new(
                self.range(-size, size),
                self.range(-size, size),
                self.range(-size, size),
            )
        }

        pub fn area(&mut self, spread: f32) -> Aabb {
            let half = Vec3::splat(0.6) + self.vec(0.5);
            Aabb::from_center_half_extents(self.vec(spread), half)
        }
    }

    impl Tree {
        /// Everything that has to be true of a tree at all times.
        fn check(&self) {
            if self.count == 0 {
                assert!(self.nodes.is_empty() || self.nodes[0].is_empty());
                return;
            }
            assert_eq!(self.parents[0], NONE);
            let (mut left, mut seen) = (vec![0u32], 0);
            while let Some(at) = left.pop() {
                let node = self.nodes[at as usize];
                if node.is_leaf() {
                    assert_eq!(self.places[node.index() as usize], at);
                    seen += 1;
                    continue;
                }
                let pair = node.index();
                assert!(pair >= 2 && pair.is_multiple_of(2) && (!self.ordered || at < pair));
                let children = &self.nodes[pair as usize..][..2];
                assert_eq!(node.moved(), children.iter().any(Node::moved));
                for (i, child) in children.iter().enumerate() {
                    assert!(within(&child.area(), &node.area()));
                    assert_eq!(self.parents[pair as usize + i], at);
                    left.push(pair + i as u32);
                }
            }
            assert_eq!(seen, self.count);
        }
    }

    /// Everything that can be done to a tree, in any order, against a plain list.
    #[test]
    fn finds_the_same_as_a_list() {
        let mut dice = Dice::new(1);
        let mut tree = Tree::new();
        let mut list: Vec<(u32, u32, Aabb)> = Vec::new();
        for round in 0..6000u32 {
            let i = dice.below(list.len().max(1));
            match dice.below(12) {
                0..=4 if list.len() < 700 => {
                    let area = dice.area(20.0);
                    let leaf = tree.insert(area, round, dice.below(2) == 0);
                    list.push((leaf, round, area));
                }
                5 | 6 if !list.is_empty() => tree.remove(list.swap_remove(i).0),
                7 if !list.is_empty() => {
                    list[i].2 = dice.area(20.0);
                    tree.replace(list[i].0, list[i].2, true);
                }
                8 | 9 if !list.is_empty() => {
                    list[i].2 = dice.area(20.0);
                    tree.enlarge(list[i].0, list[i].2);
                }
                10 => {
                    let some = 1 + dice.below(4);
                    for one in list.iter_mut().step_by(some) {
                        one.2 = Aabb::new(one.2.min + Vec3::X, one.2.max + Vec3::X);
                    }
                    let moved: Vec<_> = list.iter().step_by(some).map(|o| (o.0, o.2)).collect();
                    tree.enlarge_all(moved.into_iter());
                }
                11 if dice.below(8) == 0 => tree.rebuild(dice.below(3) == 0),
                _ => {}
            }
            if round % 16 != 0 {
                continue;
            }
            tree.check();
            for &(leaf, item, area) in &list {
                assert_eq!((tree.item(leaf), tree.area_of(leaf)), (item, area));
            }
            let area = dice.area(20.0);
            let mut found = Vec::new();
            assert!(tree.overlapping(&area, |item| {
                found.push(item);
                true
            }));
            let expected = list.iter().filter(|o| o.2.overlaps(area)).map(|o| o.1);
            compare(found, expected.collect());

            let (from, way) = (dice.vec(25.0), dice.vec(1.0));
            let reach = Vec3::splat(dice.range(0.0, 1.0));
            let (line, mut found) = (Line::new(from, way, reach), Vec::new());
            tree.along(&line, 30.0, |item, most| {
                found.push(item);
                most
            });
            let meets = |o: &&(u32, u32, Aabb)| line.enters(o.2.min, o.2.max, 30.0).is_some();
            compare(found, list.iter().filter(meets).map(|o| o.1).collect());

            // The nearest by its box.
            let gap = |o: &Aabb| {
                let d = (o.min - area.max).max(area.min - o.max).max(Vec3::ZERO);
                d.length()
            };
            let mut nearest = f32::INFINITY;
            let of = |item| list.iter().find(|o| o.1 == item).map(|o| gap(&o.2));
            tree.near(&area, f32::INFINITY, |item, most| {
                nearest = nearest.min(of(item).expect("it is in the list"));
                most.min(nearest)
            });
            let expected = list.iter().map(|o| gap(&o.2)).fold(f32::INFINITY, f32::min);
            assert_eq!(nearest, expected);
        }
    }

    fn compare(mut found: Vec<u32>, mut expected: Vec<u32>) {
        found.sort_unstable();
        expected.sort_unstable();
        assert_eq!(found, expected);
    }

    #[test]
    fn a_line_along_the_side_of_a_box_meets_it() {
        let unit = Aabb::new(Vec3::ZERO, Vec3::splat(1.0));
        for (from, way) in [
            (Vec3::new(-1.0, 0.0, 0.0), Vec3::X),
            (Vec3::new(-1.0, 1.0, 1.0), Vec3::X),
            (Vec3::new(2.0, 1.0, 0.5), -Vec3::X),
            (Vec3::new(1.0, 3.0, 0.0), -Vec3::Y),
        ] {
            let line = Line::new(from, way, Vec3::ZERO);
            assert!(line.enters(unit.min, unit.max, 10.0).is_some(), "{from:?}");
            assert!(line.enters(unit.min, unit.max, 0.5).is_none(), "{from:?}");
        }
        let beside = Line::new(Vec3::new(-1.0, 1.001, 0.5), Vec3::X, Vec3::ZERO);
        assert!(beside.enters(unit.min, unit.max, 10.0).is_none());
        // One point as a line: only what it is in.
        let stands = Line::new(Vec3::splat(0.5), Vec3::ZERO, Vec3::ZERO);
        assert_eq!(stands.enters(unit.min, unit.max, 1.0), Some(0.0));
    }

    /// Boxes in the same place, or in a row that doubles, make the most crooked trees.
    #[test]
    fn crooked_trees_lose_nothing() {
        for doubling in [false, true] {
            let mut tree = Tree::new();
            for i in 0..2000u32 {
                let x = if doubling {
                    1.05f32.powi(i as i32)
                } else {
                    0.0
                };
                let area = Aabb::new(Vec3::new(x, 0.0, 0.0), Vec3::new(x, 1.0, 1.0));
                tree.insert(area, i, true);
            }
            for _ in 0..2 {
                tree.check();
                let everything = Aabb::new(Vec3::splat(-1.0), Vec3::splat(f32::INFINITY));
                let mut count = 0;
                tree.overlapping(&everything, |_| {
                    count += 1;
                    true
                });
                assert_eq!(count, 2000);
                tree.rebuild(true);
            }
        }
    }

    /// Ten thousand fall past each other for a while: with the parts that moved built again each step
    /// the tree stays about as good as one built from nothing.
    #[test]
    fn stays_good_while_everything_falls() {
        let mut dice = Dice::new(5);
        let mut tree = Tree::new();
        let mut all: Vec<(u32, Aabb, Vec3)> = (0..10_000)
            .map(|i| {
                let area = dice.area(40.0);
                (tree.insert(area, i, true), area, dice.vec(0.2))
            })
            .collect();
        for step in 0..120 {
            // A third of them each time, as others are still within their larger boxes.
            for (_, area, way) in all.iter_mut().skip(step % 3).step_by(3) {
                *area = Aabb::new(area.min + *way, area.max + *way);
            }
            let moved: Vec<_> = (all.iter().skip(step % 3).step_by(3))
                .map(|o| (o.0, o.1))
                .collect();
            tree.enlarge_all(moved.into_iter());
            tree.rebuild(false);
        }
        tree.check();
        assert!(!tree.has_moved());
        let now = tree.cost();
        tree.rebuild(true);
        let best = tree.cost();
        assert!(now < best * 1.25, "{now} instead of {best}");
    }
}
