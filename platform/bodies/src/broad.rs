//! Which colliders are near each other: a tree for what stands, one for what moves by itself and one
//! for what is pushed.
//!
//! After Box3D's `broad_phase.c` (MIT, © Erin Catto). Instead of asking the tree about each box that
//! moved, branches are held against each other, and only where one of the two has something in it that
//! moved. The next trees are built out of the old ones while those are searched.

use std::ops::Range;

use crate::body::Kind;
use crate::eights::Eights;
use crate::known::{Known, key};
use crate::math::Aabb;
use crate::team::Team;
use crate::tree::{Line, Next, Node, Stack, Tree};

/// Places where two branches are to be held against each other: which trees, and which nodes.
#[derive(Debug, Clone, Copy)]
struct Start {
    trees: [u8; 2],
    nodes: [u32; 2],
}

/// Some of the work, for one thread, and what it finds.
#[derive(Debug, Clone, Default)]
struct Share {
    start: Option<Start>,
    /// Or all nodes of one tree in there against the one next to each.
    tree: usize,
    nodes: Range<usize>,
    found: Vec<u64>,
}

/// So many nodes of one tree go to a thread at once…
const GRAIN: usize = 128;
/// …while the roots of two trees are divided until there are about so many starts, and each of those can be a
/// lot of work.
const DIVIDED: usize = 48;

const STANDS: usize = 0;
const ITSELF: usize = 1;
const PUSHED: usize = 2;

fn place(kind: Kind) -> usize {
    match kind {
        Kind::Static => STANDS,
        Kind::Kinematic => ITSELF,
        Kind::Dynamic => PUSHED,
    }
}

/// See the top of the file. A leaf stands for a collider and says which tree it is in.
#[derive(Debug, Clone, Default)]
pub struct Broad {
    trees: [Tree; 3],
    /// What stands once more, for lines, where that pays.
    eights: Eights,
    starts: Vec<Start>,
    shares: Vec<Share>,
    keys: Vec<u64>,
    pairs: Vec<(u32, u32)>,
    known: Known,
}

fn leaf(tree: usize, leaf: u32) -> u32 {
    leaf << 2 | tree as u32
}

fn split(leaf: u32) -> (usize, u32) {
    ((leaf & 3) as usize, leaf >> 2)
}

impl Broad {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tree(&self, kind: Kind) -> &Tree {
        &self.trees[place(kind)]
    }

    /// All three: what stands, what moves by itself, what is pushed.
    pub fn trees(&self) -> &[Tree; 3] {
        &self.trees
    }

    /// Adds a collider with a box somewhat larger than it is. It counts as moved, so that whatever is
    /// there already is found.
    pub fn insert(&mut self, kind: Kind, area: Aabb, collider: u32) -> u32 {
        let tree = place(kind);
        if tree == STANDS {
            self.eights.insert(collider, &area);
        }
        leaf(tree, self.trees[tree].insert(area, collider, true))
    }

    pub fn remove(&mut self, leaf: u32) {
        let (tree, leaf) = split(leaf);
        if tree == STANDS {
            self.eights.remove(self.trees[tree].item(leaf));
        }
        self.trees[tree].remove(leaf);
    }

    /// Another box for a collider that moved out of its last one. Searches see it at once.
    pub fn set(&mut self, leaf: u32, area: Aabb) {
        let (tree, leaf) = split(leaf);
        if tree == STANDS {
            // This tree is not built again, so the leaf has to find its place now.
            self.eights.insert(self.trees[tree].item(leaf), &area);
            self.trees[tree].replace(leaf, area, true);
        } else {
            self.trees[tree].enlarge(leaf, area);
        }
    }

    /// [`Broad::set`] for many, which is quicker than one by one.
    pub fn set_all(&mut self, all: &[(u32, Aabb)]) {
        let of = |leaf: u32| split(leaf).0;
        // Most often all are of one tree.
        for tree in [PUSHED, ITSELF, STANDS] {
            let count = all.iter().filter(|&&(leaf, _)| of(leaf) == tree).count();
            let own = (all.iter()).filter(|&&(leaf, _)| of(leaf) == tree);
            if tree == STANDS {
                own.for_each(|&(leaf, area)| self.set(leaf, area));
            } else {
                self.trees[tree].enlarge_all(count, own.map(|&(leaf, area)| (split(leaf).1, area)));
            }
        }
    }

