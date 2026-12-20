//! Netlist bisection with Fiduccia–Mattheyses refinement.
//!
//! A netlist is modelled as a [`Hypergraph`]: cells carry an integer weight
//! (area, pin count, ...) and every net is a hyperedge over a set of cells with
//! its own integer weight. [`bisect`] splits the cells into two sides so that
//! the *cut* — the summed weight of nets with pins on both sides — is small
//! while the side weights stay balanced:
//!
//! ```text
//! |w0 - w1| <= floor(tol * W) + max_cell_weight
//! ```
//!
//! where `W` is the total cell weight. The `max_cell_weight` slack absorbs the
//! granularity of indivisible cells. A cell that on its own outweighs all
//! other cells by more than `tol * W` is not a granularity issue: no bisection
//! can come within the tolerance, so such inputs are rejected as
//! [`PartitionError::Infeasible`].
//!
//! # Algorithm
//!
//! 1. **Initial partition.** Cells are sorted by descending weight (ties by
//!    index; with a non-zero seed, ties between equal weights are broken by a
//!    seeded 64-bit LCG first) and each one goes to the currently lighter side
//!    (side 0 on equal weights). This greedy fill keeps `|w0 - w1|` within
//!    `max_cell_weight`, so it always satisfies the balance constraint.
//! 2. **FM passes.** Every pass computes move gains, keeps the free cells of
//!    each side in a gain bucket structure ordered by gain (descending), then
//!    most recently updated first (LIFO, which keeps a pass growing one
//!    connected region instead of scattering moves), then index, and
//!    repeatedly moves the best legal cell, locking it for the rest of the
//!    pass and updating neighbour gains incrementally. Intermediate states of a
//!    pass may exceed the balance bound by at most one more `max_cell_weight`,
//!    which lets a pass perform swap-like (Kernighan–Lin style) exchanges even
//!    with uniform cell weights and zero tolerance. Only prefixes that satisfy
//!    the balance bound are candidates for the pass result; the pass is rolled
//!    back to the prefix with the lowest cut (earliest on ties).
//! 3. **Termination.** Refinement stops when a pass does not strictly lower the
//!    cut (that pass is rolled back completely) or after `max_passes` passes.
//!
//! The incremental cut is checked against a from-scratch recomputation before
//! returning. All containers are `Vec`/`BTreeSet`, so the result depends only
//! on the input and the seed, never on hash ordering or the host OS.
//!
//! Single-pin and empty nets can never be cut and are ignored.

use std::collections::BTreeSet;
use std::fmt;

/// Weighted hypergraph view of a netlist.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Hypergraph {
    /// Weight of every cell; the cell index is the position in this vector.
    pub cell_weights: Vec<u32>,
    /// Pins of every net, as cell indices. A cell may appear once per net.
    pub nets: Vec<Vec<u32>>,
    /// Weight of every net; must have the same length as `nets`.
    pub net_weights: Vec<u32>,
}

impl Hypergraph {
    /// Builds a hypergraph where every net has weight 1.
    pub fn with_unit_net_weights(cell_weights: Vec<u32>, nets: Vec<Vec<u32>>) -> Self {
        let net_weights = vec![1; nets.len()];
        Self {
            cell_weights,
            nets,
            net_weights,
        }
    }
}

/// Tuning knobs for [`bisect`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PartitionConfig {
    /// Allowed imbalance as a fraction of the total cell weight, in `[0, 1]`.
    pub balance_tolerance: f64,
    /// Maximum number of FM passes; `0` returns the initial partition.
    pub max_passes: u32,
    /// Seed for tie-breaking in the initial partition; `0` disables it.
    pub seed: u64,
}

impl Default for PartitionConfig {
    fn default() -> Self {
        Self {
            balance_tolerance: 0.1,
            max_passes: 32,
            seed: 0,
        }
    }
}

/// Result of a bisection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bisection {
    /// Side (`0` or `1`) of every cell.
    pub side: Vec<u8>,
    /// Summed weight of the nets with pins on both sides.
    pub cut: u64,
    /// Total cell weight of side 0 and side 1.
    pub part_weights: [u64; 2],
    /// Number of FM passes that ran, including the final non-improving one.
    pub passes: u32,
}

impl Bisection {
    /// Absolute weight difference between the two sides.
    pub fn imbalance(&self) -> u64 {
        self.part_weights[0].abs_diff(self.part_weights[1])
    }
}

