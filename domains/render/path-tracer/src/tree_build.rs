//! Puts triangles, hair and copies into a [`Tree`](crate::tree::Tree) for rays.
//!
//! First a tree of pairs: each split is the best of those between and through what is there, by how
//! often a ray comes to each side times what is in it. Then the pairs become nodes of eight, chosen so
//! that a ray has the least to do. Followed here:
//! - Wald 2007, "On fast Construction of SAH-based Bounding Volume Hierarchies": sorting into bins
//! - Stich, Friedrich, Dietrich 2009, "Spatial Splits in Bounding Volume Hierarchies", and how Embree
//!   (Apache-2.0, `heuristic_spatial.h`) keeps the number of pieces within a budget
//! - Embree 4 (Apache-2.0, `heuristic_spatial_array.h`, `primrefgen.cpp`): cut only where two halves
//!   share enough, and only what is large
//! - Ylitie, Karras, Laine 2017, "Efficient Incoherent Ray Traversal on GPUs Through Compressed Wide
//!   BVHs", section 3.1: the best nodes of eight out of a tree of pairs
//!
//! The tree is the same for any number of threads: work is divided by how much there is, not by who
//! does it.

use crate::wide::Four;
use std::mem::MaybeUninit;
use threads::Pool;

/// At most so many bins for each axis, see [`Grid::new`].
const BINS: usize = 16;
/// More than this many are sorted by several threads, in pieces of [`PIECE`]; fewer are one job.
const JOB: usize = 24_000;
const PIECE: usize = 12_000;
/// A leaf holds up to so many.
pub(crate) const LEAF: usize = 8;
/// Below this depth pairs are halves, so that no tree gets deeper than [`DEEPEST`].
const HALVES_BELOW: usize = 48;
pub(crate) const DEEPEST: usize = HALVES_BELOW + 34;
/// So few stay together: they end in one leaf in any case, or nearly.
const WHOLE: usize = 3;
/// What it costs to try the eight things in a leaf, against the eight boxes of a node.
const LEAF_COST: f32 = 1.4;
/// Two halves may be cut instead if what they share is more than this part of the whole tree's surface,
const OVERLAP: f32 = 1e-5;
/// and more than this part of their own.
const OWN_OVERLAP: f32 = 0.1;
/// and if there are more than this many: cuts between a few things gain nothing.
const CUT_ABOVE: usize = 256;
/// Things with a surface below the whole tree's, shared by this many times all things, stay whole.
const LEAST_CUT: f32 = 10.0;
/// So many are asked first whether a cut is worth it, and this much worse may it look for them.
const SAMPLE: usize = 128;
const DOUBT: f32 = 1.2;

