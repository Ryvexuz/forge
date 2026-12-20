//! Deterministic Skyline texture atlas packer.
//!
//! Packs rectangular regions onto one or more atlas pages using Jylänki's
//! Skyline algorithm with either [`Skyline::BottomLeft`] or [`Skyline::MinWaste`]
//! placement heuristics. Padding is applied on all four sides of every placed
//! rectangle, overflow spawns additional pages, and pages are trimmed to tight
//! bounds with optional power-of-two rounding.

use std::collections::BTreeSet;
use std::fmt;

/// Maximum permitted atlas page width or height in texels.
pub const MAX_ATLAS_DIM: u32 = 65_536;

/// Input rectangle requested for packing into an atlas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PackRect {
    /// Caller-assigned unique identifier.
    pub id: u32,
    /// Unpadded rectangle width in texels.
    pub w: u32,
    /// Unpadded rectangle height in texels.
    pub h: u32,
}

/// Skyline placement heuristic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Skyline {
    /// Minimizes the resulting top edge (`y + h`), breaking ties leftmost.
    #[default]
    BottomLeft,
    /// Minimizes wasted empty area beneath the placed rectangle, breaking ties by top edge then leftmost.
    MinWaste,
}

/// Configuration options for [`pack`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtlasOptions {
    /// Maximum page width in texels (`1..=65536`).
    pub max_width: u32,
    /// Maximum page height in texels (`1..=65536`).
    pub max_height: u32,
    /// Padding applied on all four sides of each rectangle in texels.
    pub padding: u32,
    /// Whether rectangles may be rotated 90 degrees to fit.
    pub allow_rotate: bool,
    /// Whether output page dimensions are rounded up to the next power of two.
    pub power_of_two: bool,
    /// Placement heuristic used to score skyline positions.
    pub heuristic: Skyline,
}

impl Default for AtlasOptions {
    fn default() -> Self {
        Self {
            max_width: 2048,
            max_height: 2048,
            padding: 0,
            allow_rotate: false,
            power_of_two: false,
            heuristic: Skyline::BottomLeft,
        }
    }
}

/// Placement of a single rectangle within an [`AtlasPage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Placed {
    /// Identifier matching the input [`PackRect::id`].
    pub id: u32,
    /// Content left edge in texels (excluding padding).
    pub x: u32,
    /// Content top edge in texels (excluding padding).
    pub y: u32,
    /// Placed content width in texels (swapped with input `h` when `rotated` is `true`).
    pub w: u32,
    /// Placed content height in texels (swapped with input `w` when `rotated` is `true`).
    pub h: u32,
    /// Whether the rectangle was rotated 90 degrees relative to the input.
    pub rotated: bool,
}

/// A single packed atlas page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtlasPage {
    /// Page width in texels (trimmed, and rounded up to power of two if requested).
    pub width: u32,
    /// Page height in texels (trimmed, and rounded up to power of two if requested).
    pub height: u32,
    /// Rectangles placed on this page in deterministic insertion order.
    pub placed: Vec<Placed>,
}

/// Validation errors returned by [`pack`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackError {
    /// `max_width` or `max_height` is zero or exceeds [`MAX_ATLAS_DIM`].
    InvalidMaxDimensions { width: u32, height: u32 },
    /// Rectangle with the given `id` has zero width or zero height.
    ZeroSize(u32),
    /// Multiple input rectangles share the given `id`.
    DuplicateId(u32),
    /// Rectangle with the given `id` (including padding) exceeds page bounds even if rotated.
    TooLarge(u32),
}

impl fmt::Display for PackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMaxDimensions { width, height } => write!(
                f,
                "invalid max atlas dimensions ({width}x{height}): must be in 1..={MAX_ATLAS_DIM}"
            ),
            Self::ZeroSize(id) => write!(f, "rectangle {id} has zero width or height"),
            Self::DuplicateId(id) => write!(f, "duplicate rectangle id {id}"),
            Self::TooLarge(id) => {
                write!(
                    f,
                    "rectangle {id} (including padding) exceeds maximum atlas dimensions"
                )
            }
        }
    }
}

impl std::error::Error for PackError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SkylineNode {
    x: u32,
    y: u32,
    width: u32,
}

#[derive(Debug, Clone, Copy)]
struct Candidate {
    node_idx: usize,
    x: u32,
    y: u32,
    fw: u32,
    fh: u32,
    rotated: bool,
    score: (u64, u32, u32, bool),
}

struct SkylineBin {
    max_width: u32,
    max_height: u32,
    nodes: Vec<SkylineNode>,
    placed: Vec<Placed>,
    used_width: u32,
    used_height: u32,
}

impl SkylineBin {
    fn new(max_width: u32, max_height: u32) -> Self {
        Self {
            max_width,
            max_height,
            nodes: vec![SkylineNode {
                x: 0,
                y: 0,
                width: max_width,
            }],
            placed: Vec::new(),
            used_width: 0,
            used_height: 0,
        }
    }

