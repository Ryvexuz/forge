//! Lumped RC thermal network solver.
//!
//! A [`ThermalNetwork`] is a set of [`Node`]s joined by conductance
//! [`Link`]s. Each node has a heat capacity `C` in J/K and a heat source `Q`
//! in W, or a prescribed (Dirichlet) temperature. A link carries the heat flow
//! `g (T_a - T_b)` in W from node `a` to node `b`.
//!
//! With the symmetric conductance (graph Laplacian) matrix `G`, the network
//! obeys `C dT/dt = -G T + Q`. Fixed-temperature rows are eliminated: their
//! known temperatures move to the right-hand side, and any heat source or
//! capacitance on a fixed node is ignored (the boundary absorbs it).
//!
//! * [`ThermalNetwork::steady_state`] solves `G T = Q` on the free nodes. Each
//!   connected subnetwork (through links with `g > 0`) needs a fixed node,
//!   otherwise the temperature level is undetermined and the call returns
//!   [`NetError::FloatingSubnetwork`].
//! * [`Transient`] integrates with the theta scheme
//!   `(C/dt + θ G) T^{n+1} = (C/dt - (1-θ) G) T^n + Q`, θ = 1 for
//!   [`Scheme::BackwardEuler`] and θ = 1/2 for [`Scheme::CrankNicolson`]. The
//!   matrix is factored once and reused for every step. Floating subnetworks
//!   are allowed here, because the initial temperatures fix their level.
//!   Free nodes with `C = 0` are algebraic: they satisfy their instantaneous
//!   balance `(G T)_i = Q_i` at every time level. A subnetwork made only of
//!   algebraic nodes, with no link to a capacitive or fixed node, is singular
//!   and rejected with [`NetError::SingularAlgebraicSubnetwork`].
//!
//! Linear systems are dense and symmetric. They are solved with a Cholesky
//! factorization and fall back to `L D Lᵀ` when a Cholesky pivot drops below
//! `1e-14` times the largest diagonal entry. A fallback pivot below the same
//! tolerance is reported as [`NetError::Singular`].
//!
//! Every input is validated: non-finite values, negative capacitance or
//! conductance, self-links, out-of-range indices, empty networks and bad time
//! steps return a [`NetError`] instead of panicking.

use std::fmt;

/// Relative pivot tolerance for the Cholesky and `L D Lᵀ` factorizations.
pub const PIVOT_TOLERANCE: f64 = 1e-14;

/// One lumped node of the network.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Node {
    /// Heat capacity in J/K. Must be finite and `>= 0`; `0` makes the node
    /// algebraic in transient mode.
    pub capacitance_j_per_k: f64,
    /// Heat generated in the node in W (negative is a sink). Must be finite.
    pub heat_source_w: f64,
    /// Prescribed temperature, if any. Must be finite.
    pub fixed_temp: Option<f64>,
}

impl Node {
    /// A free node with capacitance `capacitance_j_per_k` and heat source
    /// `heat_source_w`.
    pub fn free(capacitance_j_per_k: f64, heat_source_w: f64) -> Self {
        Self {
            capacitance_j_per_k,
            heat_source_w,
            fixed_temp: None,
        }
    }

    /// A node held at temperature `temp`.
    pub fn fixed(temp: f64) -> Self {
        Self {
            capacitance_j_per_k: 0.0,
            heat_source_w: 0.0,
            fixed_temp: Some(temp),
        }
    }
}

/// A thermal conductance between nodes `a` and `b`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Link {
    /// First node index.
    pub a: usize,
    /// Second node index.
    pub b: usize,
    /// Conductance in W/K. Must be finite and `>= 0`.
    pub conductance_w_per_k: f64,
}

impl Link {
    /// A link from `a` to `b` with conductance `conductance_w_per_k`.
    pub fn new(a: usize, b: usize, conductance_w_per_k: f64) -> Self {
        Self {
            a,
            b,
            conductance_w_per_k,
        }
    }
}

/// Time integration scheme for [`Transient`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    /// Implicit Euler (θ = 1): first order, L-stable.
    BackwardEuler,
    /// Crank-Nicolson (θ = 1/2): second order, A-stable.
    CrankNicolson,
}

impl Scheme {
    /// The implicitness weight θ of the scheme.
    pub fn theta(self) -> f64 {
        match self {
            Scheme::BackwardEuler => 1.0,
            Scheme::CrankNicolson => 0.5,
        }
    }
}