/// Reasons a hypergraph, configuration or partition is rejected.
#[derive(Debug, Clone, PartialEq)]
pub enum PartitionError {
    /// The hypergraph has fewer than two cells, so there is nothing to bisect.
    Empty { cells: usize },
    /// `net_weights` and `nets` have different lengths.
    NetWeightCountMismatch { nets: usize, net_weights: usize },
    /// A net references a cell index that does not exist.
    CellOutOfRange { net: usize, cell: u32, cells: usize },
    /// A net lists the same cell more than once.
    DuplicatePinInNet { net: usize, cell: u32 },
    /// Every cell has weight zero.
    ZeroTotalWeight,
    /// The balance tolerance is not a finite value in `[0, 1]`.
    InvalidTolerance(f64),
    /// One cell outweighs all others by more than the tolerance allows.
    Infeasible {
        max_cell_weight: u64,
        total_weight: u64,
        allowed_excess: u64,
    },
    /// A supplied partition does not have one entry per cell.
    SideLengthMismatch { cells: usize, sides: usize },
    /// A supplied partition contains a side other than `0` or `1`.
    InvalidSide { cell: usize, value: u8 },
    /// A supplied partition violates the balance constraint.
    Unbalanced { imbalance: u64, allowed: u64 },
    /// Internal consistency check: the incremental cut disagrees with a
    /// from-scratch recomputation.
    CutMismatch { incremental: u64, recomputed: u64 },
}

impl fmt::Display for PartitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty { cells } => {
                write!(f, "bisection needs at least two cells, got {cells}")
            }
            Self::NetWeightCountMismatch { nets, net_weights } => write!(
                f,
                "{nets} nets but {net_weights} net weights; counts must match"
            ),
            Self::CellOutOfRange { net, cell, cells } => write!(
                f,
                "net {net} references cell {cell}, but only {cells} cells exist"
            ),
            Self::DuplicatePinInNet { net, cell } => {
                write!(f, "net {net} lists cell {cell} more than once")
            }
            Self::ZeroTotalWeight => write!(f, "total cell weight is zero"),
            Self::InvalidTolerance(tol) => {
                write!(f, "balance tolerance {tol} is not a finite value in [0, 1]")
            }
            Self::Infeasible {
                max_cell_weight,
                total_weight,
                allowed_excess,
            } => write!(
                f,
                "cell of weight {max_cell_weight} out of {total_weight} exceeds the rest by \
                 more than the allowed {allowed_excess}; no balanced bisection exists"
            ),
            Self::SideLengthMismatch { cells, sides } => {
                write!(f, "partition has {sides} entries for {cells} cells")
            }
            Self::InvalidSide { cell, value } => {
                write!(f, "cell {cell} has side {value}; expected 0 or 1")
            }
            Self::Unbalanced { imbalance, allowed } => write!(
                f,
                "partition imbalance {imbalance} exceeds the allowed {allowed}"
            ),
            Self::CutMismatch {
                incremental,
                recomputed,
            } => write!(
                f,
                "incremental cut {incremental} differs from recomputed cut {recomputed}"
            ),
        }
    }
}

impl std::error::Error for PartitionError {}

/// Validated, cut-relevant view of a hypergraph.
struct Structure {
    weights: Vec<u64>,
    /// Nets with at least two pins, with their weight.
    nets: Vec<(Vec<u32>, u64)>,
    /// Indices into `nets` for every cell.
    cell_nets: Vec<Vec<u32>>,
    total_weight: u64,
    max_cell_weight: u64,
}

fn validate_structure(hg: &Hypergraph) -> Result<Structure, PartitionError> {
    let cells = hg.cell_weights.len();
    if cells < 2 {
        return Err(PartitionError::Empty { cells });
    }
    if hg.nets.len() != hg.net_weights.len() {
        return Err(PartitionError::NetWeightCountMismatch {
            nets: hg.nets.len(),
            net_weights: hg.net_weights.len(),
        });
    }
    let mut nets = Vec::new();
    let mut cell_nets = vec![Vec::new(); cells];
    let mut scratch = Vec::new();
    for (net, (pins, &weight)) in hg.nets.iter().zip(&hg.net_weights).enumerate() {
        if let Some(&cell) = pins.iter().find(|&&c| c as usize >= cells) {
            return Err(PartitionError::CellOutOfRange { net, cell, cells });
        }
        scratch.clear();
        scratch.extend_from_slice(pins);
        scratch.sort_unstable();
        if let Some(pair) = scratch.windows(2).find(|w| w[0] == w[1]) {
            return Err(PartitionError::DuplicatePinInNet { net, cell: pair[0] });
        }
        if pins.len() < 2 {
            continue;
        }
        let Ok(index) = u32::try_from(nets.len()) else {
            // More multi-pin nets than u32 can index; treat as out of range.
            return Err(PartitionError::CellOutOfRange {
                net,
                cell: u32::MAX,
                cells,
            });
        };
        for &c in pins {
            cell_nets[c as usize].push(index);
        }
        nets.push((pins.clone(), u64::from(weight)));
    }
    let weights: Vec<u64> = hg.cell_weights.iter().map(|&w| u64::from(w)).collect();
    let total_weight: u64 = weights.iter().sum();
    if total_weight == 0 {
        return Err(PartitionError::ZeroTotalWeight);
    }
    let max_cell_weight = weights.iter().copied().max().unwrap_or(0);
    Ok(Structure {
        weights,
        nets,
        cell_nets,
        total_weight,
        max_cell_weight,
    })
}