/// Rays go to and fro in a tree, and a processor remembers where only some thousand pages are. On Linux
/// a program gets pages of 2 MB instead of 4 KB where it asks before it writes. Embree does so too.
fn ask_for_large_pages<T>(room: &mut [MaybeUninit<T>]) {
    #[cfg(target_os = "linux")]
    {
        const PAGE: usize = 4096;
        let begin = (room.as_ptr() as usize).next_multiple_of(PAGE);
        let end = (room.as_ptr_range().end as usize) & !(PAGE - 1);
        if end.saturating_sub(begin) >= 1 << 21 {
            // SAFETY: these pages are ours, and the advice does not change what is in them. If it is
            // refused, the pages stay small.
            unsafe { libc::madvise(begin as *mut libc::c_void, end - begin, libc::MADV_HUGEPAGE) };
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = room;
}

/// Fills `more` places behind `all`, each piece of `lengths` by a job of its own.
pub(crate) fn grow<T: Copy + Send>(
    all: &mut Vec<T>,
    lengths: &[usize],
    pool: &Pool,
    fill: impl Fn(usize, &mut [MaybeUninit<T>]) + Sync,
) {
    let more: usize = lengths.iter().sum();
    all.reserve_exact(more);
    ask_for_large_pages(all.spare_capacity_mut());
    let mut rest = &mut all.spare_capacity_mut()[..more];
    let mut pieces = Vec::with_capacity(lengths.len());
    for &length in lengths {
        let (piece, behind) = rest.split_at_mut(length);
        pieces.push((pieces.len(), piece));
        rest = behind;
    }
    pool.map(pieces, |(i, piece)| {
        fill(i, piece);
        assert!(piece.len() == lengths[i]);
    });
    // SAFETY: `fill` has written every place, as all callers here go through each of `piece`.
    unsafe { all.set_len(all.len() + more) };
}

/// A box whose fourth lane is free: an [`Item`] has its number there.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C, align(32))]
pub(crate) struct Bounds {
    pub low: [f32; 4],
    pub high: [f32; 4],
}

impl Bounds {
    pub const EMPTY: Self = Self {
        low: [f32::INFINITY; 4],
        high: [f32::NEG_INFINITY; 4],
    };

    #[inline(always)]
    pub fn add(&mut self, o: &Self) {
        self.low = Four::new(o.low).min(Four::new(self.low)).to_array();
        self.high = Four::new(o.high).max(Four::new(self.high)).to_array();
    }

    #[inline(always)]
    pub fn add_point(&mut self, p: [f32; 3]) {
        let p = [p[0], p[1], p[2], 0.0];
        self.add(&Self { low: p, high: p });
    }

    #[inline(always)]
    fn both(&self, o: &Self) -> Self {
        Self {
            low: Four::new(o.low).max(Four::new(self.low)).to_array(),
            high: Four::new(o.high).min(Four::new(self.high)).to_array(),
        }
    }

    /// Half of the surface, nothing for an empty box.
    #[inline(always)]
    pub fn area(&self) -> f32 {
        let [x, y, z, _] = Four::new(self.high)
            .sub(Four::new(self.low))
            .max(Four::all(0.0))
            .to_array();
        x * y + y * z + z * x
    }

    #[inline(always)]
    fn is_empty(&self) -> bool {
        (0..3).any(|i| self.low[i] > self.high[i])
    }
}

/// Something to put into the tree: its box, and which one it is.
#[derive(Debug, Clone, Copy)]
#[repr(transparent)]
pub(crate) struct Item(Bounds);

impl Item {
    pub fn new(mut bounds: Bounds, id: u32) -> Self {
        bounds.low[3] = f32::from_bits(id);
        bounds.high[3] = 0.0;
        Self(bounds)
    }
    #[inline(always)]
    pub fn id(&self) -> u32 {
        self.0.low[3].to_bits()
    }
    #[inline(always)]
    pub fn bounds(&self) -> &Bounds {
        &self.0
    }
    /// Twice the middle.
    #[inline(always)]
    fn middle(&self) -> [f32; 4] {
        Four::new(self.0.low).add(Four::new(self.0.high)).to_array()
    }
}

/// Knows what the items are, to cut them.
pub(crate) trait Shapes: Sync {
    /// The boxes around the parts of an item on both sides of a plane, within the box it has.
    fn cut(&self, item: &Item, axis: usize, at: f32) -> (Bounds, Bounds);
    /// The boxes around the parts between several planes that lie in order. `parts` are empty, and one
    /// more than there are planes. They may reach out of the box that the item has.
    fn slice(&self, item: &Item, axis: usize, planes: &[f32], parts: &mut [Bounds]);
}

/// The boxes of a triangle's parts before and behind a plane.
pub(crate) fn cut_triangle(corners: &[[f32; 3]; 3], axis: usize, at: f32) -> (Bounds, Bounds) {
    let (mut low, mut high) = (Bounds::EMPTY, Bounds::EMPTY);
    for i in 0..3 {
        let (a, b) = (corners[i], corners[(i + 1) % 3]);
        if a[axis] <= at {
            low.add_point(a);
        }
        if a[axis] >= at {
            high.add_point(a);
        }
        if (a[axis] < at) != (b[axis] < at) && a[axis] != b[axis] {
            let part = ((at - a[axis]) / (b[axis] - a[axis])).clamp(0.0, 1.0);
            let mut p: [f32; 3] = std::array::from_fn(|k| a[k] + (b[k] - a[k]) * part);
            p[axis] = at;
            low.add_point(p);
            high.add_point(p);
        }
    }
    (low, high)
}

/// The boxes of a triangle's parts between planes: each side goes through them once.
pub(crate) fn slice_triangle(
    corners: &[[f32; 3]; 3],
    axis: usize,
    planes: &[f32],
    parts: &mut [Bounds],
) {
    let part_of = |p: &[f32; 3]| planes.iter().filter(|&&at| at <= p[axis]).count();
    let place = corners.map(|p| part_of(&p));
    for i in 0..3 {
        let next = (i + 1) % 3;
        parts[place[i]].add_point(corners[i]);
        // From the lower to the higher corner, so that a side shared by two triangles is cut the same.
        let (low, high) = if place[i] <= place[next] {
            (i, next)
        } else {
            (next, i)
        };
        if place[low] == place[high] {
            continue;
        }
        let [from, to] =
            [low, high].map(|i| Four::new([corners[i][0], corners[i][1], corners[i][2], 0.0]));
        let (along, begin) = (to.sub(from), corners[low][axis]);
        let over = 1.0 / (corners[high][axis] - begin);
        for bin in place[low]..place[high] {
            let mut p = from
                .add(along.mul(Four::all(((planes[bin] - begin) * over).clamp(0.0, 1.0))))
                .to_array();
            p[axis] = planes[bin];
            let p = Bounds { low: p, high: p };
            parts[bin].add(&p);
            parts[bin + 1].add(&p);
        }
    }
}

/// A pair, or up to [`LEAF`] items.
#[derive(Debug, Clone, Copy)]
struct Two {
    bounds: Bounds,
    /// The two parts, or [`NO`] for items.
    left: u32,
    right: u32,
    /// Where its items begin, and how many there are below it.
    from: u32,
    count: u32,
    /// The least cost of making it into 1 to 7 places of a node, and how to come to it: into how many
    /// places the left part goes, 0 for one node or leaf less.
    cost: [f32; 7],
    ways: [u8; 8],
}

const NO: u32 = u32::MAX;

/// What one job builds.
#[derive(Debug, Default)]
struct Pairs {
    all: Vec<Two>,
    ids: Vec<u32>,
}

/// A node of eight as it comes out.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Place {
    Nothing,
    /// The number of a node in the same [`Part`].
    Node(u32),
    /// A leaf: the first and how many in [`Part::ids`].
    Leaf(u32, u32),
    /// The first node of another part.
    Part(u32),
}

pub(crate) type EightPlaces = [(Bounds, Place); 8];

/// Nodes made by one job. The first is the one that others lead to; those below come after those above.
#[derive(Debug, Default)]
pub(crate) struct Part {
    pub nodes: Vec<EightPlaces>,
    pub ids: Vec<u32>,
}

/// Sums of one axis' bins.
#[derive(Clone, Copy)]
struct Bin {
    bounds: Bounds,
    begins: u32,
    ends: u32,
}

const EMPTY_BIN: Bin = Bin {
    bounds: Bounds::EMPTY,
    begins: 0,
    ends: 0,
};
type Bins = [[Bin; BINS]; 3];

fn join_bins(all: &mut Bins, more: &Bins) {
    for (a, b) in all.iter_mut().flatten().zip(more.iter().flatten()) {
        a.bounds.add(&b.bounds);
        a.begins += b.begins;
        a.ends += b.ends;
    }
}

/// How numbers along each axis go into bins.
#[derive(Clone, Copy)]
struct Grid {
    low: [f32; 4],
    scale: [f32; 4],
    /// So many bins are in use.
    bins: usize,
}

impl Grid {
    /// A few things do not need many bins, and most of a tree is made of a few things each.
    fn new(low: [f32; 4], high: [f32; 4], items: usize) -> Self {
        let bins = (4 + items / 16).min(BINS);
        let scale = std::array::from_fn(|i| {
            let wide = high[i] - low[i];
            // Nothing to divide where all are the same.
            if i < 3 && wide > 1e-30 {
                (bins as f32 * 0.99999 / wide).min(1e30)
            } else {
                0.0
            }
        });
        Self { low, scale, bins }
    }
    #[inline(always)]
    fn bins(&self, p: &[f32; 4]) -> [usize; 3] {
        let at = Four::new(*p)
            .sub(Four::new(self.low))
            .mul(Four::new(self.scale));
        let [x, y, z, _] = at
            .max(Four::all(0.0))
            .min(Four::all((self.bins - 1) as f32))
            .to_whole();
        [x as usize, y as usize, z as usize]
    }
    /// The first and last bins of an item. One with less surface than `least` is not worth cutting: it
    /// goes where its middle is.
    #[inline(always)]
    fn bins_of(&self, item: &Item, least: f32) -> ([usize; 3], [usize; 3]) {
        if item.0.area() < least {
            let middle = self.bins(&Four::new(item.middle()).mul(Four::all(0.5)).to_array());
            return (middle, middle);
        }
        (self.bins(&item.0.low), self.bins(&item.0.high))
    }
    /// Where bin `bin` begins.
    #[inline(always)]
    fn at(&self, axis: usize, bin: usize) -> f32 {
        self.low[axis] + bin as f32 / self.scale[axis]
    }
}

#[derive(Debug, Clone, Copy)]
struct Split {
    axis: usize,
    /// What lies in this bin or after it goes to the right.
    bin: usize,
    cost: f32,
}

const NO_SPLIT: Split = Split {
    axis: 0,
    bin: 0,
    cost: f32::INFINITY,
};

/// The cheapest place between two bins, and how many begin before and end behind it.
fn best_split(bins: &Bins, grid: &Grid) -> (Split, f32) {
    let (mut best, mut overlap) = (NO_SPLIT, 0.0);
    for axis in 0..3 {
        if grid.scale[axis] == 0.0 {
            continue;
        }
        let bins = &bins[axis];
        let mut behind = [(0.0, 0, Bounds::EMPTY); BINS];
        let (mut bounds, mut count) = (Bounds::EMPTY, 0);
        for i in (1..grid.bins).rev() {
            bounds.add(&bins[i].bounds);
            count += bins[i].ends;
            behind[i] = (bounds.area(), count, bounds);
        }
        let (mut bounds, mut count) = (Bounds::EMPTY, 0);
        for i in 1..grid.bins {
            bounds.add(&bins[i - 1].bounds);
            count += bins[i - 1].begins;
            let (area, more, other) = behind[i];
            if count == 0 || more == 0 {
                continue;
            }
            let cost = bounds.area() * count as f32 + area * more as f32;
            if cost < best.cost {
                best = Split { axis, bin: i, cost };
                let both = bounds.both(&other);
                overlap = if both.is_empty() { 0.0 } else { both.area() };
            }
        }
    }
    (best, overlap)
}

fn bin_middles(items: &[Item], grid: &Grid) -> Bins {
    let mut bins = [[EMPTY_BIN; BINS]; 3];
    for item in items {
        let at = grid.bins(&item.middle());
        for axis in 0..3 {
            let bin = &mut bins[axis][at[axis]];
            bin.bounds.add(&item.0);
            bin.begins += 1;
            bin.ends += 1;
        }
    }
    bins
}

/// Every `step`th of the items.
fn bin_pieces(items: &[Item], step: usize, grid: &Grid, least: f32, shapes: &impl Shapes) -> Bins {
    let mut bins = [[EMPTY_BIN; BINS]; 3];
    let planes: [[f32; BINS]; 3] =
        std::array::from_fn(|axis| std::array::from_fn(|bin| grid.at(axis, bin + 1)));
    let mut parts = [Bounds::EMPTY; BINS];
    for item in items.iter().step_by(step) {
        let (first, last) = grid.bins_of(item, least);
        for axis in 0..3 {
            let (first, last) = (first[axis], last[axis]);
            let bins = &mut bins[axis];
            bins[first].begins += 1;
            bins[last].ends += 1;
            if first == last {
                bins[first].bounds.add(&item.0);
                continue;
            }
            let parts = &mut parts[..=last - first];
            parts.fill(Bounds::EMPTY);
            shapes.slice(item, axis, &planes[axis][first..last], parts);
            for (bin, part) in bins[first..=last].iter_mut().zip(parts) {
                bin.bounds.add(&part.both(&item.0));
            }
        }
    }
    bins
}

/// The box around all, and around twice their middles.
type Extent = (Bounds, Bounds);
const NOTHING: Extent = (Bounds::EMPTY, Bounds::EMPTY);

fn join_extents(all: &mut Extent, more: Extent) {
    all.0.add(&more.0);
    all.1.add(&more.1);
}

fn extent(items: &[Item]) -> Extent {
    let (mut bounds, mut middles) = (Bounds::EMPTY, Bounds::EMPTY);
    for item in items {
        bounds.add(&item.0);
        let m = item.middle();
        middles.add(&Bounds { low: m, high: m });
    }
    (bounds, middles)
}

/// What to do with some items.
enum Choice {
    Middles(Grid, Split),
    Cut(Grid, Split),
    Halves,
}

struct Builder<'a, S> {
    shapes: &'a S,
    pool: &'a Pool,
    /// Boxes that share less than this are not worth cutting.
    least_overlap: f32,
    /// Items with less surface than this are not cut.
    least_cut: f32,
}