/// Errors from building or solving a thermal network.
#[derive(Debug, Clone, PartialEq)]
pub enum NetError {
    /// The network has no nodes.
    EmptyNetwork,
    /// A node capacitance is non-finite or negative.
    InvalidCapacitance {
        /// Node index.
        node: usize,
        /// Offending value.
        value: f64,
    },
    /// A node heat source is non-finite.
    InvalidHeatSource {
        /// Node index.
        node: usize,
        /// Offending value.
        value: f64,
    },
    /// A fixed temperature is non-finite.
    InvalidFixedTemperature {
        /// Node index.
        node: usize,
        /// Offending value.
        value: f64,
    },
    /// A link conductance is non-finite or negative.
    InvalidConductance {
        /// Link index.
        link: usize,
        /// Offending value.
        value: f64,
    },
    /// A link joins a node to itself.
    SelfLink {
        /// Link index.
        link: usize,
        /// The node on both ends.
        node: usize,
    },
    /// A link refers to a node that does not exist.
    NodeOutOfRange {
        /// Link index.
        link: usize,
        /// Offending node index.
        node: usize,
        /// Number of nodes in the network.
        node_count: usize,
    },
    /// A link index passed to a query does not exist.
    LinkOutOfRange {
        /// Offending link index.
        link: usize,
        /// Number of links in the network.
        link_count: usize,
    },
    /// A connected subnetwork has no fixed-temperature node, so its steady
    /// state is undetermined. `node` is the lowest node index in it.
    FloatingSubnetwork {
        /// Lowest node index of the floating subnetwork.
        node: usize,
    },
    /// A connected subnetwork has only zero-capacitance free nodes and no
    /// fixed node, so its transient system is singular. `node` is the lowest
    /// node index in it.
    SingularAlgebraicSubnetwork {
        /// Lowest node index of the singular subnetwork.
        node: usize,
    },
    /// The time step is zero, negative or non-finite.
    InvalidTimeStep {
        /// Offending time step.
        dt: f64,
    },
    /// A temperature vector has the wrong length.
    TemperatureLengthMismatch {
        /// Number of nodes.
        expected: usize,
        /// Length supplied.
        got: usize,
    },
    /// A supplied temperature is non-finite.
    InvalidTemperature {
        /// Node index.
        node: usize,
        /// Offending value.
        value: f64,
    },
    /// The assembled system or its solution overflowed to a non-finite value.
    NonFiniteSystem,
    /// A factorization pivot fell below the pivot tolerance.
    Singular {
        /// Index (in the reduced free-node system) of the failing pivot.
        pivot: usize,
    },
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NetError::EmptyNetwork => write!(f, "thermal network has no nodes"),
            NetError::InvalidCapacitance { node, value } => write!(
                f,
                "node {node}: capacitance must be finite and >= 0, got {value}"
            ),
            NetError::InvalidHeatSource { node, value } => {
                write!(f, "node {node}: heat source must be finite, got {value}")
            }
            NetError::InvalidFixedTemperature { node, value } => write!(
                f,
                "node {node}: fixed temperature must be finite, got {value}"
            ),
            NetError::InvalidConductance { link, value } => write!(
                f,
                "link {link}: conductance must be finite and >= 0, got {value}"
            ),
            NetError::SelfLink { link, node } => {
                write!(f, "link {link}: joins node {node} to itself")
            }
            NetError::NodeOutOfRange {
                link,
                node,
                node_count,
            } => write!(
                f,
                "link {link}: node {node} out of range (network has {node_count} nodes)"
            ),
            NetError::LinkOutOfRange { link, link_count } => write!(
                f,
                "link {link} out of range (network has {link_count} links)"
            ),
            NetError::FloatingSubnetwork { node } => write!(
                f,
                "subnetwork containing node {node} has no fixed-temperature node"
            ),
            NetError::SingularAlgebraicSubnetwork { node } => write!(
                f,
                "subnetwork containing node {node} has only zero-capacitance free nodes"
            ),
            NetError::InvalidTimeStep { dt } => {
                write!(f, "time step must be finite and > 0, got {dt}")
            }
            NetError::TemperatureLengthMismatch { expected, got } => {
                write!(f, "expected {expected} temperatures, got {got}")
            }
            NetError::InvalidTemperature { node, value } => {
                write!(f, "node {node}: temperature must be finite, got {value}")
            }
            NetError::NonFiniteSystem => {
                write!(f, "thermal network system is not finite")
            }
            NetError::Singular { pivot } => {
                write!(f, "thermal network matrix is singular at pivot {pivot}")
            }
        }
    }
}

