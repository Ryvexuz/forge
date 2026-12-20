//! Simulated-annealing component placement.
//!
//! Components are axis-aligned rectangles positioned by their centre and an
//! orientation in quarter turns (`rot` in `0..4`, counter-clockwise). The cost
//! being minimised is
//!
//! ```text
//! total = Σ weight · HPWL(net)
//!       + λ_overlap  · Σ_{i<j} overlap_area(i, j)
//!       + λ_keepout  · Σ_{i,k} intrusion_area(i, keepout k)
//!       + λ_boundary · Σ_i area of component i outside the board
//! ```
//!
//! Moves are a temperature-scaled displacement, a position swap between two
//! movable components of identical size, and a 90° rotation. Acceptance uses
//! the Metropolis criterion driven by a built-in xorshift64* generator and a
//! software exponential built only from IEEE-754 basic operations, so a given
//! problem and seed produce bit-identical results on every OS.
//!
//! Overlap lengths thinner than [`LEN_EPS`] are treated as numerical noise and
//! count as zero, so abutting components never register a phantom overlap.

use std::collections::BTreeSet;
use std::fmt;

/// Lengths at or below this value are treated as zero when measuring overlap,
/// keepout intrusion and boundary excess.
pub const LEN_EPS: f64 = 1e-9;

/// Upper bound on the total number of annealing moves (`steps × iters_per_temp`).
pub const MAX_ITERATIONS: u64 = 50_000_000;

/// Upper bound on the number of candidate grid cells scanned by [`legalize`].
pub const MAX_GRID_CELLS: u64 = 4_000_000;

/// Fraction of the board's larger side used as the displacement range at the
/// lowest temperatures (the range never shrinks below this).
const MIN_RANGE_FRACTION: f64 = 0.01;

/// Probability of attempting a swap move (when a same-size partner exists).
const SWAP_PROBABILITY: f64 = 0.15;

/// Cumulative probability threshold for a rotate move (when allowed).
const ROTATE_THRESHOLD: f64 = 0.30;

/// Axis-aligned rectangle given by its minimum corner and size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    pub fn x1(&self) -> f64 {
        self.x + self.w
    }

    pub fn y1(&self) -> f64 {
        self.y + self.h
    }

    pub fn area(&self) -> f64 {
        self.w * self.h
    }

    fn is_finite_positive(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.w.is_finite()
            && self.h.is_finite()
            && self.w > 0.0
            && self.h > 0.0
            && self.x1().is_finite()
            && self.y1().is_finite()
            && self.area().is_finite()
    }
}

/// A component to be placed.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaceComponent {
    /// Unique, non-empty identifier (e.g. reference designator).
    pub id: String,
    /// Width at rotation 0.
    pub w: f64,
    /// Height at rotation 0.
    pub h: f64,
    /// Fixed centre position. Fixed components keep rotation 0 and never move.
    pub fixed: Option<[f64; 2]>,
    /// Whether the annealer may rotate the component by quarter turns.
    pub allow_rotate: bool,
}

/// A weighted net connecting component pins.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaceNet {
    /// `(component index, pin offset from the component centre at rotation 0)`.
    pub pins: Vec<(usize, [f64; 2])>,
    /// Non-negative HPWL weight.
    pub weight: f64,
}

/// Penalty multipliers applied to the non-wirelength cost terms.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CostWeights {
    pub overlap: f64,
    pub keepout: f64,
    pub boundary: f64,
}

impl Default for CostWeights {
    fn default() -> Self {
        Self {
            overlap: 10.0,
            keepout: 10.0,
            boundary: 10.0,
        }
    }
}

/// A complete placement problem.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaceProblem {
    pub board: Rect,
    pub keepouts: Vec<Rect>,
    pub comps: Vec<PlaceComponent>,
    pub nets: Vec<PlaceNet>,
    pub weights: CostWeights,
}

impl PlaceProblem {
    /// Builds a problem with [`CostWeights::default`].
    pub fn new(
        board: Rect,
        keepouts: Vec<Rect>,
        comps: Vec<PlaceComponent>,
        nets: Vec<PlaceNet>,
    ) -> Self {
        Self {
            board,
            keepouts,
            comps,
            nets,
            weights: CostWeights::default(),
        }
    }
}

/// Geometric cooling schedule: `T ← T · alpha` while `T > t_min`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnnealSchedule {
    pub t0: f64,
    pub alpha: f64,
    pub iters_per_temp: usize,
    pub t_min: f64,
    pub seed: u64,
}

/// Component centres and quarter-turn rotations, indexed like `PlaceProblem::comps`.
#[derive(Debug, Clone, PartialEq)]
pub struct Placement {
    pub pos: Vec<[f64; 2]>,
    pub rot: Vec<u8>,
}

/// Individual cost terms (unweighted) and the weighted total.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CostBreakdown {
    /// Σ weight · HPWL.
    pub hpwl: f64,
    /// Σ pairwise overlap area.
    pub overlap: f64,
    /// Σ keepout intrusion area.
    pub keepout: f64,
    /// Σ component area outside the board.
    pub boundary: f64,
    /// `hpwl + λ_overlap·overlap + λ_keepout·keepout + λ_boundary·boundary`.
    pub total: f64,
}