enum Tree {
    Pair(Bounds, Box<[Tree; 2]>),
    Job(Pairs),
}

impl<S: Shapes> Builder<'_, S> {
    /// Does the same with pieces of `items` on all threads and joins the results in order.
    fn sums<T: Send>(
        &self,
        items: &[Item],
        of: impl Fn(&[Item]) -> T + Sync,
        join: impl Fn(&mut T, T),
    ) -> T {
        if items.len() <= 2 * PIECE {
            return of(items);
        }
        let pieces: Vec<&[Item]> = items.chunks(PIECE).collect();
        let mut all = self.pool.each(pieces.len(), |i| of(pieces[i])).into_iter();
        let mut sum = all.next().unwrap_or_else(|| of(&[]));
        all.for_each(|more| join(&mut sum, more));
        sum
    }

    fn choose(
        &self,
        items: &[Item],
        bounds: &Bounds,
        middles: &Bounds,
        spare: usize,
        depth: usize,
    ) -> Choice {
        if depth >= HALVES_BELOW || items.len() == 2 {
            return Choice::Halves;
        }
        let grid = Grid::new(middles.low, middles.high, items.len());
        let bins = self.sums(
            items,
            |items| bin_middles(items, &grid),
            |a, b| join_bins(a, &b),
        );
        let (split, overlap) = best_split(&bins, &grid);
        let worth = overlap > self.least_overlap && overlap > OWN_OVERLAP * bounds.area();
        if spare > 0
            && items.len() > CUT_ABOVE
            && (worth || split.cost.is_infinite())
            && let Some((grid, split)) = self.choose_cut(items, bounds, split.cost, spare)
        {
            return Choice::Cut(grid, split);
        }
        if split.cost.is_finite() {
            Choice::Middles(grid, split)
        } else {
            Choice::Halves
        }
    }

    /// The best cut, if it costs less than `most` and the budget is enough for it. Most tries come to
    /// nothing, so a part of the items is asked first whether it is worth it.
    fn choose_cut(
        &self,
        items: &[Item],
        bounds: &Bounds,
        most: f32,
        spare: usize,
    ) -> Option<(Grid, Split)> {
        let more_items = |bins: &Bins, cut: &Split| -> usize {
            let row = &bins[cut.axis];
            let left: u32 = row[..cut.bin].iter().map(|b| b.begins).sum();
            let right: u32 = row[cut.bin..].iter().map(|b| b.ends).sum();
            (left + right) as usize
        };
        let grid = Grid::new(bounds.low, bounds.high, items.len());
        let step = (items.len() / SAMPLE).clamp(1, 16);
        if step > 1 {
            let asked = items.len().div_ceil(step);
            let bins = bin_pieces(items, step, &grid, self.least_cut, self.shapes);
            let (cut, _) = best_split(&bins, &grid);
            let more = (more_items(&bins, &cut) - asked) * step;
            if !(cut.cost * (step as f32) < most * DOUBT && more as f32 <= spare as f32 * DOUBT) {
                return None;
            }
        }
        let bins = self.sums(
            items,
            |items| bin_pieces(items, 1, &grid, self.least_cut, self.shapes),
            |a, b| join_bins(a, &b),
        );
        let (cut, _) = best_split(&bins, &grid);
        (cut.cost < most && more_items(&bins, &cut) - items.len() <= spare).then_some((grid, cut))
    }

    /// Gives each side its items.
    fn deal(&self, item: &Item, choice: &Choice, left: &mut Vec<Item>, right: &mut Vec<Item>) {
        match choice {
            Choice::Middles(grid, split) => {
                if grid.bins(&item.middle())[split.axis] < split.bin {
                    left.push(*item)
                } else {
                    right.push(*item)
                }
            }
            Choice::Cut(grid, split) => {
                let (first, last) = grid.bins_of(item, self.least_cut);
                let (first, last) = (first[split.axis], last[split.axis]);
                if last < split.bin {
                    left.push(*item);
                } else if first >= split.bin {
                    right.push(*item);
                } else {
                    let (a, b) = self
                        .shapes
                        .cut(item, split.axis, grid.at(split.axis, split.bin));
                    // Rounding may leave nothing on one side.
                    let (no_a, no_b) = (a.is_empty(), b.is_empty());
                    if no_a && no_b {
                        left.push(*item);
                    }
                    if !no_a {
                        left.push(Item::new(a, item.id()));
                    }
                    if !no_b {
                        right.push(Item::new(b, item.id()));
                    }
                }
            }
            Choice::Halves => {}
        }
    }

    /// Splits with all threads until there are only jobs left.
    fn large(
        &self,
        items: Vec<Item>,
        (bounds, middles): Extent,
        spare: usize,
        depth: usize,
    ) -> Tree {
        if items.len() <= JOB {
            let room = items.len() + spare;
            let mut job = Job {
                builder: self,
                items,
                pairs: Pairs {
                    all: Vec::with_capacity(room),
                    ids: Vec::with_capacity(room),
                },
                right: Vec::new(),
            };
            job.small(0, spare, depth);
            return Tree::Job(job.pairs);
        }
        let choice = self.choose(&items, &bounds, &middles, spare, depth);
        let mut sides = [(Vec::new(), NOTHING), (Vec::new(), NOTHING)];
        if !matches!(choice, Choice::Halves) {
            let pieces: Vec<&[Item]> = items.chunks(PIECE).collect();
            let dealt = self.pool.each(pieces.len(), |i| {
                let mut sides = [(); 2].map(|()| Vec::with_capacity(pieces[i].len()));
                let [left, right] = &mut sides;
                pieces[i]
                    .iter()
                    .for_each(|item| self.deal(item, &choice, left, right));
                sides.map(|side| {
                    let about = extent(&side);
                    (side, about)
                })
            });
            for (i, (all, about)) in sides.iter_mut().enumerate() {
                let lengths: Vec<usize> = dealt.iter().map(|d| d[i].0.len()).collect();
                grow(all, &lengths, self.pool, |piece, room| {
                    for (place, item) in room.iter_mut().zip(&dealt[piece][i].0) {
                        place.write(*item);
                    }
                });
                dealt.iter().for_each(|d| join_extents(about, d[i].1));
            }
        }
        if sides.iter().any(|side| side.0.is_empty()) {
            let (left, right) = items.split_at(items.len() / 2);
            sides = [left, right].map(|side| (side.to_vec(), extent(side)));
        }
        let [(left, about_left), (right, about_right)] = sides;
        let more = (left.len() + right.len()).saturating_sub(items.len());
        let (a, b) = share(spare.saturating_sub(more), left.len(), right.len());
        drop(items);
        let (left, right) = self.pool.join(
            || self.large(left, about_left, a, depth + 1),
            || self.large(right, about_right, b, depth + 1),
        );
        Tree::Pair(bounds, Box::new([left, right]))
    }
}

