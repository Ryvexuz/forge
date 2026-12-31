//! Boxes in a tree, to find what is near without looking at everything.
//!
//! After Box3D's `dynamic_tree.c` (MIT, © Erin Catto): two children always lie next to each other, so
//! one read brings both, and what moved is marked up to the root, so that only marked branches are
//! searched for new pairs and built again. Unlike there, a branch knows how many leaves it has, so that
//! several threads can build at once: each knows where in memory its part goes.

use std::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::NONE;
use crate::math::{Aabb, Vec3};
use crate::shared::fetch_whole;
use crate::simd::Four;

const LEAF: u32 = 1 << 31;
/// It moved, or something below it did, since [`Tree::rebuild`] or [`Tree::forget_moves`].
const MOVED: u32 = 1 << 30;
const INDEX: u32 = MOVED - 1;
/// A place without a node. It counts as a leaf, and its box overlaps nothing.
const EMPTY: Node = Node {
    low: Four::of(Vec3::splat(f32::INFINITY), f32::from_bits(LEAF | INDEX)),
    high: Four::of(Vec3::splat(f32::NEG_INFINITY), f32::from_bits(NONE)),
};

/// Two registers, written and read as a whole: a processor waits when it reads at once what was just
/// written in pieces.
#[derive(Debug, Clone, Copy)]
#[repr(C, align(32))]
pub(crate) struct Node {
    /// Behind the box: the number of a leaf, or where the first of the two children is; and the two
    /// marks.
    low: Four,
    /// Behind the box: what a leaf stands for, or how many leaves a branch has.
    high: Four,
}

const _: () = assert!(size_of::<Node>() == 32);

impl Node {
    #[inline]
    fn leaf(area: Aabb, leaf: u32, item: u32, moved: bool) -> Self {
        let link = leaf | LEAF | if moved { MOVED } else { 0 };
        Self {
            low: Four::of(area.min, f32::from_bits(link)),
            high: Four::of(area.max, f32::from_bits(item)),
        }
    }

    /// What is above the two at `pair`.
    #[inline]
    fn above(nodes: &[Self], pair: u32) -> Self {
        Self::joining(&nodes[pair as usize], &nodes[pair as usize + 1], pair)
    }

    /// What is above two that are at `pair`.
    #[inline(always)]
    fn joining(a: &Self, b: &Self, pair: u32) -> Self {
        let link = pair | (a.link() | b.link()) & MOVED;
        let leaves = a.leaves() + b.leaves();
        Self {
            low: a.low.min(b.low).with_last(f32::from_bits(link)),
            high: a.high.max(b.high).with_last(f32::from_bits(leaves)),
        }
    }

    #[inline(always)]
    fn link(&self) -> u32 {
        self.low.to_array()[3].to_bits()
    }

    #[inline(always)]
    fn set_link(&mut self, link: u32) {
        self.low = self.low.with_last(f32::from_bits(link));
    }

    #[inline(always)]
    fn mark(&mut self) {
        self.set_link(self.link() | MOVED);
    }

    #[inline(always)]
    fn forget(&mut self) {
        self.set_link(self.link() & !MOVED);
    }

    /// What a leaf stands for.
    #[inline(always)]
    pub fn item(&self) -> u32 {
        self.high.to_array()[3].to_bits()
    }

    #[inline(always)]
    fn leaves(&self) -> u32 {
        if self.is_leaf() { 1 } else { self.item() }
    }

    #[inline]
    pub fn area(&self) -> Aabb {
        Aabb::new(self.low.vec(), self.high.vec())
    }

    #[inline(always)]
    fn set_area(&mut self, area: &Aabb) {
        self.low = Four::of(area.min, f32::from_bits(self.link()));
        self.high = Four::of(area.max, f32::from_bits(self.item()));
    }

    /// Its box as one to hold others against.
    #[inline(always)]
    pub fn sides(&self) -> Sides {
        Sides {
            low: self.low,
            high: self.high,
        }
    }

