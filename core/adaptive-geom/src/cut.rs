//! Cuts triangles into pieces of neighbours. A piece grows from one triangle by the neighbour that adds least to its edge and
//! is nearest, as in Arseny Kapoulkine's `clusterizer.cpp` in meshoptimizer (MIT).
use crate::cluster::morton_code_3d;
use crate::quant::{FxHashMap, cross3, dot3, sub3};

type V3 = [f32; 3];
const NONE: u32 = u32::MAX;

/// How many triangles are cut into pieces in one go. At the edges between those, pieces are not as round as elsewhere.
pub(crate) const AT_ONCE: usize = 32_768;

/// In so many parts large lists are worked on at once.
pub(crate) const PARTS: usize = 8;

/// How many places are kept in mind where another piece could begin.
const BEGINS: usize = 256;

/// What pieces should be like.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Kind {
    /// The most triangles, and how many there are at least where enough are nearby.
    pub triangles: usize,
    pub least: usize,
    /// The most vertices, where those count.
    pub vertices: usize,
    /// What a new corner costs, against being as far from the middle as a piece should reach.
    pub corner: f32,
    /// What it costs that a triangle looks elsewhere than the others: so much for one that is upright on them.
    pub turn: f32,
}

pub(crate) fn gap(a: V3, b: V3) -> f32 {
    let d = sub3(a, b);
    dot3(d, d).sqrt()
}

/// A small sphere around things of which `furthest` says which reaches furthest away from a point, and how far.
pub(crate) fn sphere(
    first: Option<V3>,
    furthest: impl Fn(V3) -> (usize, f32),
    at: impl Fn(usize) -> V3,
) -> (V3, f32) {
    let Some(first) = first else {
        return ([0.0; 3], 0.0);
    };
    // From one end to the other, and then a little towards whatever is furthest away, less each time.
    let a = at(furthest(first).0);
    let b = at(furthest(a).0);
    let mut middle: V3 = std::array::from_fn(|k| 0.5 * (a[k] + b[k]));
    let mut best = (middle, f32::INFINITY);
    for step in 0..12 {
        let (i, far) = furthest(middle);
        if far < best.1 {
            best = (middle, far);
        }
        let (by, to) = (1.0 / (step + 3) as f32, at(i));
        middle = std::array::from_fn(|k| middle[k] + (to[k] - middle[k]) * by);
    }
    // A little more, for those who calculate less precisely.
    (best.0, best.1 * 1.000_01)
}

/// The same around points.
pub(crate) fn around_points(all: &[V3]) -> (V3, f32) {
    let furthest = |from: V3| {
        let mut most = (0, 0.0);
        for (i, p) in all.iter().enumerate() {
            let d = sub3(*p, from);
            let far = dot3(d, d);
            if far > most.1 {
                most = (i, far);
            }
        }
        (most.0, most.1.sqrt())
    };
    sphere(all.first().copied(), furthest, |i| all[i])
}