    /// Finds the pairs of this collider again the next time, although it did not move: after its filter
    /// changed or a joint went.
    pub fn again(&mut self, leaf: u32) {
        let (tree, leaf) = split(leaf);
        self.trees[tree].mark(leaf);
    }

    pub fn area(&self, leaf: u32) -> Aabb {
        let (tree, leaf) = split(leaf);
        self.trees[tree].area_of(leaf)
    }

    /// Calls `each` with every collider whose box a line meets before `most`, the nearest boxes first within
    /// a branch, and how far it still goes. `each` gives back the new `most`, or a negative one to stop.
    pub(crate) fn along(&self, line: &Line, from: f32, mut each: impl FnMut(u32, f32) -> f32) {
        let mut most = from;
        let first = |index: u32, now: f32| {
            most = each(index, now);
            most
        };
        if let Some(eights) = self.eights(1) {
            eights.along(line, from, first);
        } else {
            self.trees[STANDS].along(line, from, first);
        }
        self.along_moving(line, most, each);
    }

    /// The same without what stands.
    pub(crate) fn along_moving(
        &self,
        line: &Line,
        mut most: f32,
        mut each: impl FnMut(u32, f32) -> f32,
    ) {
        for tree in [ITSELF, PUSHED] {
            if most < 0.0 {
                return;
            }
            self.trees[tree].along(line, most, |index, now| {
                most = each(index, now);
                most
            });
        }
    }

    /// What stands, if there is a tree of it for lines. If not, that is remembered: so many lines would
    /// have gone through it.
    pub(crate) fn eights(&self, lines: u32) -> Option<&Eights> {
        if self.eights.is_there() {
            return Some(&self.eights);
        }
        self.eights.missed(lines);
        None
    }

    /// Whether lines have a tree of their own through what stands. Only their speed tells the difference.
    pub fn is_quick_for_rays(&self) -> bool {
        self.eights.is_there()
    }

    /// From now on [`Broad::pairs`] leaves out these two, until [`Broad::untie`].
    pub fn tie(&mut self, [a, b]: [u32; 2]) {
        self.known.add(key(a, b));
    }

    /// Makes room for so many to be tied in all.
    pub fn make_room(&mut self, all: usize) {
        self.known.make_room(all.saturating_sub(self.known.len()));
    }

    pub fn untie(&mut self, [a, b]: [u32; 2]) {
        self.known.remove(key(a, b));
    }

    pub fn tied(&self, [a, b]: [u32; 2]) -> bool {
        self.known.has(key(a, b))
    }

    pub fn count_tied(&self) -> usize {
        self.known.len()
    }

    /// Every pair of colliders whose boxes overlap, of which at least one moved or was added since the
    /// last time, that are not tied, and that `keep` wants: the lower number first, in ascending order, each
    /// once. `keep` is asked from several threads. Two that stand are no pair.
    ///
    /// Then all that moved is forgotten in the tree of what stands. The others need [`Broad::renew`].
    pub fn pairs(
        &mut self,
        team: &mut Team,
        keep: impl Fn(u32, u32) -> bool + Sync,
    ) -> &[(u32, u32)] {
        self.begin();
        let Self {
            trees,
            eights,
            shares,
            keys,
            pairs,
            known,
            ..
        } = self;
        team.change(shares, 1, |share| {
            share.found.clear();
            if let Some(start) = share.start {
                let [a, b] = start.trees.map(|tree| trees[usize::from(tree)].nodes());
                hold(a, b, start.nodes, &mut share.found);
            }
            let nodes = trees[share.tree].nodes();
            for pair in share.nodes.clone().step_by(2) {
                if nodes[pair].moved() || nodes[pair + 1].moved() {
                    let pair = [pair as u32, pair as u32 + 1];
                    hold(nodes, nodes, pair, &mut share.found);
                }
            }
            sift(&mut share.found, known, &keep);
        });
        keys.clear();
        for share in &*shares {
            keys.extend_from_slice(&share.found);
        }
        keys.sort_unstable();
        pairs.clear();
        pairs.extend(keys.iter().map(|&key| both(key)));

        trees[STANDS].forget_moves();
        eights.think(&trees[STANDS]);
        pairs
    }

