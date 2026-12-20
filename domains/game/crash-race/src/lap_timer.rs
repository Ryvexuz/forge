//! Deterministic checkpoint-ordered lap and sector timer with best-lap tracking
//! and live sector-boundary delta queries.
//!
//! Checkpoint `0` is the start/finish line. The first crossing of checkpoint `0`
//! arms the timer. Thereafter, checkpoints must be crossed strictly in order
//! `1, 2, ..., checkpoint_count - 1, 0`. Out-of-order, repeated, or premature
//! crossings return [`CrossEvent::Ignored`], preventing shortcuts.
//!
//! All timestamps are monotonic `u64` milliseconds. Non-monotonic timestamps and
//! out-of-range checkpoint indices return an error without mutating state. All
//! arithmetic is checked or saturating, with pure `std` and no unsafe code.

use std::fmt;

/// Configuration parameters for [`LapTimer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LapTimerConfig {
    /// Total number of checkpoints on the track, including start/finish (`0`).
    /// Must be at least `1`.
    pub checkpoint_count: u32,
    /// Minimum duration in milliseconds for a completed lap to be accepted.
    /// Crossings completing a lap shorter than this threshold are rejected as
    /// [`CrossEvent::Ignored`] to guard against start/finish line jitter.
    pub min_lap_ms: u64,
}

/// Event emitted when processing a valid checkpoint crossing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrossEvent {
    /// Crossing was ignored (initial arming, out-of-order, repeated, before arming,
    /// or rejected due to `min_lap_ms`).
    Ignored,
    /// An intermediate checkpoint completed a sector within the current lap.
    SectorComplete {
        /// Zero-based index of the completed sector (`0..checkpoint_count - 1`).
        sector: u32,
        /// Duration of the completed sector in milliseconds.
        split_ms: u64,
    },
    /// The start/finish line (`0`) completed a full valid lap.
    LapComplete {
        /// One-based completed lap number.
        lap: u32,
        /// Total duration of the completed lap in milliseconds.
        lap_ms: u64,
        /// `true` if this lap is strictly faster than all previous valid laps
        /// (or is the first valid lap). Ties go to the earliest lap.
        is_best: bool,
    },
}

/// Immutable record of a single completed valid lap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LapRecord {
    /// One-based completed lap number.
    pub lap: u32,
    /// Total lap duration in milliseconds. Equals the exact sum of `sector_ms`.
    pub total_ms: u64,
    /// Per-sector split durations in milliseconds, in sector order `0..checkpoint_count`.
    pub sector_ms: Vec<u64>,
}

/// Errors returned by [`LapTimer::new`] and [`LapTimer::cross`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LapError {
    /// `checkpoint_count` was `0`.
    ZeroCheckpoints,
    /// `now_ms` was strictly less than the previously observed timestamp.
    TimeWentBackwards { prev: u64, now: u64 },
    /// `checkpoint` was greater than or equal to `checkpoint_count`.
    CheckpointOutOfRange(u32),
}

impl fmt::Display for LapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LapError::ZeroCheckpoints => {
                write!(f, "lap timer: checkpoint_count must be at least 1")
            }
            LapError::TimeWentBackwards { prev, now } => {
                write!(
                    f,
                    "lap timer: time went backwards (prev={prev}ms, now={now}ms)"
                )
            }
            LapError::CheckpointOutOfRange(cp) => {
                write!(f, "lap timer: checkpoint {cp} is out of range")
            }
        }
    }
}

impl std::error::Error for LapError {}

/// Deterministic checkpoint-ordered lap and sector timer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LapTimer {
    config: LapTimerConfig,
    last_time_ms: Option<u64>,
    armed: bool,
    next_checkpoint: u32,
    lap_start_ms: u64,
    sector_start_ms: u64,
    current_sector_ms: Vec<u64>,
    laps: Vec<LapRecord>,
    best_lap_idx: Option<usize>,
    best_sectors: Vec<Option<u64>>,
}

impl LapTimer {
    /// Construct a new disarmed lap timer from `cfg`.
    ///
    /// Returns [`LapError::ZeroCheckpoints`] if `cfg.checkpoint_count == 0`.
    pub fn new(cfg: LapTimerConfig) -> Result<Self, LapError> {
        if cfg.checkpoint_count == 0 {
            return Err(LapError::ZeroCheckpoints);
        }
        let n = cfg.checkpoint_count as usize;
        Ok(Self {
            config: cfg,
            last_time_ms: None,
            armed: false,
            next_checkpoint: 0,
            lap_start_ms: 0,
            sector_start_ms: 0,
            current_sector_ms: Vec::with_capacity(n),
            laps: Vec::new(),
            best_lap_idx: None,
            best_sectors: vec![None; n],
        })
    }

