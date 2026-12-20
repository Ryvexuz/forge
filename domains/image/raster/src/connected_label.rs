//! Two-pass connected-component labeling with path-compressed union-find and
//! per-region geometry statistics.
//!
//! Operates on row-major binary masks (`&[bool]`) or 8-bit grayscale images
//! (`&[u8]` with a `>= threshold` foreground rule) under 4- or 8-connectivity.
//! Background pixels are labeled `0` and foreground components receive
//! consecutive IDs `1..=count` ordered by the raster scan position `(y, x)` of
//! each component's first pixel.

use std::collections::BTreeMap;
use std::fmt;

/// Maximum supported pixel count (`2^31`).
const MAX_PIXELS: usize = 1usize << 31;

/// Pixel neighborhood connectivity rule for connected-component labeling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Connectivity {
    /// 4-connectivity (horizontal and vertical neighbors only).
    Four,
    /// 8-connectivity (horizontal, vertical, and diagonal neighbors).
    Eight,
}

/// Errors returned by connected-component labeling routines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelError {
    /// Image `width` or `height` was zero.
    ZeroDimension,
    /// Input slice length did not equal `width * height`.
    SizeMismatch,
    /// `width * height` overflowed `usize` or exceeded `2^31` pixels.
    TooLarge,
}

impl fmt::Display for LabelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroDimension => write!(f, "image dimensions must be non-zero"),
            Self::SizeMismatch => write!(f, "input slice length does not match width * height"),
            Self::TooLarge => write!(f, "image pixel count overflows usize or exceeds 2^31"),
        }
    }
}

impl std::error::Error for LabelError {}

/// Connected-component labeling output for a 2D image.
///
/// Label `0` denotes background. Foreground components are numbered
/// consecutively `1..=count` in raster scan order of their first pixel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Labels {
    /// Image width in pixels.
    pub width: usize,
    /// Image height in pixels.
    pub height: usize,
    /// Row-major per-pixel labels of length `width * height`.
    pub labels: Vec<u32>,
    /// Number of foreground connected components (`0` when all pixels are background).
    pub count: u32,
}

/// Summary statistics for a single foreground connected component.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    /// 1-based component label.
    pub label: u32,
    /// Total number of pixels in the component.
    pub area: usize,
    /// Inclusive minimum x (column) coordinate of the component's bounding box.
    pub min_x: usize,
    /// Inclusive minimum y (row) coordinate of the component's bounding box.
    pub min_y: usize,
    /// Inclusive maximum x (column) coordinate of the component's bounding box.
    pub max_x: usize,
    /// Inclusive maximum y (row) coordinate of the component's bounding box.
    pub max_y: usize,
    /// Arithmetic centroid `(mean_x, mean_y)` of the component's pixel coordinates.
    pub centroid: (f64, f64),
}

/// Labels connected foreground components in a row-major boolean mask.
///
/// `true` pixels are foreground and `false` pixels are background (`0`).
/// Uses a deterministic two-pass algorithm with union-by-rank and path
/// compression, relabeling components consecutively `1..=count` in raster
/// scan order of first occurrence.
///
/// # Errors
/// - [`LabelError::ZeroDimension`] if `width == 0` or `height == 0`.
/// - [`LabelError::TooLarge`] if `width * height` overflows `usize` or exceeds `2^31`.
/// - [`LabelError::SizeMismatch`] if `mask.len() != width * height`.
pub fn label(
    mask: &[bool],
    width: usize,
    height: usize,
    conn: Connectivity,
) -> Result<Labels, LabelError> {
    label_with(mask.len(), width, height, conn, |idx| mask[idx])
}

/// Labels connected foreground components in a row-major 8-bit grayscale image.
///
/// A pixel is treated as foreground iff `gray[idx] >= threshold`.
///
/// # Errors
/// - [`LabelError::ZeroDimension`] if `width == 0` or `height == 0`.
/// - [`LabelError::TooLarge`] if `width * height` overflows `usize` or exceeds `2^31`.
/// - [`LabelError::SizeMismatch`] if `gray.len() != width * height`.
pub fn label_u8(
    gray: &[u8],
    width: usize,
    height: usize,
    threshold: u8,
    conn: Connectivity,
) -> Result<Labels, LabelError> {
    label_with(gray.len(), width, height, conn, |idx| {
        gray[idx] >= threshold
    })
}