impl std::error::Error for NetError {}

/// A lumped RC thermal network.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThermalNetwork {
    /// Nodes, addressed by index.
    pub nodes: Vec<Node>,
    /// Conductance links between nodes.
    pub links: Vec<Link>,
}

impl ThermalNetwork {
    /// An empty network.
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates and appends `node`, returning its index.
    pub fn add_node(&mut self, node: Node) -> Result<usize, NetError> {
        let index = self.nodes.len();
        validate_node(index, &node)?;
        self.nodes.push(node);
        Ok(index)
    }

    /// Validates and appends `link`, returning its index. Both nodes must
    /// already exist.
    pub fn add_link(&mut self, link: Link) -> Result<usize, NetError> {
        let index = self.links.len();
        validate_link(index, &link, self.nodes.len())?;
        self.links.push(link);
        Ok(index)
    }

    /// Checks every node and link. The fields are public, so the solvers call
    /// this again before using them.
    pub fn validate(&self) -> Result<(), NetError> {
        if self.nodes.is_empty() {
            return Err(NetError::EmptyNetwork);
        }
        for (i, node) in self.nodes.iter().enumerate() {
            validate_node(i, node)?;
        }
        for (i, link) in self.links.iter().enumerate() {
            validate_link(i, link, self.nodes.len())?;
        }
        Ok(())
    }

    /// Solves the steady state `G T = Q` and returns the temperature of every
    /// node (fixed nodes carry their prescribed value).
    pub fn steady_state(&self) -> Result<Vec<f64>, NetError> {
        self.validate()?;
        let roots = self.component_roots();
        let mut grounded = vec![false; self.nodes.len()];
        for (i, node) in self.nodes.iter().enumerate() {
            if node.fixed_temp.is_some() {
                grounded[roots[i]] = true;
            }
        }
        if let Some(node) = (0..self.nodes.len()).find(|&i| !grounded[roots[i]]) {
            return Err(NetError::FloatingSubnetwork { node });
        }

        let part = Partition::new(self);
        let (k, b) = assemble(self, &part)?;
        let m = part.free_nodes.len();
        let mut temps = part.initial_temperatures(self);
        if m > 0 {
            let factor = Factor::new(k, m)?;
            let mut x = b;
            factor.solve(&mut x);
            if x.iter().any(|v| !v.is_finite()) {
                return Err(NetError::NonFiniteSystem);
            }
            for (f, &node) in part.free_nodes.iter().enumerate() {
                temps[node] = x[f];
            }
        }
        Ok(temps)
    }

    /// Heat flow in W through `link` from its node `a` to its node `b` for the
    /// node temperatures `temps`.
    pub fn heat_flow(&self, link: usize, temps: &[f64]) -> Result<f64, NetError> {
        self.check_temperatures(temps)?;
        let l = self.links.get(link).ok_or(NetError::LinkOutOfRange {
            link,
            link_count: self.links.len(),
        })?;
        validate_link(link, l, self.nodes.len())?;
        let q = l.conductance_w_per_k * (temps[l.a] - temps[l.b]);
        if !q.is_finite() {
            return Err(NetError::NonFiniteSystem);
        }
        Ok(q)
    }

    /// Net heat in W flowing into each node: its source plus the heat
    /// arriving through its links. For a free node at steady state this is
    /// ~0. For a fixed node it is the heat the boundary must remove (its own
    /// source is ignored, as in the solvers).
    pub fn net_heat_into(&self, temps: &[f64]) -> Result<Vec<f64>, NetError> {
        self.validate()?;
        self.check_temperatures(temps)?;
        let mut net: Vec<f64> = self
            .nodes
            .iter()
            .map(|n| {
                if n.fixed_temp.is_some() {
                    0.0
                } else {
                    n.heat_source_w
                }
            })
            .collect();
        for l in &self.links {
            let q = l.conductance_w_per_k * (temps[l.a] - temps[l.b]);
            if !q.is_finite() {
                return Err(NetError::NonFiniteSystem);
            }
            net[l.a] -= q;
            net[l.b] += q;
        }
        if net.iter().any(|q| !q.is_finite()) {
            return Err(NetError::NonFiniteSystem);
        }
        Ok(net)
    }