/// The box around points: where it begins, and one over its sides.
pub(crate) fn frame(points: impl Iterator<Item = V3>) -> (V3, V3) {
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in points {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let side = (0..3)
        .map(|k| hi[k] - lo[k])
        .fold(f32::MIN_POSITIVE, f32::max);
    (lo, [1.0 / side; 3])
}

/// The numbers below the length of `points`, in the order of a curve that leaves no corner before it has been everywhere in
/// it.
pub(crate) fn along(points: &[V3]) -> Vec<u32> {
    let (low, over) = frame(points.iter().copied());
    let key = |(i, p): (u32, &V3)| u64::from(morton_code_3d(*p, low, over)) << 32 | u64::from(i);
    let mut keys: Vec<u64> = (0..).zip(points).map(key).collect();
    keys.sort_unstable();
    keys.into_iter().map(|key| key as u32).collect()
}

/// For each number below `count` all things that have it, one after the other, and where they begin.
pub(crate) fn sorted(
    count: usize,
    all: impl Iterator<Item = (u32, u32)> + Clone,
) -> (Vec<u32>, Vec<u32>) {
    let mut start = vec![0_u32; count + 1];
    for (of, _) in all.clone() {
        start[of as usize + 1] += 1;
    }
    for i in 0..count {
        start[i + 1] += start[i];
    }
    let mut next = start.clone();
    let mut out = vec![0; start[count] as usize];
    for (of, what) in all {
        let at = &mut next[of as usize];
        out[*at as usize] = what;
        *at += 1;
    }
    (start, out)
}

/// Which of some numbers in a row are left.
struct Left {
    /// For each number itself if it is left, or one further up or down that may be.
    up: Vec<u32>,
    down: Vec<u32>,
}

impl Left {
    /// There is one more at each end, which never goes.
    fn new(count: usize) -> Self {
        let all: Vec<u32> = (0..count as u32 + 2).collect();
        Self {
            up: all.clone(),
            down: all,
        }
    }

    fn take(&mut self, i: u32) {
        self.up[i as usize + 1] = i + 2;
        self.down[i as usize + 1] = i;
    }

    fn end(to: &mut [u32], mut i: u32) -> u32 {
        while to[i as usize] != i {
            to[i as usize] = to[to[i as usize] as usize];
            i = to[i as usize];
        }
        i
    }

    /// Those next to a number that are left, below and above.
    fn beside(&mut self, i: u32) -> [Option<u32>; 2] {
        let last = self.up.len() as u32 - 1;
        let below = Self::end(&mut self.down, i + 1);
        let above = Self::end(&mut self.up, i + 1);
        [
            (below > 0).then(|| below - 1),
            (above < last).then(|| above - 1),
        ]
    }
}

/// Finds the nearest of the points that are left. They are in the order of a curve, so that each eight of them, each eight of
/// those and so on are near each other.
struct Nearest {
    points: Vec<V3>,
    /// The boxes around eight of what is below, the smallest first, and how many of the points in each are left.
    levels: Vec<Vec<(V3, V3, u32)>>,
}

impl Nearest {
    fn new(points: Vec<V3>) -> Self {
        let empty = ([f32::MAX; 3], [f32::MIN; 3], 0);
        let join = |a: (V3, V3, u32), b: &(V3, V3, u32)| {
            let low = std::array::from_fn(|k| a.0[k].min(b.0[k]));
            let high = std::array::from_fn(|k| a.1[k].max(b.1[k]));
            (low, high, a.2 + b.2)
        };
        let mut below: Vec<_> = points.iter().map(|p| (*p, *p, 1)).collect();
        let mut levels: Vec<Vec<(V3, V3, u32)>> = Vec::new();
        while below.len() > 1 {
            let next = below.chunks(8).map(|own| own.iter().fold(empty, join));
            let next: Vec<_> = next.collect();
            levels.push(below);
            below = next;
        }
        levels.push(below);
        // The points themselves have no boxes.
        levels.remove(0);
        Self { points, levels }
    }

    fn take(&mut self, mut i: usize) {
        for level in &mut self.levels {
            i /= 8;
            level[i].2 -= 1;
        }
    }

    /// The nearest for which `left` holds. It is probably not far from `guess`.
    fn find(&self, from: V3, guess: usize, left: impl Fn(usize) -> bool) -> Option<usize> {
        let mut best = (f32::INFINITY, usize::MAX);
        self.below(0, guess / 8, from, &left, &mut best);
        if let Some(top) = self.levels.len().checked_sub(1) {
            self.below(top, 0, from, &left, &mut best);
        }
        (best.1 != usize::MAX).then_some(best.1)
    }

    fn below(
        &self,
        level: usize,
        at: usize,
        from: V3,
        left: &impl Fn(usize) -> bool,
        best: &mut (f32, usize),
    ) {
        if level == 0 {
            for (i, p) in (8 * at..).zip(self.points[8 * at..].iter().take(8)) {
                let d = sub3(*p, from);
                let far = dot3(d, d);
                if far < best.0 && left(i) {
                    *best = (far, i);
                }
            }
            return;
        }
        let own = &self.levels[level - 1];
        let own = &own[8 * at..(8 * at + 8).min(own.len())];
        let mut near = [f32::INFINITY; 8];
        for ((low, high, count), near) in own.iter().zip(&mut near) {
            if *count > 0 {
                let d: V3 =
                    std::array::from_fn(|k| (low[k] - from[k]).max(from[k] - high[k]).max(0.0));
                *near = dot3(d, d);
            }
        }
        // Mostly only one or two of them are near enough.
        loop {
            let mut next = 0;
            for i in 1..8 {
                if near[i] < near[next] {
                    next = i;
                }
            }
            if near[next] >= best.0 {
                return;
            }
            near[next] = f32::INFINITY;
            self.below(level - 1, 8 * at + next, from, left, best);
        }
    }
}

/// Triangles that are being cut into pieces, by numbers of their own.
struct Cutter {
    /// The places of their corners, numbered from none, and their middles.
    corners: Vec<[u32; 3]>,
    middles: Vec<V3>,
    /// The triangles around each place, and how many of them have no piece yet.
    start: Vec<u32>,
    around: Vec<u32>,
    free: Vec<u32>,
    /// The piece of each triangle, and the last that touched each place.
    piece: Vec<u32>,
    touched: Vec<u32>,
    /// The same for the vertices that are there, or none if places are all that counts.
    own: Vec<[u32; 3]>,
    own_free: Vec<u32>,
    own_touched: Vec<u32>,
    /// The ways that they look, or none if that does not count.
    ways: Vec<V3>,
    /// How far a piece should reach.
    reach: f32,
    kind: Kind,
}

/// The triangles without a piece next to the one that grows: their middles, what their new corners cost, and their numbers.
#[derive(Default)]
struct Edge {
    middles: [Vec<f32>; 3],
    /// The ways that they look, where that counts.
    ways: [Vec<f32>; 3],
    costs: Vec<f32>,
    all: Vec<u32>,
    scores: Vec<f32>,
}

impl Edge {
    fn clear(&mut self) {
        self.middles.iter_mut().for_each(Vec::clear);
        self.ways.iter_mut().for_each(Vec::clear);
        self.costs.clear();
        self.all.clear();
    }

    fn push(&mut self, t: u32, middle: V3) {
        for (to, v) in self.middles.iter_mut().zip(middle) {
            to.push(v);
        }
        self.costs.push(0.0);
        self.all.push(t);
    }

    fn remove(&mut self, i: usize) {
        for of in &mut self.middles {
            of.swap_remove(i);
        }
        if !self.ways[0].is_empty() {
            for of in &mut self.ways {
                of.swap_remove(i);
            }
        }
        self.costs.swap_remove(i);
        self.all.swap_remove(i);
    }

    /// Where the one is that costs least, counting how far it is from the middle too. Of the same the lowest number.
    /// `way` is where the piece looks, in parts of what turning away from it costs.
    fn best(&mut self, middle: V3, reach: f32, way: V3) -> Option<usize> {
        let count = self.all.len();
        self.scores.resize(count, 0.0);
        let [x, y, z] = &self.middles;
        let (x, y, z) = (&x[..count], &y[..count], &z[..count]);
        let (costs, scores) = (&self.costs[..count], &mut self.scores[..count]);
        for i in 0..count {
            let d = [x[i] - middle[0], y[i] - middle[1], z[i] - middle[2]];
            scores[i] = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() / reach + costs[i];
        }
        if !self.ways[0].is_empty() {
            let [x, y, z] = &self.ways;
            let (x, y, z) = (&x[..count], &y[..count], &z[..count]);
            for i in 0..count {
                scores[i] -= x[i] * way[0] + y[i] * way[1] + z[i] * way[2];
            }
        }
        self.least()
    }

    /// Where the lowest score is.
    fn least(&self) -> Option<usize> {
        let (count, scores) = (self.all.len(), &self.scores[..]);
        // The least of eight rows at once, and then where that is.
        let (rows, rest) = scores.as_chunks::<8>();
        let mut least = [f32::INFINITY; 8];
        for row in rows {
            for (least, score) in least.iter_mut().zip(row) {
                *least = if *score < *least { *score } else { *least };
            }
        }
        let least = least
            .iter()
            .chain(rest)
            .copied()
            .fold(f32::INFINITY, f32::min);
        let same = (0..count).filter(|i| scores[*i] == least && least < f32::INFINITY);
        same.min_by_key(|i| self.all[*i])
    }
}

impl Cutter {
    /// Which of the triangles beside a piece costs least and has at most so many vertices that are new to it.
    fn fitting(&self, edge: &mut Edge, piece: u32, vertices: usize) -> Option<usize> {
        for (score, t) in edge.scores.iter_mut().zip(&edge.all) {
            let own = self.own[*t as usize];
            let new = own.map(|v| usize::from(self.own_touched[v as usize] != piece));
            if new[0] + new[1] + new[2] > vertices {
                *score = f32::INFINITY;
            }
        }
        edge.least()
    }

    /// What a triangle beside a piece costs it. One that nothing else hangs on would be left alone, so it comes before those
    /// that bring a new vertex, and so does, among those that bring as many, one after which another is alone.
    fn cost(&self, t: usize, piece: u32) -> f32 {
        let own = self.own[t];
        let new = own.map(|v| f32::from(self.own_touched[v as usize] != piece));
        let new = new[0] + new[1] + new[2];
        let free = own.map(|v| self.own_free[v as usize]);
        let cost = if new == 0.0 {
            0.0
        } else if free.contains(&1) {
            0.5
        } else if free.iter().filter(|free| **free == 2).count() >= 2 {
            new - 0.5
        } else {
            new
        };
        cost * self.kind.corner
    }

    /// Numbers a piece for each triangle.
    ///
    /// With `SEAMS` several vertices can be in one place, and pieces have as many triangles or vertices as they may. So that few
    /// are left over, a piece then begins where least is left beside any before it, and what is nearest is looked for among
    /// all. That takes longer in crowns, and makes no difference to pieces that become coarser later.
    fn cut<const SEAMS: bool>(&mut self) -> usize {
        let kind = self.kind;
        let count = self.corners.len();
        let order = along(&self.middles);
        let mut rank = vec![0; count];
        for (i, t) in (0..).zip(&order) {
            rank[*t as usize] = i;
        }
        let mut free = Left::new(count);
        let (mut next, mut pieces, mut last) = (0, 0, 0);
        let mut edge = Edge::default();
        let (mut begins, mut few): (Vec<u32>, Vec<u32>) = (Vec::new(), Vec::new());
        // Where each triangle is in there, and the last piece that it was beside.
        let mut seat = vec![0_u32; count];
        let mut seen = vec![NONE; count];
        // The last of the piece since when its cost is right.
        let mut judged = vec![NONE; if SEAMS { count } else { 0 }];
        let middles = |t: &u32| self.middles[*t as usize];
        let mut nearest = SEAMS.then(|| Nearest::new(order.iter().map(middles).collect()));
        let corner = frame(self.middles.iter().copied()).0;
        let mut before_it = corner;
        while next < count {
            // Go on beside the piece before, where least is left.
            let left = |t: &u32| -> u32 {
                if SEAMS {
                    let own = self.own[*t as usize];
                    own.iter().map(|v| self.own_free[*v as usize]).sum()
                } else {
                    let own = self.corners[*t as usize];
                    own.iter().map(|p| self.free[*p as usize]).sum()
                }
            };
            let mut take = if SEAMS {
                begins.retain(|t| self.piece[*t as usize] == NONE);
                // Of the same the one nearest to a corner of all, so that the pieces go from there to the other end.
                let own = |t: &u32| {
                    let far = gap(self.middles[*t as usize], corner);
                    (left(t), far.to_bits(), *t)
                };
                for t in &edge.all {
                    // The best four beside the last piece.
                    let at = few.partition_point(|other| own(other) <= own(t));
                    if at < 4 {
                        few.truncate(3);
                        few.insert(at, *t);
                    }
                }
                begins.append(&mut few);
                begins.drain(..begins.len().saturating_sub(BEGINS));
                begins.iter().min_by_key(|t| own(t)).copied()
            } else {
                edge.all.iter().min_by_key(|t| (left(t), **t)).copied()
            };
            edge.clear();
            let (mut size, mut sum, mut wide) = (0_usize, [0.0_f32; 3], 0.0_f32);
            let (mut way, mut used) = ([0.0_f32; 3], 0_usize);
            while size < kind.triangles {
                let middle = sum.map(|v| v / size.max(1) as f32);
                if take.is_none() {
                    // One that is not beside it brings three, and one that is did not fit.
                    if used + 3 > kind.vertices {
                        break;
                    }
                    while next < count && self.piece[order[next] as usize] != NONE {
                        next += 1;
                    }
                    if let Some(nearest) = &nearest {
                        let from = if size == 0 { before_it } else { middle };
                        let left = |i: usize| self.piece[order[i] as usize] == NONE;
                        let near = nearest.find(from, last as usize, left);
                        // Some may be nowhere.
                        take = order.get(near.unwrap_or(next)).copied();
                    } else if size == 0 {
                        take = order.get(next).copied();
                    } else {
                        // What hangs together with nothing here is done, and the nearest goes on.
                        let far = |i: u32| gap(self.middles[order[i as usize] as usize], middle);
                        let beside = free.beside(last).into_iter().flatten();
                        let near = beside.min_by(|a, b| far(*a).total_cmp(&far(*b)));
                        let wide = 1.5 * self.reach.max(wide);
                        let near = near.filter(|i| size < kind.least || far(*i) <= wide);
                        take = near.map(|i| order[i as usize]);
                    }
                }
                let Some(t) = take else {
                    break;
                };
                let own = t as usize;
                self.piece[own] = pieces;
                last = rank[own];
                free.take(last);
                if let Some(nearest) = &mut nearest {
                    nearest.take(last as usize);
                }
                if seen[own] == pieces {
                    let at = seat[own] as usize;
                    edge.remove(at);
                    if let Some(other) = edge.all.get(at) {
                        seat[*other as usize] = at as u32;
                    }
                }
                if size > 0 {
                    wide = wide.max(gap(self.middles[own], middle));
                }
                size += 1;
                for k in 0..3 {
                    sum[k] += self.middles[own][k];
                }
                if let Some(own) = self.ways.get(own) {
                    for k in 0..3 {
                        way[k] += own[k];
                    }
                }
                let before = edge.all.len();
                for k in 0..3 {
                    let p = self.corners[own][k] as usize;
                    self.free[p] -= 1;
                    if SEAMS {
                        let vertex = self.own[own][k] as usize;
                        self.own_free[vertex] -= 1;
                        used += usize::from(self.own_touched[vertex] != pieces);
                        self.own_touched[vertex] = pieces;
                    }
                    if self.touched[p] == pieces {
                        continue;
                    }
                    self.touched[p] = pieces;
                    for t in &self.around[self.start[p] as usize..self.start[p + 1] as usize] {
                        let other = *t as usize;
                        if self.piece[other] != NONE {
                            continue;
                        }
                        if seen[other] != pieces {
                            seen[other] = pieces;
                            seat[other] = edge.all.len() as u32;
                            edge.push(*t, self.middles[other]);
                            if let Some(way) = self.ways.get(other) {
                                for (to, v) in edge.ways.iter_mut().zip(way) {
                                    to.push(*v);
                                }
                            }
                        } else if !SEAMS && (seat[other] as usize) < before {
                            // This corner is no longer new to it.
                            edge.costs[seat[other] as usize] -= kind.corner;
                        }
                    }
                }
                if SEAMS {
                    // What is left around its corners has become less, which counts for all that are there.
                    for p in self.corners[own] {
                        let (from, to) = (self.start[p as usize], self.start[p as usize + 1]);
                        for t in &self.around[from as usize..to as usize] {
                            let other = *t as usize;
                            if self.piece[other] == NONE && judged[other] != own as u32 {
                                judged[other] = own as u32;
                                edge.costs[seat[other] as usize] = self.cost(other, pieces);
                            }
                        }
                    }
                } else {
                    for i in before..edge.all.len() {
                        // One that no other triangle needs costs nothing.
                        let new = |p: &&u32| {
                            self.touched[**p as usize] != pieces && self.free[**p as usize] > 1
                        };
                        let new = self.corners[edge.all[i] as usize].iter().filter(new);
                        edge.costs[i] = kind.corner * new.count() as f32;
                    }
                }
                let middle = sum.map(|v| v / size as f32);
                let long = dot3(way, way).sqrt().max(f32::MIN_POSITIVE);
                let way = way.map(|v| v * kind.turn / long);
                let mut best = edge.best(middle, self.reach, way);
                // Across a seam even a neighbour can bring three.
                if used + 3 > kind.vertices {
                    best = self.fitting(&mut edge, pieces, kind.vertices - used);
                }
                take = best.map(|i| edge.all[i]);
            }
            if size == 0 {
                break;
            }
            before_it = sum.map(|v| v / size as f32);
            pieces += 1;
        }
        pieces as usize
    }
}

/// The number of a piece for each triangle, and how many pieces there are. `corners` are what the triangles have in common
/// with each other, numbered below `count`, and `at` is where the corners of each are. Where several vertices can be in one
/// place, `own` are those of the triangles, numbered below the second.
pub(crate) fn pieces(
    (corners, count): (Vec<[u32; 3]>, usize),
    own: Option<(Vec<[u32; 3]>, usize)>,
    at: impl Fn(usize) -> [V3; 3],
    kind: Kind,
) -> (Vec<u32>, usize) {
    let triangles = corners.len();
    let mut all = 0.0_f32;
    let mut middles = Vec::with_capacity(triangles);
    let mut ways = Vec::new();
    for t in 0..triangles {
        let [a, b, c] = at(t);
        let n = cross3(sub3(b, a), sub3(c, a));
        let twice = dot3(n, n).sqrt();
        all += 0.5 * twice;
        middles.push(std::array::from_fn(|k| (a[k] + b[k] + c[k]) / 3.0));
        if kind.turn > 0.0 {
            ways.push(n.map(|v| if twice > 0.0 { v / twice } else { 0.0 }));
        }
    }
    let one = all / triangles as f32 * kind.triangles as f32;
    let owners = (0..).zip(&corners);
    let owners = owners.flat_map(|(t, own)| own.iter().map(move |p| (*p, t)));
    let (start, around) = sorted(count, owners);
    let seams = own.is_some();
    let (own, vertices) = own.unwrap_or_default();
    let mut own_free = vec![0; vertices];
    for i in own.as_flattened() {
        own_free[*i as usize] += 1;
    }
    let free = start.windows(2).map(|w| w[1] - w[0]).collect();
    let mut cutter = Cutter {
        middles,
        ways,
        start,
        around,
        free,
        piece: vec![NONE; triangles],
        touched: vec![NONE; count],
        own,
        own_free,
        own_touched: vec![NONE; vertices],
        reach: (one / std::f32::consts::PI).sqrt().max(f32::MIN_POSITIVE),
        corners,
        kind,
    };
    let count = if seams {
        cutter.cut::<true>()
    } else {
        cutter.cut::<false>()
    };
    (cutter.piece, count)
}

/// For each point the first that is the same.
pub(crate) fn first_there(points: &[V3]) -> Vec<u32> {
    let mut out: Vec<u32> = (0..points.len() as u32).collect();
    let parts = if points.len() < AT_ONCE { 1 } else { PARTS };
    let again = threads::each(parts, |own| {
        let mut known: FxHashMap<[u32; 3], u32> =
            FxHashMap::with_capacity_and_hasher(points.len() / parts, Default::default());
        let mut again = Vec::new();
        for (i, p) in (0..).zip(points) {
            let p @ [x, y, z] = bits(*p);
            let mixed = (x ^ y.rotate_left(11) ^ z.rotate_left(22)).wrapping_mul(0x9e37_79b9);
            if (mixed >> 24) as usize % parts == own {
                let first = *known.entry(p).or_insert(i);
                if first != i {
                    again.push((i, first));
                }
            }
        }
        again
    });
    for (i, first) in again.into_iter().flatten() {
        out[i as usize] = first;
    }
    out
}

fn bits(p: V3) -> [u32; 3] {
    p.map(|v| (v + 0.0).to_bits())
}