/// Run statistics returned by [`anneal`].
#[derive(Debug, Clone, PartialEq)]
pub struct AnnealStats {
    /// Number of temperature levels visited.
    pub temperature_steps: usize,
    /// Number of moves proposed.
    pub iterations: u64,
    /// Number of moves accepted.
    pub accepted: u64,
    /// Total cost of the initial placement.
    pub initial_cost: f64,
    /// Best total cost seen at the end of each temperature level (non-increasing).
    pub best_trace: Vec<f64>,
    /// Full recomputed cost breakdown of the returned placement.
    pub best: CostBreakdown,
}

/// Validation errors for placement inputs.
#[derive(Debug, Clone, PartialEq)]
pub enum PlacementError {
    /// The board rectangle is non-finite (including an overflowing far corner
    /// or area) or has a non-positive size.
    InvalidBoard,
    /// A keepout rectangle is non-finite (including an overflowing far corner
    /// or area) or has a non-positive size.
    InvalidKeepout { index: usize },
    /// The problem has no components.
    NoComponents,
    /// A component id is empty.
    EmptyId { index: usize },
    /// Two components share an id.
    DuplicateId { id: String },
    /// A component size is non-finite or non-positive.
    InvalidSize { index: usize },
    /// A component does not fit on the board in any allowed orientation.
    ComponentTooLarge { index: usize },
    /// The summed component area exceeds the board area.
    BoardTooSmall {
        component_area: f64,
        board_area: f64,
    },
    /// A fixed component position is non-finite or its footprint leaves the board.
    FixedOutsideBoard { index: usize },
    /// A net has fewer than two pins.
    NetTooSmall { net: usize },
    /// A net pin references a component index that does not exist.
    BadPinComponent { net: usize, comp: usize },
    /// A net pin offset is non-finite.
    BadPinOffset { net: usize },
    /// A net weight is non-finite or negative.
    BadNetWeight { net: usize },
    /// A cost weight is non-finite or negative.
    BadCostWeight,
    /// `alpha` is not inside the open interval (0, 1).
    BadAlpha,
    /// `t0` / `t_min` are non-finite, non-positive or `t_min >= t0`.
    BadTemperature,
    /// `iters_per_temp` is zero.
    ZeroIterations,
    /// The schedule would exceed [`MAX_ITERATIONS`] moves.
    TooManyIterations,
    /// The placement vectors do not match the component count.
    PlacementLength {
        expected: usize,
        pos: usize,
        rot: usize,
    },
    /// A placement position is non-finite.
    BadPosition { index: usize },
    /// A placement rotation is outside `0..4`.
    BadRotation { index: usize },
    /// A component index passed to a delta function is out of range.
    BadIndex { index: usize },
    /// A swap was requested between a component and itself.
    SelfSwap { index: usize },
    /// The legalization grid pitch is non-finite or non-positive.
    BadGrid,
    /// The legalization grid would exceed [`MAX_GRID_CELLS`] cells.
    GridTooFine,
    /// Two fixed components overlap, so no legal placement exists.
    FixedOverlap { a: usize, b: usize },
    /// A fixed component intrudes into a keepout, so no legal placement exists.
    FixedKeepout { index: usize, keepout: usize },
    /// A cost term or cost difference is not finite (coordinates, pin offsets
    /// or weights too large to evaluate in `f64`).
    CostOverflow,
    /// No free grid site was found for a component.
    LegalizationFailed { index: usize },
}

impl fmt::Display for PlacementError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBoard => write!(f, "board rectangle must be finite with positive size"),
            Self::InvalidKeepout { index } => {
                write!(f, "keepout {index} must be finite with positive size")
            }
            Self::NoComponents => write!(f, "placement problem has no components"),
            Self::EmptyId { index } => write!(f, "component {index} has an empty id"),
            Self::DuplicateId { id } => write!(f, "duplicate component id {id:?}"),
            Self::InvalidSize { index } => {
                write!(f, "component {index} size must be finite and positive")
            }
            Self::ComponentTooLarge { index } => {
                write!(f, "component {index} does not fit on the board")
            }
            Self::BoardTooSmall {
                component_area,
                board_area,
            } => write!(
                f,
                "component area {component_area} exceeds board area {board_area}"
            ),
            Self::FixedOutsideBoard { index } => {
                write!(f, "fixed component {index} lies outside the board")
            }
            Self::NetTooSmall { net } => write!(f, "net {net} has fewer than two pins"),
            Self::BadPinComponent { net, comp } => {
                write!(f, "net {net} references missing component {comp}")
            }
            Self::BadPinOffset { net } => write!(f, "net {net} has a non-finite pin offset"),
            Self::BadNetWeight { net } => {
                write!(f, "net {net} weight must be finite and non-negative")
            }
            Self::BadCostWeight => write!(f, "cost weights must be finite and non-negative"),
            Self::BadAlpha => write!(f, "alpha must lie strictly between 0 and 1"),
            Self::BadTemperature => {
                write!(f, "temperatures must be finite, positive and t_min < t0")
            }
            Self::ZeroIterations => write!(f, "iters_per_temp must be positive"),
            Self::TooManyIterations => {
                write!(f, "schedule exceeds {MAX_ITERATIONS} total iterations")
            }
            Self::PlacementLength { expected, pos, rot } => write!(
                f,
                "placement has {pos} positions and {rot} rotations, expected {expected}"
            ),
            Self::BadPosition { index } => write!(f, "position {index} is not finite"),
            Self::BadRotation { index } => write!(f, "rotation {index} is outside 0..4"),
            Self::BadIndex { index } => write!(f, "component index {index} is out of range"),
            Self::SelfSwap { index } => write!(f, "cannot swap component {index} with itself"),
            Self::BadGrid => write!(f, "grid pitch must be finite and positive"),
            Self::GridTooFine => write!(f, "grid exceeds {MAX_GRID_CELLS} cells"),
            Self::FixedOverlap { a, b } => {
                write!(f, "fixed components {a} and {b} overlap")
            }
            Self::FixedKeepout { index, keepout } => {
                write!(f, "fixed component {index} intrudes into keepout {keepout}")
            }
            Self::CostOverflow => write!(f, "placement cost is not finite"),
            Self::LegalizationFailed { index } => {
                write!(f, "no legal grid site for component {index}")
            }
        }
    }
}