    /// Makes the trees of what moves good again and forgets what moved. That takes a while on one thread,
    /// so `during` gets it to do beside something else. Whatever it does not do is done after it.
    pub fn renew<T>(&mut self, during: impl FnOnce(&mut (dyn FnMut() + Send)) -> T) -> T {
        let [_, itself, pushed] = &mut self.trees;
        let mut next = [pushed.renew(false), itself.renew(false)];
        let renewed = next.each_ref().map(Option::is_some);
        let mut build = || {
            for next in &mut next {
                next.take().into_iter().for_each(Next::build);
            }
        };
        let result = during(&mut build);
        build();
        for (tree, renewed) in [pushed, itself].into_iter().zip(renewed) {
            if renewed {
                tree.take_over();
            }
        }
        result
    }

    /// What [`Broad::pairs`] found last.
    pub fn found(&self) -> &[(u32, u32)] {
        &self.pairs
    }

    /// Finds out where to begin and who does what.
    fn begin(&mut self) {
        self.starts.clear();
        for trees in [[PUSHED, STANDS], [PUSHED, ITSELF], [ITSELF, STANDS]] {
            self.divide(trees);
        }
        let within = [PUSHED, ITSELF].into_iter().flat_map(|tree| {
            let count = self.trees[tree].nodes().len();
            let ranges = (2..count).step_by(GRAIN);
            ranges.map(move |from| (tree, from..count.min(from + GRAIN)))
        });
        let starts = self
            .starts
            .iter()
            .map(|&start| (Some(start), (PUSHED, 0..0)));
        let mut work = starts.chain(within.map(|nodes| (None, nodes)));
        // Shares that are not needed stay, empty, with the memory they have.
        for share in &mut self.shares {
            (share.start, (share.tree, share.nodes)) =
                work.next().unwrap_or((None, (PUSHED, 0..0)));
        }
        self.shares.extend(work.map(|(start, (tree, nodes))| Share {
            start,
            tree,
            nodes,
            found: Vec::new(),
        }));
    }

    /// Goes down from the roots of two trees until there is work for everybody.
    fn divide(&mut self, trees: [usize; 2]) {
        let [a, b] = trees.map(|tree| self.trees[tree].nodes());
        if a.is_empty() || b.is_empty() {
            return;
        }
        let first = self.starts.len();
        let add = |starts: &mut Vec<Start>, x: u32, y: u32| {
            if meet(&a[x as usize], &b[y as usize]) {
                starts.push(Start {
                    trees: trees.map(|tree| tree as u8),
                    nodes: [x, y],
                });
            }
        };
        add(&mut self.starts, 0, 0);
        // How many were looked at since the last one that had parts.
        let mut whole = 0;
        while (whole + 1..DIVIDED).contains(&(self.starts.len() - first)) {
            // The one that waits longest is the largest.
            let start = self.starts.remove(first);
            let [x, y] = start.nodes;
            let (one, two) = (&a[x as usize], &b[y as usize]);
            if one.is_leaf() || two.is_leaf() {
                self.starts.push(start);
                whole += 1;
                continue;
            }
            whole = 0;
            for i in 0..2 {
                for j in 0..2 {
                    add(&mut self.starts, one.index() + i, two.index() + j);
                }
            }
        }
    }
}

fn both(key: u64) -> (u32, u32) {
    ((key >> 32) as u32, key as u32)
}

/// Leaves those that are not known and that `keep` wants.
fn sift(found: &mut Vec<u64>, known: &Known, keep: impl Fn(u32, u32) -> bool) {
    /// Far enough ahead for the memory to answer.
    const AHEAD: usize = 12;
    let mut kept = 0;
    for i in 0..found.len() {
        if let Some(&later) = found.get(i + AHEAD) {
            known.soon(later);
        }
        let key = found[i];
        let (a, b) = both(key);
        if !known.has(key) && keep(a, b) {
            found[kept] = key;
            kept += 1;
        }
    }
    found.truncate(kept);
}

