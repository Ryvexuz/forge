//! Structural support graph for fractured chunks.
//!
//! Tracks bond integrity under cumulative impulse damage, computes deterministic
//! connected islands with anchor propagation via iterative union-find, and finds
//! articulation bonds (bridges) whose removal would detach anchored-connected
//! chunks via iterative Tarjan bridge finding.

use std::collections::BTreeSet;
use std::fmt;

/// Errors returned by [`SupportGraph`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupportGraphError {
    /// `chunk_count` was zero.
    Empty,
    /// A chunk index was out of range (or `chunk_count` exceeds `u32` range).
    InvalidChunk,
    /// A bond was a self-loop, referenced an out-of-range chunk, or duplicated an existing pair.
    InvalidBond,
    /// A bond `strength` or `area` was non-positive or non-finite.
    InvalidParameter,
    /// An impulse value was negative or non-finite.
    InvalidImpulse,
    /// A bond index was out of range.
    UnknownBond,
    /// Attempted to break a bond that was already broken.
    AlreadyBroken,
}

impl fmt::Display for SupportGraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "support graph must contain at least one chunk"),
            Self::InvalidChunk => write!(f, "chunk index is out of range"),
            Self::InvalidBond => {
                write!(
                    f,
                    "invalid bond: self-bond, out-of-range chunk, or duplicate pair"
                )
            }
            Self::InvalidParameter => {
                write!(f, "bond strength and area must be finite and positive")
            }
            Self::InvalidImpulse => write!(f, "impulse must be finite and non-negative"),
            Self::UnknownBond => write!(f, "unknown bond index"),
            Self::AlreadyBroken => write!(f, "bond is already broken"),
        }
    }
}

impl std::error::Error for SupportGraphError {}

/// A structural bond connecting two distinct chunks (`a < b`).
#[derive(Debug, Clone, PartialEq)]
pub struct Bond {
    pub a: u32,
    pub b: u32,
    pub strength: f64,
    pub area: f64,
}

/// A connected component of chunks linked by unbroken bonds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Island {
    pub chunks: Vec<u32>,
    pub anchored: bool,
}

/// Graph of chunk-to-chunk structural bonds and anchor constraints.
#[derive(Debug, Clone)]
pub struct SupportGraph {
    chunk_count: usize,
    anchored: Vec<bool>,
    bonds: Vec<Bond>,
    broken: Vec<bool>,
    pairs: BTreeSet<(u32, u32)>,
    alive_count: usize,
}

impl SupportGraph {
    /// Creates a new support graph with `chunk_count` chunks and the given anchored chunk indices.
    pub fn new(chunk_count: usize, anchored: &[u32]) -> Result<Self, SupportGraphError> {
        if chunk_count == 0 {
            return Err(SupportGraphError::Empty);
        }
        if u32::try_from(chunk_count - 1).is_err() {
            return Err(SupportGraphError::InvalidChunk);
        }

        let mut is_anchored = vec![false; chunk_count];
        for &chunk in anchored {
            let idx = chunk as usize;
            if idx >= chunk_count {
                return Err(SupportGraphError::InvalidChunk);
            }
            is_anchored[idx] = true;
        }

        Ok(Self {
            chunk_count,
            anchored: is_anchored,
            bonds: Vec::new(),
            broken: Vec::new(),
            pairs: BTreeSet::new(),
            alive_count: 0,
        })
    }

    /// Adds a structural bond between chunks `a` and `b`, returning its bond index.
    ///
    /// Endpoints are stored normalised so that `a < b`.
    pub fn add_bond(
        &mut self,
        a: u32,
        b: u32,
        strength: f64,
        area: f64,
    ) -> Result<usize, SupportGraphError> {
        if a == b || a as usize >= self.chunk_count || b as usize >= self.chunk_count {
            return Err(SupportGraphError::InvalidBond);
        }
        let (lo, hi) = if a < b { (a, b) } else { (b, a) };
        if self.pairs.contains(&(lo, hi)) {
            return Err(SupportGraphError::InvalidBond);
        }
        if !strength.is_finite() || strength <= 0.0 || !area.is_finite() || area <= 0.0 {
            return Err(SupportGraphError::InvalidParameter);
        }

        let idx = self.bonds.len();
        self.pairs.insert((lo, hi));
        self.bonds.push(Bond {
            a: lo,
            b: hi,
            strength,
            area,
        });
        self.broken.push(false);
        self.alive_count += 1;
        Ok(idx)
    }