    /// Largest `|net heat into node|` over the free nodes, in W.
    pub fn steady_state_residual(&self, temps: &[f64]) -> Result<f64, NetError> {
        let net = self.net_heat_into(temps)?;
        let mut residual = 0.0_f64;
        for (_, q) in self
            .nodes
            .iter()
            .zip(&net)
            .filter(|(n, _)| n.fixed_temp.is_none())
        {
            // `f64::max` drops NaN, so reject non-finite values explicitly.
            if !q.is_finite() {
                return Err(NetError::NonFiniteSystem);
            }
            residual = residual.max(q.abs());
        }
        Ok(residual)
    }

    fn check_temperatures(&self, temps: &[f64]) -> Result<(), NetError> {
        if temps.len() != self.nodes.len() {
            return Err(NetError::TemperatureLengthMismatch {
                expected: self.nodes.len(),
                got: temps.len(),
            });
        }
        if let Some((node, &value)) = temps.iter().enumerate().find(|(_, t)| !t.is_finite()) {
            return Err(NetError::InvalidTemperature { node, value });
        }
        Ok(())
    }

    /// Union-find root of every node over links with positive conductance.
    /// Roots are the lowest node index of each component.
    fn component_roots(&self) -> Vec<usize> {
        let mut parent: Vec<usize> = (0..self.nodes.len()).collect();
        fn find(parent: &mut [usize], mut x: usize) -> usize {
            while parent[x] != x {
                parent[x] = parent[parent[x]];
                x = parent[x];
            }
            x
        }
        for l in &self.links {
            if l.conductance_w_per_k > 0.0 {
                let ra = find(&mut parent, l.a);
                let rb = find(&mut parent, l.b);
                if ra != rb {
                    let (lo, hi) = if ra < rb { (ra, rb) } else { (rb, ra) };
                    parent[hi] = lo;
                }
            }
        }
        (0..self.nodes.len())
            .map(|i| find(&mut parent, i))
            .collect()
    }
}

fn validate_node(index: usize, node: &Node) -> Result<(), NetError> {
    let c = node.capacitance_j_per_k;
    if !c.is_finite() || c < 0.0 {
        return Err(NetError::InvalidCapacitance {
            node: index,
            value: c,
        });
    }
    if !node.heat_source_w.is_finite() {
        return Err(NetError::InvalidHeatSource {
            node: index,
            value: node.heat_source_w,
        });
    }
    if let Some(t) = node.fixed_temp
        && !t.is_finite()
    {
        return Err(NetError::InvalidFixedTemperature {
            node: index,
            value: t,
        });
    }
    Ok(())
}

fn validate_link(index: usize, link: &Link, node_count: usize) -> Result<(), NetError> {
    for node in [link.a, link.b] {
        if node >= node_count {
            return Err(NetError::NodeOutOfRange {
                link: index,
                node,
                node_count,
            });
        }
    }
    if link.a == link.b {
        return Err(NetError::SelfLink {
            link: index,
            node: link.a,
        });
    }
    let g = link.conductance_w_per_k;
    if !g.is_finite() || g < 0.0 {
        return Err(NetError::InvalidConductance {
            link: index,
            value: g,
        });
    }
    Ok(())
}

/// Mapping between network nodes and the reduced free-node system.
struct Partition {
    /// Reduced index of each node, `None` for fixed nodes.
    free_of: Vec<Option<usize>>,
    /// Network index of each reduced unknown.
    free_nodes: Vec<usize>,
}

impl Partition {
    fn new(net: &ThermalNetwork) -> Self {
        let mut free_of = vec![None; net.nodes.len()];
        let mut free_nodes = Vec::new();
        for (i, node) in net.nodes.iter().enumerate() {
            if node.fixed_temp.is_none() {
                free_of[i] = Some(free_nodes.len());
                free_nodes.push(i);
            }
        }
        Self {
            free_of,
            free_nodes,
        }
    }

    /// Fixed nodes at their prescribed value, free nodes at 0.
    fn initial_temperatures(&self, net: &ThermalNetwork) -> Vec<f64> {
        net.nodes
            .iter()
            .map(|n| n.fixed_temp.unwrap_or(0.0))
            .collect()
    }
}