    fn rectangle_fits(&self, node_idx: usize, fw: u32, fh: u32) -> Option<u32> {
        let x = self.nodes[node_idx].x;
        if u64::from(x) + u64::from(fw) > u64::from(self.max_width) {
            return None;
        }
        let mut width_left = fw;
        let mut i = node_idx;
        let mut y = self.nodes[i].y;
        while width_left > 0 {
            y = y.max(self.nodes[i].y);
            if u64::from(y) + u64::from(fh) > u64::from(self.max_height) {
                return None;
            }
            if self.nodes[i].width >= width_left {
                return Some(y);
            }
            width_left -= self.nodes[i].width;
            i += 1;
            debug_assert!(i < self.nodes.len());
        }
        Some(y)
    }

    fn wasted_area(&self, node_idx: usize, fw: u32, y: u32) -> u64 {
        let rect_left = self.nodes[node_idx].x;
        let rect_right = rect_left + fw;
        let mut wasted = 0u64;
        for node in &self.nodes[node_idx..] {
            if node.x >= rect_right {
                break;
            }
            let overlap_left = node.x.max(rect_left);
            let overlap_right = (node.x + node.width).min(rect_right);
            let overlap_w = u64::from(overlap_right - overlap_left);
            if node.y < y {
                wasted += overlap_w * u64::from(y - node.y);
            }
        }
        wasted
    }

    fn find_best(&self, fw: u32, fh: u32, opts: &AtlasOptions) -> Option<Candidate> {
        let mut best: Option<Candidate> = None;

        let try_orient =
            |orient_w: u32, orient_h: u32, rotated: bool, best: &mut Option<Candidate>| {
                if orient_w > self.max_width || orient_h > self.max_height {
                    return;
                }
                for node_idx in 0..self.nodes.len() {
                    if let Some(y) = self.rectangle_fits(node_idx, orient_w, orient_h) {
                        let x = self.nodes[node_idx].x;
                        let top = y + orient_h;
                        let score = match opts.heuristic {
                            Skyline::BottomLeft => (u64::from(top), x, y, rotated),
                            Skyline::MinWaste => {
                                (self.wasted_area(node_idx, orient_w, y), top, x, rotated)
                            }
                        };
                        let replace = match best {
                            None => true,
                            Some(current) => score < current.score,
                        };
                        if replace {
                            *best = Some(Candidate {
                                node_idx,
                                x,
                                y,
                                fw: orient_w,
                                fh: orient_h,
                                rotated,
                                score,
                            });
                        }
                    }
                }
            };

        try_orient(fw, fh, false, &mut best);
        if opts.allow_rotate && fw != fh {
            try_orient(fh, fw, true, &mut best);
        }

        best
    }

    fn add_skyline_level(&mut self, node_idx: usize, x: u32, y: u32, fw: u32, fh: u32) {
        self.nodes.insert(
            node_idx,
            SkylineNode {
                x,
                y: y + fh,
                width: fw,
            },
        );

        let i = node_idx + 1;
        while i < self.nodes.len() {
            let prev_end = self.nodes[i - 1].x + self.nodes[i - 1].width;
            if self.nodes[i].x < prev_end {
                let shrink = prev_end - self.nodes[i].x;
                if self.nodes[i].width <= shrink {
                    self.nodes.remove(i);
                } else {
                    self.nodes[i].x += shrink;
                    self.nodes[i].width -= shrink;
                    break;
                }
            } else {
                break;
            }
        }

        let mut i = 0;
        while i + 1 < self.nodes.len() {
            if self.nodes[i].y == self.nodes[i + 1].y {
                self.nodes[i].width += self.nodes[i + 1].width;
                self.nodes.remove(i + 1);
            } else {
                i += 1;
            }
        }
    }

    fn try_insert(&mut self, rect: PackRect, opts: &AtlasOptions) -> bool {
        let two_pad = opts.padding.saturating_mul(2);
        let fw = rect.w + two_pad;
        let fh = rect.h + two_pad;

        let Some(cand) = self.find_best(fw, fh, opts) else {
            return false;
        };

        self.add_skyline_level(cand.node_idx, cand.x, cand.y, cand.fw, cand.fh);
        self.used_width = self.used_width.max(cand.x + cand.fw);
        self.used_height = self.used_height.max(cand.y + cand.fh);

        let (placed_w, placed_h) = if cand.rotated {
            (rect.h, rect.w)
        } else {
            (rect.w, rect.h)
        };

        self.placed.push(Placed {
            id: rect.id,
            x: cand.x + opts.padding,
            y: cand.y + opts.padding,
            w: placed_w,
            h: placed_h,
            rotated: cand.rotated,
        });
        true
    }

    fn into_page(self, power_of_two: bool) -> AtlasPage {
        let width = if power_of_two {
            self.used_width.max(1).next_power_of_two()
        } else {
            self.used_width
        };
        let height = if power_of_two {
            self.used_height.max(1).next_power_of_two()
        } else {
            self.used_height
        };
        AtlasPage {
            width,
            height,
            placed: self.placed,
        }
    }
}