    /// Explicitly breaks the bond at `idx`.
    pub fn break_bond(&mut self, idx: usize) -> Result<(), SupportGraphError> {
        if idx >= self.bonds.len() {
            return Err(SupportGraphError::UnknownBond);
        }
        if self.broken[idx] {
            return Err(SupportGraphError::AlreadyBroken);
        }
        self.broken[idx] = true;
        self.bonds[idx].strength = 0.0;
        self.alive_count -= 1;
        Ok(())
    }

    /// What the bond at `idx` has left of its strength.
    #[must_use]
    pub fn strength(&self, idx: usize) -> Option<f64> {
        self.bonds.get(idx).map(|b| b.strength)
    }

    /// Puts back what a saved bond had left; nothing left breaks it.
    pub fn set_strength(&mut self, idx: usize, left: f64) -> Result<(), SupportGraphError> {
        if !(left.is_finite() && left >= 0.0) {
            return Err(SupportGraphError::InvalidParameter);
        }
        if left == 0.0 {
            return self.break_bond(idx);
        }
        let broken = self.broken.get(idx).ok_or(SupportGraphError::UnknownBond)?;
        if *broken {
            return Err(SupportGraphError::AlreadyBroken);
        }
        self.bonds[idx].strength = left;
        Ok(())
    }

    /// Applies `(bond_idx, impulse)` damage entries atomically (validating all entries before
    /// mutating state).
    ///
    /// Subtracts `impulse / area` from each bond's remaining strength and breaks any bond whose
    /// strength reaches `<= 0`. Already-broken bonds are ignored. Returns the sorted list of
    /// newly broken bond indices.
    pub fn apply_damage(
        &mut self,
        impulses: &[(usize, f64)],
    ) -> Result<Vec<usize>, SupportGraphError> {
        for &(idx, impulse) in impulses {
            if idx >= self.bonds.len() {
                return Err(SupportGraphError::UnknownBond);
            }
            if !impulse.is_finite() || impulse < 0.0 {
                return Err(SupportGraphError::InvalidImpulse);
            }
        }

        let mut newly_broken = Vec::new();
        for &(idx, impulse) in impulses {
            if self.broken[idx] {
                continue;
            }
            let bond = &mut self.bonds[idx];
            bond.strength -= impulse / bond.area;
            if bond.strength <= 0.0 {
                bond.strength = 0.0;
                self.broken[idx] = true;
                self.alive_count -= 1;
                newly_broken.push(idx);
            }
        }

        newly_broken.sort_unstable();
        Ok(newly_broken)
    }

    /// Computes connected islands over unbroken bonds using iterative union-find with path
    /// compression.
    ///
    /// Chunks within each island are sorted in ascending order, and islands are sorted by their
    /// minimum chunk index.
    #[must_use]
    pub fn islands(&self) -> Vec<Island> {
        let n = self.chunk_count;
        let mut parent: Vec<usize> = (0..n).collect();
        let mut rank = vec![0u8; n];
        let mut island_anchored = self.anchored.clone();

        for (idx, bond) in self.bonds.iter().enumerate() {
            if self.broken[idx] {
                continue;
            }
            let ra = find_root(&mut parent, bond.a as usize);
            let rb = find_root(&mut parent, bond.b as usize);
            if ra != rb {
                let (new_root, child) = match rank[ra].cmp(&rank[rb]) {
                    std::cmp::Ordering::Less => (rb, ra),
                    std::cmp::Ordering::Greater => (ra, rb),
                    std::cmp::Ordering::Equal => {
                        rank[ra] = rank[ra].saturating_add(1);
                        (ra, rb)
                    }
                };
                parent[child] = new_root;
                island_anchored[new_root] |= island_anchored[child];
            }
        }

        let mut slot_for_root = vec![usize::MAX; n];
        let mut islands: Vec<Island> = Vec::new();

        for chunk in 0..n {
            let root = find_root(&mut parent, chunk);
            let slot = slot_for_root[root];
            let chunk_id = u32::try_from(chunk).expect("chunk_count checked in new");
            if slot == usize::MAX {
                slot_for_root[root] = islands.len();
                islands.push(Island {
                    chunks: vec![chunk_id],
                    anchored: island_anchored[root],
                });
            } else {
                islands[slot].chunks.push(chunk_id);
            }
        }

        islands
    }