/// Assembles the reduced conductance matrix `K = G_FF` (row-major, m×m) and
/// the constant right-hand side `b = Q_F - G_FD T_D`.
fn assemble(net: &ThermalNetwork, part: &Partition) -> Result<(Vec<f64>, Vec<f64>), NetError> {
    let m = part.free_nodes.len();
    let mut k = vec![0.0; m * m];
    let mut b: Vec<f64> = part
        .free_nodes
        .iter()
        .map(|&i| net.nodes[i].heat_source_w)
        .collect();
    for l in &net.links {
        let g = l.conductance_w_per_k;
        match (part.free_of[l.a], part.free_of[l.b]) {
            (Some(fa), Some(fb)) => {
                k[fa * m + fa] += g;
                k[fb * m + fb] += g;
                k[fa * m + fb] -= g;
                k[fb * m + fa] -= g;
            }
            (Some(fa), None) => {
                k[fa * m + fa] += g;
                b[fa] += g * net.nodes[l.b].fixed_temp.unwrap_or(0.0);
            }
            (None, Some(fb)) => {
                k[fb * m + fb] += g;
                b[fb] += g * net.nodes[l.a].fixed_temp.unwrap_or(0.0);
            }
            (None, None) => {}
        }
    }
    if k.iter().chain(&b).any(|v| !v.is_finite()) {
        return Err(NetError::NonFiniteSystem);
    }
    Ok((k, b))
}

/// Dense symmetric factorization, reused for repeated solves.
#[derive(Debug, Clone)]
enum Factor {
    /// `A = L Lᵀ`, `l` lower triangular row-major.
    Cholesky { n: usize, l: Vec<f64> },
    /// `A = L D Lᵀ`, `l` unit lower triangular row-major.
    Ldlt { n: usize, l: Vec<f64>, d: Vec<f64> },
}

impl Factor {
    fn new(a: Vec<f64>, n: usize) -> Result<Self, NetError> {
        if a.iter().any(|v| !v.is_finite()) {
            return Err(NetError::NonFiniteSystem);
        }
        let scale = (0..n)
            .map(|i| a[i * n + i].abs())
            .fold(0.0_f64, f64::max)
            .max(f64::MIN_POSITIVE);
        let tol = PIVOT_TOLERANCE * scale;
        match cholesky(&a, n, tol) {
            Some(l) => Ok(Factor::Cholesky { n, l }),
            None => ldlt(&a, n, tol).map(|(l, d)| Factor::Ldlt { n, l, d }),
        }
    }

    fn solve(&self, x: &mut [f64]) {
        match self {
            Factor::Cholesky { n, l } => {
                let n = *n;
                for i in 0..n {
                    let mut s = x[i];
                    for j in 0..i {
                        s -= l[i * n + j] * x[j];
                    }
                    x[i] = s / l[i * n + i];
                }
                for i in (0..n).rev() {
                    let mut s = x[i];
                    for j in i + 1..n {
                        s -= l[j * n + i] * x[j];
                    }
                    x[i] = s / l[i * n + i];
                }
            }
            Factor::Ldlt { n, l, d } => {
                let n = *n;
                for i in 0..n {
                    let mut s = x[i];
                    for j in 0..i {
                        s -= l[i * n + j] * x[j];
                    }
                    x[i] = s;
                }
                for i in 0..n {
                    x[i] /= d[i];
                }
                for i in (0..n).rev() {
                    let mut s = x[i];
                    for j in i + 1..n {
                        s -= l[j * n + i] * x[j];
                    }
                    x[i] = s;
                }
            }
        }
    }
}

fn cholesky(a: &[f64], n: usize, tol: f64) -> Option<Vec<f64>> {
    let mut l = vec![0.0; n * n];
    for j in 0..n {
        let mut d = a[j * n + j];
        for k in 0..j {
            d -= l[j * n + k] * l[j * n + k];
        }
        if d.is_nan() || d <= tol {
            return None;
        }
        let ljj = d.sqrt();
        l[j * n + j] = ljj;
        for i in j + 1..n {
            let mut s = a[i * n + j];
            for k in 0..j {
                s -= l[i * n + k] * l[j * n + k];
            }
            l[i * n + j] = s / ljj;
        }
    }
    Some(l)
}