fn validate_inputs(rects: &[PackRect], opts: &AtlasOptions) -> Result<(), PackError> {
    if opts.max_width == 0
        || opts.max_height == 0
        || opts.max_width > MAX_ATLAS_DIM
        || opts.max_height > MAX_ATLAS_DIM
    {
        return Err(PackError::InvalidMaxDimensions {
            width: opts.max_width,
            height: opts.max_height,
        });
    }

    let max_w = u64::from(opts.max_width);
    let max_h = u64::from(opts.max_height);
    let two_pad = u64::from(opts.padding) * 2;
    let mut seen_ids = BTreeSet::new();

    for r in rects {
        if r.w == 0 || r.h == 0 {
            return Err(PackError::ZeroSize(r.id));
        }
        if !seen_ids.insert(r.id) {
            return Err(PackError::DuplicateId(r.id));
        }
        let pw = u64::from(r.w) + two_pad;
        let ph = u64::from(r.h) + two_pad;
        let fits_normal = pw <= max_w && ph <= max_h;
        let fits_rotated = opts.allow_rotate && ph <= max_w && pw <= max_h;
        if !fits_normal && !fits_rotated {
            return Err(PackError::TooLarge(r.id));
        }
    }

    Ok(())
}

/// Packs `rects` onto one or more atlas pages according to `opts`.
///
/// Inputs are deterministically sorted by max side descending, then area descending,
/// then `id` ascending. Padding is applied on all four sides of every rectangle.
/// Pages are trimmed to tight bounds and optionally rounded up to powers of two.
///
/// Returns `Ok(Vec::new())` when `rects` is empty (after validating `opts`).
pub fn pack(rects: &[PackRect], opts: &AtlasOptions) -> Result<Vec<AtlasPage>, PackError> {
    validate_inputs(rects, opts)?;

    if rects.is_empty() {
        return Ok(Vec::new());
    }

    let mut sorted = rects.to_vec();
    sorted.sort_by(|a, b| {
        let max_a = a.w.max(a.h);
        let max_b = b.w.max(b.h);
        max_b
            .cmp(&max_a)
            .then_with(|| {
                let area_a = u64::from(a.w) * u64::from(a.h);
                let area_b = u64::from(b.w) * u64::from(b.h);
                area_b.cmp(&area_a)
            })
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut bins: Vec<SkylineBin> = Vec::new();
    for rect in sorted {
        let mut inserted = false;
        for bin in &mut bins {
            if bin.try_insert(rect, opts) {
                inserted = true;
                break;
            }
        }
        if !inserted {
            let mut bin = SkylineBin::new(opts.max_width, opts.max_height);
            let ok = bin.try_insert(rect, opts);
            debug_assert!(ok, "validated rectangle must fit on an empty page");
            bins.push(bin);
        }
    }

    Ok(bins
        .into_iter()
        .map(|bin| bin.into_page(opts.power_of_two))
        .collect())
}

/// Returns the fraction of `page` area covered by placed content rectangles in `[0.0, 1.0]`.
///
/// Returns `0.0` if `page` has zero area or contains no placed rectangles.
#[must_use]
pub fn occupancy(page: &AtlasPage) -> f64 {
    let page_area = u128::from(page.width) * u128::from(page.height);
    if page_area == 0 || page.placed.is_empty() {
        return 0.0;
    }
    let used_area: u128 = page
        .placed
        .iter()
        .map(|p| u128::from(p.w) * u128::from(p.h))
        .sum();
    (used_area as f64 / page_area as f64).clamp(0.0, 1.0)
}

/// Computes normalized UV bounds `[u0, v0, u1, v1]` for `placed` within `page`.
///
/// When `half_texel_inset` is `true`, each edge is inset by half a texel to prevent
/// bilinear sampling bleed across neighboring atlas entries. Zero-dimension pages
/// safely return `[0.0, 0.0, 0.0, 0.0]`.
#[must_use]
pub fn uv_rect(placed: &Placed, page: &AtlasPage, half_texel_inset: bool) -> [f32; 4] {
    if page.width == 0 || page.height == 0 {
        return [0.0, 0.0, 0.0, 0.0];
    }

    let inv_w = 1.0_f64 / f64::from(page.width);
    let inv_h = 1.0_f64 / f64::from(page.height);

    let edge_pair = |origin: u32, size: u32| -> (f64, f64) {
        let start = f64::from(origin);
        let end = f64::from(origin) + f64::from(size);
        if half_texel_inset {
            let lo = start + 0.5;
            let hi = end - 0.5;
            if lo > hi {
                let mid = start + 0.5 * f64::from(size);
                (mid, mid)
            } else {
                (lo, hi)
            }
        } else {
            (start, end)
        }
    };

    let (x0, x1) = edge_pair(placed.x, placed.w);
    let (y0, y1) = edge_pair(placed.y, placed.h);

    [
        (x0 * inv_w) as f32,
        (y0 * inv_h) as f32,
        (x1 * inv_w) as f32,
        (y1 * inv_h) as f32,
    ]
}