impl std::error::Error for PlacementError {}

/// xorshift64* pseudo-random generator (Vigna), seeded through splitmix64.
#[derive(Debug, Clone)]
pub struct XorShift64Star {
    state: u64,
}

impl XorShift64Star {
    pub fn new(seed: u64) -> Self {
        // splitmix64 scrambles the seed so that nearby seeds diverge immediately.
        let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        Self {
            state: if z == 0 { 0x2545_F491_4F6C_DD1D } else { z },
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform in `[0, 1)` with 53 bits of precision.
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// Uniform in `0..n` (returns 0 when `n == 0`).
    pub fn below(&mut self, n: usize) -> usize {
        ((u128::from(self.next_u64()) * n as u128) >> 64) as usize
    }
}

/// `e^x` for `x <= 0` using only IEEE-754 basic operations, so the result is
/// bit-identical on every platform (unlike the system libm).
fn det_exp_nonpos(x: f64) -> f64 {
    if x.is_nan() || x < -745.0 {
        return 0.0;
    }
    if x >= 0.0 {
        return 1.0;
    }
    let k = (x * std::f64::consts::LOG2_E).round();
    // Cody-Waite reduction: ln 2 split into a high part with trailing zero bits
    // (so `k * LN2_HI` is exact) and a low correction term (fdlibm constants).
    const LN2_HI: f64 = f64::from_bits(0x3FE6_2E42_FEE0_0000);
    const LN2_LO: f64 = f64::from_bits(0x3DEA_39EF_3579_3C76);
    let r = (x - k * LN2_HI) - k * LN2_LO;
    let mut p = 1.0;
    for i in (1..=14).rev() {
        p = 1.0 + r * p / f64::from(i);
    }
    // k lies in [-1075, 0]; scale by 2^k via exact power-of-two factors.
    let k = k as i64;
    if k >= -1022 {
        p * f64::from_bits(((k + 1023) as u64) << 52)
    } else {
        p * f64::from_bits(1u64 << 52) * f64::from_bits(((k + 1022 + 1023) as u64) << 52)
    }
}

fn effective_size(comp: &PlaceComponent, rot: u8) -> (f64, f64) {
    if rot % 2 == 1 {
        (comp.h, comp.w)
    } else {
        (comp.w, comp.h)
    }
}

fn rotate_offset(offset: [f64; 2], rot: u8) -> [f64; 2] {
    let [x, y] = offset;
    match rot % 4 {
        0 => [x, y],
        1 => [-y, x],
        2 => [-x, -y],
        _ => [y, -x],
    }
}

/// `[x0, y0, x1, y1]` footprint of a component.
fn footprint(comp: &PlaceComponent, pos: [f64; 2], rot: u8) -> [f64; 4] {
    let (w, h) = effective_size(comp, rot);
    [
        pos[0] - w / 2.0,
        pos[1] - h / 2.0,
        pos[0] + w / 2.0,
        pos[1] + h / 2.0,
    ]
}

fn overlap_len(a0: f64, a1: f64, b0: f64, b1: f64) -> f64 {
    let d = a1.min(b1) - a0.max(b0);
    if d > LEN_EPS { d } else { 0.0 }
}

fn overlap_area(a: [f64; 4], b: [f64; 4]) -> f64 {
    let dx = overlap_len(a[0], a[2], b[0], b[2]);
    if dx == 0.0 {
        return 0.0;
    }
    dx * overlap_len(a[1], a[3], b[1], b[3])
}

fn rect_bounds(r: &Rect) -> [f64; 4] {
    [r.x, r.y, r.x1(), r.y1()]
}

/// Area of the component's footprint outside the board.
fn outside_area(comp: &PlaceComponent, pos: [f64; 2], rot: u8, board: &Rect) -> f64 {
    let (w, h) = effective_size(comp, rot);
    let f = footprint(comp, pos, rot);
    let excess = |v: f64| if v > LEN_EPS { v } else { 0.0 };
    let inside_w = (w - excess(board.x - f[0]) - excess(f[2] - board.x1())).max(0.0);
    let inside_h = (h - excess(board.y - f[1]) - excess(f[3] - board.y1())).max(0.0);
    if inside_w == w && inside_h == h {
        0.0
    } else {
        w * h - inside_w * inside_h
    }
}

fn fits(board: &Rect, w: f64, h: f64) -> bool {
    w <= board.w + LEN_EPS && h <= board.h + LEN_EPS
}

fn validate_problem(problem: &PlaceProblem) -> Result<(), PlacementError> {
    let board = &problem.board;
    if !board.is_finite_positive() {
        return Err(PlacementError::InvalidBoard);
    }
    let wts = &problem.weights;
    for v in [wts.overlap, wts.keepout, wts.boundary] {
        if !v.is_finite() || v < 0.0 {
            return Err(PlacementError::BadCostWeight);
        }
    }
    for (index, k) in problem.keepouts.iter().enumerate() {
        if !k.is_finite_positive() {
            return Err(PlacementError::InvalidKeepout { index });
        }
    }
    if problem.comps.is_empty() {
        return Err(PlacementError::NoComponents);
    }
    let mut ids = BTreeSet::new();
    let mut total_area = 0.0;
    for (index, c) in problem.comps.iter().enumerate() {
        if c.id.is_empty() {
            return Err(PlacementError::EmptyId { index });
        }
        if !ids.insert(c.id.as_str()) {
            return Err(PlacementError::DuplicateId { id: c.id.clone() });
        }
        if !(c.w.is_finite() && c.h.is_finite() && c.w > 0.0 && c.h > 0.0) {
            return Err(PlacementError::InvalidSize { index });
        }
        let fits_any = if c.fixed.is_some() {
            fits(board, c.w, c.h)
        } else {
            fits(board, c.w, c.h) || (c.allow_rotate && fits(board, c.h, c.w))
        };
        if !fits_any {
            return Err(PlacementError::ComponentTooLarge { index });
        }
        if let Some(p) = c.fixed {
            if !(p[0].is_finite() && p[1].is_finite()) {
                return Err(PlacementError::FixedOutsideBoard { index });
            }
            let f = footprint(c, p, 0);
            if f[0] < board.x - LEN_EPS
                || f[1] < board.y - LEN_EPS
                || f[2] > board.x1() + LEN_EPS
                || f[3] > board.y1() + LEN_EPS
            {
                return Err(PlacementError::FixedOutsideBoard { index });
            }
        }
        total_area += c.w * c.h;
    }
    let board_area = board.area();
    if !total_area.is_finite() || total_area > board_area {
        return Err(PlacementError::BoardTooSmall {
            component_area: total_area,
            board_area,
        });
    }
    let n = problem.comps.len();
    for (net_idx, net) in problem.nets.iter().enumerate() {
        if net.pins.len() < 2 {
            return Err(PlacementError::NetTooSmall { net: net_idx });
        }
        if !net.weight.is_finite() || net.weight < 0.0 {
            return Err(PlacementError::BadNetWeight { net: net_idx });
        }
        for &(comp, off) in &net.pins {
            if comp >= n {
                return Err(PlacementError::BadPinComponent { net: net_idx, comp });
            }
            if !(off[0].is_finite() && off[1].is_finite()) {
                return Err(PlacementError::BadPinOffset { net: net_idx });
            }
        }
    }
    Ok(())
}

fn validate_placement(n: usize, placement: &Placement) -> Result<(), PlacementError> {
    if placement.pos.len() != n || placement.rot.len() != n {
        return Err(PlacementError::PlacementLength {
            expected: n,
            pos: placement.pos.len(),
            rot: placement.rot.len(),
        });
    }
    for (index, p) in placement.pos.iter().enumerate() {
        if !(p[0].is_finite() && p[1].is_finite()) {
            return Err(PlacementError::BadPosition { index });
        }
    }
    for (index, &r) in placement.rot.iter().enumerate() {
        if r >= 4 {
            return Err(PlacementError::BadRotation { index });
        }
    }
    Ok(())
}

/// Number of temperature levels the schedule visits.
fn schedule_steps(schedule: &AnnealSchedule) -> Result<usize, PlacementError> {
    let s = schedule;
    if !(s.alpha.is_finite() && s.alpha > 0.0 && s.alpha < 1.0) {
        return Err(PlacementError::BadAlpha);
    }
    if !(s.t0.is_finite() && s.t_min.is_finite() && s.t0 > 0.0 && s.t_min > 0.0 && s.t_min < s.t0) {
        return Err(PlacementError::BadTemperature);
    }
    if s.iters_per_temp == 0 {
        return Err(PlacementError::ZeroIterations);
    }
    let max_steps = MAX_ITERATIONS / s.iters_per_temp as u64;
    let mut steps = 0u64;
    let mut t = s.t0;
    while t > s.t_min {
        steps += 1;
        if steps > max_steps {
            return Err(PlacementError::TooManyIterations);
        }
        t *= s.alpha;
    }
    Ok(steps as usize)
}

/// One component's proposed new state.
#[derive(Debug, Clone, Copy)]
struct Change {
    idx: usize,
    pos: [f64; 2],
    rot: u8,
}

/// Validated cost evaluator with per-component net adjacency for incremental deltas.
#[derive(Debug, Clone)]
pub struct CostModel<'a> {
    problem: &'a PlaceProblem,
    comp_nets: Vec<Vec<usize>>,
}

impl<'a> CostModel<'a> {
    /// Validates `problem` and builds the net adjacency.
    pub fn new(problem: &'a PlaceProblem) -> Result<Self, PlacementError> {
        validate_problem(problem)?;
        let mut comp_nets: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); problem.comps.len()];
        for (net_idx, net) in problem.nets.iter().enumerate() {
            for &(comp, _) in &net.pins {
                comp_nets[comp].insert(net_idx);
            }
        }
        Ok(Self {
            problem,
            comp_nets: comp_nets
                .into_iter()
                .map(|s| s.into_iter().collect())
                .collect(),
        })
    }

    /// Full cost breakdown of `placement`.
    pub fn breakdown(&self, placement: &Placement) -> Result<CostBreakdown, PlacementError> {
        validate_placement(self.problem.comps.len(), placement)?;
        finite_breakdown(self.breakdown_unchecked(placement))
    }

    /// Cost change from moving component `idx` to `pos` with rotation `rot`.
    pub fn delta_move(
        &self,
        placement: &Placement,
        idx: usize,
        pos: [f64; 2],
        rot: u8,
    ) -> Result<f64, PlacementError> {
        let n = self.problem.comps.len();
        validate_placement(n, placement)?;
        if idx >= n {
            return Err(PlacementError::BadIndex { index: idx });
        }
        if !(pos[0].is_finite() && pos[1].is_finite()) {
            return Err(PlacementError::BadPosition { index: idx });
        }
        if rot >= 4 {
            return Err(PlacementError::BadRotation { index: idx });
        }
        finite_delta(self.delta_unchecked(placement, &[Change { idx, pos, rot }]))
    }

    /// Cost change from exchanging the positions of components `a` and `b`
    /// (each keeps its own rotation).
    pub fn delta_swap(
        &self,
        placement: &Placement,
        a: usize,
        b: usize,
    ) -> Result<f64, PlacementError> {
        let n = self.problem.comps.len();
        validate_placement(n, placement)?;
        for i in [a, b] {
            if i >= n {
                return Err(PlacementError::BadIndex { index: i });
            }
        }
        if a == b {
            return Err(PlacementError::SelfSwap { index: a });
        }
        finite_delta(self.delta_unchecked(placement, &swap_changes(placement, a, b)))
    }

    fn weighted(&self, hpwl: f64, overlap: f64, keepout: f64, boundary: f64) -> f64 {
        let w = &self.problem.weights;
        hpwl + scaled(w.overlap, overlap)
            + scaled(w.keepout, keepout)
            + scaled(w.boundary, boundary)
    }

    /// Weighted HPWL of one net: `0.0` for a zero-weight net, otherwise a
    /// non-negative value that is `+inf` (never NaN) when a pin coordinate or
    /// the span overflows.
    fn net_hpwl(&self, net_idx: usize, placement: &Placement, changes: &[Change]) -> f64 {
        let net = &self.problem.nets[net_idx];
        if net.weight == 0.0 {
            return 0.0;
        }
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        for &(comp, off) in &net.pins {
            let (pos, rot) = state_of(placement, changes, comp);
            let o = rotate_offset(off, rot);
            for axis in 0..2 {
                let v = pos[axis] + o[axis];
                if !v.is_finite() {
                    return f64::INFINITY;
                }
                lo[axis] = lo[axis].min(v);
                hi[axis] = hi[axis].max(v);
            }
        }
        net.weight * ((hi[0] - lo[0]) + (hi[1] - lo[1]))
    }

    fn comp_footprint(&self, placement: &Placement, changes: &[Change], i: usize) -> [f64; 4] {
        let (pos, rot) = state_of(placement, changes, i);
        footprint(&self.problem.comps[i], pos, rot)
    }

    fn keepout_of(&self, f: [f64; 4]) -> f64 {
        self.problem
            .keepouts
            .iter()
            .map(|k| overlap_area(f, rect_bounds(k)))
            .sum()
    }

    fn breakdown_unchecked(&self, placement: &Placement) -> CostBreakdown {
        let p = self.problem;
        let hpwl: f64 = (0..p.nets.len())
            .map(|n| self.net_hpwl(n, placement, &[]))
            .sum();
        let fps: Vec<[f64; 4]> = (0..p.comps.len())
            .map(|i| self.comp_footprint(placement, &[], i))
            .collect();
        let mut overlap = 0.0;
        for i in 0..fps.len() {
            for j in (i + 1)..fps.len() {
                overlap += overlap_area(fps[i], fps[j]);
            }
        }
        let keepout: f64 = fps.iter().map(|&f| self.keepout_of(f)).sum();
        let boundary: f64 = (0..p.comps.len())
            .map(|i| outside_area(&p.comps[i], placement.pos[i], placement.rot[i], &p.board))
            .sum();
        CostBreakdown {
            hpwl,
            overlap,
            keepout,
            boundary,
            total: self.weighted(hpwl, overlap, keepout, boundary),
        }
    }

    /// Weighted cost difference after applying `changes` (distinct indices).
    fn delta_unchecked(&self, placement: &Placement, changes: &[Change]) -> f64 {
        let p = self.problem;
        let mut nets = BTreeSet::new();
        for c in changes {
            nets.extend(self.comp_nets[c.idx].iter().copied());
        }
        let mut d_hpwl = 0.0;
        for &n in &nets {
            d_hpwl += self.net_hpwl(n, placement, changes) - self.net_hpwl(n, placement, &[]);
        }

        let mut d_overlap = 0.0;
        let mut d_keepout = 0.0;
        let mut d_boundary = 0.0;
        for (ci, c) in changes.iter().enumerate() {
            let old_f = self.comp_footprint(placement, &[], c.idx);
            let new_f = footprint(&p.comps[c.idx], c.pos, c.rot);
            for j in 0..p.comps.len() {
                if j == c.idx {
                    continue;
                }
                // Count pairs of two changed components only once.
                if let Some(cj) = changes.iter().position(|o| o.idx == j)
                    && cj < ci
                {
                    continue;
                }
                let old_j = self.comp_footprint(placement, &[], j);
                let new_j = self.comp_footprint(placement, changes, j);
                d_overlap += overlap_area(new_f, new_j) - overlap_area(old_f, old_j);
            }
            d_keepout += self.keepout_of(new_f) - self.keepout_of(old_f);
            d_boundary += outside_area(&p.comps[c.idx], c.pos, c.rot, &p.board)
                - outside_area(
                    &p.comps[c.idx],
                    placement.pos[c.idx],
                    placement.rot[c.idx],
                    &p.board,
                );
        }
        self.weighted(d_hpwl, d_overlap, d_keepout, d_boundary)
    }
}