    /// Process a crossing of `checkpoint` at monotonic timestamp `now_ms`.
    ///
    /// Validation errors ([`LapError::CheckpointOutOfRange`] and
    /// [`LapError::TimeWentBackwards`]) never mutate timer state.
    pub fn cross(&mut self, checkpoint: u32, now_ms: u64) -> Result<CrossEvent, LapError> {
        if checkpoint >= self.config.checkpoint_count {
            return Err(LapError::CheckpointOutOfRange(checkpoint));
        }
        if let Some(prev) = self.last_time_ms
            && now_ms < prev
        {
            return Err(LapError::TimeWentBackwards { prev, now: now_ms });
        }

        self.last_time_ms = Some(now_ms);

        if !self.armed {
            if checkpoint != 0 {
                return Ok(CrossEvent::Ignored);
            }
            self.armed = true;
            self.lap_start_ms = now_ms;
            self.sector_start_ms = now_ms;
            self.current_sector_ms.clear();
            self.next_checkpoint = self.advance_checkpoint(0);
            return Ok(CrossEvent::Ignored);
        }

        if checkpoint != self.next_checkpoint {
            return Ok(CrossEvent::Ignored);
        }

        if checkpoint != 0 {
            let split_ms = now_ms.saturating_sub(self.sector_start_ms);
            let sector = checkpoint - 1;
            self.current_sector_ms.push(split_ms);
            self.sector_start_ms = now_ms;
            self.next_checkpoint = self.advance_checkpoint(checkpoint);
            return Ok(CrossEvent::SectorComplete { sector, split_ms });
        }

        let lap_ms = now_ms.saturating_sub(self.lap_start_ms);
        if lap_ms < self.config.min_lap_ms {
            return Ok(CrossEvent::Ignored);
        }

        let final_split_ms = now_ms.saturating_sub(self.sector_start_ms);
        let mut sector_ms = Vec::with_capacity(self.config.checkpoint_count as usize);
        sector_ms.append(&mut self.current_sector_ms);
        sector_ms.push(final_split_ms);

        let lap = u32::try_from(self.laps.len())
            .unwrap_or(u32::MAX)
            .saturating_add(1);

        let is_best = match self.best_lap_idx {
            None => true,
            Some(best_idx) => lap_ms < self.laps[best_idx].total_ms,
        };
        if is_best {
            self.best_lap_idx = Some(self.laps.len());
        }

        for (best, &split) in self.best_sectors.iter_mut().zip(sector_ms.iter()) {
            match best {
                Some(prev) if split >= *prev => {}
                _ => *best = Some(split),
            }
        }

        self.laps.push(LapRecord {
            lap,
            total_ms: lap_ms,
            sector_ms,
        });

        self.lap_start_ms = now_ms;
        self.sector_start_ms = now_ms;
        self.next_checkpoint = self.advance_checkpoint(0);

        Ok(CrossEvent::LapComplete {
            lap,
            lap_ms,
            is_best,
        })
    }

    /// All completed valid laps in chronological order.
    pub fn laps(&self) -> &[LapRecord] {
        &self.laps
    }

    /// The fastest completed valid lap, or `None` if no lap has completed yet.
    /// Ties are broken in favor of the earliest lap.
    pub fn best_lap(&self) -> Option<&LapRecord> {
        self.best_lap_idx.map(|idx| &self.laps[idx])
    }

    /// Best recorded split duration for each sector across all valid laps.
    /// Entries are `None` until at least one valid lap has completed.
    pub fn best_sectors(&self) -> Vec<Option<u64>> {
        self.best_sectors.clone()
    }

    /// Sum of the best recorded split durations across all sectors, or `None`
    /// if any sector lacks a recorded split.
    ///
    /// When `Some(t)`, `t <= best_lap().total_ms`.
    pub fn theoretical_best(&self) -> Option<u64> {
        let mut total = 0u64;
        for sector in &self.best_sectors {
            total = total.checked_add((*sector)?)?;
        }
        Some(total)
    }

    /// Live time delta in milliseconds at the boundary of `checkpoint` compared
    /// against the current best lap.
    ///
    /// Positive values mean behind (slower than) the best lap; negative values
    /// mean ahead (faster than) the best lap.
    ///
    /// For checkpoint `k` in `1..checkpoint_count`, compares elapsed lap time
    /// against the cumulative time of sectors `0..k` in the best lap. For
    /// checkpoint `0`, compares against the full best lap total.
    ///
    /// Returns `None` if the timer is not armed, no best lap exists, `checkpoint`
    /// is out of range, or `now_ms < lap_start_ms`.
    pub fn live_delta_ms(&self, checkpoint: u32, now_ms: u64) -> Option<i64> {
        if !self.armed || checkpoint >= self.config.checkpoint_count {
            return None;
        }
        let best = self.best_lap()?;
        let current_elapsed = now_ms.checked_sub(self.lap_start_ms)?;

        let boundary_sectors = if checkpoint == 0 {
            self.config.checkpoint_count as usize
        } else {
            checkpoint as usize
        };
        if boundary_sectors > best.sector_ms.len() {
            return None;
        }

        let mut best_elapsed = 0u64;
        for &split in &best.sector_ms[..boundary_sectors] {
            best_elapsed = best_elapsed.checked_add(split)?;
        }

        Some(saturating_diff_i64(current_elapsed, best_elapsed))
    }

    fn advance_checkpoint(&self, current: u32) -> u32 {
        if self.config.checkpoint_count.saturating_sub(current) <= 1 {
            0
        } else {
            current.saturating_add(1)
        }
    }
}

/// Compute `current - reference` as an `i64`, saturating to `i64::MIN..=i64::MAX`.
fn saturating_diff_i64(current: u64, reference: u64) -> i64 {
    if current >= reference {
        let diff = current - reference;
        i64::try_from(diff).unwrap_or(i64::MAX)
    } else {
        let diff = reference - current;
        i64::try_from(diff).map(|v| -v).unwrap_or(i64::MIN)
    }
}
