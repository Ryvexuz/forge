//! A tree with eight boxes in each node, for lines.
//!
//! A line through a [`Tree`] of a hundred thousand boxes comes to forty pairs of nodes, and what takes the
//! time is waiting for each of them to come out of memory. Here it comes to eight nodes of two lines of
//! the cache. The answers are the same with and without it.
//!
//! It takes a while to make, so that goes on beside the game. A step only copies some of the leaves;
//! when it has them all, a thread that no step waits for puts them in order. What comes and goes
//! meanwhile is written down and done to the new tree afterwards, again some of it in each step, and only
//! then do lines go through it. Until then they have the one before, or the other tree.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};

use threads::{Later, Pool};

use crate::NONE;
use crate::math::{Aabb, Vec3};
use crate::shared::fetch_whole;
use crate::simd::{Wide, on_widest};
use crate::tree::{Line, Stack, Tree, within};

/// Up to eight boxes in another one, rounded outwards to steps of a byte.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub(crate) struct Boxes {
    /// The corner of the box around them, and how much one step is along each axis.
    pub low: [f32; 3],
    pub step: [f32; 3],
    /// `min.x`, `min.y`, `min.z`, `max.x`, `max.y`, `max.z` of all eight.
    pub sides: [[u8; 8]; 6],
}

impl Boxes {
    pub const EMPTY: Self = Self {
        low: [0.0; 3],
        step: [0.0; 3],
        sides: [[0; 8]; 6],
    };

    pub fn around(areas: &[Aabb]) -> Self {
        let all = areas.iter().fold(Aabb::EMPTY, |all, &area| all.union(area));
        let mut boxes = Self {
            low: all.min.to_array(),
            ..Self::EMPTY
        };
        let high = all.max.to_array();
        for axis in 0..3 {
            let low = boxes.low[axis];
            let mut step = (high[axis] - low) / 255.0;
            while low + step * 255.0 < high[axis] {
                step = step.next_up().max(step * (1.0 + f32::EPSILON));
            }
            boxes.step[axis] = step;
        }
        for (i, area) in areas.iter().enumerate() {
            boxes.put(i, area);
        }
        boxes
    }

    /// Another box at a place. It has to be inside of the box around all.
    #[inline]
    fn put(&mut self, i: usize, area: &Aabb) {
        let (min, max) = (area.min.to_array(), area.max.to_array());
        for axis in 0..3 {
            let (low, step) = (self.low[axis], self.step[axis]);
            if step == 0.0 {
                continue;
            }
            let (min, max) = (min[axis], max[axis]);
            // Searches work out the box in the same way, so what holds here holds there.
            let at = |byte: u8| low + step * f32::from(byte);
            let mut byte = ((min - low) / step).clamp(0.0, 255.0) as u8;
            while byte > 0 && at(byte) > min {
                byte -= 1;
            }
            self.sides[axis][i] = byte;
            let mut byte = ((max - low) / step).ceil().clamp(0.0, 255.0) as u8;
            while byte < 255 && at(byte) < max {
                byte += 1;
            }
            self.sides[axis + 3][i] = byte;
        }
    }

    /// The box around all of them.
    fn whole(&self) -> Aabb {
        let high = |axis: usize| self.low[axis] + self.step[axis] * 255.0;
        Aabb::new(
            Vec3::from_array(self.low),
            Vec3::new(high(0), high(1), high(2)),
        )
    }

    /// The box at a place, as large as it is stored.
    fn at(&self, i: usize) -> Aabb {
        let side =
            |side: usize| self.low[side % 3] + self.step[side % 3] * f32::from(self.sides[side][i]);
        Aabb::new(
            Vec3::new(side(0), side(1), side(2)),
            Vec3::new(side(3), side(4), side(5)),
        )
    }

    /// One side of all eight, as large as they are stored.
    #[inline(always)]
    pub fn side<W: Wide>(&self, side: usize) -> W {
        let axis = side % 3;
        let bytes = W::from_array(self.sides[side].map(f32::from));
        W::all(self.low[axis]).add(W::all(self.step[axis]).mul(bytes))
    }
}

/// This link leads to no node: the rest of it is what a leaf stands for.
const LEAF: u32 = 1 << 31;