/// `weight · value` with a zero weight contributing exactly zero, so an
/// infinite unweighted term never turns into NaN.
fn scaled(weight: f64, value: f64) -> f64 {
    if weight == 0.0 { 0.0 } else { weight * value }
}

fn finite_breakdown(b: CostBreakdown) -> Result<CostBreakdown, PlacementError> {
    if [b.hpwl, b.overlap, b.keepout, b.boundary, b.total]
        .iter()
        .all(|v| v.is_finite())
    {
        Ok(b)
    } else {
        Err(PlacementError::CostOverflow)
    }
}

fn finite_delta(d: f64) -> Result<f64, PlacementError> {
    if d.is_finite() {
        Ok(d)
    } else {
        Err(PlacementError::CostOverflow)
    }
}

fn state_of(placement: &Placement, changes: &[Change], i: usize) -> ([f64; 2], u8) {
    match changes.iter().find(|c| c.idx == i) {
        Some(c) => (c.pos, c.rot),
        None => (placement.pos[i], placement.rot[i]),
    }
}

fn swap_changes(placement: &Placement, a: usize, b: usize) -> [Change; 2] {
    [
        Change {
            idx: a,
            pos: placement.pos[b],
            rot: placement.rot[a],
        },
        Change {
            idx: b,
            pos: placement.pos[a],
            rot: placement.rot[b],
        },
    ]
}