/// Divides what is left of the budget by how much there is on each side.
fn share(spare: usize, left: usize, right: usize) -> (usize, usize) {
    let a = (spare as u64 * left as u64 / (left + right) as u64) as usize;
    (a, spare - a)
}

/// Builds pairs on one thread. The items it still has to split lie at the end of `items`.
struct Job<'a, S> {
    builder: &'a Builder<'a, S>,
    items: Vec<Item>,
    pairs: Pairs,
    right: Vec<Item>,
}

impl<S: Shapes> Job<'_, S> {
    /// Uses up all items after `from`.
    fn small(&mut self, from: usize, spare: usize, depth: usize) -> u32 {
        let here = &self.items[from..];
        let count = here.len();
        let (bounds, middles) = extent(here);
        let same = (0..3).all(|i| middles.low[i] == middles.high[i]);
        let first = self.pairs.ids.len() as u32;
        let mut two = Two {
            bounds,
            left: NO,
            right: NO,
            from: first,
            count: count as u32,
            cost: [0.0; 7],
            ways: [0; 8],
        };
        if count <= WHOLE || (same && count <= LEAF) {
            self.pairs.ids.extend(here.iter().map(Item::id));
            two.cost = [bounds.area() * LEAF_COST; 7];
            self.pairs.all.push(two);
            return self.pairs.all.len() as u32 - 1;
        }
        let choice = self.builder.choose(here, &bounds, &middles, spare, depth);
        let middle = self.deal(from, &choice);
        let more = (self.items.len() - from).saturating_sub(count);
        let (a, b) = share(
            spare.saturating_sub(more),
            middle - from,
            self.items.len() - middle,
        );
        two.right = self.small(middle, b, depth + 1);
        self.items.truncate(middle);
        two.left = self.small(from, a, depth + 1);
        two.count = self.pairs.ids.len() as u32 - first;
        self.weigh(&mut two);
        self.pairs.all.push(two);
        self.pairs.all.len() as u32 - 1
    }

    /// Puts the items for the right side behind those for the left. Gives where they begin.
    fn deal(&mut self, from: usize, choice: &Choice) -> usize {
        let end = self.items.len();
        let mut right = std::mem::take(&mut self.right);
        right.clear();
        let mut to = from;
        if !matches!(choice, Choice::Halves) {
            // Most go one way or the other as they are; only cut ones may need room for one more.
            let mut left = Vec::new();
            for i in from..end {
                let item = self.items[i];
                left.clear();
                if let Choice::Middles(grid, split) = choice {
                    if grid.bins(&item.middle())[split.axis] < split.bin {
                        self.items[to] = item;
                        to += 1;
                    } else {
                        right.push(item);
                    }
                    continue;
                }
                self.builder.deal(&item, choice, &mut left, &mut right);
                if let Some(&item) = left.first() {
                    self.items[to] = item;
                    to += 1;
                }
            }
        }
        if to == from || right.is_empty() {
            // Everything went one way: cut the row in the middle.
            if to == from && !right.is_empty() {
                self.items[from..from + right.len()].copy_from_slice(&right);
            }
            right.clear();
            to = from + (end - from) / 2;
        } else {
            self.items.truncate(to);
            self.items.extend_from_slice(&right);
        }
        self.right = right;
        to
    }

    fn weigh(&self, two: &mut Two) {
        let (left, right) = (
            &self.pairs.all[two.left as usize].cost,
            &self.pairs.all[two.right as usize].cost,
        );
        weigh(two, left, right);
    }
}