fn label_with<F>(
    input_len: usize,
    width: usize,
    height: usize,
    conn: Connectivity,
    is_fg: F,
) -> Result<Labels, LabelError>
where
    F: Fn(usize) -> bool,
{
    if width == 0 || height == 0 {
        return Err(LabelError::ZeroDimension);
    }
    let total = width.checked_mul(height).ok_or(LabelError::TooLarge)?;
    if total > MAX_PIXELS {
        return Err(LabelError::TooLarge);
    }
    if input_len != total {
        return Err(LabelError::SizeMismatch);
    }

    let mut labels = vec![0u32; total];
    let mut uf = UnionFind::new();

    // Pass 1: provisional labeling and union-find equivalence recording.
    for y in 0..height {
        let row = y * width;
        let prev_row = if y > 0 { row - width } else { 0 };
        for x in 0..width {
            let idx = row + x;
            if !is_fg(idx) {
                continue;
            }

            let mut chosen = 0u32;

            match conn {
                Connectivity::Four => {
                    if x > 0 {
                        let left = labels[idx - 1];
                        if left != 0 {
                            chosen = left;
                        }
                    }
                    if y > 0 {
                        let top = labels[prev_row + x];
                        if top != 0 {
                            chosen = merge_or_select(&mut uf, chosen, top);
                        }
                    }
                }
                Connectivity::Eight => {
                    if y > 0 {
                        if x > 0 {
                            let tl = labels[prev_row + x - 1];
                            if tl != 0 {
                                chosen = tl;
                            }
                        }
                        let top = labels[prev_row + x];
                        if top != 0 {
                            chosen = merge_or_select(&mut uf, chosen, top);
                        }
                        if x + 1 < width {
                            let tr = labels[prev_row + x + 1];
                            if tr != 0 {
                                chosen = merge_or_select(&mut uf, chosen, tr);
                            }
                        }
                    }
                    if x > 0 {
                        let left = labels[idx - 1];
                        if left != 0 {
                            chosen = merge_or_select(&mut uf, chosen, left);
                        }
                    }
                }
            }

            if chosen == 0 {
                chosen = uf.make_set();
            }
            labels[idx] = chosen;
        }
    }

    // Pass 2: resolve equivalence classes and assign consecutive 1..=count IDs
    // in raster scan order of each component's first pixel.
    let mut remap = vec![0u32; uf.len()];
    let mut count = 0u32;
    for cell in &mut labels {
        let provisional = *cell;
        if provisional != 0 {
            let root = uf.find(provisional) as usize;
            let mapped = remap[root];
            if mapped == 0 {
                count += 1;
                remap[root] = count;
                *cell = count;
            } else {
                *cell = mapped;
            }
        }
    }

    Ok(Labels {
        width,
        height,
        labels,
        count,
    })
}

#[inline]
fn merge_or_select(uf: &mut UnionFind, chosen: u32, neighbor: u32) -> u32 {
    if chosen == 0 {
        neighbor
    } else if chosen == neighbor {
        chosen
    } else {
        uf.union(chosen, neighbor)
    }
}

/// Disjoint-set union structure with union-by-rank and iterative path compression.
struct UnionFind {
    parent: Vec<u32>,
    rank: Vec<u8>,
}

impl UnionFind {
    fn new() -> Self {
        // Index 0 is reserved for background and never represents a component.
        Self {
            parent: vec![0],
            rank: vec![0],
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.parent.len()
    }

    #[inline]
    fn make_set(&mut self) -> u32 {
        let id = self.parent.len() as u32;
        self.parent.push(id);
        self.rank.push(0);
        id
    }

    #[inline]
    fn find(&mut self, mut x: u32) -> u32 {
        let mut root = x;
        while self.parent[root as usize] != root {
            root = self.parent[root as usize];
        }
        while self.parent[x as usize] != root {
            let next = self.parent[x as usize];
            self.parent[x as usize] = root;
            x = next;
        }
        root
    }

    #[inline]
    fn union(&mut self, a: u32, b: u32) -> u32 {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra == rb {
            return ra;
        }
        let rank_a = self.rank[ra as usize];
        let rank_b = self.rank[rb as usize];
        if rank_a < rank_b {
            self.parent[ra as usize] = rb;
            rb
        } else if rank_a > rank_b {
            self.parent[rb as usize] = ra;
            ra
        } else {
            self.parent[rb as usize] = ra;
            self.rank[ra as usize] = rank_a.saturating_add(1);
            ra
        }
    }
}

#[derive(Clone, Copy)]
struct RegionAccum {
    area: usize,
    min_x: usize,
    min_y: usize,
    max_x: usize,
    max_y: usize,
    sum_x: u128,
    sum_y: u128,
}

impl RegionAccum {
    #[inline]
    fn new(x: usize, y: usize) -> Self {
        Self {
            area: 1,
            min_x: x,
            min_y: y,
            max_x: x,
            max_y: y,
            sum_x: x as u128,
            sum_y: y as u128,
        }
    }

