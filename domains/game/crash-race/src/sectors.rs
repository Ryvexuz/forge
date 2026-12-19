//! Sector maps, arc-length projection, sector split timing, and ghost delta comparison.
//!
//! All distances are measured in metres along the closed centreline starting at `track.start`
//! in driving order. Pure math with zero physics dependencies.

use crate::track::Track;
use std::fmt;

/// Errors returned by sector and ghost timing operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectorError {
    /// Zero sectors were requested, or the track has no usable sectors/checkpoints.
    ZeroSectors,
    /// A coordinate, arc position, or computed length is not finite (or track length is non-positive).
    NonFinite,
    /// Inputs were not in non-decreasing order (e.g. time went backwards, ghost arc decreased,
    /// or checkpoints were invalid/out of order).
    OutOfOrder,
    /// Ghost delta was queried before any ghost sample was recorded.
    EmptyGhost,
}

impl fmt::Display for SectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SectorError::ZeroSectors => write!(f, "sectors: count must be at least 1"),
            SectorError::NonFinite => write!(f, "sectors: value is not finite"),
            SectorError::OutOfOrder => write!(f, "sectors: value is out of order"),
            SectorError::EmptyGhost => write!(f, "sectors: ghost has no recorded samples"),
        }
    }
}

impl std::error::Error for SectorError {}

/// Compute cumulative arc lengths starting at `track.start` in driving order.
/// Returns a vector of length `n + 1` where index 0 is `0.0` and index `n` is `lap_length_m`.
fn cumulative_arc_lengths(track: &Track) -> Result<Vec<f64>, SectorError> {
    let n = track.points.len();
    if n < 2 || track.start >= n {
        return Err(SectorError::ZeroSectors);
    }
    for p in &track.points {
        if !p[0].is_finite() || !p[1].is_finite() {
            return Err(SectorError::NonFinite);
        }
    }
    let mut cum = Vec::with_capacity(n + 1);
    cum.push(0.0);
    let mut total = 0.0;
    for k in 0..n {
        let a = track.points[(track.start + k) % n];
        let b = track.points[(track.start + k + 1) % n];
        let seg_len = (b[0] - a[0]).hypot(b[1] - a[1]);
        total += seg_len;
        cum.push(total);
    }
    if !total.is_finite() || total <= 0.0 {
        return Err(SectorError::NonFinite);
    }
    Ok(cum)
}

/// Sector split boundaries along a closed track loop, measured from `track.start`.
///
/// `boundaries_m` holds the end arc distance of each sector in strictly increasing order,
/// ending with `lap_length_m`. So `boundaries_m.len()` equals the number of sectors.
#[derive(Clone, Debug, PartialEq)]
pub struct SectorMap {
    pub boundaries_m: Vec<f64>,
    pub lap_length_m: f64,
}

impl SectorMap {
    /// Split `track` into `sectors` equal arc-length sectors starting at `track.start`.
    pub fn from_track(track: &Track, sectors: usize) -> Result<Self, SectorError> {
        if sectors == 0 {
            return Err(SectorError::ZeroSectors);
        }
        let cum = cumulative_arc_lengths(track)?;
        let lap_length_m = *cum.last().ok_or(SectorError::ZeroSectors)?;
        let mut boundaries_m = Vec::with_capacity(sectors);
        for i in 1..sectors {
            let b = lap_length_m * (i as f64) / (sectors as f64);
            if !b.is_finite() {
                return Err(SectorError::NonFinite);
            }
            boundaries_m.push(b);
        }
        boundaries_m.push(lap_length_m);
        Ok(Self {
            boundaries_m,
            lap_length_m,
        })
    }