/// Finds the cheapest way of making a pair into 1 to 7 places of a node, see [`Two::cost`].
fn weigh(two: &mut Two, left: &[f32; 7], right: &[f32; 7]) {
    let mut spread = [(f32::INFINITY, 0); 8];
    for places in 2..=8 {
        for on_left in 1..places {
            if on_left > 7 || places - on_left > 7 {
                continue;
            }
            let cost = left[on_left - 1] + right[places - on_left - 1];
            if cost < spread[places - 1].0 {
                spread[places - 1] = (cost, on_left as u8);
            }
        }
    }
    let area = two.bounds.area();
    let node = area + spread[7].0;
    let leaf = if two.count as usize <= LEAF {
        area * LEAF_COST
    } else {
        f32::INFINITY
    };
    // As one place: a leaf, or a node for its own eight. `ways[7]` is for that node.
    two.cost[0] = leaf.min(node);
    two.ways[0] = u8::from(leaf <= node);
    two.ways[7] = spread[7].1;
    for places in 2..=7 {
        let (cost, on_left) = spread[places - 1];
        let less = two.cost[places - 2];
        (two.cost[places - 1], two.ways[places - 1]) = if cost < less {
            (cost, on_left)
        } else {
            (less, 0)
        };
    }
}

/// Makes nodes of eight out of the pairs of one job.
struct Maker<'a> {
    pairs: &'a Pairs,
    part: Part,
}