    #[inline]
    pub fn is_leaf(&self) -> bool {
        self.link() & LEAF != 0
    }

    #[inline]
    pub fn moved(&self) -> bool {
        self.link() & MOVED != 0
    }

    #[inline]
    pub fn index(&self) -> u32 {
        self.link() & INDEX
    }

    fn is_empty(&self) -> bool {
        self.link() | MOVED == EMPTY.link() | MOVED
    }
}

/// A box, ready to be held against many others. What the fourth lanes have in them means nothing.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sides {
    low: Four,
    high: Four,
}

impl Sides {
    #[inline]
    pub fn of(area: &Aabb) -> Self {
        Self {
            low: Four::of(area.min, 0.0),
            high: Four::of(area.max, 0.0),
        }
    }

    #[inline(always)]
    pub fn overlap(&self, o: &Self) -> bool {
        self.low.at_most(o.high) & o.low.at_most(self.high) & 7 == 7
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

    /// What [`Stack::pop`] would give.
    #[inline]
    pub fn last(&self) -> Option<T> {
        let near = || self.near[..self.count].last();
        self.more.last().or_else(near).copied()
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
    /// Where it begins, with how far around it things are met taken off and added.
    from: [Four; 2],
    /// One divided by each part of its direction.
    per: Four,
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
        // As much more as is lost by rounding, so that what runs right along a side meets it.
        let reach = reach + (from.abs() + reach) * (2.0 * f32::EPSILON) + Vec3::splat(1e-9);
        Self {
            from: [Four::of(from + reach, 0.0), Four::of(from - reach, 0.0)],
            per: Four::of(Vec3::new(per(way.x), per(way.y), per(way.z)), 0.0),
        }
    }

    /// What to take off the low and the high sides of boxes, and what to multiply that with, to get where
    /// it crosses them.
    #[inline(always)]
    pub(crate) fn parts(&self) -> [[f32; 4]; 3] {
        [self.from[0], self.from[1], self.per].map(Four::to_array)
    }

    /// Where it enters the box, if it does before `most`. Zero if it begins inside.
    #[inline(always)]
    pub(crate) fn enters(&self, sides: &Sides, most: f32) -> Option<f32> {
        let a = (sides.low - self.from[0]) * self.per;
        let b = (sides.high - self.from[1]) * self.per;
        let (near, far) = (a.min(b).vec(), a.max(b).vec());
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
    places: Places,
    free_leaves: Vec<u32>,
    count: usize,
    /// Whether all children come after their parents, so that one pass from the back serves for
    /// everything that has to go from below to above.
    ordered: bool,
    spare: Vec<Node>,
    kept: Vec<Node>,
    middles: Vec<Middle>,
}

/// Which node each leaf is. Threads that build different branches write it at once, each its own
/// leaves.
#[derive(Debug, Default)]
struct Places(Vec<AtomicU32>);

impl Clone for Places {
    fn clone(&self) -> Self {
        let all = (0..self.0.len() as u32).map(|leaf| AtomicU32::new(self.get(leaf)));
        Self(all.collect())
    }
}

impl Places {
    #[inline(always)]
    fn get(&self, leaf: u32) -> u32 {
        self.0[leaf as usize].load(Ordering::Relaxed)
    }

    #[inline(always)]
    fn set(&self, leaf: u32, at: u32) {
        self.0[leaf as usize].store(at, Ordering::Relaxed);
    }
}

/// Twice the middle of the box of a node that is kept, and which one it is.
#[derive(Debug, Clone, Copy)]
#[repr(C)]
struct Middle {
    at: Vec3,
    kept: u32,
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
        let place = self.places.get(leaf);
        debug_assert!(place != NONE, "leaf {leaf} was removed");
        place as usize
    }

    pub fn item(&self, leaf: u32) -> u32 {
        self.nodes[self.place(leaf)].item()
    }

    pub fn area_of(&self, leaf: u32) -> Aabb {
        self.nodes[self.place(leaf)].area()
    }

    /// A tree of these boxes, each with what it stands for. The first is leaf 0, and so on.
    pub(crate) fn of(leaves: &[(u32, Aabb)]) -> Self {
        let mut tree = Self::default();
        tree.insert_all(leaves, false, |_, _| ());
        tree
    }

    /// [`Tree::insert`] for all of these, each with what it stands for. Says for each of those which leaf it is.
    /// Many are made into a new tree with those that are there, which takes an eighth of the time for each.
    pub(crate) fn insert_all(
        &mut self,
        leaves: &[(u32, Aabb)],
        moved: bool,
        mut each: impl FnMut(u32, u32),
    ) {
        if leaves.len() < 8 || leaves.len() * 4 < self.count {
            for &(item, area) in leaves {
                each(item, self.insert(area, item, moved));
            }
            return;
        }
        let mut new = Vec::with_capacity(leaves.len());
        for &(item, area) in leaves {
            let leaf = self.new_leaf();
            new.push(Node::leaf(area, leaf, item, moved));
            each(item, leaf);
        }
        self.count += new.len();
        let there = |node: &&Node| node.is_leaf() && !node.is_empty();
        let old = self.nodes.iter().filter(there).copied();
        let next = Next {
            all: true,
            count: self.count,
            nodes: &self.nodes,
            places: &self.places,
            spare: &mut self.spare,
            parents: &mut self.parents,
            kept: &mut self.kept,
            middles: &mut self.middles,
        };
        next.join(old.chain(new));
        self.take_over();
    }

    /// One more than the largest number of a leaf that there may be.
    pub(crate) fn most_leaves(&self) -> u32 {
        self.places.0.len() as u32
    }

    /// The box of each leaf with a number in there, and what it stands for.
    pub(crate) fn leaves(&self, numbers: Range<u32>) -> impl Iterator<Item = (u32, Aabb)> {
        /// They lie scattered in memory. Far enough ahead for that to answer.
        const AHEAD: u32 = 16;
        let there = |leaf: u32| {
            let place = self.places.0.get(leaf as usize)?;
            self.nodes.get(place.load(Ordering::Relaxed) as usize)
        };
        numbers.filter_map(move |leaf| {
            there(leaf + AHEAD).into_iter().for_each(fetch_whole);
            there(leaf).map(|node| (node.item(), node.area()))
        })
    }

    /// Adds a box that stands for `item` and gives the number of its leaf.
    pub fn insert(&mut self, area: Aabb, item: u32, moved: bool) -> u32 {
        let leaf = self.new_leaf();
        self.hang(Node::leaf(area, leaf, item, moved), true);
        self.count += 1;
        leaf
    }

    fn new_leaf(&mut self) -> u32 {
        self.free_leaves.pop().unwrap_or_else(|| {
            self.places.0.push(AtomicU32::new(NONE));
            self.places.0.len() as u32 - 1
        })
    }

    pub fn remove(&mut self, leaf: u32) {
        self.unhang(leaf);
        self.places.set(leaf, NONE);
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
        node.set_area(&area);
        node.mark();
        let mut fits = false;
        while self.parents[at] != NONE {
            at = self.parents[at] as usize;
            let node = &mut self.nodes[at];
            fits = fits || within(&area, &node.area());
            if fits && node.moved() {
                break;
            }
            if !fits {
                node.set_area(&around(&node.area(), &area));
            }
            node.mark();
        }
    }

    /// [`Tree::enlarge`] for `count` at once.
    pub fn enlarge_all(&mut self, count: usize, all: impl Iterator<Item = (u32, Aabb)>) {
        // One pass over the whole tree is cheaper than many ways up.
        if !self.ordered || count * 8 < self.count {
            return all.for_each(|(leaf, area)| self.enlarge(leaf, area));
        }
        for (leaf, area) in all {
            let at = self.place(leaf);
            let node = &mut self.nodes[at];
            node.set_area(&area);
            node.mark();
        }
        for at in (0..self.nodes.len()).rev() {
            let node = self.nodes[at];
            if node.is_leaf() {
                continue;
            }
            let pair = node.index() as usize;
            if self.nodes[pair].moved() | self.nodes[pair + 1].moved() {
                self.nodes[at] = Node::above(&self.nodes, node.index());
            }
        }
    }

    /// Marks a leaf as if it had moved.
    pub fn mark(&mut self, leaf: u32) {
        let mut at = self.place(leaf);
        while !self.nodes[at].moved() {
            self.nodes[at].mark();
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
                node.forget();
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
            self.places.set(node.index(), at);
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
        // Where two boxes on top of each other stay as they are, nothing above has a reason to turn.
        let mut same = 0;
        while at != NONE {
            if rotate && same < 2 {
                self.rotate(at);
            }
            let node = self.nodes[at as usize];
            let new = Node::above(&self.nodes, node.index());
            same = if new.area() == node.area() {
                same + 1
            } else {
                0
            };
            self.nodes[at as usize] = new;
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
                    ((node.low + node.high).vec() - middle).length_sq()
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
        let next = self.renew(all);
        if let Some(next) = next {
            next.build();
            self.take_over();
        }
    }

    /// The first half of [`Tree::rebuild`]: the nodes as they are, for others to look at meanwhile, and
    /// what makes the next ones out of them, if anything is to do. [`Tree::take_over`] is the other half.
    pub(crate) fn renew(&mut self, all: bool) -> Option<Next<'_>> {
        let need = self.count > 0 && (all || self.has_moved() || !self.ordered);
        need.then_some(Next {
            all,
            count: self.count,
            nodes: &self.nodes,
            places: &self.places,
            spare: &mut self.spare,
            parents: &mut self.parents,
            kept: &mut self.kept,
            middles: &mut self.middles,
        })
    }

    /// The nodes that [`Next::build`] made become those of the tree.
    pub(crate) fn take_over(&mut self) {
        std::mem::swap(&mut self.nodes, &mut self.spare);
        self.free_pair = None;
        self.ordered = true;
    }

    /// Calls `each` with every item whose box overlaps `area`, until it says no. Says whether it went
    /// through all of them.
    #[inline]
    pub fn overlapping(&self, area: &Aabb, mut each: impl FnMut(u32) -> bool) -> bool {
        if self.count == 0 {
            return true;
        }
        let area = Sides::of(area);
        let root = &self.nodes[0];
        if root.is_leaf() {
            // Next to it is nothing, and the box of nothing would overlap one without end.
            return !root.sides().overlap(&area) || each(root.item());
        }
        let mut left = Stack::new(0);
        left.push(root.index());
        while let Some(pair) = left.pop() {
            for node in &self.nodes[pair as usize..][..2] {
                if !node.sides().overlap(&area) {
                } else if !node.is_leaf() {
                    left.push(node.index());
                } else if !each(node.item()) {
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
            if line.enters(&root.sides(), most).is_some() {
                each(root.item(), most);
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
            let at = [0, 1].map(|i| line.enters(&both[i].sides(), most));
            let later = at[0] > at[1];
            // The nearer first: leaves at once, branches as the last that is put aside.
            for i in [usize::from(later), usize::from(!later)] {
                if let Some(enters) = at[i]
                    && both[i].is_leaf()
                    && enters <= most
                {
                    most = each(both[i].item(), most);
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
        let area = Sides::of(area);
        let gap = |node: &Node| {
            let sides = node.sides();
            let apart = (sides.low - area.high).max(area.low - sides.high);
            apart.max(Four::new([0.0; 4])).vec().length_sq()
        };
        let mut left = Stack::new((0, 0.0));
        left.push((0, gap(&self.nodes[0])));
        while let Some((at, gap_sq)) = left.pop() {
            if gap_sq > most * most {
                continue;
            }
            let node = &self.nodes[at as usize];
            if node.is_leaf() {
                most = each(node.item(), most);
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

/// What makes the next nodes of a tree while others still look at those it has.
pub(crate) struct Next<'a> {
    all: bool,
    count: usize,
    nodes: &'a [Node],
    places: &'a Places,
    spare: &'a mut Vec<Node>,
    parents: &'a mut Vec<u32>,
    kept: &'a mut Vec<Node>,
    middles: &'a mut Vec<Middle>,
}

impl Next<'_> {
    pub fn build(self) {
        let (nodes, all) = (self.nodes, self.all);
        let mut left = Stack::new(0);
        left.push(0);
        self.join(std::iter::from_fn(|| {
            loop {
                let mut node = nodes[left.pop()? as usize];
                if node.is_leaf() || !all && !node.moved() {
                    node.forget();
                    return Some(node);
                }
                left.push(node.index() + 1);
                left.push(node.index());
            }
        }));
    }

    /// Makes one tree of all these, which stay as they are.
    fn join(self, kept: impl Iterator<Item = Node>) {
        self.kept.clear();
        self.middles.clear();
        for node in kept {
            self.middles.push(Middle {
                at: (node.low + node.high).vec(),
                kept: self.kept.len() as u32,
            });
            self.kept.push(node);
        }
        // All of it is written below, but for what belongs to the root.
        self.spare.resize(2 * self.count, EMPTY);
        self.parents.resize(2 * self.count, NONE);
        self.spare[1] = EMPTY;
        self.parents[..2].fill(NONE);
        let grower = Grower {
            nodes: self.nodes,
            places: self.places,
            kept: self.kept,
        };
        let plot = Plot {
            at: 0,
            first: 2,
            nodes: &mut self.spare[2..],
            parents: &mut self.parents[2..],
        };
        self.spare[0] = grower.grow(self.middles, plot);
    }
}

/// Where a branch goes: its own node, and the room for all those below it.
struct Plot<'a> {
    at: u32,
    /// The number of the first node in there.
    first: u32,
    nodes: &'a mut [Node],
    parents: &'a mut [u32],
}

struct Grower<'a> {
    nodes: &'a [Node],
    places: &'a Places,
    kept: &'a [Node],
}

impl Grower<'_> {
    /// Builds a branch out of what is kept and gives the node that goes to `plot.at`.
    fn grow(&self, middles: &mut [Middle], plot: Plot) -> Node {
        let count = middles.len();
        if let [one] = middles {
            return self.carry_over(self.kept[one.kept as usize], plot);
        }
        let half = split(middles);
        let (low, high) = middles.split_at_mut(half);
        // So many leaves go to the lower side. If nothing larger is kept, they need no counting.
        let leaves = if plot.nodes.len() == 2 * (count - 1) {
            low.len()
        } else {
            let leaves = |one: &Middle| self.kept[one.kept as usize].leaves() as usize;
            low.iter().map(leaves).sum()
        };
        let Plot {
            at,
            first,
            nodes,
            parents,
        } = plot;
        let (pair, nodes) = nodes.split_at_mut(2);
        let (up, parents) = parents.split_at_mut(2);
        let room = 2 * (leaves - 1);
        let (nodes_low, nodes_high) = nodes.split_at_mut(room);
        let (parents_low, parents_high) = parents.split_at_mut(room);
        let one = Plot {
            at: first,
            first: first + 2,
            nodes: nodes_low,
            parents: parents_low,
        };
        let two = Plot {
            at: first + 1,
            first: first + 2 + room as u32,
            nodes: nodes_high,
            parents: parents_high,
        };
        let (one, two) = (self.grow(low, one), self.grow(high, two));
        up.fill(at);
        pair.copy_from_slice(&[one, two]);
        Node::joining(&one, &two, first)
    }

    /// A leaf, or a branch of the old tree as it is.
    fn carry_over(&self, mut top: Node, plot: Plot) -> Node {
        if top.is_leaf() {
            self.places.set(top.index(), plot.at);
            return top;
        }
        let mut left = Stack::new((0, 0));
        left.push((top.index(), plot.at));
        let mut next = plot.first;
        while let Some((old, up)) = left.pop() {
            let pair = next;
            next += 2;
            match up.checked_sub(plot.first) {
                Some(inside) => plot.nodes[inside as usize].set_link(pair),
                None => top.set_link(pair),
            }
            let to = (pair - plot.first) as usize;
            plot.parents[to..][..2].fill(up);
            for side in [1, 0] {
                let node = self.nodes[old as usize + side];
                plot.nodes[to + side] = node;
                if node.is_leaf() {
                    self.places.set(node.index(), pair + side as u32);
                } else {
                    left.push((node.index(), pair + side as u32));
                }
            }
        }
        top
    }
}

/// Puts those on the lower side of the middle of their longest extent first and says how many they are;
/// half of them if that would leave one side without any.
fn split(middles: &mut [Middle]) -> usize {
    let count = middles.len();
    if count <= 2 {
        return count / 2;
    }
    let lanes = |m: &Middle| Four::of(m.at, f32::from_bits(m.kept));
    let first = lanes(&middles[0]);
    let (min, max) = middles.iter().fold((first, first), |(min, max), m| {
        (min.min(lanes(m)), max.max(lanes(m)))
    });
    let (min, max) = (min.vec(), max.vec());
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

/// Every one is moved, needed or not: which side it belongs to cannot be guessed, so jumps cost more.
#[inline(always)]
fn divide(items: &mut [Middle], below: impl Fn(Vec3) -> bool) -> usize {
    let mut end = 0;
    for i in 0..items.len() {
        let at = items[i].at;
        items.swap(i, end);
        end += usize::from(below(at));
    }
    end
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
                    assert_eq!(self.places.get(node.index()), at);
                    seen += 1;
                    continue;
                }
                let pair = node.index();
                assert!(pair >= 2 && pair.is_multiple_of(2) && (!self.ordered || at < pair));
                let children = &self.nodes[pair as usize..][..2];
                assert_eq!(node.moved(), children.iter().any(Node::moved));
                assert_eq!(node.item(), children.iter().map(Node::leaves).sum::<u32>());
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
            match dice.below(13) {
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
                    tree.enlarge_all(moved.len(), moved.into_iter());
                }
                11 if dice.below(8) == 0 => tree.rebuild(dice.below(3) == 0),
                12 if dice.below(8) == 0 => {
                    let count = [3, 20, 200][dice.below(3)];
                    let new: Vec<_> = (0..count)
                        .map(|i| (100_000 + round * 1000 + i, dice.area(20.0)))
                        .collect();
                    let moved = dice.below(2) == 0;
                    tree.insert_all(&new, moved, |item, leaf| {
                        list.push((leaf, item, Aabb::EMPTY));
                    });
                    let at = list.len() - new.len();
                    for (one, &(item, area)) in list[at..].iter_mut().zip(&new) {
                        assert_eq!(one.1, item);
                        one.2 = area;
                    }
                }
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
            let meets = |o: &&(u32, u32, Aabb)| line.enters(&Sides::of(&o.2), 30.0).is_some();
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
            assert!(line.enters(&Sides::of(&unit), 10.0).is_some(), "{from:?}");
            assert!(line.enters(&Sides::of(&unit), 0.5).is_none(), "{from:?}");
        }
        let beside = Line::new(Vec3::new(-1.0, 1.001, 0.5), Vec3::X, Vec3::ZERO);
        assert!(beside.enters(&Sides::of(&unit), 10.0).is_none());
        // One point as a line: only what it is in.
        let stands = Line::new(Vec3::splat(0.5), Vec3::ZERO, Vec3::ZERO);
        assert_eq!(stands.enters(&Sides::of(&unit), 1.0), Some(0.0));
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
            tree.enlarge_all(moved.len(), moved.into_iter());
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