fn ldlt(a: &[f64], n: usize, tol: f64) -> Result<(Vec<f64>, Vec<f64>), NetError> {
    let mut l = vec![0.0; n * n];
    let mut d = vec![0.0; n];
    for j in 0..n {
        let mut dj = a[j * n + j];
        for k in 0..j {
            dj -= l[j * n + k] * l[j * n + k] * d[k];
        }
        if dj.is_nan() || dj.abs() <= tol {
            return Err(NetError::Singular { pivot: j });
        }
        d[j] = dj;
        l[j * n + j] = 1.0;
        for i in j + 1..n {
            let mut s = a[i * n + j];
            for k in 0..j {
                s -= l[i * n + k] * l[j * n + k] * d[k];
            }
            l[i * n + j] = s / dj;
        }
    }
    Ok((l, d))
}

/// Compensated (Neumaier) running sum for the energy bookkeeping.
#[derive(Debug, Clone, Copy, Default)]
struct KahanSum {
    sum: f64,
    comp: f64,
}

impl KahanSum {
    fn add(&mut self, v: f64) {
        let t = self.sum + v;
        if self.sum.abs() >= v.abs() {
            self.comp += (self.sum - t) + v;
        } else {
            self.comp += (v - t) + self.sum;
        }
        self.sum = t;
    }

    fn value(&self) -> f64 {
        self.sum + self.comp
    }
}

/// Free-node link to a fixed node, for the boundary energy bookkeeping.
#[derive(Debug, Clone, Copy)]
struct BoundaryLink {
    free: usize,
    conductance: f64,
    fixed_temp: f64,
}

/// Theta-scheme transient integrator with a prefactored system matrix.
#[derive(Debug, Clone)]
pub struct Transient {
    scheme: Scheme,
    dt: f64,
    theta: f64,
    net: ThermalNetwork,
    free_nodes: Vec<usize>,
    /// `C/dt` per free unknown (0 for algebraic nodes).
    cap_over_dt: Vec<f64>,
    /// Capacitance per free unknown.
    capacitance: Vec<f64>,
    k: Vec<f64>,
    b: Vec<f64>,
    factor: Factor,
    /// Reduced indices of algebraic unknowns and the factor of `K_AA`.
    algebraic: Vec<usize>,
    algebraic_factor: Option<Factor>,
    boundary: Vec<BoundaryLink>,
    source_power_w: f64,
    temps: Vec<f64>,
    steps: u64,
    initial_energy: f64,
    source_energy: KahanSum,
    boundary_energy: KahanSum,
}

impl Transient {
    /// Builds an integrator for `net` with time step `dt` in s. Free nodes
    /// start at 0 (algebraic ones are then brought to their balance); call
    /// [`Transient::set_temperatures`] to set other initial conditions.
    pub fn new(net: &ThermalNetwork, scheme: Scheme, dt: f64) -> Result<Self, NetError> {
        net.validate()?;
        if !dt.is_finite() || dt <= 0.0 {
            return Err(NetError::InvalidTimeStep { dt });
        }

        let roots = net.component_roots();
        let mut anchored = vec![false; net.nodes.len()];
        for (i, node) in net.nodes.iter().enumerate() {
            if node.fixed_temp.is_some() || node.capacitance_j_per_k > 0.0 {
                anchored[roots[i]] = true;
            }
        }
        if let Some(node) = (0..net.nodes.len()).find(|&i| !anchored[roots[i]]) {
            return Err(NetError::SingularAlgebraicSubnetwork { node });
        }

        let theta = scheme.theta();
        let part = Partition::new(net);
        let (k, b) = assemble(net, &part)?;
        let m = part.free_nodes.len();
        let capacitance: Vec<f64> = part
            .free_nodes
            .iter()
            .map(|&i| net.nodes[i].capacitance_j_per_k)
            .collect();
        let cap_over_dt: Vec<f64> = capacitance.iter().map(|c| c / dt).collect();

        let mut a: Vec<f64> = k.iter().map(|v| theta * v).collect();
        for i in 0..m {
            a[i * m + i] += cap_over_dt[i];
        }
        let factor = Factor::new(a, m)?;

        let algebraic: Vec<usize> = (0..m).filter(|&i| capacitance[i] == 0.0).collect();
        let algebraic_factor = if algebraic.is_empty() {
            None
        } else {
            let na = algebraic.len();
            let mut kaa = vec![0.0; na * na];
            for (r, &i) in algebraic.iter().enumerate() {
                for (c, &j) in algebraic.iter().enumerate() {
                    kaa[r * na + c] = k[i * m + j];
                }
            }
            Some(Factor::new(kaa, na)?)
        };

        let mut boundary = Vec::new();
        for l in &net.links {
            match (part.free_of[l.a], part.free_of[l.b]) {
                (Some(f), None) => boundary.push(BoundaryLink {
                    free: f,
                    conductance: l.conductance_w_per_k,
                    fixed_temp: net.nodes[l.b].fixed_temp.unwrap_or(0.0),
                }),
                (None, Some(f)) => boundary.push(BoundaryLink {
                    free: f,
                    conductance: l.conductance_w_per_k,
                    fixed_temp: net.nodes[l.a].fixed_temp.unwrap_or(0.0),
                }),
                _ => {}
            }
        }
        let source_power_w: f64 = part
            .free_nodes
            .iter()
            .map(|&i| net.nodes[i].heat_source_w)
            .sum();
        if !source_power_w.is_finite() {
            return Err(NetError::NonFiniteSystem);
        }

        let temps = part.initial_temperatures(net);
        let mut transient = Self {
            scheme,
            dt,
            theta,
            net: net.clone(),
            free_nodes: part.free_nodes,
            cap_over_dt,
            capacitance,
            k,
            b,
            factor,
            algebraic,
            algebraic_factor,
            boundary,
            source_power_w,
            temps,
            steps: 0,
            initial_energy: 0.0,
            source_energy: KahanSum::default(),
            boundary_energy: KahanSum::default(),
        };
        transient.project_algebraic()?;
        transient.reset_bookkeeping()?;
        Ok(transient)
    }