#[derive(Debug, Clone, Copy)]
#[repr(C, align(64))]
struct Node {
    boxes: Boxes,
    links: [u32; 8],
    /// A bit for each place that has something.
    used: u32,
    /// The [`Spot`] that leads here. The first node has none.
    up: Spot,
}

const _: () = assert!(size_of::<Node>() == 128);

/// A place in a node: eight times its number, and which of the eight.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Spot(u32);

impl Spot {
    const NONE: Self = Self(NONE);

    fn new(node: usize, i: usize) -> Self {
        Self((node << 3 | i) as u32)
    }

    fn node(self) -> usize {
        self.0 as usize >> 3
    }

    fn i(self) -> usize {
        self.0 as usize & 7
    }
}

/// What is left of the way of a line.
struct Search {
    /// Where it enters what is there, and what that is. The nearest of each node lies on top.
    left: Stack<(f32, u32)>,
    most: f32,
}

/// See the top of the file. No two leaves may stand for the same.
#[derive(Debug, Default)]
pub(crate) struct Eights {
    /// What lines go through. Nothing as long as it does not pay.
    now: Nodes,
    /// The one after it, while that is made.
    next: Option<Next>,
    /// What came, with its box, or went since that began, and is not done to it.
    news: VecDeque<(u32, Option<Aabb>)>,
    /// How much of that came since the last step.
    fresh: usize,
    /// How many lines went through the other tree because this was not there.
    asked: AtomicU32,
}

#[derive(Debug)]
enum Next {
    /// All leaves of the other tree up to this number.
    Copying(u32, Vec<(u32, Aabb)>),
    Building(Later<Nodes>),
    Following(Nodes),
}

/// A copy makes the next one by itself.
impl Clone for Eights {
    fn clone(&self) -> Self {
        Self {
            now: self.now.clone(),
            asked: AtomicU32::new(self.asked.load(Ordering::Relaxed)),
            ..Self::default()
        }
    }
}

/// So many boxes are put in order for each line that was asked for: about what it saves.
const PAYS: usize = 64;
/// In each step so many leaves are copied at most, …
const COPIED: u32 = 4096;
/// … or so many that came or went done to the new tree, and two for each that comes meanwhile.
const FOLLOWED: usize = 64;

impl Eights {
    pub fn is_there(&self) -> bool {
        self.now.is_there()
    }

    /// So many lines went through the other tree because this was not there.
    pub fn missed(&self, lines: u32) {
        // Beyond that nobody needs to know, and threads would only get in each other's way.
        if self.asked.load(Ordering::Relaxed) < 1 << 20 {
            self.asked.fetch_add(lines, Ordering::Relaxed);
        }
    }

    /// Goes on for a step with what is to be made: the first one if enough lines were asked for, and
    /// another if much has changed since.
    pub fn think(&mut self, tree: &Tree) {
        let fresh = std::mem::take(&mut self.fresh);
        let pays = !self.is_there() && *self.asked.get_mut() as usize * PAYS > tree.len();
        // It is quicker to begin again than to do all that to it.
        let late = self.news.len() > tree.len() + FOLLOWED;
        if (self.next.is_none() || late) && (pays || late || self.now.changes > tree.len()) {
            self.news.clear();
            let leaves = Vec::with_capacity(tree.len());
            self.next = (!tree.is_empty()).then_some(Next::Copying(0, leaves));
        }
        self.next = match self.next.take() {
            None => None,
            Some(Next::Copying(from, mut leaves)) => {
                let to = from + COPIED;
                leaves.extend(tree.leaves(from..to));
                Some(if to < tree.most_leaves() {
                    Next::Copying(to, leaves)
                } else {
                    Next::Building(Pool::beside().later(move || Nodes::of(&leaves)))
                })
            }
            Some(Next::Building(later)) if later.is_done() => Some(Next::Following(later.wait())),
            Some(Next::Building(later)) => Some(Next::Building(later)),
            Some(Next::Following(mut nodes)) => {
                let some = (FOLLOWED + 2 * fresh).min(self.news.len());
                for (item, area) in self.news.drain(..some) {
                    nodes.change(item, area.as_ref());
                }
                if self.news.is_empty() {
                    let old = std::mem::replace(&mut self.now, nodes);
                    // Giving back so much memory takes a while too.
                    drop(Pool::beside().later(move || drop(old)));
                    None
                } else {
                    Some(Next::Following(nodes))
                }
            }
        };
    }

