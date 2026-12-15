//! Dense generational slot adjacency, `EpochMark` O(1)-reset traversal scratch,
//! and immutable `PackedCsrGraph` + `PackedCsrOverlayBranch` with `has_delta` bitmasks.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::path::Path;
use std::sync::Arc;

use crate::codec::{
    DEFAULT_MAX_DECOMPRESSED_BYTES, PackedCsrGraphSnapshot, ValidatedRkyvArchive,
    decode_rkyv_lz4_with_limit, encode_rkyv_lz4,
};
use crate::store::{atomic_write_file, ensure_not_symlink, io_err};
use crate::{AssetDbError, AssetId};

// ---------------------------------------------------------------------------
// Strong fast integer mixer hasher (replaces weak FNV-1a on sequential keys)
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct MixHasher(u64);

impl MixHasher {
    #[inline]
    fn mix64(mut x: u64) -> u64 {
        x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }
}

impl Hasher for MixHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0 ^ 0x517c_c1b7_2722_0a95;
        for chunk in bytes.chunks(8) {
            let mut buf = [0_u8; 8];
            buf[..chunk.len()].copy_from_slice(chunk);
            h = Self::mix64(h ^ u64::from_le_bytes(buf));
        }
        self.0 = h;
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = Self::mix64(u64::from(i) ^ self.0);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = Self::mix64(i ^ self.0);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = Self::mix64((i as u64) ^ self.0);
    }
}

pub type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<MixHasher>>;
pub type FastSet<K> = HashSet<K, BuildHasherDefault<MixHasher>>;

#[inline]
fn mix32(mut x: u32) -> u32 {
    x = x.wrapping_add(0x9e37_79b9);
    x = (x ^ (x >> 16)).wrapping_mul(0x045d_9f3b);
    x = (x ^ (x >> 16)).wrapping_mul(0x045d_9f3b);
    x ^ (x >> 16)
}

// ---------------------------------------------------------------------------
// Open-addressed backward-shift FlatU32Set (O(1) insert/remove/contains)
// ---------------------------------------------------------------------------

const FLAT_EMPTY: u32 = u32::MAX;

#[derive(Clone, Debug)]
pub struct FlatU32Set {
    slots: Vec<u32>,
    len: usize,
}