    /// Sets the current temperature of every node and restarts the clock and
    /// the energy bookkeeping. Entries for fixed nodes are replaced by their
    /// prescribed value; entries for algebraic nodes are replaced by the
    /// value that balances them against their neighbours.
    pub fn set_temperatures(&mut self, temps: &[f64]) -> Result<(), NetError> {
        self.net.check_temperatures(temps)?;
        let previous = self.temps.clone();
        for (i, (dst, &src)) in self.temps.iter_mut().zip(temps).enumerate() {
            *dst = self.net.nodes[i].fixed_temp.unwrap_or(src);
        }
        if let Err(e) = self.project_algebraic() {
            self.temps = previous;
            return Err(e);
        }
        if let Err(e) = self.reset_bookkeeping() {
            self.temps = previous;
            return Err(e);
        }
        Ok(())
    }

    /// Advances one time step and returns the new node temperatures.
    pub fn step(&mut self) -> &[f64] {
        let m = self.free_nodes.len();
        let tf: Vec<f64> = self.free_nodes.iter().map(|&i| self.temps[i]).collect();
        let mut rhs = vec![0.0; m];
        for i in 0..m {
            if self.capacitance[i] == 0.0 {
                rhs[i] = self.theta * self.b[i];
            } else {
                let kt: f64 = (0..m).map(|j| self.k[i * m + j] * tf[j]).sum();
                rhs[i] = self.cap_over_dt[i] * tf[i] - (1.0 - self.theta) * kt + self.b[i];
            }
        }
        self.factor.solve(&mut rhs);

        let mut boundary_power = 0.0;
        for bl in &self.boundary {
            let t_mid = self.theta * rhs[bl.free] + (1.0 - self.theta) * tf[bl.free];
            boundary_power += bl.conductance * (t_mid - bl.fixed_temp);
        }
        self.boundary_energy.add(self.dt * boundary_power);
        self.source_energy.add(self.dt * self.source_power_w);

        for (f, &node) in self.free_nodes.iter().enumerate() {
            self.temps[node] = rhs[f];
        }
        self.steps += 1;
        &self.temps
    }

    /// Advances `n` steps, calling `observer(step, time, temperatures)` after
    /// each one, and returns the final temperatures.
    pub fn run<F>(&mut self, n: u64, mut observer: F) -> &[f64]
    where
        F: FnMut(u64, f64, &[f64]),
    {
        for _ in 0..n {
            self.step();
            observer(self.steps, self.time(), &self.temps);
        }
        &self.temps
    }

    /// Current node temperatures.
    pub fn temperatures(&self) -> &[f64] {
        &self.temps
    }

    /// Time since the start (or the last [`Transient::set_temperatures`]) in s.
    pub fn time(&self) -> f64 {
        self.steps as f64 * self.dt
    }

    /// Number of steps taken.
    pub fn steps(&self) -> u64 {
        self.steps
    }

    /// Time step in s.
    pub fn dt(&self) -> f64 {
        self.dt
    }