    /// Build sector boundaries from the arc distances of `track.checkpoints`, closing with
    /// `lap_length_m` at the start/finish line.
    pub fn from_checkpoints(track: &Track) -> Result<Self, SectorError> {
        if track.checkpoints.is_empty() {
            return Err(SectorError::ZeroSectors);
        }
        let cum = cumulative_arc_lengths(track)?;
        let n = track.points.len();
        let lap_length_m = cum[n];

        let mut boundaries_m = Vec::with_capacity(track.checkpoints.len() + 1);
        let mut prev_offset = 0usize;
        let mut prev_arc = 0.0;
        for &cp in &track.checkpoints {
            if cp >= n {
                return Err(SectorError::OutOfOrder);
            }
            let offset = (cp + n - track.start) % n;
            if offset <= prev_offset {
                return Err(SectorError::OutOfOrder);
            }
            let arc = cum[offset];
            if !arc.is_finite() {
                return Err(SectorError::NonFinite);
            }
            if arc <= prev_arc {
                return Err(SectorError::OutOfOrder);
            }
            boundaries_m.push(arc);
            prev_offset = offset;
            prev_arc = arc;
        }
        if lap_length_m <= prev_arc {
            return Err(SectorError::OutOfOrder);
        }
        boundaries_m.push(lap_length_m);
        Ok(Self {
            boundaries_m,
            lap_length_m,
        })
    }

    /// Number of sectors in this map.
    pub fn sector_count(&self) -> usize {
        self.boundaries_m.len()
    }

    /// Length of sector `index` in metres, or `None` if `index` is out of range.
    pub fn sector_length(&self, index: usize) -> Option<f64> {
        let end = *self.boundaries_m.get(index)?;
        let start = if index == 0 {
            0.0
        } else {
            self.boundaries_m[index - 1]
        };
        Some(end - start)
    }
}

/// Project a ground-plane position `(x, z)` onto the nearest segment of `track`'s centreline
/// and return its arc distance in metres from `track.start` in `[0.0, lap_length_m)`.
pub fn arc_position(track: &Track, pos: [f64; 2]) -> Result<f64, SectorError> {
    if !pos[0].is_finite() || !pos[1].is_finite() {
        return Err(SectorError::NonFinite);
    }
    let cum = cumulative_arc_lengths(track)?;
    let n = track.points.len();

    let mut best_dist = f64::INFINITY;
    let mut best_arc = 0.0;
    for k in 0..n {
        let a = track.points[(track.start + k) % n];
        let b = track.points[(track.start + k + 1) % n];
        let ab = [b[0] - a[0], b[1] - a[1]];
        let ab_len_sq = ab[0] * ab[0] + ab[1] * ab[1];
        if ab_len_sq == 0.0 {
            continue;
        }
        let seg_len = cum[k + 1] - cum[k];
        let f = if ab_len_sq.is_finite() {
            ((pos[0] - a[0]) * ab[0] + (pos[1] - a[1]) * ab[1]) / ab_len_sq
        } else {
            let ux = ab[0] / seg_len;
            let uz = ab[1] / seg_len;
            ((pos[0] - a[0]) * ux + (pos[1] - a[1]) * uz) / seg_len
        };
        if !f.is_finite() {
            return Err(SectorError::NonFinite);
        }
        let f = f.clamp(0.0, 1.0);
        let q = [a[0] + ab[0] * f, a[1] + ab[1] * f];
        let dist = (pos[0] - q[0]).hypot(pos[1] - q[1]);
        if !dist.is_finite() {
            return Err(SectorError::NonFinite);
        }
        if dist < best_dist {
            best_dist = dist;
            best_arc = cum[k] + f * seg_len;
        }
    }
    if !best_dist.is_finite() || !best_arc.is_finite() {
        return Err(SectorError::NonFinite);
    }
    Ok(best_arc)
}

/// Tracks progress through a [`SectorMap`] and emits completed sector split times in milliseconds.
#[derive(Clone, Debug)]
pub struct SectorTimer {
    map: SectorMap,
    next_sector: usize,
    sector_start_ms: u64,
    last_t_ms: Option<u64>,
    last_arc_m: Option<f64>,
    splits: Vec<u64>,
}

impl SectorTimer {
    /// Create a new timer for `map`.
    pub fn new(map: SectorMap) -> Self {
        let cap = map.boundaries_m.len();
        Self {
            map,
            next_sector: 0,
            sector_start_ms: 0,
            last_t_ms: None,
            last_arc_m: None,
            splits: Vec::with_capacity(cap),
        }
    }