impl Maker<'_> {
    /// Fills places with what is below a pair.
    fn fill(&mut self, at: u32, places: usize, out: &mut Vec<(Bounds, Place)>) {
        let two = &self.pairs.all[at as usize];
        if places > 1 && two.left != NO {
            return match two.ways[places - 1] {
                0 if places < 8 => self.fill(at, places - 1, out),
                on_left => {
                    self.fill(two.left, on_left as usize, out);
                    self.fill(two.right, places - on_left as usize, out);
                }
            };
        }
        if two.left == NO || two.ways[0] == 1 {
            let from = self.part.ids.len();
            for &id in &self.pairs.ids[two.from as usize..(two.from + two.count) as usize] {
                // Both parts of something that was cut may end in the same leaf.
                if !self.part.ids[from..].contains(&id) {
                    self.part.ids.push(id);
                }
            }
            let count = (self.part.ids.len() - from) as u32;
            out.push((two.bounds, Place::Leaf(from as u32, count)));
        } else {
            let bounds = two.bounds;
            let node = self.node(at);
            out.push((bounds, Place::Node(node)));
        }
    }

    fn node(&mut self, at: u32) -> u32 {
        let here = self.part.nodes.len();
        self.part.nodes.push([(Bounds::EMPTY, Place::Nothing); 8]);
        let mut places = Vec::with_capacity(8);
        self.fill(at, 8, &mut places);
        self.part.nodes[here][..places.len()].copy_from_slice(&places);
        here as u32
    }
}