    /// Returns the sorted chunk indices belonging to unanchored islands.
    #[must_use]
    pub fn detached(&self) -> Vec<u32> {
        let mut detached = Vec::new();
        for island in self.islands() {
            if !island.anchored {
                detached.extend(island.chunks);
            }
        }
        detached.sort_unstable();
        detached
    }

    /// Whether the bond at `idx` has broken. False for one that is not there.
    #[must_use]
    pub fn is_broken(&self, idx: usize) -> bool {
        self.broken.get(idx).copied().unwrap_or(false)
    }

    /// Returns the number of unbroken bonds currently in the graph.
    #[must_use]
    pub fn bond_count_alive(&self) -> usize {
        self.alive_count
    }

    /// Finds all unbroken bridge bonds whose removal would detach at least one currently
    /// anchored-connected chunk, using iterative Tarjan bridge finding.
    ///
    /// Returns bond indices sorted in ascending order.
    #[must_use]
    pub fn articulation_bonds(&self) -> Vec<usize> {
        let n = self.chunk_count;
        let mut adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
        for (idx, bond) in self.bonds.iter().enumerate() {
            if self.broken[idx] {
                continue;
            }
            let a = bond.a as usize;
            let b = bond.b as usize;
            adj[a].push((b, idx));
            adj[b].push((a, idx));
        }

        const UNVISITED: usize = usize::MAX;
        let mut disc = vec![UNVISITED; n];
        let mut low = vec![0usize; n];
        let mut sub_anchors = vec![0usize; n];
        let mut timer = 0usize;
        let mut bridges = Vec::new();

        struct Frame {
            node: usize,
            parent_bond: usize,
            next_edge: usize,
        }

        let mut stack = Vec::new();

        for start in 0..n {
            if !self.anchored[start] || disc[start] != UNVISITED {
                continue;
            }

            disc[start] = timer;
            low[start] = timer;
            timer += 1;
            sub_anchors[start] = usize::from(self.anchored[start]);
            stack.push(Frame {
                node: start,
                parent_bond: UNVISITED,
                next_edge: 0,
            });

            while let Some(frame) = stack.last_mut() {
                let u = frame.node;
                if frame.next_edge < adj[u].len() {
                    let (v, bond_idx) = adj[u][frame.next_edge];
                    frame.next_edge += 1;

                    if bond_idx == frame.parent_bond {
                        continue;
                    }
                    if disc[v] == UNVISITED {
                        disc[v] = timer;
                        low[v] = timer;
                        timer += 1;
                        sub_anchors[v] = usize::from(self.anchored[v]);
                        stack.push(Frame {
                            node: v,
                            parent_bond: bond_idx,
                            next_edge: 0,
                        });
                    } else {
                        low[u] = low[u].min(disc[v]);
                    }
                } else {
                    let Some(done) = stack.pop() else {
                        break;
                    };
                    if let Some(parent) = stack.last() {
                        let p = parent.node;
                        low[p] = low[p].min(low[done.node]);
                        sub_anchors[p] += sub_anchors[done.node];
                        if low[done.node] > disc[p] && sub_anchors[done.node] == 0 {
                            bridges.push(done.parent_bond);
                        }
                    }
                }
            }
        }

        bridges.sort_unstable();
        bridges
    }
}

fn find_root(parent: &mut [usize], mut x: usize) -> usize {
    let mut root = x;
    while parent[root] != root {
        root = parent[root];
    }
    while parent[x] != root {
        let next = parent[x];
        parent[x] = root;
        x = next;
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bonds_are_normalized_and_error_display_works() {
        let mut g = SupportGraph::new(3, &[0]).expect("valid graph");
        let idx = g.add_bond(2, 0, 10.0, 2.0).expect("valid bond");
        assert_eq!(idx, 0);
        assert_eq!(g.bonds[0].a, 0);
        assert_eq!(g.bonds[0].b, 2);

        let err: Box<dyn std::error::Error> = Box::new(SupportGraphError::InvalidParameter);
        assert!(!err.to_string().is_empty());
    }
}