/// Validated problem: structure plus the balance bound.
struct Problem {
    st: Structure,
    /// Maximum allowed `|w0 - w1|` for any returned partition.
    allowed: u64,
}

fn validate(hg: &Hypergraph, cfg: &PartitionConfig) -> Result<Problem, PartitionError> {
    let tol = cfg.balance_tolerance;
    if !tol.is_finite() || !(0.0..=1.0).contains(&tol) {
        return Err(PartitionError::InvalidTolerance(tol));
    }
    let st = validate_structure(hg)?;
    // tol * W <= W, which is exactly representable up to 2^53; floor keeps the
    // bound an integer so every comparison afterwards is exact.
    let tol_weight = (tol * st.total_weight as f64).floor() as u64;
    let rest = st.total_weight - st.max_cell_weight;
    if st.max_cell_weight > rest && st.max_cell_weight - rest > tol_weight {
        return Err(PartitionError::Infeasible {
            max_cell_weight: st.max_cell_weight,
            total_weight: st.total_weight,
            allowed_excess: tol_weight,
        });
    }
    let allowed = tol_weight + st.max_cell_weight;
    Ok(Problem { st, allowed })
}

fn check_sides(cells: usize, side: &[u8]) -> Result<(), PartitionError> {
    if side.len() != cells {
        return Err(PartitionError::SideLengthMismatch {
            cells,
            sides: side.len(),
        });
    }
    if let Some((cell, &value)) = side.iter().enumerate().find(|&(_, &s)| s > 1) {
        return Err(PartitionError::InvalidSide { cell, value });
    }
    Ok(())
}

fn compute_cut(st: &Structure, side: &[u8]) -> u64 {
    st.nets
        .iter()
        .filter(|(pins, _)| {
            let first = side[pins[0] as usize];
            pins.iter().any(|&p| side[p as usize] != first)
        })
        .map(|&(_, w)| w)
        .sum()
}

fn part_weights(st: &Structure, side: &[u8]) -> [u64; 2] {
    let mut pw = [0u64; 2];
    for (&w, &s) in st.weights.iter().zip(side) {
        pw[s as usize] += w;
    }
    pw
}

/// Recomputes the cut of `side` from scratch.
pub fn cut_size(hg: &Hypergraph, side: &[u8]) -> Result<u64, PartitionError> {
    let st = validate_structure(hg)?;
    check_sides(st.weights.len(), side)?;
    Ok(compute_cut(&st, side))
}

/// Largest `|w0 - w1|` a returned partition may have for this input.
pub fn balance_limit(hg: &Hypergraph, cfg: &PartitionConfig) -> Result<u64, PartitionError> {
    Ok(validate(hg, cfg)?.allowed)
}

/// Knuth's MMIX 64-bit linear congruential generator.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }
}

fn greedy_sides(st: &Structure, seed: u64) -> Vec<u8> {
    let n = st.weights.len();
    let keys: Vec<u64> = if seed == 0 {
        vec![0; n]
    } else {
        let mut lcg = Lcg(seed);
        (0..n).map(|_| lcg.next()).collect()
    };
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| {
        st.weights[b]
            .cmp(&st.weights[a])
            .then(keys[a].cmp(&keys[b]))
            .then(a.cmp(&b))
    });
    let mut side = vec![0u8; n];
    let mut pw = [0u64; 2];
    for c in order {
        let s = usize::from(pw[0] > pw[1]);
        side[c] = s as u8;
        pw[s] += st.weights[c];
    }
    side
}