/// Whether a pair may be found in there.
#[inline(always)]
fn meet(a: &Node, b: &Node) -> bool {
    (a.moved() | b.moved()) & a.sides().overlap(&b.sides())
}

/// Finds all pairs of a leaf below one node and a leaf below the other. As every pair of leaves has one
/// node above both where they part, none is found twice.
fn hold(a: &[Node], b: &[Node], [x, y]: [u32; 2], found: &mut Vec<u64>) {
    let (one, two) = (&a[x as usize], &b[y as usize]);
    if !meet(one, two) {
        return;
    }
    let mut leaves = |one: &Node, two: &Node| found.push(key(one.item(), two.item()));
    let mut left = Stack::new([0; 2]);
    let mut visit = |one: &Node, two: &Node, left: &mut Stack<[u32; 2]>| {
        if !meet(one, two) {
            return;
        }
        match (one.is_leaf(), two.is_leaf()) {
            (true, true) => leaves(one, two),
            (true, false) => below(one, b, two.index(), |other| leaves(one, other)),
            (false, true) => below(two, a, one.index(), |other| leaves(other, two)),
            (false, false) => left.push([one.index(), two.index()]),
        }
    };
    visit(one, two, &mut left);
    while let Some([x, y]) = left.pop() {
        for one in &a[x as usize..][..2] {
            for two in &b[y as usize..][..2] {
                visit(one, two, &mut left);
            }
        }
    }
}