/// Goes from the top down to the jobs in the same way as [`Maker`].
struct Top<'a> {
    pairs: Vec<Two>,
    /// For each pair without parts here: the job and where in it.
    jobs: Vec<&'a Pairs>,
    part: Part,
    /// Parts that other threads make: the job and the pair to begin with.
    later: Vec<(usize, u32)>,
}

impl<'a> Top<'a> {
    fn gather(&mut self, tree: &'a Tree) -> u32 {
        match tree {
            Tree::Job(pairs) => {
                let mut two = *pairs.all.last().expect("a job builds something");
                two.from = self.jobs.len() as u32;
                (two.left, two.right) = (NO, NO);
                self.jobs.push(pairs);
                self.pairs.push(two);
            }
            Tree::Pair(bounds, parts) => {
                let left = self.gather(&parts[0]);
                let right = self.gather(&parts[1]);
                let count = self.pairs[left as usize]
                    .count
                    .saturating_add(self.pairs[right as usize].count);
                let mut two = Two {
                    bounds: *bounds,
                    left,
                    right,
                    from: 0,
                    count,
                    cost: [0.0; 7],
                    ways: [0; 8],
                };
                let (left, right) = (
                    self.pairs[left as usize].cost,
                    self.pairs[right as usize].cost,
                );
                weigh(&mut two, &left, &right);
                self.pairs.push(two);
            }
        }
        self.pairs.len() as u32 - 1
    }