    /// Advance the timer with the car's arc position (m) and elapsed time (ms).
    ///
    /// Returns `Ok(Some((sector_index, split_ms)))` when a sector boundary is crossed, or
    /// `Ok(None)` otherwise. On the final sector, both reaching `lap_length_m` and wrapping
    /// past the start/finish line (from the second half of the lap into the first half) complete
    /// the sector.
    pub fn update(&mut self, arc_m: f64, t_ms: u64) -> Result<Option<(usize, u64)>, SectorError> {
        if !arc_m.is_finite() {
            return Err(SectorError::NonFinite);
        }
        if arc_m < 0.0 {
            return Err(SectorError::OutOfOrder);
        }
        if let Some(prev_t) = self.last_t_ms
            && t_ms < prev_t
        {
            return Err(SectorError::OutOfOrder);
        }
        if self.last_t_ms.is_none() && arc_m == 0.0 {
            self.sector_start_ms = t_ms;
        }
        let prev_arc = self.last_arc_m;
        self.last_t_ms = Some(t_ms);
        self.last_arc_m = Some(arc_m);

        let total_sectors = self.map.boundaries_m.len();
        if self.next_sector >= total_sectors {
            return Ok(None);
        }

        let boundary = self.map.boundaries_m[self.next_sector];
        let is_final = self.next_sector + 1 == total_sectors;
        let wrapped = is_final
            && prev_arc.is_some_and(|p| {
                let half = self.map.lap_length_m * 0.5;
                p > half && arc_m < half
            });

        if arc_m >= boundary || wrapped {
            let idx = self.next_sector;
            let split_ms = t_ms - self.sector_start_ms;
            self.sector_start_ms = t_ms;
            self.next_sector += 1;
            self.splits.push(split_ms);
            return Ok(Some((idx, split_ms)));
        }

        Ok(None)
    }

    /// Completed sector split times in milliseconds, in order.
    pub fn splits(&self) -> &[u64] {
        &self.splits
    }
}

/// Recorded reference lap mapping arc distance (m) to elapsed time (ms) for live delta queries.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ghost {
    samples: Vec<(f64, u64)>,
}

impl Ghost {
    /// Create an empty ghost recording.
    pub fn new() -> Self {
        Self {
            samples: Vec::new(),
        }
    }

    /// Append a sample `(arc_m, t_ms)`. Both `arc_m` and `t_ms` must be non-decreasing.
    pub fn record(&mut self, arc_m: f64, t_ms: u64) -> Result<(), SectorError> {
        if !arc_m.is_finite() {
            return Err(SectorError::NonFinite);
        }
        if let Some(&(prev_arc, prev_t)) = self.samples.last()
            && (arc_m < prev_arc || t_ms < prev_t)
        {
            return Err(SectorError::OutOfOrder);
        }
        self.samples.push((arc_m, t_ms));
        Ok(())
    }

    /// Recorded `(arc_m, t_ms)` samples in order.
    pub fn samples(&self) -> &[(f64, u64)] {
        &self.samples
    }

    /// Time delta in milliseconds relative to the ghost at `arc_m`, using linear interpolation
    /// between adjacent samples (clamped to the first/last sample outside the recorded range).
    ///
    /// Returns `0` for an identical run, positive when slower (`t_ms > ghost_t`), and negative
    /// when faster (`t_ms < ghost_t`).
    pub fn delta_ms(&self, arc_m: f64, t_ms: u64) -> Result<i64, SectorError> {
        if !arc_m.is_finite() {
            return Err(SectorError::NonFinite);
        }
        let Some(&(first_arc, first_t)) = self.samples.first() else {
            return Err(SectorError::EmptyGhost);
        };
        let &(last_arc, last_t) = self.samples.last().ok_or(SectorError::EmptyGhost)?;

        let ref_t: i128 = if arc_m <= first_arc {
            i128::from(first_t)
        } else if arc_m >= last_arc {
            i128::from(last_t)
        } else {
            let hi = self.samples.partition_point(|&(a, _)| a < arc_m);
            let (a1, t1) = self.samples[hi];
            if a1 == arc_m {
                i128::from(t1)
            } else {
                let (a0, t0) = self.samples[hi - 1];
                let denom = a1 - a0;
                if !denom.is_finite() || denom == 0.0 {
                    return Err(SectorError::NonFinite);
                }
                let frac = (arc_m - a0) / denom;
                let ghost_t = (t0 as f64) + frac * ((t1 - t0) as f64);
                if !ghost_t.is_finite() {
                    return Err(SectorError::NonFinite);
                }
                ghost_t.round() as i128
            }
        };

        let delta = (i128::from(t_ms) - ref_t).clamp(i128::from(i64::MIN), i128::from(i64::MAX));
        Ok(delta as i64)
    }
}