    #[inline]
    fn push(&mut self, x: usize, y: usize) {
        self.area += 1;
        if x < self.min_x {
            self.min_x = x;
        }
        if y < self.min_y {
            self.min_y = y;
        }
        if x > self.max_x {
            self.max_x = x;
        }
        if y > self.max_y {
            self.max_y = y;
        }
        self.sum_x += x as u128;
        self.sum_y += y as u128;
    }

    #[inline]
    fn finish(self, label: u32) -> Region {
        let denom = self.area as f64;
        Region {
            label,
            area: self.area,
            min_x: self.min_x,
            min_y: self.min_y,
            max_x: self.max_x,
            max_y: self.max_y,
            centroid: ((self.sum_x as f64) / denom, (self.sum_y as f64) / denom),
        }
    }
}

impl Labels {
    /// Computes per-component region statistics sorted in ascending order of `label`.
    ///
    /// Background (`0`) is excluded. Returns an empty vector when there are no
    /// foreground components.
    pub fn regions(&self) -> Vec<Region> {
        if self.width == 0 || self.height == 0 || self.labels.is_empty() {
            return Vec::new();
        }

        let dense_cap = if (self.count as usize) <= self.labels.len() {
            self.count as usize
        } else {
            0
        };
        let mut dense: Vec<Option<RegionAccum>> = vec![None; dense_cap];
        let mut overflow: BTreeMap<u32, RegionAccum> = BTreeMap::new();

        for (y, row) in self.labels.chunks(self.width).take(self.height).enumerate() {
            for (x, &lbl) in row.iter().enumerate() {
                if lbl == 0 {
                    continue;
                }
                let idx = (lbl - 1) as usize;
                if idx < dense.len() {
                    match &mut dense[idx] {
                        Some(acc) => acc.push(x, y),
                        slot => *slot = Some(RegionAccum::new(x, y)),
                    }
                } else {
                    overflow
                        .entry(lbl)
                        .and_modify(|acc| acc.push(x, y))
                        .or_insert_with(|| RegionAccum::new(x, y));
                }
            }
        }

        let mut regions = Vec::with_capacity(dense_cap.saturating_add(overflow.len()));
        for (idx, maybe_acc) in dense.into_iter().enumerate() {
            if let Some(acc) = maybe_acc {
                regions.push(acc.finish((idx + 1) as u32));
            }
        }
        for (lbl, acc) in overflow {
            regions.push(acc.finish(lbl));
        }
        regions
    }

    /// Returns a new [`Labels`] keeping only components with `area >= min_area`.
    ///
    /// Removed components are set to `0` (background) and surviving components
    /// are relabeled consecutively `1..=new_count` in raster scan order of first
    /// occurrence.
    pub fn filter_min_area(&self, min_area: usize) -> Labels {
        if self.width == 0 || self.height == 0 || self.labels.is_empty() {
            return Labels {
                width: self.width,
                height: self.height,
                labels: vec![0; self.labels.len()],
                count: 0,
            };
        }

        let active_len = self
            .width
            .saturating_mul(self.height)
            .min(self.labels.len());
        let dense_cap = if (self.count as usize) <= active_len {
            self.count as usize
        } else {
            0
        };

        let mut dense_areas = vec![0usize; dense_cap];
        let mut overflow_areas: BTreeMap<u32, usize> = BTreeMap::new();

        for &lbl in &self.labels[..active_len] {
            if lbl == 0 {
                continue;
            }
            let idx = (lbl - 1) as usize;
            if idx < dense_areas.len() {
                dense_areas[idx] += 1;
            } else {
                *overflow_areas.entry(lbl).or_insert(0) += 1;
            }
        }

        let mut dense_remap = vec![0u32; dense_cap];
        let mut overflow_remap: BTreeMap<u32, u32> = BTreeMap::new();
        let mut out = vec![0u32; self.labels.len()];
        let mut new_count = 0u32;

        for (dst, &lbl) in out[..active_len]
            .iter_mut()
            .zip(self.labels[..active_len].iter())
        {
            if lbl == 0 {
                continue;
            }
            let idx = (lbl - 1) as usize;
            if idx < dense_areas.len() {
                if dense_areas[idx] < min_area {
                    continue;
                }
                let mapped = dense_remap[idx];
                if mapped == 0 {
                    new_count += 1;
                    dense_remap[idx] = new_count;
                    *dst = new_count;
                } else {
                    *dst = mapped;
                }
            } else {
                let area = overflow_areas.get(&lbl).copied().unwrap_or(0);
                if area < min_area {
                    continue;
                }
                let mapped = *overflow_remap.entry(lbl).or_insert_with(|| {
                    new_count += 1;
                    new_count
                });
                *dst = mapped;
            }
        }

        Labels {
            width: self.width,
            height: self.height,
            labels: out,
            count: new_count,
        }
    }
}