    fn fill(&mut self, at: u32, places: usize, out: &mut Vec<(Bounds, Place)>) {
        let two = self.pairs[at as usize];
        if two.left == NO {
            let job = two.from as usize;
            let mut maker = Maker {
                pairs: self.jobs[job],
                part: Part::default(),
            };
            return self.fill_job(&mut maker, job, maker_root(self.jobs[job]), places, out);
        }
        if places > 1 {
            return match two.ways[places - 1] {
                0 if places < 8 => self.fill(at, places - 1, out),
                on_left => {
                    self.fill(two.left, on_left as usize, out);
                    self.fill(two.right, places - on_left as usize, out);
                }
            };
        }
        let node = self.node(at);
        out.push((two.bounds, Place::Node(node)));
    }

    /// The upper pairs of a job that belong to a node up here. Whatever becomes a node or a leaf of its
    /// own is left for later.
    fn fill_job(
        &mut self,
        maker: &mut Maker,
        job: usize,
        at: u32,
        places: usize,
        out: &mut Vec<(Bounds, Place)>,
    ) {
        let two = &maker.pairs.all[at as usize];
        if places > 1 && two.left != NO {
            let (left, right) = (two.left, two.right);
            return match two.ways[places - 1] {
                0 if places < 8 => self.fill_job(maker, job, at, places - 1, out),
                on_left => {
                    self.fill_job(maker, job, left, on_left as usize, out);
                    self.fill_job(maker, job, right, places - on_left as usize, out);
                }
            };
        }
        if two.left == NO || two.ways[0] == 1 {
            let from = self.part.ids.len() as u32;
            let bounds = two.bounds;
            maker.part.ids.clear();
            let mut leaf = Vec::new();
            maker.fill(at, 1, &mut leaf);
            self.part.ids.append(&mut maker.part.ids);
            out.push((bounds, Place::Leaf(from, self.part.ids.len() as u32 - from)));
        } else {
            out.push((two.bounds, Place::Part(self.later.len() as u32 + 1)));
            self.later.push((job, at));
        }
    }

    fn node(&mut self, at: u32) -> u32 {
        let here = self.part.nodes.len();
        self.part.nodes.push([(Bounds::EMPTY, Place::Nothing); 8]);
        let mut places = Vec::with_capacity(8);
        self.fill(at, 8, &mut places);
        self.part.nodes[here][..places.len()].copy_from_slice(&places);
        here as u32
    }
}

fn maker_root(pairs: &Pairs) -> u32 {
    pairs.all.len() as u32 - 1
}

/// Builds nodes for all `items`. `spare` of them more may come out, because some are cut. The first
/// part has the first node, and [`Place::Part`] counts from it.
pub(crate) fn build(
    items: Vec<Item>,
    shapes: &impl Shapes,
    spare: usize,
    pool: &Pool,
) -> Vec<Part> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut builder = Builder {
        shapes,
        pool,
        least_overlap: 0.0,
        least_cut: 0.0,
    };
    let about = builder.sums(&items, extent, join_extents);
    let bounds = about.0;
    builder.least_cut = bounds.area() / (items.len() as f32 * LEAST_CUT);
    builder.least_overlap = bounds.area() * OVERLAP;
    let tree = pool.run(|| builder.large(items, about, spare, 0));
    let mut top = Top {
        pairs: Vec::new(),
        jobs: Vec::new(),
        part: Part::default(),
        later: Vec::new(),
    };
    let root = top.gather(&tree);
    if let (true, Tree::Job(pairs)) = (top.jobs.len() == 1, &tree) {
        // All in one job.
        let mut maker = Maker {
            pairs,
            part: Part::default(),
        };
        maker.node(maker_root(pairs));
        return vec![maker.part];
    }
    top.node(root);
    let Top {
        jobs, part, later, ..
    } = top;
    let mut parts = vec![part];
    parts.extend(pool.each(later.len(), |i| {
        let (job, at) = later[i];
        let mut maker = Maker {
            pairs: jobs[job],
            part: Part::default(),
        };
        maker.node(at);
        maker.part
    }));
    parts
}