    fn tell(&mut self, item: u32, area: Option<&Aabb>) {
        if self.next.is_some() {
            self.news.push_back((item, area.copied()));
            self.fresh += 1;
        }
        if self.is_there() {
            self.now.change(item, area);
        }
    }

    /// The other tree has a new leaf, or one with another box.
    pub fn insert(&mut self, item: u32, area: &Aabb) {
        self.tell(item, Some(area));
    }

    /// The leaf went out of the other tree.
    pub fn remove(&mut self, item: u32) {
        self.tell(item, None);
    }

    /// [`Tree::along`].
    #[inline]
    pub fn along(&self, line: &Line, most: f32, mut each: impl FnMut(u32, f32) -> f32) {
        let mut search = Search::new(most);
        while let Some(item) = next(&self.now.nodes, line, &mut search) {
            search.most = each(item, search.most);
            if search.most < 0.0 {
                return;
            }
        }
    }
}

/// The tree itself.
#[derive(Debug, Clone, Default)]
struct Nodes {
    nodes: Vec<Node>,
    free: Vec<u32>,
    /// Where the leaf for each item is.
    spots: Vec<Spot>,
    /// How many leaves came and went since it was made. It only gets worse by that.
    changes: usize,
}

/// A part of the other tree that becomes a node here, and where that hangs.
#[derive(Debug, Clone, Copy)]
struct Task {
    from: u32,
    up: Spot,
}

impl Nodes {
    fn is_there(&self) -> bool {
        !self.nodes.is_empty()
    }

    fn of(leaves: &[(u32, Aabb)]) -> Self {
        let mut all = Self::default();
        if leaves.is_empty() {
            return all;
        }
        let tree = Tree::of(leaves);
        let first = Task {
            from: 0,
            up: Spot::NONE,
        };
        let mut left = vec![first];
        while let Some(task) = left.pop() {
            all.open(&tree, task, |task| left.push(task));
        }
        all
    }

    /// Makes a node out of the largest eight parts of the tree there. `later` gets those that are
    /// branches themselves.
    fn open(&mut self, tree: &Tree, Task { from, up }: Task, mut later: impl FnMut(Task)) {
        let below = tree.nodes();
        let at = self.nodes.len();
        if at > 0 {
            self.nodes[up.node()].links[up.i()] = at as u32;
        }
        const NOT: f32 = f32::NEG_INFINITY;
        let (mut places, mut sizes, mut count) = ([from; 8], [NOT; 8], 1);
        if !below[from as usize].is_leaf() {
            sizes[0] = 0.0;
        }
        while count < 8 {
            let largest = (1..count).fold(0, |a, b| if sizes[b] > sizes[a] { b } else { a });
            if sizes[largest] == NOT {
                break;
            }
            let pair = below[places[largest] as usize].index();
            for (i, child) in [(largest, pair), (count, pair + 1)] {
                let node = &below[child as usize];
                places[i] = child;
                sizes[i] = if node.is_leaf() {
                    NOT
                } else {
                    node.area().surface_area()
                };
            }
            count += 1;
        }
        let nodes = places.map(|place| &below[place as usize]);
        let mut links = [0; 8];
        for i in 0..count {
            let spot = Spot::new(at, i);
            if nodes[i].is_leaf() {
                links[i] = nodes[i].item() | LEAF;
                self.settle(nodes[i].item(), spot);
            } else {
                later(Task {
                    from: places[i],
                    up: spot,
                });
            }
        }
        self.nodes.push(Node {
            boxes: Boxes::around(&nodes.map(|node| node.area())[..count]),
            links,
            used: (1 << count) - 1,
            up,
        });
    }

    /// The leaf has this box from now on, or is none any more. It may not have been there.
    fn change(&mut self, item: u32, area: Option<&Aabb>) {
        let there = self.spots.get(item as usize);
        if there.is_some_and(|&spot| spot != Spot::NONE) {
            self.remove(item);
        }
        if let Some(area) = area {
            self.insert(item, area);
        }
    }