fn finish(
    problem: &Problem,
    side: Vec<u8>,
    cut: u64,
    passes: u32,
) -> Result<Bisection, PartitionError> {
    let recomputed = compute_cut(&problem.st, &side);
    if recomputed != cut {
        return Err(PartitionError::CutMismatch {
            incremental: cut,
            recomputed,
        });
    }
    let pw = part_weights(&problem.st, &side);
    let imbalance = pw[0].abs_diff(pw[1]);
    if imbalance > problem.allowed {
        return Err(PartitionError::Unbalanced {
            imbalance,
            allowed: problem.allowed,
        });
    }
    Ok(Bisection {
        side,
        cut,
        part_weights: pw,
        passes,
    })
}

/// Returns the greedy initial partition without any FM refinement.
pub fn initial_partition(
    hg: &Hypergraph,
    cfg: &PartitionConfig,
) -> Result<Bisection, PartitionError> {
    let problem = validate(hg, cfg)?;
    let side = greedy_sides(&problem.st, cfg.seed);
    let cut = compute_cut(&problem.st, &side);
    finish(&problem, side, cut, 0)
}

/// Bisects `hg`: greedy initial partition followed by FM refinement.
pub fn bisect(hg: &Hypergraph, cfg: &PartitionConfig) -> Result<Bisection, PartitionError> {
    let problem = validate(hg, cfg)?;
    let side = greedy_sides(&problem.st, cfg.seed);
    run_fm(&problem, side, cfg.max_passes)
}

/// Runs FM refinement starting from an existing partition.
///
/// The partition must have one entry (`0` or `1`) per cell and satisfy the
/// balance constraint. The seed is not used. Refining an output of [`bisect`]
/// or [`refine`] with the same configuration returns it unchanged.
pub fn refine(
    hg: &Hypergraph,
    cfg: &PartitionConfig,
    side: &[u8],
) -> Result<Bisection, PartitionError> {
    let problem = validate(hg, cfg)?;
    check_sides(problem.st.weights.len(), side)?;
    let pw = part_weights(&problem.st, side);
    let imbalance = pw[0].abs_diff(pw[1]);
    if imbalance > problem.allowed {
        return Err(PartitionError::Unbalanced {
            imbalance,
            allowed: problem.allowed,
        });
    }
    run_fm(&problem, side.to_vec(), cfg.max_passes)
}

fn run_fm(
    problem: &Problem,
    mut side: Vec<u8>,
    max_passes: u32,
) -> Result<Bisection, PartitionError> {
    let mut cut = compute_cut(&problem.st, &side);
    let mut passes = 0;
    while passes < max_passes {
        passes += 1;
        let mut pass = Pass::new(problem, &mut side, cut);
        let improved = pass.run();
        cut = pass.cut;
        if !improved {
            break;
        }
    }
    finish(problem, side, cut, passes)
}

/// Gain-bucket entry: (negated gain, reversed update stamp, cell).
type BucketKey = (i64, u64, u32);

/// State of one FM pass.
struct Pass<'a> {
    st: &'a Structure,
    allowed: u64,
    side: &'a mut [u8],
    pw: [u64; 2],
    /// Pin count of every net on side 0 and side 1.
    count: Vec<[u32; 2]>,
    gain: Vec<i64>,
    locked: Vec<bool>,
    /// Gain-update stamp per cell; later updates sort first within a gain.
    stamp: Vec<u64>,
    /// Next update stamp.
    clock: u64,
    /// Free cells per side, ordered by (gain desc, most recently updated
    /// first, index asc).
    buckets: [BTreeSet<BucketKey>; 2],
    cut: u64,
}

impl<'a> Pass<'a> {
    fn new(problem: &'a Problem, side: &'a mut [u8], cut: u64) -> Self {
        let st = &problem.st;
        let n = st.weights.len();
        let count: Vec<[u32; 2]> = st
            .nets
            .iter()
            .map(|(pins, _)| {
                let mut c = [0u32; 2];
                for &p in pins {
                    c[side[p as usize] as usize] += 1;
                }
                c
            })
            .collect();
        let mut gain = vec![0i64; n];
        let mut buckets = [BTreeSet::new(), BTreeSet::new()];
        for c in 0..n {
            let from = side[c] as usize;
            let mut g = 0i64;
            for &ni in &st.cell_nets[c] {
                let w = st.nets[ni as usize].1 as i64;
                let cnt = count[ni as usize];
                if cnt[from] == 1 {
                    g += w;
                }
                if cnt[1 - from] == 0 {
                    g -= w;
                }
            }
            gain[c] = g;
            buckets[from].insert((-g, u64::MAX, c as u32));
        }
        let pw = part_weights(st, side);
        Self {
            st,
            allowed: problem.allowed,
            side,
            pw,
            count,
            gain,
            locked: vec![false; n],
            stamp: vec![0; n],
            clock: 0,
            buckets,
            cut,
        }
    }