fn apply(placement: &mut Placement, changes: &[Change]) {
    for c in changes {
        placement.pos[c.idx] = c.pos;
        placement.rot[c.idx] = c.rot;
    }
}

/// Clamps a centre coordinate so a span of `len` stays within `[lo, lo + extent]`.
fn clamp_center(v: f64, lo: f64, extent: f64, len: f64) -> f64 {
    let min = lo + len / 2.0;
    let max = lo + extent - len / 2.0;
    if min > max {
        lo + extent / 2.0
    } else {
        v.clamp(min, max)
    }
}

fn clamp_to_board(board: &Rect, comp: &PlaceComponent, pos: [f64; 2], rot: u8) -> [f64; 2] {
    let (w, h) = effective_size(comp, rot);
    [
        clamp_center(pos[0], board.x, board.w, w),
        clamp_center(pos[1], board.y, board.h, h),
    ]
}

/// Full cost breakdown of `placement` for `problem`.
///
/// Returns an error (instead of panicking) when the problem or placement is invalid.
pub fn cost(
    problem: &PlaceProblem,
    placement: &Placement,
) -> Result<CostBreakdown, PlacementError> {
    CostModel::new(problem)?.breakdown(placement)
}

/// Deterministic random initial placement: fixed parts at their fixed position,
/// movable parts uniformly inside the board.
fn initial_placement(problem: &PlaceProblem, rng: &mut XorShift64Star) -> Placement {
    let board = &problem.board;
    let n = problem.comps.len();
    let mut pos = Vec::with_capacity(n);
    let mut rot = Vec::with_capacity(n);
    for c in &problem.comps {
        match c.fixed {
            Some(p) => {
                pos.push(p);
                rot.push(0);
            }
            None => {
                let r = if fits(board, c.w, c.h) { 0 } else { 1 };
                let guess = [
                    board.x + rng.next_f64() * board.w,
                    board.y + rng.next_f64() * board.h,
                ];
                pos.push(clamp_to_board(board, c, guess, r));
                rot.push(r);
            }
        }
    }
    Placement { pos, rot }
}