    fn settle(&mut self, item: u32, spot: Spot) {
        let item = item as usize;
        if self.spots.len() <= item {
            self.spots.resize(item + 1, Spot::NONE);
        }
        self.spots[item] = spot;
    }

    fn insert(&mut self, item: u32, area: &Aabb) {
        if self.nodes.is_empty() {
            self.nodes.push(Node {
                boxes: Boxes::EMPTY,
                links: [0; 8],
                used: 0,
                up: Spot::NONE,
            });
        }
        self.changes += 1;
        let mut at = 0;
        let spot = loop {
            let node = &mut self.nodes[at];
            let (mut best, mut least) = (None, f32::INFINITY);
            for i in 0..8 {
                if node.used >> i & 1 != 0 {
                    let there = node.boxes.at(i);
                    let grows = there.union(*area).surface_area() - there.surface_area();
                    if grows < least {
                        (best, least) = (Some(i), grows);
                    }
                }
            }
            let free = node.used.trailing_ones() as usize;
            let inside = best.filter(|_| least <= 0.0);
            if let Some(i) = inside.filter(|&i| node.links[i] & LEAF == 0) {
                at = node.links[i] as usize;
            } else if free < 8 {
                node.set(free, area);
                node.used |= 1 << free;
                break Spot::new(at, free);
            } else {
                // All eight are taken, so there is a best one.
                let i = best.unwrap_or(0);
                let (link, there) = (node.links[i], node.boxes.at(i));
                node.set(i, &there.union(*area));
                if link & LEAF == 0 {
                    at = link as usize;
                    continue;
                }
                // A leaf moves down beside the new one.
                let below = self.new_node(Node {
                    boxes: Boxes::around(&[there, *area]),
                    links: [link, 0, 0, 0, 0, 0, 0, 0],
                    used: 0b11,
                    up: Spot::new(at, i),
                });
                self.nodes[at].links[i] = below as u32;
                self.settle(link & !LEAF, Spot::new(below, 0));
                break Spot::new(below, 1);
            }
        };
        self.nodes[spot.node()].links[spot.i()] = item | LEAF;
        self.settle(item, spot);
    }

    fn remove(&mut self, item: u32) {
        self.changes += 1;
        let mut spot = std::mem::replace(&mut self.spots[item as usize], Spot::NONE);
        loop {
            let node = &mut self.nodes[spot.node()];
            node.used &= !(1 << spot.i());
            if node.used != 0 || node.up == Spot::NONE {
                return;
            }
            // An empty node goes as well.
            self.free.push(spot.node() as u32);
            spot = node.up;
        }
    }

    fn new_node(&mut self, node: Node) -> usize {
        if let Some(at) = self.free.pop() {
            self.nodes[at as usize] = node;
            return at as usize;
        }
        self.nodes.push(node);
        self.nodes.len() - 1
    }
}

impl Node {
    /// Another box at a place, if need be with a larger one around all.
    fn set(&mut self, i: usize, area: &Aabb) {
        if within(area, &self.boxes.whole()) {
            return self.boxes.put(i, area);
        }
        let areas = std::array::from_fn::<_, 8, _>(|k| {
            if k != i && self.used >> k & 1 != 0 {
                self.boxes.at(k)
            } else {
                *area
            }
        });
        self.boxes = Boxes::around(&areas);
    }
}

/// So many lines take turns: while one waits for its next node, the others go on.
pub(crate) const PACKET: usize = 32;

/// Several lines on their way through the same tree.
pub(crate) struct Packet {
    searches: [Search; PACKET],
    /// A bit for each that has not come to its end.
    busy: u32,
}

impl Packet {
    pub fn new(most: [f32; PACKET]) -> Self {
        Self {
            searches: most.map(Search::new),
            busy: u32::MAX,
        }
    }

    /// Follows each line to the next leaf whose box it comes to. Gives the lines that came to one and
    /// what the leaves stand for; none if all lines are at their end.
    pub fn go(&mut self, eights: &Eights, lines: &[Line; PACKET]) -> ([(u8, u32); PACKET], usize) {
        go(&eights.now.nodes, lines, self)
    }