    /// Changes the gain of a free cell, keeping its bucket entry in sync.
    fn adjust(&mut self, cell: u32, delta: i64) {
        let c = cell as usize;
        if self.locked[c] {
            return;
        }
        let s = self.side[c] as usize;
        self.buckets[s].remove(&self.key(cell));
        self.gain[c] += delta;
        self.clock += 1;
        self.stamp[c] = self.clock;
        self.buckets[s].insert(self.key(cell));
    }

    fn key(&self, cell: u32) -> BucketKey {
        let c = cell as usize;
        (-self.gain[c], u64::MAX - self.stamp[c], cell)
    }

    /// Best free cell of side `s` whose move keeps the in-pass balance bound.
    fn candidate(&self, s: usize, move_limit: u64) -> Option<(i64, u32)> {
        let (from_w, to_w) = (self.pw[s], self.pw[1 - s]);
        self.buckets[s]
            .iter()
            .find(|&&(_, _, c)| {
                let w = self.st.weights[c as usize];
                (from_w - w).abs_diff(to_w + w) <= move_limit
            })
            .map(|&(ng, _, c)| (-ng, c))
    }

    fn move_cell(&mut self, cell: u32) {
        let c = cell as usize;
        let from = self.side[c] as usize;
        let to = 1 - from;
        self.buckets[from].remove(&self.key(cell));
        self.locked[c] = true;
        let st = self.st;
        for &ni in &st.cell_nets[c] {
            let (pins, w) = &st.nets[ni as usize];
            let w = *w as i64;
            let ni = ni as usize;
            match self.count[ni][to] {
                0 => {
                    for &p in pins {
                        self.adjust(p, w);
                    }
                }
                1 => {
                    if let Some(&p) = pins.iter().find(|&&p| self.side[p as usize] as usize == to) {
                        self.adjust(p, -w);
                    }
                }
                _ => {}
            }
            self.count[ni][from] -= 1;
            self.count[ni][to] += 1;
            match self.count[ni][from] {
                0 => {
                    for &p in pins {
                        self.adjust(p, -w);
                    }
                }
                1 => {
                    if let Some(&p) = pins
                        .iter()
                        .find(|&&p| p != cell && self.side[p as usize] as usize == from)
                    {
                        self.adjust(p, w);
                    }
                }
                _ => {}
            }
        }
        self.side[c] = to as u8;
        let w = st.weights[c];
        self.pw[from] -= w;
        self.pw[to] += w;
    }

    /// Runs the pass; returns whether the cut strictly improved.
    fn run(&mut self) -> bool {
        let start_cut = i128::from(self.cut);
        let mut cur = start_cut;
        let mut best = start_cut;
        let mut best_len = 0usize;
        let mut moves: Vec<u32> = Vec::new();
        let move_limit = self.allowed + self.st.max_cell_weight;
        loop {
            let c0 = self.candidate(0, move_limit);
            let c1 = self.candidate(1, move_limit);
            let pick = match (c0, c1) {
                (None, None) => break,
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (Some(a), Some(b)) => {
                    // Higher gain first, then the move from the heavier side,
                    // then the lower cell index.
                    let heavier_is_0 = self.pw[0] >= self.pw[1];
                    match a.0.cmp(&b.0) {
                        std::cmp::Ordering::Greater => a,
                        std::cmp::Ordering::Less => b,
                        std::cmp::Ordering::Equal => {
                            if self.pw[0] != self.pw[1] {
                                if heavier_is_0 { a } else { b }
                            } else if a.1 <= b.1 {
                                a
                            } else {
                                b
                            }
                        }
                    }
                }
            };
            let (g, cell) = pick;
            self.move_cell(cell);
            cur -= i128::from(g);
            moves.push(cell);
            if cur < best && self.pw[0].abs_diff(self.pw[1]) <= self.allowed {
                best = cur;
                best_len = moves.len();
            }
        }
        for &cell in moves[best_len..].iter().rev() {
            let c = cell as usize;
            let from = self.side[c] as usize;
            let w = self.st.weights[c];
            self.side[c] = (1 - from) as u8;
            self.pw[from] -= w;
            self.pw[1 - from] += w;
        }
        // `best` is a cut reached by a sequence of exact gain updates starting
        // from a non-negative cut; the final recomputation in `finish` checks it.
        self.cut = u64::try_from(best).unwrap_or(u64::MAX);
        best < start_cut
    }
}