/// Finds all leaves below the children at `pair` that `leaf` makes a pair with.
#[inline(always)]
fn below(leaf: &Node, nodes: &[Node], pair: u32, mut each: impl FnMut(&Node)) {
    let area = leaf.sides();
    let mut left = Stack::new(0);
    left.push(pair);
    while let Some(pair) = left.pop() {
        for node in &nodes[pair as usize..][..2] {
            if !((leaf.moved() | node.moved()) & node.sides().overlap(&area)) {
            } else if node.is_leaf() {
                each(node);
            } else {
                left.push(node.index());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Vec3;
    use crate::team::with;
    use crate::tree::tests::Dice;
    use std::collections::BTreeSet;
    use threads::Pool;

    struct Thing {
        kind: Kind,
        leaf: u32,
        area: Aabb,
    }

    fn pairs(
        broad: &mut Broad,
        pool: &Pool,
        keep: impl Fn(u32, u32) -> bool + Sync + Send,
    ) -> Vec<(u32, u32)> {
        let pairs = with(pool, |team| broad.pairs(team, keep).to_vec());
        broad.renew(|_| ());
        pairs
    }

    const KINDS: [Kind; 3] = [Kind::Static, Kind::Kinematic, Kind::Dynamic];

    /// Everything moves at once, so that there is work for all threads.
    #[test]
    fn many_threads_find_what_one_finds() {
        let pools = [Pool::one(), Pool::new(6)];
        let mut dice = Dice::new(21);
        let mut broads = [Broad::new(), Broad::new()];
        let mut things = Vec::new();
        for i in 0..3000 {
            let (kind, area) = (KINDS[i % 5 / 2], dice.area(25.0));
            let leaves = (broads.each_mut()).map(|b| b.insert(kind, area, i as u32));
            assert_eq!(leaves[0], leaves[1]);
            let leaf = leaves[0];
            things.push(Thing { kind, leaf, area });
        }
        for _ in 0..6 {
            let mut expected = Vec::new();
            for (i, a) in things.iter().enumerate() {
                let others = things.iter().enumerate().skip(i + 1);
                expected.extend(others.filter_map(|(j, b)| {
                    let stand = a.kind == Kind::Static && b.kind == Kind::Static;
                    (!stand && a.area.overlaps(b.area)).then_some((i as u32, j as u32))
                }));
            }
            for (broad, pool) in broads.iter_mut().zip(&pools) {
                assert_eq!(pairs(broad, pool, |_, _| true), expected);
            }
            for thing in things.iter_mut().filter(|t| t.kind != Kind::Static) {
                thing.area = dice.area(25.0);
                broads
                    .iter_mut()
                    .for_each(|b| b.set(thing.leaf, thing.area));
            }
        }
    }

    /// Things come, go and move for a while. Whoever keeps what is given and drops what parts has
    /// exactly the pairs that overlap, for any number of threads.
    #[test]
    fn every_new_pair_comes_once() {
        let pools = [Pool::one(), Pool::new(2), Pool::new(6)];
        let mut dice = Dice::new(9);
        let mut broads = [Broad::new(), Broad::new(), Broad::new()];
        let mut things: Vec<Option<Thing>> = Vec::new();
        let mut known: BTreeSet<(u32, u32)> = BTreeSet::new();
        for step in 0..120 {
            for _ in 0..if step == 0 { 1500 } else { 10 } {
                let (kind, area) = (KINDS[dice.below(3)], dice.area(18.0));
                let place = things.iter().position(Option::is_none);
                let place = place.unwrap_or_else(|| {
                    things.push(None);
                    things.len() - 1
                });
                let leaves = (broads.each_mut()).map(|b| b.insert(kind, area, place as u32));
                assert!(leaves[0] == leaves[1] && leaves[1] == leaves[2]);
                let leaf = leaves[0];
                things[place] = Some(Thing { kind, leaf, area });
            }
            for _ in 0..10 {
                let i = dice.below(things.len());
                if let Some(thing) = things[i].take() {
                    broads.iter_mut().for_each(|b| b.remove(thing.leaf));
                    known.retain(|&(a, b)| a != i as u32 && b != i as u32);
                }
            }
            let mut moved = Vec::new();
            for thing in things.iter_mut().flatten() {
                let moves = match thing.kind {
                    Kind::Static => dice.below(100) == 0,
                    Kind::Kinematic => dice.below(3) == 0,
                    Kind::Dynamic => dice.below(3) == 0,
                };
                if !moves {
                    continue;
                }
                let by = dice.vec(0.7);
                thing.area = Aabb::new(thing.area.min + by, thing.area.max + by);
                if thing.kind == Kind::Dynamic && step % 2 == 0 {
                    moved.push((thing.leaf, thing.area));
                } else {
                    (broads.iter_mut()).for_each(|b| b.set(thing.leaf, thing.area));
                }
            }
            for broad in &mut broads {
                broad.set_all(&moved);
            }

            let overlap = |a: u32, b: u32| {
                let [a, b] = [a, b].map(|i| things[i as usize].as_ref().expect("it is there"));
                a.area.overlaps(b.area)
            };
            known.retain(|&(a, b)| overlap(a, b));
            let new: Vec<_> = (broads.iter_mut().zip(&pools))
                .map(|(broad, pool)| pairs(broad, pool, |a, b| !known.contains(&(a, b))))
                .collect();
            assert!(new[0] == new[1] && new[1] == new[2]);
            assert!(new[0].is_sorted_by(|a, b| a < b), "sorted, and none twice");
            for pair in &new[0] {
                assert!(overlap(pair.0, pair.1) && known.insert(*pair));
            }

            let mut expected = BTreeSet::new();
            for (i, a) in things.iter().enumerate() {
                for (j, b) in things.iter().enumerate().skip(i + 1) {
                    if let (Some(a), Some(b)) = (a, b)
                        && a.area.overlaps(b.area)
                        && (a.kind != Kind::Static || b.kind != Kind::Static)
                    {
                        expected.insert((i as u32, j as u32));
                    }
                }
            }
            assert_eq!(known, expected, "step {step}");
        }
    }

    #[test]
    fn what_did_not_move_is_found_again_only_when_asked() {
        let mut broad = Broad::new();
        let area = Aabb::new(Vec3::ZERO, Vec3::splat(1.0));
        broad.insert(Kind::Static, area, 7);
        let leaf = broad.insert(Kind::Dynamic, area, 3);
        let pool = Pool::one();
        assert_eq!(pairs(&mut broad, &pool, |_, _| true), [(3, 7)]);
        assert!(pairs(&mut broad, &pool, |_, _| true).is_empty());
        broad.again(leaf);
        assert!(pairs(&mut broad, &pool, |_, _| false).is_empty());
        broad.again(leaf);
        assert_eq!(pairs(&mut broad, &pool, |_, _| true), [(3, 7)]);
    }
}