    /// How far that line still goes from now on, negative if no further.
    pub fn set_most(&mut self, line: usize, most: f32) {
        self.searches[line].most = most;
    }
}

on_widest! {
    /// The next leaf whose box the line comes to.
    fn next(nodes: &[Node], line: &Line, search: &mut Search) -> Option<u32> = next_wide;
}

on_widest! {
    fn go(nodes: &[Node], lines: &[Line; PACKET], packet: &mut Packet) -> ([(u8, u32); PACKET], usize) = go_wide;
}

#[inline(always)]
fn next_wide<W: Wide>(nodes: &[Node], line: &Line, search: &mut Search) -> Option<u32> {
    loop {
        match search.step::<W>(nodes, line) {
            Step::Node => {}
            Step::Leaf(item) => return Some(item),
            Step::End => return None,
        }
    }
}

#[inline(always)]
fn go_wide<W: Wide>(
    nodes: &[Node],
    lines: &[Line; PACKET],
    packet: &mut Packet,
) -> ([(u8, u32); PACKET], usize) {
    let (mut found, mut count) = ([(0, 0); PACKET], 0);
    let mut going = packet.busy;
    while going != 0 {
        let mut left = going;
        while left != 0 {
            let i = left.trailing_zeros() as usize % PACKET;
            left &= left - 1;
            let search = &mut packet.searches[i];
            match search.step::<W>(nodes, &lines[i]) {
                Step::Node => {
                    if let Some((_, link)) = search.left.last()
                        && link & LEAF == 0
                    {
                        fetch_whole(&nodes[link as usize]);
                    }
                }
                Step::Leaf(item) => {
                    going &= !(1 << i);
                    found[count % PACKET] = (i as u8, item);
                    count += 1;
                }
                Step::End => {
                    going &= !(1 << i);
                    packet.busy &= !(1 << i);
                }
            }
        }
    }
    (found, count)
}

enum Step {
    Node,
    Leaf(u32),
    End,
}

impl Search {
    fn new(most: f32) -> Self {
        let mut left = Stack::new((0.0, 0));
        left.push((0.0, 0));
        Self { left, most }
    }