/// Runs simulated annealing and returns the best placement found.
pub fn anneal(
    problem: &PlaceProblem,
    schedule: &AnnealSchedule,
) -> Result<(Placement, AnnealStats), PlacementError> {
    let model = CostModel::new(problem)?;
    let steps = schedule_steps(schedule)?;
    let board = &problem.board;
    let comps = &problem.comps;
    let mut rng = XorShift64Star::new(schedule.seed);

    let movable: Vec<usize> = (0..comps.len())
        .filter(|&i| comps[i].fixed.is_none())
        .collect();
    let partners: Vec<Vec<usize>> = (0..comps.len())
        .map(|i| {
            if comps[i].fixed.is_some() {
                return Vec::new();
            }
            movable
                .iter()
                .copied()
                .filter(|&j| j != i && comps[j].w == comps[i].w && comps[j].h == comps[i].h)
                .collect()
        })
        .collect();

    let mut current = initial_placement(problem, &mut rng);
    // A finite starting cost keeps every later delta free of `inf - inf`: a
    // move to a non-finite state yields `+inf` and is always rejected.
    let mut current_cost = finite_breakdown(model.breakdown_unchecked(&current))?.total;
    let initial_cost = current_cost;
    let mut best = current.clone();
    let mut best_cost = current_cost;
    let mut best_trace = Vec::with_capacity(steps);
    let mut iterations = 0u64;
    let mut accepted = 0u64;
    let span = board.w.max(board.h);

    let mut t = schedule.t0;
    for _ in 0..steps {
        if !movable.is_empty() {
            let range = span * (t / schedule.t0).max(MIN_RANGE_FRACTION);
            for _ in 0..schedule.iters_per_temp {
                iterations += 1;
                let i = movable[rng.below(movable.len())];
                let comp = &comps[i];
                let roll = rng.next_f64();
                let rot_next = (current.rot[i] + 1) % 4;
                let (rw, rh) = effective_size(comp, rot_next);
                let mut changes = [Change {
                    idx: i,
                    pos: current.pos[i],
                    rot: current.rot[i],
                }; 2];
                let count = if roll < SWAP_PROBABILITY && !partners[i].is_empty() {
                    let j = partners[i][rng.below(partners[i].len())];
                    changes = swap_changes(&current, i, j);
                    2
                } else if roll < ROTATE_THRESHOLD && comp.allow_rotate && fits(board, rw, rh) {
                    changes[0].rot = rot_next;
                    changes[0].pos = clamp_to_board(board, comp, current.pos[i], rot_next);
                    1
                } else {
                    let dx = (rng.next_f64() * 2.0 - 1.0) * range;
                    let dy = (rng.next_f64() * 2.0 - 1.0) * range;
                    let p = current.pos[i];
                    changes[0].pos =
                        clamp_to_board(board, comp, [p[0] + dx, p[1] + dy], current.rot[i]);
                    1
                };
                let changes = &changes[..count];
                let delta = model.delta_unchecked(&current, changes);
                if delta.is_nan() {
                    return Err(PlacementError::CostOverflow);
                }
                let accept = delta <= 0.0 || rng.next_f64() < det_exp_nonpos(-delta / t);
                if accept {
                    apply(&mut current, changes);
                    current_cost += delta;
                    accepted += 1;
                    if current_cost < best_cost {
                        best_cost = current_cost;
                        best.clone_from(&current);
                    }
                }
            }
            // Resynchronise to remove floating-point drift from accumulated deltas.
            current_cost = finite_breakdown(model.breakdown_unchecked(&current))?.total;
            if current_cost < best_cost {
                best_cost = current_cost;
                best.clone_from(&current);
            }
        }
        best_trace.push(best_cost);
        t *= schedule.alpha;
    }

    let best_breakdown = finite_breakdown(model.breakdown_unchecked(&best))?;
    Ok((
        best,
        AnnealStats {
            temperature_steps: steps,
            iterations,
            accepted,
            initial_cost,
            best_trace,
            best: best_breakdown,
        },
    ))
}