impl FlatU32Set {
    pub fn with_capacity(cap_elems: usize) -> Self {
        let cap = (cap_elems * 2).next_power_of_two().max(32);
        Self {
            slots: vec![FLAT_EMPTY; cap],
            len: 0,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn contains(&self, val: u32) -> bool {
        debug_assert_ne!(val, FLAT_EMPTY);
        let mask = self.slots.len() - 1;
        let mut idx = (mix32(val) as usize) & mask;
        loop {
            let cur = self.slots[idx];
            if cur == val {
                return true;
            }
            if cur == FLAT_EMPTY {
                return false;
            }
            idx = (idx + 1) & mask;
        }
    }

    pub fn insert(&mut self, val: u32) -> bool {
        debug_assert_ne!(val, FLAT_EMPTY);
        if (self.len + 1) * 10 >= self.slots.len() * 7 {
            self.rehash(self.slots.len() * 2);
        }
        let mask = self.slots.len() - 1;
        let mut idx = (mix32(val) as usize) & mask;
        loop {
            let cur = self.slots[idx];
            if cur == val {
                return false;
            }
            if cur == FLAT_EMPTY {
                self.slots[idx] = val;
                self.len += 1;
                return true;
            }
            idx = (idx + 1) & mask;
        }
    }

    pub fn remove(&mut self, val: u32) -> bool {
        debug_assert_ne!(val, FLAT_EMPTY);
        let mask = self.slots.len() - 1;
        let mut idx = (mix32(val) as usize) & mask;
        loop {
            let cur = self.slots[idx];
            if cur == FLAT_EMPTY {
                return false;
            }
            if cur == val {
                break;
            }
            idx = (idx + 1) & mask;
        }
        // Knuth Algorithm R backward-shift deletion: zero tombstones.
        let mut hole = idx;
        let mut cur = (hole + 1) & mask;
        loop {
            let v = self.slots[cur];
            if v == FLAT_EMPTY {
                self.slots[hole] = FLAT_EMPTY;
                break;
            }
            let ideal = (mix32(v) as usize) & mask;
            let dist_cur = cur.wrapping_sub(ideal) & mask;
            let dist_hole = cur.wrapping_sub(hole) & mask;
            if dist_cur >= dist_hole {
                self.slots[hole] = v;
                hole = cur;
            }
            cur = (cur + 1) & mask;
        }
        self.len -= 1;
        true
    }

    #[inline]
    pub fn for_each<F: FnMut(u32)>(&self, mut f: F) {
        for &v in &self.slots {
            if v != FLAT_EMPTY {
                f(v);
            }
        }
    }

    pub fn to_sorted_vec(&self) -> Vec<u32> {
        let mut out = Vec::with_capacity(self.len);
        self.for_each(|v| out.push(v));
        out.sort_unstable();
        out
    }

    fn rehash(&mut self, new_cap: usize) {
        let old = std::mem::replace(&mut self.slots, vec![FLAT_EMPTY; new_cap]);
        let mask = new_cap - 1;
        for v in old {
            if v != FLAT_EMPTY {
                let mut idx = (mix32(v) as usize) & mask;
                while self.slots[idx] != FLAT_EMPTY {
                    idx = (idx + 1) & mask;
                }
                self.slots[idx] = v;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Hybrid compact EdgeAdj: Inline4 (0 heap allocs) -> Sorted16 -> FlatU32Set
// ---------------------------------------------------------------------------

const INLINE_CAP: usize = 4;
const SMALL_SORTED_CAP: usize = 16;

#[derive(Clone, Debug)]
pub enum EdgeAdj {
    Inline { len: u8, elems: [u32; INLINE_CAP] },
    Small(Vec<u32>),
    Large(Box<FlatU32Set>),
}

impl Default for EdgeAdj {
    #[inline]
    fn default() -> Self {
        Self::Inline {
            len: 0,
            elems: [0; INLINE_CAP],
        }
    }
}

impl EdgeAdj {
    #[inline]
    pub fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => *len as usize,
            Self::Small(v) => v.len(),
            Self::Large(s) => s.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn contains(&self, val: u32) -> bool {
        match self {
            Self::Inline { len, elems } => elems[..*len as usize].contains(&val),
            Self::Small(v) => v.binary_search(&val).is_ok(),
            Self::Large(s) => s.contains(val),
        }
    }

    pub fn insert(&mut self, val: u32) -> bool {
        match self {
            Self::Inline { len, elems } => {
                let n = *len as usize;
                let slice = &mut elems[..n];
                match slice.binary_search(&val) {
                    Ok(_) => false,
                    Err(pos) => {
                        if n < INLINE_CAP {
                            elems.copy_within(pos..n, pos + 1);
                            elems[pos] = val;
                            *len = (n + 1) as u8;
                            true
                        } else {
                            let mut v = Vec::with_capacity(8);
                            v.extend_from_slice(&elems[..pos]);
                            v.push(val);
                            v.extend_from_slice(&elems[pos..n]);
                            *self = Self::Small(v);
                            true
                        }
                    }
                }
            }
            Self::Small(v) => match v.binary_search(&val) {
                Ok(_) => false,
                Err(pos) => {
                    if v.len() < SMALL_SORTED_CAP {
                        v.insert(pos, val);
                        true
                    } else {
                        let mut set = FlatU32Set::with_capacity(v.len() + 1);
                        for &x in v.iter() {
                            set.insert(x);
                        }
                        set.insert(val);
                        *self = Self::Large(Box::new(set));
                        true
                    }
                }
            },
            Self::Large(s) => s.insert(val),
        }
    }

    pub fn remove(&mut self, val: u32) -> bool {
        match self {
            Self::Inline { len, elems } => {
                let n = *len as usize;
                if let Ok(pos) = elems[..n].binary_search(&val) {
                    elems.copy_within(pos + 1..n, pos);
                    *len = (n - 1) as u8;
                    true
                } else {
                    false
                }
            }
            Self::Small(v) => {
                if let Ok(pos) = v.binary_search(&val) {
                    v.remove(pos);
                    if v.len() <= INLINE_CAP {
                        let mut elems = [0_u32; INLINE_CAP];
                        elems[..v.len()].copy_from_slice(v);
                        *self = Self::Inline {
                            len: v.len() as u8,
                            elems,
                        };
                    }
                    true
                } else {
                    false
                }
            }
            Self::Large(s) => {
                let removed = s.remove(val);
                if removed && s.len() <= SMALL_SORTED_CAP / 2 {
                    *self = Self::Small(s.to_sorted_vec());
                }
                removed
            }
        }
    }

    #[inline]
    pub fn for_each<F: FnMut(u32)>(&self, mut f: F) {
        match self {
            Self::Inline { len, elems } => {
                for &v in &elems[..*len as usize] {
                    f(v);
                }
            }
            Self::Small(v) => {
                for &x in v {
                    f(x);
                }
            }
            Self::Large(s) => s.for_each(f),
        }
    }

    pub fn to_sorted_vec(&self) -> Vec<u32> {
        match self {
            Self::Inline { len, elems } => elems[..*len as usize].to_vec(),
            Self::Small(v) => v.clone(),
            Self::Large(s) => s.to_sorted_vec(),
        }
    }

    #[inline]
    fn as_sorted_slice(&self) -> Option<&[u32]> {
        match self {
            Self::Inline { len, elems } => Some(&elems[..*len as usize]),
            Self::Small(v) => Some(v.as_slice()),
            Self::Large(_) => None,
        }
    }
}

// ---------------------------------------------------------------------------
// O(1)-reset EpochMark traversal scratch
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct EpochMark {
    epoch: u32,
    marks: Vec<u32>,
    pub stack: Vec<u32>,
}

impl Default for EpochMark {
    fn default() -> Self {
        Self::new(0)
    }
}

impl EpochMark {
    pub fn new(n: u32) -> Self {
        Self {
            epoch: 0,
            marks: vec![0; n as usize],
            stack: Vec::with_capacity(256),
        }
    }

    #[inline]
    pub fn ensure_len(&mut self, n: usize) {
        if self.marks.len() < n {
            self.marks.resize(n, 0);
        }
    }

    #[inline]
    pub fn reset(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.marks.fill(0);
            self.epoch = 1;
        }
        self.stack.clear();
    }

    #[inline]
    pub fn mark_if_unseen(&mut self, u: u32) -> bool {
        let idx = u as usize;
        if idx >= self.marks.len() {
            self.marks.resize(idx + 1, 0);
        }
        let slot = &mut self.marks[idx];
        if *slot == self.epoch {
            false
        } else {
            *slot = self.epoch;
            true
        }
    }
}

// ---------------------------------------------------------------------------
// Upgraded EdgeDelta (O(|base| + |removed|) merge <=16, O(1) hash lookup >16)
// ---------------------------------------------------------------------------

#[derive(Clone, Default, Debug)]
pub struct EdgeDelta {
    pub added: EdgeAdj,
    pub removed: EdgeAdj,
}

impl EdgeDelta {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

#[inline]
fn has_bit(bits: &[u64], idx: u32) -> bool {
    let i = (idx as usize) >> 6;
    i < bits.len() && ((bits[i] >> (idx & 63)) & 1) != 0
}

#[inline]
fn set_bit(bits: &mut Vec<u64>, idx: u32) {
    let word = (idx as usize) >> 6;
    if word >= bits.len() {
        bits.resize(word + 1, 0);
    }
    bits[word] |= 1_u64 << (idx & 63);
}

#[inline]
fn clear_bit(bits: &mut [u64], idx: u32) {
    let word = (idx as usize) >> 6;
    if word < bits.len() {
        bits[word] &= !(1_u64 << (idx & 63));
    }
}

/// Visits effective neighbors `((base \ removed) U added)` in `O(|base| + |delta|)` worst-case:
/// - Untouched nodes skip delta lookup entirely via `has_delta` bitmask.
/// - Small sorted `removed` (`<= 16`) uses linear two-pointer merge over sorted `base_slice`.
/// - Large `removed` (`> 16`, e.g. 10K-fan-in hub removals) uses `O(1)` `FlatU32Set::contains`.
#[inline]
pub fn visit_merged_neighbors<F>(base_slice: &[u32], delta: Option<&EdgeDelta>, mut f: F)
where
    F: FnMut(u32),
{
    match delta {
        None => {
            for &v in base_slice {
                f(v);
            }
        }
        Some(d) => {
            if d.removed.is_empty() {
                for &v in base_slice {
                    f(v);
                }
            } else if let Some(rem) = d.removed.as_sorted_slice() {
                // Two-pointer merge over two sorted slices: strictly O(|base| + |rem|).
                let mut ri = 0;
                let rlen = rem.len();
                for &v in base_slice {
                    while ri < rlen && rem[ri] < v {
                        ri += 1;
                    }
                    if ri < rlen && rem[ri] == v {
                        ri += 1;
                    } else {
                        f(v);
                    }
                }
            } else if let EdgeAdj::Large(set) = &d.removed {
                // O(1) per-edge membership test: strictly O(|base|).
                for &v in base_slice {
                    if !set.contains(v) {
                        f(v);
                    }
                }
            }
            d.added.for_each(f);
        }
    }
}

// ---------------------------------------------------------------------------
// Immutable PackedCsrGraph & Sparse-Delta PackedCsrOverlayBranch
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct PackedCsrGraph {
    n: u32,
    edge_count: usize,
    idx_to_id: Vec<AssetId>,
    id_to_idx: FastMap<AssetId, u32>,
    fwd_offsets: Vec<u32>,
    fwd_edges: Vec<u32>,
    rev_offsets: Vec<u32>,
    rev_edges: Vec<u32>,
}

impl PackedCsrGraph {
    /// Build directly from dense node count `n` and `0..n` edges `(dependent, depends_on)`.
    /// Assigns `AssetId(u64::from(idx) + 1)` for `idx in 0..n`.
    pub fn from_dense_dag_edges(n: u32, edges: &[(u32, u32)]) -> Arc<Self> {
        let nu = n as usize;
        let mut fwd_deg = vec![0_u32; nu];
        let mut rev_deg = vec![0_u32; nu];
        for &(dep, target) in edges {
            fwd_deg[dep as usize] += 1;
            rev_deg[target as usize] += 1;
        }

        let mut fwd_offsets = Vec::with_capacity(nu + 1);
        let mut rev_offsets = Vec::with_capacity(nu + 1);
        let mut acc_f = 0_u32;
        let mut acc_r = 0_u32;
        fwd_offsets.push(0);
        rev_offsets.push(0);
        for i in 0..nu {
            acc_f += fwd_deg[i];
            acc_r += rev_deg[i];
            fwd_offsets.push(acc_f);
            rev_offsets.push(acc_r);
        }

        let mut fwd_cursor = fwd_offsets[..nu].to_vec();
        let mut rev_cursor = rev_offsets[..nu].to_vec();
        let mut fwd_edges = vec![0_u32; acc_f as usize];
        let mut rev_edges = vec![0_u32; acc_r as usize];
        for &(dep, target) in edges {
            let fi = fwd_cursor[dep as usize] as usize;
            fwd_edges[fi] = target;
            fwd_cursor[dep as usize] += 1;

            let ri = rev_cursor[target as usize] as usize;
            rev_edges[ri] = dep;
            rev_cursor[target as usize] += 1;
        }

        for u in 0..nu {
            let fs = fwd_offsets[u] as usize;
            let fe = fwd_offsets[u + 1] as usize;
            if fe - fs > 1 {
                fwd_edges[fs..fe].sort_unstable();
            }
            let rs = rev_offsets[u] as usize;
            let re = rev_offsets[u + 1] as usize;
            if re - rs > 1 {
                rev_edges[rs..re].sort_unstable();
            }
        }

        let mut idx_to_id = Vec::with_capacity(nu);
        let mut id_to_idx = FastMap::with_capacity_and_hasher(nu, Default::default());
        for i in 0..n {
            let id = AssetId(u64::from(i) + 1);
            idx_to_id.push(id);
            id_to_idx.insert(id, i);
        }

        Arc::new(Self {
            n,
            edge_count: edges.len(),
            idx_to_id,
            id_to_idx,
            fwd_offsets,
            fwd_edges,
            rev_offsets,
            rev_edges,
        })
    }

    /// Build from sorted `AssetId` nodes and already-mapped dense edges `(dep_idx, target_idx)`.
    pub(crate) fn from_sorted_ids_and_dense_edges(
        idx_to_id: Vec<AssetId>,
        id_to_idx: FastMap<AssetId, u32>,
        edges: &[(u32, u32)],
    ) -> Arc<Self> {
        let nu = idx_to_id.len();
        let n = u32::try_from(nu).expect("node count exceeds u32");
        let mut fwd_deg = vec![0_u32; nu];
        let mut rev_deg = vec![0_u32; nu];
        for &(dep, target) in edges {
            fwd_deg[dep as usize] += 1;
            rev_deg[target as usize] += 1;
        }

        let mut fwd_offsets = Vec::with_capacity(nu + 1);
        let mut rev_offsets = Vec::with_capacity(nu + 1);
        let mut acc_f = 0_u32;
        let mut acc_r = 0_u32;
        fwd_offsets.push(0);
        rev_offsets.push(0);
        for i in 0..nu {
            acc_f += fwd_deg[i];
            acc_r += rev_deg[i];
            fwd_offsets.push(acc_f);
            rev_offsets.push(acc_r);
        }

        let mut fwd_cursor = fwd_offsets[..nu].to_vec();
        let mut rev_cursor = rev_offsets[..nu].to_vec();
        let mut fwd_edges = vec![0_u32; acc_f as usize];
        let mut rev_edges = vec![0_u32; acc_r as usize];
        for &(dep, target) in edges {
            let fi = fwd_cursor[dep as usize] as usize;
            fwd_edges[fi] = target;
            fwd_cursor[dep as usize] += 1;

            let ri = rev_cursor[target as usize] as usize;
            rev_edges[ri] = dep;
            rev_cursor[target as usize] += 1;
        }

        for u in 0..nu {
            let fs = fwd_offsets[u] as usize;
            let fe = fwd_offsets[u + 1] as usize;
            if fe - fs > 1 {
                fwd_edges[fs..fe].sort_unstable();
            }
            let rs = rev_offsets[u] as usize;
            let re = rev_offsets[u + 1] as usize;
            if re - rs > 1 {
                rev_edges[rs..re].sort_unstable();
            }
        }

        Arc::new(Self {
            n,
            edge_count: edges.len(),
            idx_to_id,
            id_to_idx,
            fwd_offsets,
            fwd_edges,
            rev_offsets,
            rev_edges,
        })
    }

    #[inline]
    pub fn node_count(&self) -> usize {
        self.n as usize
    }

    #[inline]
    pub fn edge_count(&self) -> usize {
        self.edge_count
    }

    #[inline]
    pub fn contains(&self, id: AssetId) -> bool {
        self.id_to_idx.contains_key(&id)
    }

    #[inline]
    pub fn idx_of(&self, id: AssetId) -> Option<u32> {
        self.id_to_idx.get(&id).copied()
    }

    #[inline]
    pub fn id_of(&self, idx: u32) -> AssetId {
        self.idx_to_id[idx as usize]
    }

    #[inline]
    pub fn fwd_base_idx(&self, u: u32) -> &[u32] {
        let i = u as usize;
        if i + 1 >= self.fwd_offsets.len() {
            &[]
        } else {
            &self.fwd_edges[self.fwd_offsets[i] as usize..self.fwd_offsets[i + 1] as usize]
        }
    }

    #[inline]
    pub fn rev_base_idx(&self, u: u32) -> &[u32] {
        let i = u as usize;
        if i + 1 >= self.rev_offsets.len() {
            &[]
        } else {
            &self.rev_edges[self.rev_offsets[i] as usize..self.rev_offsets[i + 1] as usize]
        }
    }

    pub fn fork(self: &Arc<Self>) -> PackedCsrOverlayBranch {
        PackedCsrOverlayBranch::fork(self)
    }

    pub fn dependencies(&self, id: AssetId) -> Vec<AssetId> {
        let Some(u) = self.idx_of(id) else {
            return Vec::new();
        };
        let mut out: Vec<AssetId> = self.fwd_base_idx(u).iter().map(|&v| self.id_of(v)).collect();
        out.sort_unstable();
        out
    }

    pub fn dependents(&self, id: AssetId) -> Vec<AssetId> {
        let Some(u) = self.idx_of(id) else {
            return Vec::new();
        };
        let mut out: Vec<AssetId> = self.rev_base_idx(u).iter().map(|&v| self.id_of(v)).collect();
        out.sort_unstable();
        out
    }

    pub fn reaches_idx(&self, start: u32, target: u32, scratch: &mut EpochMark) -> bool {
        if start >= self.n || target >= self.n {
            return false;
        }
        scratch.ensure_len(self.n as usize);
        scratch.reset();
        scratch.mark_if_unseen(start);
        scratch.stack.push(start);
        while let Some(cur) = scratch.stack.pop() {
            if cur == target {
                return true;
            }
            for &n in self.fwd_base_idx(cur) {
                if n == target {
                    return true;
                }
                if scratch.mark_if_unseen(n) {
                    scratch.stack.push(n);
                }
            }
        }
        false
    }

    pub fn reaches(&self, start: AssetId, target: AssetId, scratch: &mut EpochMark) -> bool {
        let (Some(s), Some(t)) = (self.idx_of(start), self.idx_of(target)) else {
            return false;
        };
        self.reaches_idx(s, t, scratch)
    }

    pub fn transitive_dependents_idx(&self, root: u32, scratch: &mut EpochMark) -> Vec<u32> {
        if root >= self.n {
            return Vec::new();
        }
        let mut out = Vec::new();
        scratch.ensure_len(self.n as usize);
        scratch.reset();
        scratch.mark_if_unseen(root);
        scratch.stack.push(root);
        while let Some(cur) = scratch.stack.pop() {
            for &d in self.rev_base_idx(cur) {
                if scratch.mark_if_unseen(d) {
                    out.push(d);
                    scratch.stack.push(d);
                }
            }
        }
        out.sort_unstable();
        out
    }

    pub fn transitive_dependents(&self, root: AssetId, scratch: &mut EpochMark) -> Vec<AssetId> {
        let Some(r) = self.idx_of(root) else {
            return Vec::new();
        };
        let mut out: Vec<AssetId> = self
            .transitive_dependents_idx(r, scratch)
            .into_iter()
            .map(|idx| self.id_of(idx))
            .collect();
        out.sort_unstable();
        out
    }

    pub fn bulk_dirty_count_idx(&self, roots: &[u32], scratch: &mut EpochMark) -> usize {
        scratch.ensure_len(self.n as usize);
        scratch.reset();
        let mut count = 0_usize;
        for &r in roots {
            if r < self.n && scratch.mark_if_unseen(r) {
                scratch.stack.push(r);
                count += 1;
            }
        }
        while let Some(cur) = scratch.stack.pop() {
            for &d in self.rev_base_idx(cur) {
                if scratch.mark_if_unseen(d) {
                    scratch.stack.push(d);
                    count += 1;
                }
            }
        }
        count
    }

    pub fn bulk_dirty_count(&self, roots: &[AssetId], scratch: &mut EpochMark) -> usize {
        scratch.ensure_len(self.n as usize);
        scratch.reset();
        let mut count = 0_usize;
        for &root_id in roots {
            if let Some(r) = self.idx_of(root_id)
                && scratch.mark_if_unseen(r)
            {
                scratch.stack.push(r);
                count += 1;
            }
        }
        while let Some(cur) = scratch.stack.pop() {
            for &d in self.rev_base_idx(cur) {
                if scratch.mark_if_unseen(d) {
                    scratch.stack.push(d);
                    count += 1;
                }
            }
        }
        count
    }

    /// Exports this packed CSR graph to a serializable [`PackedCsrGraphSnapshot`].
    pub fn to_snapshot(&self) -> PackedCsrGraphSnapshot {
        PackedCsrGraphSnapshot {
            n: self.n,
            edge_count: self.edge_count as u64,
            idx_to_id: self.idx_to_id.iter().map(|id| id.0).collect(),
            fwd_offsets: self.fwd_offsets.clone(),
            fwd_edges: self.fwd_edges.clone(),
            rev_offsets: self.rev_offsets.clone(),
            rev_edges: self.rev_edges.clone(),
        }
    }

    /// Reconstructs and validates a [`PackedCsrGraph`] from a [`PackedCsrGraphSnapshot`].
    pub fn from_snapshot(snap: &PackedCsrGraphSnapshot) -> Result<Arc<Self>, AssetDbError> {
        let nu = snap.n as usize;
        if snap.idx_to_id.len() != nu {
            return Err(AssetDbError::CorruptStore(format!(
                "snapshot idx_to_id len {} != n {nu}",
                snap.idx_to_id.len()
            )));
        }
        if snap.fwd_offsets.len() != nu + 1 || snap.rev_offsets.len() != nu + 1 {
            return Err(AssetDbError::CorruptStore(
                "snapshot CSR offset array length mismatch".to_string(),
            ));
        }
        let edge_count = usize::try_from(snap.edge_count).map_err(|_| {
            AssetDbError::CorruptStore("snapshot edge_count overflows usize".to_string())
        })?;
        if snap.fwd_edges.len() != edge_count || snap.rev_edges.len() != edge_count {
            return Err(AssetDbError::CorruptStore(
                "snapshot CSR edge array length mismatch".to_string(),
            ));
        }
        let validate_csr = |offsets: &[u32], edges: &[u32]| -> Result<(), AssetDbError> {
            if offsets.first().copied() != Some(0)
                || offsets.last().copied().map(|v| v as usize) != Some(edges.len())
            {
                return Err(AssetDbError::CorruptStore(
                    "invalid CSR boundary offsets".to_string(),
                ));
            }
            for w in offsets.windows(2) {
                if w[0] > w[1] {
                    return Err(AssetDbError::CorruptStore(
                        "non-monotonic CSR offsets".to_string(),
                    ));
                }
            }
            for &dst in edges {
                if dst >= snap.n {
                    return Err(AssetDbError::CorruptStore(format!(
                        "CSR edge target {dst} out of range 0..{}",
                        snap.n
                    )));
                }
            }
            Ok(())
        };
        validate_csr(&snap.fwd_offsets, &snap.fwd_edges)?;
        validate_csr(&snap.rev_offsets, &snap.rev_edges)?;

        let mut idx_to_id = Vec::with_capacity(nu);
        let mut id_to_idx = FastMap::with_capacity_and_hasher(nu, Default::default());
        for (i, &raw_id) in snap.idx_to_id.iter().enumerate() {
            let id = AssetId(raw_id);
            if id_to_idx.insert(id, i as u32).is_some() {
                return Err(AssetDbError::CorruptStore(format!(
                    "duplicate AssetId {raw_id} in CSR snapshot"
                )));
            }
            idx_to_id.push(id);
        }

        Ok(Arc::new(Self {
            n: snap.n,
            edge_count,
            idx_to_id,
            id_to_idx,
            fwd_offsets: snap.fwd_offsets.clone(),
            fwd_edges: snap.fwd_edges.clone(),
            rev_offsets: snap.rev_offsets.clone(),
            rev_edges: snap.rev_edges.clone(),
        }))
    }

    /// Serializes this packed CSR graph into a validated `bsdc-rkyv-lz4` byte envelope.
    pub fn to_rkyv_lz4_bytes(&self) -> Result<Vec<u8>, AssetDbError> {
        encode_rkyv_lz4(&self.to_snapshot())
    }

    /// Decompresses, `bytecheck`-validates, and opens a zero-copy view of a CSR snapshot.
    pub fn access_rkyv_lz4(
        bytes: &[u8],
        max_decompressed_bytes: usize,
    ) -> Result<ValidatedRkyvArchive<PackedCsrGraphSnapshot>, AssetDbError> {
        decode_rkyv_lz4_with_limit(bytes, max_decompressed_bytes)
    }

    /// Decompresses, `bytecheck`-validates, and reconstructs a [`PackedCsrGraph`].
    pub fn from_rkyv_lz4_bytes(
        bytes: &[u8],
        max_decompressed_bytes: usize,
    ) -> Result<Arc<Self>, AssetDbError> {
        let archive = Self::access_rkyv_lz4(bytes, max_decompressed_bytes)?;
        let snap = archive.deserialize()?;
        Self::from_snapshot(&snap)
    }

    /// Atomically persists this packed CSR graph to `path` using `bsdc-rkyv-lz4`.
    pub fn save_rkyv_lz4(&self, path: &Path) -> Result<(), AssetDbError> {
        let bytes = self.to_rkyv_lz4_bytes()?;
        atomic_write_file(path, &bytes)
    }

    /// Loads and validates a packed CSR graph from a `bsdc-rkyv-lz4` file at `path`.
    pub fn load_rkyv_lz4(path: &Path) -> Result<Arc<Self>, AssetDbError> {
        ensure_not_symlink(path)?;
        let bytes = std::fs::read(path).map_err(|e| io_err(path, e))?;
        Self::from_rkyv_lz4_bytes(&bytes, DEFAULT_MAX_DECOMPRESSED_BYTES)
    }
}

#[derive(Clone)]
pub struct PackedCsrOverlayBranch {
    base: Arc<PackedCsrGraph>,
    fwd_has_delta: Vec<u64>,
    rev_has_delta: Vec<u64>,
    fwd_delta: FastMap<u32, EdgeDelta>,
    rev_delta: FastMap<u32, EdgeDelta>,
}

impl PackedCsrOverlayBranch {
    pub fn fork(base: &Arc<PackedCsrGraph>) -> Self {
        let words = (base.n as usize).div_ceil(64);
        Self {
            base: Arc::clone(base),
            fwd_has_delta: vec![0_u64; words],
            rev_has_delta: vec![0_u64; words],
            fwd_delta: FastMap::default(),
            rev_delta: FastMap::default(),
        }
    }

    #[inline]
    pub fn base(&self) -> &Arc<PackedCsrGraph> {
        &self.base
    }

    #[inline]
    fn get_fwd_delta(&self, u: u32) -> Option<&EdgeDelta> {
        if has_bit(&self.fwd_has_delta, u) {
            self.fwd_delta.get(&u)
        } else {
            None
        }
    }

    #[inline]
    fn get_rev_delta(&self, u: u32) -> Option<&EdgeDelta> {
        if has_bit(&self.rev_has_delta, u) {
            self.rev_delta.get(&u)
        } else {
            None
        }
    }

    #[inline]
    fn has_base_edge(base_slice: &[u32], v: u32) -> bool {
        base_slice.binary_search(&v).is_ok()
    }

    #[inline]
    pub fn has_fwd_edge_idx(&self, u: u32, v: u32) -> bool {
        let in_base = Self::has_base_edge(self.base.fwd_base_idx(u), v);
        match self.get_fwd_delta(u) {
            None => in_base,
            Some(d) => {
                if in_base {
                    !d.removed.contains(v)
                } else {
                    d.added.contains(v)
                }
            }
        }
    }

    pub fn reaches_idx(&self, start: u32, target: u32, scratch: &mut EpochMark) -> bool {
        if start >= self.base.n || target >= self.base.n {
            return false;
        }
        scratch.ensure_len(self.base.n as usize);
        scratch.reset();
        scratch.mark_if_unseen(start);
        scratch.stack.push(start);
        while let Some(cur) = scratch.stack.pop() {
            if cur == target {
                return true;
            }
            let base_slice = self.base.fwd_base_idx(cur);
            let delta = self.get_fwd_delta(cur);
            let mut found = false;
            visit_merged_neighbors(base_slice, delta, |n| {
                if n == target {
                    found = true;
                } else if scratch.mark_if_unseen(n) {
                    scratch.stack.push(n);
                }
            });
            if found {
                return true;
            }
        }
        false
    }

    pub fn reaches(&self, start: AssetId, target: AssetId, scratch: &mut EpochMark) -> bool {
        let (Some(s), Some(t)) = (self.base.idx_of(start), self.base.idx_of(target)) else {
            return false;
        };
        self.reaches_idx(s, t, scratch)
    }

    fn insert_pair(
        base_slice: &[u32],
        has_delta: &mut Vec<u64>,
        delta_map: &mut FastMap<u32, EdgeDelta>,
        u: u32,
        v: u32,
    ) {
        let in_base = Self::has_base_edge(base_slice, v);
        let d = delta_map.entry(u).or_default();
        if in_base {
            d.removed.remove(v);
        } else {
            d.added.insert(v);
        }
        if d.is_empty() {
            delta_map.remove(&u);
            clear_bit(has_delta, u);
        } else {
            set_bit(has_delta, u);
        }
    }

    fn remove_pair(
        base_slice: &[u32],
        has_delta: &mut Vec<u64>,
        delta_map: &mut FastMap<u32, EdgeDelta>,
        u: u32,
        v: u32,
    ) -> bool {
        let in_base = Self::has_base_edge(base_slice, v);
        if in_base {
            let d = delta_map.entry(u).or_default();
            let inserted = d.removed.insert(v);
            if inserted {
                set_bit(has_delta, u);
            }
            inserted
        } else if let Some(d) = delta_map.get_mut(&u) {
            let removed = d.added.remove(v);
            if d.is_empty() {
                delta_map.remove(&u);
                clear_bit(has_delta, u);
            }
            removed
        } else {
            false
        }
    }

    // Preserve the public index API's unit error for callers that match Err(()).
    #[allow(clippy::result_unit_err)]
    pub fn add_dependency_idx(
        &mut self,
        dependent: u32,
        depends_on: u32,
        scratch: &mut EpochMark,
    ) -> Result<(), ()> {
        if dependent >= self.base.n || depends_on >= self.base.n {
            return Err(());
        }
        if dependent == depends_on || self.reaches_idx(depends_on, dependent, scratch) {
            return Err(());
        }
        if self.has_fwd_edge_idx(dependent, depends_on) {
            return Ok(());
        }
        Self::insert_pair(
            self.base.fwd_base_idx(dependent),
            &mut self.fwd_has_delta,
            &mut self.fwd_delta,
            dependent,
            depends_on,
        );
        Self::insert_pair(
            self.base.rev_base_idx(depends_on),
            &mut self.rev_has_delta,
            &mut self.rev_delta,
            depends_on,
            dependent,
        );
        Ok(())
    }

    pub fn add_dependency(
        &mut self,
        dependent: AssetId,
        depends_on: AssetId,
        scratch: &mut EpochMark,
    ) -> Result<(), AssetDbError> {
        let Some(dep_idx) = self.base.idx_of(dependent) else {
            return Err(AssetDbError::NotFound(format!("{dependent:?}")));
        };
        let Some(target_idx) = self.base.idx_of(depends_on) else {
            return Err(AssetDbError::NotFound(format!("{depends_on:?}")));
        };
        self.add_dependency_idx(dep_idx, target_idx, scratch)
            .map_err(|()| AssetDbError::CycleDetected {
                from: dependent,
                to: depends_on,
            })
    }

    pub fn remove_dependency_idx(&mut self, dependent: u32, depends_on: u32) -> bool {
        if dependent >= self.base.n || depends_on >= self.base.n {
            return false;
        }
        let r = Self::remove_pair(
            self.base.fwd_base_idx(dependent),
            &mut self.fwd_has_delta,
            &mut self.fwd_delta,
            dependent,
            depends_on,
        );
        if r {
            Self::remove_pair(
                self.base.rev_base_idx(depends_on),
                &mut self.rev_has_delta,
                &mut self.rev_delta,
                depends_on,
                dependent,
            );
        }
        r
    }

    pub fn remove_dependency(&mut self, dependent: AssetId, depends_on: AssetId) -> bool {
        let (Some(d), Some(t)) = (self.base.idx_of(dependent), self.base.idx_of(depends_on)) else {
            return false;
        };
        self.remove_dependency_idx(d, t)
    }

    // The public batch API shares the single-edge unit error contract after rollback.
    #[allow(clippy::result_unit_err)]
    pub fn add_dependency_batch_atomic_idx(
        &mut self,
        batch: &[(u32, u32)],
        scratch: &mut EpochMark,
    ) -> Result<(), ()> {
        let mut undo: Vec<(u32, u32)> = Vec::new();
        for &(dep, target) in batch {
            if dep >= self.base.n || target >= self.base.n {
                for (u, v) in undo.into_iter().rev() {
                    self.remove_dependency_idx(u, v);
                }
                return Err(());
            }
            let already = self.has_fwd_edge_idx(dep, target);
            match self.add_dependency_idx(dep, target, scratch) {
                Ok(()) => {
                    if !already {
                        undo.push((dep, target));
                    }
                }
                Err(()) => {
                    for (u, v) in undo.into_iter().rev() {
                        self.remove_dependency_idx(u, v);
                    }
                    return Err(());
                }
            }
        }
        Ok(())
    }

    pub fn add_dependency_batch_atomic(
        &mut self,
        batch: &[(AssetId, AssetId)],
        scratch: &mut EpochMark,
    ) -> Result<(), AssetDbError> {
        let mut undo: Vec<(u32, u32)> = Vec::new();
        for &(dep, target) in batch {
            let Some(dep_idx) = self.base.idx_of(dep) else {
                for (u, v) in undo.into_iter().rev() {
                    self.remove_dependency_idx(u, v);
                }
                return Err(AssetDbError::NotFound(format!("{dep:?}")));
            };
            let Some(target_idx) = self.base.idx_of(target) else {
                for (u, v) in undo.into_iter().rev() {
                    self.remove_dependency_idx(u, v);
                }
                return Err(AssetDbError::NotFound(format!("{target:?}")));
            };
            let already = self.has_fwd_edge_idx(dep_idx, target_idx);
            match self.add_dependency_idx(dep_idx, target_idx, scratch) {
                Ok(()) => {
                    if !already {
                        undo.push((dep_idx, target_idx));
                    }
                }
                Err(()) => {
                    for (u, v) in undo.into_iter().rev() {
                        self.remove_dependency_idx(u, v);
                    }
                    return Err(AssetDbError::CycleDetected {
                        from: dep,
                        to: target,
                    });
                }
            }
        }
        Ok(())
    }

    pub fn dependencies(&self, id: AssetId) -> Vec<AssetId> {
        let Some(u) = self.base.idx_of(id) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        visit_merged_neighbors(self.base.fwd_base_idx(u), self.get_fwd_delta(u), |v| {
            out.push(self.base.id_of(v));
        });
        out.sort_unstable();
        out
    }

    pub fn dependents(&self, id: AssetId) -> Vec<AssetId> {
        let Some(u) = self.base.idx_of(id) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        visit_merged_neighbors(self.base.rev_base_idx(u), self.get_rev_delta(u), |v| {
            out.push(self.base.id_of(v));
        });
        out.sort_unstable();
        out
    }

    pub fn transitive_dependents_idx(&self, root: u32, scratch: &mut EpochMark) -> Vec<u32> {
        if root >= self.base.n {
            return Vec::new();
        }
        let mut out = Vec::new();
        scratch.ensure_len(self.base.n as usize);
        scratch.reset();
        scratch.mark_if_unseen(root);
        scratch.stack.push(root);
        while let Some(cur) = scratch.stack.pop() {
            let base_slice = self.base.rev_base_idx(cur);
            let delta = self.get_rev_delta(cur);
            visit_merged_neighbors(base_slice, delta, |d| {
                if scratch.mark_if_unseen(d) {
                    out.push(d);
                    scratch.stack.push(d);
                }
            });
        }
        out.sort_unstable();
        out
    }

    pub fn transitive_dependents(&self, root: AssetId, scratch: &mut EpochMark) -> Vec<AssetId> {
        let Some(r) = self.base.idx_of(root) else {
            return Vec::new();
        };
        let mut out: Vec<AssetId> = self
            .transitive_dependents_idx(r, scratch)
            .into_iter()
            .map(|idx| self.base.id_of(idx))
            .collect();
        out.sort_unstable();
        out
    }

    pub fn bulk_dirty_count_idx(&self, roots: &[u32], scratch: &mut EpochMark) -> usize {
        scratch.ensure_len(self.base.n as usize);
        scratch.reset();
        let mut count = 0_usize;
        for &r in roots {
            if r < self.base.n && scratch.mark_if_unseen(r) {
                scratch.stack.push(r);
                count += 1;
            }
        }
        while let Some(cur) = scratch.stack.pop() {
            let base_slice = self.base.rev_base_idx(cur);
            let delta = self.get_rev_delta(cur);
            visit_merged_neighbors(base_slice, delta, |d| {
                if scratch.mark_if_unseen(d) {
                    scratch.stack.push(d);
                    count += 1;
                }
            });
        }
        count
    }

    pub fn bulk_dirty_count(&self, roots: &[AssetId], scratch: &mut EpochMark) -> usize {
        scratch.ensure_len(self.base.n as usize);
        scratch.reset();
        let mut count = 0_usize;
        for &root_id in roots {
            if let Some(r) = self.base.idx_of(root_id)
                && scratch.mark_if_unseen(r)
            {
                scratch.stack.push(r);
                count += 1;
            }
        }
        while let Some(cur) = scratch.stack.pop() {
            let base_slice = self.base.rev_base_idx(cur);
            let delta = self.get_rev_delta(cur);
            visit_merged_neighbors(base_slice, delta, |d| {
                if scratch.mark_if_unseen(d) {
                    scratch.stack.push(d);
                    count += 1;
                }
            });
        }
        count
    }

    pub fn overlay_entry_count(&self) -> usize {
        self.fwd_delta.len() + self.rev_delta.len()
    }

    /// Compacts the base graph + sparse overlay into a fresh immutable `Arc<PackedCsrGraph>`.
    pub fn compact(&self) -> Arc<PackedCsrGraph> {
        let mut edges = Vec::with_capacity(self.base.edge_count);
        for u in 0..self.base.n {
            visit_merged_neighbors(self.base.fwd_base_idx(u), self.get_fwd_delta(u), |v| {
                edges.push((u, v));
            });
        }
        PackedCsrGraph::from_sorted_ids_and_dense_edges(
            self.base.idx_to_id.clone(),
            self.base.id_to_idx.clone(),
            &edges,
        )
    }
}