    /// Looks into the nearest node there is, or gives the leaf if it is one.
    #[inline(always)]
    fn step<W: Wide>(&mut self, nodes: &[Node], line: &Line) -> Step {
        let [low, high, per] = line.parts();
        let most = self.most;
        let link = loop {
            let Some((enter, link)) = self.left.pop() else {
                return Step::End;
            };
            if enter <= most {
                break link;
            }
        };
        if link & LEAF != 0 {
            return Step::Leaf(link & !LEAF);
        }
        let node = &nodes[link as usize];
        let (mut enter, mut leave) = (W::zero(), W::all(f32::INFINITY));
        for axis in 0..3 {
            let per = W::all(per[axis]);
            let a = (node.boxes.side::<W>(axis).sub(W::all(low[axis]))).mul(per);
            let b = (node.boxes.side::<W>(axis + 3).sub(W::all(high[axis]))).mul(per);
            enter = enter.max(a.min(b));
            leave = leave.min(a.max(b));
        }
        // A little more than it is, because each of the numbers is rounded.
        let leave = (leave.mul(W::all(1.0 + 4.0 * f32::EPSILON))).min(W::all(most));
        let mut hit = enter.at_most(leave).bits() & node.used;
        let enter = enter.to_array();
        let (mut some, mut count) = ([(0.0, 0); 8], 0);
        while hit != 0 {
            let i = hit.trailing_zeros() as usize % 8;
            hit &= hit - 1;
            // The nearest goes to the end.
            let mut place = count % 8;
            while place > 0 && some[place - 1].0 < enter[i] {
                some[place] = some[place - 1];
                place -= 1;
            }
            some[place] = (enter[i], node.links[i]);
            count += 1;
        }
        for &one in &some[..count] {
            self.left.push(one);
        }
        Step::Node
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::Sides;
    use crate::tree::tests::Dice;

    /// What holds for every node, and that each leaf is there once and inside of all above it.
    fn check(eights: &Nodes, there: &[(u32, Aabb)]) {
        let mut found = 0;
        let mut left = vec![(0, Aabb::new(Vec3::splat(-1e9), Vec3::splat(1e9)))];
        while let Some((at, above)) = left.pop() {
            let node = &eights.nodes[at];
            for i in 0..8 {
                if node.used >> i & 1 == 0 {
                    continue;
                }
                // It is only looked at inside of everything above.
                let area = node.boxes.at(i);
                let low = |a: Vec3, b: Vec3| Vec3::new(a.x.max(b.x), a.y.max(b.y), a.z.max(b.z));
                let high = |a: Vec3, b: Vec3| Vec3::new(a.x.min(b.x), a.y.min(b.y), a.z.min(b.z));
                let area = Aabb::new(low(area.min, above.min), high(area.max, above.max));
                let link = node.links[i];
                if link & LEAF == 0 {
                    assert_eq!(eights.nodes[link as usize].up, Spot::new(at, i));
                    left.push((link as usize, area));
                    continue;
                }
                found += 1;
                let item = link & !LEAF;
                assert_eq!(eights.spots[item as usize], Spot::new(at, i));
                let own = there.iter().find(|one| one.0 == item).expect("it is there");
                assert!(within(&own.1, &area), "{own:?} in {area:?}");
            }
        }
        assert_eq!(found, there.len());
    }

    fn area(dice: &mut Dice) -> Aabb {
        let (at, half) = (dice.vec(50.0), dice.vec(2.0).abs());
        // Some are flat, as floors are.
        let half = half * Vec3::new(1.0, [1.0, 0.0][dice.below(2)], 1.0);
        Aabb::new(at - half, at + half)
    }

    /// The other tree, and what is in it.
    #[derive(Clone, Default)]
    struct Forest {
        tree: Tree,
        eights: Eights,
        there: Vec<(u32, Aabb)>,
        leaves: Vec<u32>,
    }

    impl Forest {
        fn add(&mut self, area: Aabb) {
            let item = (0..).find(|i| self.there.iter().all(|one| one.0 != *i));
            let item = item.expect("a free number");
            self.leaves.push(self.tree.insert(area, item, false));
            self.eights.insert(item, &area);
            self.there.push((item, area));
        }

        fn remove(&mut self, i: usize) {
            self.tree.remove(self.leaves.swap_remove(i));
            self.eights.remove(self.there.swap_remove(i).0);
        }

        fn shift(&mut self, i: usize, area: Aabb) {
            self.there[i].1 = area;
            self.tree.replace(self.leaves[i], area, false);
            self.eights.insert(self.there[i].0, &area);
        }

        /// Somebody asks, and as many steps go by as it takes.
        fn wait(&mut self) {
            self.eights.missed(1 << 19);
            self.eights.think(&self.tree);
            while self.eights.next.is_some() {
                self.eights.think(&self.tree);
                std::thread::yield_now();
            }
            assert!(self.eights.is_there());
        }

        /// A line meets all that it meets when each is asked.
        fn ask(&self, dice: &mut Dice) {
            let (from, way) = (dice.vec(60.0), dice.vec(1.0));
            let axis = [Vec3::X, Vec3::Y, Vec3::Z][dice.below(3)];
            let way = [way, axis][dice.below(2)];
            let line = Line::new(from, way, Vec3::splat(0.01));
            let most = dice.range(0.0, 100.0);
            let mut found = Vec::new();
            self.eights.along(&line, most, |item, most| {
                found.push(item);
                most
            });
            found.sort_unstable();
            let enters = |area: &Aabb| line.enters(&Sides::of(area), most).is_some();
            let mut met: Vec<u32> = (self.there.iter())
                .filter(|(_, area)| enters(area))
                .map(|one| one.0)
                .collect();
            met.sort_unstable();
            // Its boxes are a little larger, so it may ask for a few more.
            assert!(met.iter().all(|item| found.binary_search(item).is_ok()));
            let (many, few) = (found.len(), met.len());
            assert!(many <= few + 6, "{many} for {few}");
            found.dedup();
            assert_eq!(found.len(), many, "each once");
        }
    }

    #[test]
    fn finds_what_asking_everybody_finds() {
        for seed in 1..3 {
            let mut dice = Dice::new(seed);
            let mut all = Forest::default();
            for round in 0..300 {
                // It grows, shrinks to nothing, and grows again.
                let shrinks = (150..200).contains(&round);
                for _ in 0..if shrinks { 60 } else { 20 } {
                    if all.there.is_empty() || !shrinks && dice.below(3) > 0 {
                        all.add(area(&mut dice));
                    } else if shrinks || dice.below(2) == 0 {
                        all.remove(dice.below(all.there.len()));
                    } else {
                        all.shift(dice.below(all.there.len()), area(&mut dice));
                    }
                }
                all.eights.think(&all.tree);
                if round == 20 {
                    assert!(!all.eights.is_there(), "nobody asked");
                    all.wait();
                }
                if all.eights.is_there() {
                    check(&all.eights.now, &all.there);
                    (0..20).for_each(|_| all.ask(&mut dice));
                }
            }
        }
    }

    /// It takes many steps until the next one is there. What comes, goes and moves in each of them is in
    /// it then, and whoever is copied on the way gets there too.
    #[test]
    fn nothing_is_lost_while_it_is_made() {
        let mut dice = Dice::new(5);
        let mut all = Forest::default();
        for i in 0..20_000 {
            let area = area(&mut dice);
            all.leaves.push(all.tree.insert(area, i, false));
            all.there.push((i, area));
        }
        all.eights.missed(1000);
        let (mut steps, mut copy) = (0, None);
        while !all.eights.is_there() {
            steps += 1;
            assert!(steps < 1_000_000, "it never comes");
            // Fewer once it is built, or it would take long to bring it up to date in a test.
            let some = [40, 4][usize::from(steps > 20)];
            for _ in 0..some {
                let i = dice.below(all.there.len());
                all.shift(i, area(&mut dice));
                let new = 20_000 + all.there.len() as u32 + steps * 64;
                if dice.below(2) == 0 && all.there.iter().all(|one| one.0 != new) {
                    let area = area(&mut dice);
                    all.leaves.push(all.tree.insert(area, new, false));
                    all.eights.insert(new, &area);
                    all.there.push((new, area));
                }
                all.remove(dice.below(all.there.len()));
            }
            all.eights.think(&all.tree);
            if steps == 3 {
                copy = Some(all.clone());
            }
            std::thread::yield_now();
        }
        assert!(steps > 20_000 / COPIED, "only {steps} steps");
        let mut copy = copy.expect("it took longer");
        copy.wait();
        for all in [all, copy] {
            check_many(&all);
            (0..200).for_each(|_| all.ask(&mut dice));
        }
    }

    /// [`check`], which looks through all for each, for many.
    fn check_many(all: &Forest) {
        let found: usize = (all.eights.now.spots.iter())
            .filter(|&&spot| spot != Spot::NONE)
            .count();
        assert_eq!(found, all.there.len());
        for (item, area) in &all.there {
            let spot = all.eights.now.spots[*item as usize];
            let node = &all.eights.now.nodes[spot.node()];
            assert_eq!(node.links[spot.i()], item | LEAF);
            assert!(node.used >> spot.i() & 1 != 0 && within(area, &node.boxes.at(spot.i())));
        }
    }

    /// More comes and goes than there is, again and again: then it is begun anew instead of running after
    /// all that for ever, and is right in the end.
    #[test]
    fn it_begins_again_when_too_much_has_changed() {
        let mut dice = Dice::new(6);
        let mut all = Forest::default();
        (0..600).for_each(|_| all.add(area(&mut dice)));
        all.eights.missed(1000);
        for _ in 0..50 {
            for _ in 0..1500 {
                all.shift(dice.below(all.there.len()), area(&mut dice));
            }
            all.eights.think(&all.tree);
            assert!(all.eights.news.len() < 4 * (600 + FOLLOWED));
        }
        all.wait();
        check(&all.eights.now, &all.there);
        // And when it is there but worn out, lines go on through it until the next one is.
        for _ in 0..700 {
            all.shift(dice.below(all.there.len()), area(&mut dice));
        }
        all.eights.think(&all.tree);
        assert!(all.eights.next.is_some() && all.eights.is_there());
        all.ask(&mut dice);
        all.wait();
        assert_eq!(all.eights.now.changes, 0);
        check(&all.eights.now, &all.there);
    }
}