/// Greedy grid legalization: removes overlaps and keepout intrusions.
///
/// Fixed components stay at their fixed position (rotation 0). Movable
/// components are processed largest-area first (ties by index); each keeps its
/// current spot when that spot is already legal, otherwise it moves to the
/// legal grid site (corners at `board.x + i·grid`, `board.y + j·grid`) nearest
/// its current centre, trying its current rotation first and, if allowed, a
/// quarter turn. Fixed components that overlap each other or intrude into a
/// keepout make the problem unsolvable and are rejected. The result has zero overlap, zero keepout intrusion and every
/// footprint inside the board.
pub fn legalize(
    problem: &PlaceProblem,
    placement: &Placement,
    grid: f64,
) -> Result<Placement, PlacementError> {
    validate_problem(problem)?;
    let comps = &problem.comps;
    let n = comps.len();
    validate_placement(n, placement)?;
    if !grid.is_finite() || grid <= 0.0 {
        return Err(PlacementError::BadGrid);
    }
    let board = &problem.board;
    let cells_x = (board.w / grid).floor() + 1.0;
    let cells_y = (board.h / grid).floor() + 1.0;
    if cells_x * cells_y > MAX_GRID_CELLS as f64 {
        return Err(PlacementError::GridTooFine);
    }
    let keepouts: Vec<[f64; 4]> = problem.keepouts.iter().map(rect_bounds).collect();

    let mut out = placement.clone();
    let mut placed: Vec<[f64; 4]> = Vec::with_capacity(n);
    let fixed: Vec<usize> = (0..n).filter(|&i| comps[i].fixed.is_some()).collect();
    for (k, &i) in fixed.iter().enumerate() {
        let p = comps[i].fixed.unwrap_or(placement.pos[i]);
        out.pos[i] = p;
        out.rot[i] = 0;
        let f = footprint(&comps[i], p, 0);
        for &j in &fixed[..k] {
            if overlap_area(f, footprint(&comps[j], out.pos[j], 0)) > 0.0 {
                return Err(PlacementError::FixedOverlap { a: j, b: i });
            }
        }
        if let Some(keepout) = keepouts.iter().position(|&k| overlap_area(f, k) > 0.0) {
            return Err(PlacementError::FixedKeepout { index: i, keepout });
        }
        placed.push(f);
    }

    let mut order: Vec<usize> = (0..n).filter(|&i| comps[i].fixed.is_none()).collect();
    order.sort_by(|&a, &b| {
        let aa = comps[a].w * comps[a].h;
        let ab = comps[b].w * comps[b].h;
        ab.total_cmp(&aa).then(a.cmp(&b))
    });

    let is_free = |f: [f64; 4], placed: &[[f64; 4]]| {
        f[0] >= board.x - LEN_EPS
            && f[1] >= board.y - LEN_EPS
            && f[2] <= board.x1() + LEN_EPS
            && f[3] <= board.y1() + LEN_EPS
            && placed.iter().all(|&o| overlap_area(f, o) == 0.0)
            && keepouts.iter().all(|&k| overlap_area(f, k) == 0.0)
    };

    for i in order {
        let comp = &comps[i];
        let cur = placement.pos[i];
        let cur_rot = placement.rot[i];
        let current_fp = footprint(comp, cur, cur_rot);
        if is_free(current_fp, &placed) {
            placed.push(current_fp);
            continue;
        }
        let mut rots = vec![cur_rot];
        if comp.allow_rotate {
            rots.push((cur_rot + 1) % 4);
        }
        let mut best: Option<(f64, [f64; 2], u8)> = None;
        for &r in &rots {
            let (w, h) = effective_size(comp, r);
            if !fits(board, w, h) {
                continue;
            }
            let nx = ((board.w - w) / grid + LEN_EPS).floor().max(0.0) as u64;
            let ny = ((board.h - h) / grid + LEN_EPS).floor().max(0.0) as u64;
            for iy in 0..=ny {
                for ix in 0..=nx {
                    let c = [
                        board.x + ix as f64 * grid + w / 2.0,
                        board.y + iy as f64 * grid + h / 2.0,
                    ];
                    let (ex, ey) = (c[0] - cur[0], c[1] - cur[1]);
                    let d = ex * ex + ey * ey;
                    if best.is_some_and(|(bd, _, _)| d >= bd) {
                        continue;
                    }
                    if is_free(footprint(comp, c, r), &placed) {
                        best = Some((d, c, r));
                    }
                }
            }
        }
        let Some((_, c, r)) = best else {
            return Err(PlacementError::LegalizationFailed { index: i });
        };
        out.pos[i] = c;
        out.rot[i] = r;
        placed.push(footprint(comp, c, r));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn det_exp_matches_std_closely() {
        for &x in &[0.0, -1e-6, -0.1, -0.5, -1.0, -2.5, -10.0, -50.0, -700.0] {
            let a = det_exp_nonpos(x);
            let b = f64::exp(x);
            assert!(
                (a - b).abs() <= 1e-14 * b.max(f64::MIN_POSITIVE),
                "x={x} a={a} b={b}"
            );
        }
        assert_eq!(det_exp_nonpos(-800.0), 0.0);
        assert_eq!(det_exp_nonpos(f64::NAN), 0.0);
    }

    #[test]
    fn rng_below_stays_in_range() {
        let mut rng = XorShift64Star::new(0);
        for _ in 0..1000 {
            assert!(rng.below(7) < 7);
            let f = rng.next_f64();
            assert!((0.0..1.0).contains(&f));
        }
        assert_eq!(rng.below(0), 0);
    }
}