    /// Integration scheme.
    pub fn scheme(&self) -> Scheme {
        self.scheme
    }

    /// The network being integrated.
    pub fn network(&self) -> &ThermalNetwork {
        &self.net
    }

    /// Heat flow in W through `link` from node `a` to node `b` at the current
    /// temperatures.
    pub fn heat_flow(&self, link: usize) -> Result<f64, NetError> {
        self.net.heat_flow(link, &self.temps)
    }

    /// Stored energy `Σ C_i T_i` of the free nodes in J (relative to T = 0).
    pub fn stored_energy(&self) -> f64 {
        self.free_nodes
            .iter()
            .zip(&self.capacitance)
            .map(|(&i, c)| c * self.temps[i])
            .sum()
    }

    /// Energy delivered by free-node heat sources so far, in J.
    pub fn source_energy(&self) -> f64 {
        self.source_energy.value()
    }

    /// Energy that left the free nodes into fixed nodes so far, in J.
    pub fn boundary_energy(&self) -> f64 {
        self.boundary_energy.value()
    }

    /// `ΔE_stored - (E_sources - E_boundary)` in J. The theta scheme
    /// conserves this discrete balance exactly, so it is round-off only.
    pub fn energy_balance_residual(&self) -> f64 {
        (self.stored_energy() - self.initial_energy)
            - (self.source_energy.value() - self.boundary_energy.value())
    }

    /// Restarts the clock and energy bookkeeping. Fails without changing
    /// anything if the stored energy `Σ C_i T_i` overflows.
    fn reset_bookkeeping(&mut self) -> Result<(), NetError> {
        let initial_energy = self.stored_energy();
        if !initial_energy.is_finite() {
            return Err(NetError::NonFiniteSystem);
        }
        self.steps = 0;
        self.source_energy = KahanSum::default();
        self.boundary_energy = KahanSum::default();
        self.initial_energy = initial_energy;
        Ok(())
    }

    /// Solves `K_AA T_A = b_A - K_AC T_C` so algebraic nodes are consistent
    /// with the current capacitive temperatures.
    fn project_algebraic(&mut self) -> Result<(), NetError> {
        let Some(factor) = &self.algebraic_factor else {
            return Ok(());
        };
        let m = self.free_nodes.len();
        let mut is_alg = vec![false; m];
        for &i in &self.algebraic {
            is_alg[i] = true;
        }
        let mut x: Vec<f64> = self
            .algebraic
            .iter()
            .map(|&i| {
                let coupled: f64 = (0..m)
                    .filter(|&j| !is_alg[j])
                    .map(|j| self.k[i * m + j] * self.temps[self.free_nodes[j]])
                    .sum();
                self.b[i] - coupled
            })
            .collect();
        factor.solve(&mut x);
        if x.iter().any(|v| !v.is_finite()) {
            return Err(NetError::NonFiniteSystem);
        }
        for (r, &i) in self.algebraic.iter().enumerate() {
            self.temps[self.free_nodes[i]] = x[r];
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ldlt_fallback_solves_symmetric_indefinite_system() {
        // Symmetric, nonsingular, indefinite: Cholesky must fail.
        let a = vec![2.0, 1.0, 0.0, 1.0, -3.0, 1.0, 0.0, 1.0, 4.0];
        let factor = Factor::new(a.clone(), 3).unwrap();
        assert!(matches!(factor, Factor::Ldlt { .. }));
        let x_true = [1.0, -2.0, 0.5];
        let mut x: Vec<f64> = (0..3)
            .map(|i| (0..3).map(|j| a[i * 3 + j] * x_true[j]).sum())
            .collect();
        factor.solve(&mut x);
        for (got, want) in x.iter().zip(x_true) {
            assert!((got - want).abs() < 1e-14);
        }
    }

    #[test]
    fn singular_matrix_is_reported() {
        // Graph Laplacian of a floating pair: singular.
        let a = vec![1.0, -1.0, -1.0, 1.0];
        assert_eq!(
            Factor::new(a, 2).err(),
            Some(NetError::Singular { pivot: 1 })
        );
    }

    #[test]
    fn spd_matrix_uses_cholesky() {
        let a = vec![4.0, 1.0, 1.0, 3.0];
        assert!(matches!(
            Factor::new(a, 2).unwrap(),
            Factor::Cholesky { .. }
        ));
    }
}
