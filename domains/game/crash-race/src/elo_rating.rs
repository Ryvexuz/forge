//! Multiplayer Elo rating system computed from race finishing orders.
//!
//! Each race is decomposed into all ordered pairs `(i, j)` of distinct participants:
//! - Expected score: `E_ij = 1 / (1 + 10^((R_j - R_i) / scale))`
//! - Actual score `S_ij`: `1.0` if `i` beat `j`, `0.5` on a tie (two DNFs), `0.0` if `i` lost to `j`.
//! - Rating delta: `Delta_i = (K_i / (N - 1)) * sum_{j != i} (S_ij - E_ij)`.
//!
//! All updates within a race are evaluated simultaneously from pre-race ratings,
//! using deterministic `BTreeMap` ordering with zero physics dependencies and no unsafe code.

use std::collections::BTreeMap;
use std::collections::btree_map;
use std::fmt;

/// Rating system configuration parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RatingConfig {
    /// Standard K-factor applied once a driver has completed `provisional_races` races.
    pub k_factor: f64,
    /// Logistic scale denominator (classic Elo uses `400.0`).
    pub scale: f64,
    /// Initial rating assigned to drivers not yet recorded in the table.
    pub initial: f64,
    /// Number of initial races during which a driver uses `provisional_k`.
    pub provisional_races: u32,
    /// K-factor applied while a driver's completed race count is below `provisional_races`.
    pub provisional_k: f64,
}

impl Default for RatingConfig {
    fn default() -> Self {
        Self {
            k_factor: 32.0,
            scale: 400.0,
            initial: 1500.0,
            provisional_races: 5,
            provisional_k: 64.0,
        }
    }
}

impl RatingConfig {
    /// Validate that `k_factor`, `provisional_k`, and `scale` are finite and strictly positive,
    /// and that `initial` is finite.
    pub fn validate(&self) -> Result<(), RatingError> {
        if !self.k_factor.is_finite() || self.k_factor <= 0.0 {
            return Err(RatingError::InvalidKFactor);
        }
        if !self.provisional_k.is_finite() || self.provisional_k <= 0.0 {
            return Err(RatingError::InvalidProvisionalK);
        }
        if !self.scale.is_finite() || self.scale <= 0.0 {
            return Err(RatingError::InvalidScale);
        }
        if !self.initial.is_finite() {
            return Err(RatingError::InvalidInitialRating);
        }
        Ok(())
    }

    /// Effective K-factor for a driver with `races` completed races prior to the current race.
    #[inline]
    pub fn effective_k(&self, races: u32) -> f64 {
        if races < self.provisional_races {
            self.provisional_k
        } else {
            self.k_factor
        }
    }
}

/// Stored rating state for a single driver.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DriverRating {
    /// Current Elo rating.
    pub rating: f64,
    /// Total rated races completed by this driver.
    pub races: u32,
}

/// Classification outcome of a single race.
///
/// `order` lists finishing driver IDs from 1st place to last finisher.
/// `dnf` lists drivers who did not finish; DNFs tie among themselves (`S = 0.5`)
/// and lose to every finisher (`S = 0.0`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RaceResult {
    pub order: Vec<u32>,
    pub dnf: Vec<u32>,
}

impl RaceResult {
    /// Create a race result from finishing order and DNF driver IDs.
    pub fn new(order: Vec<u32>, dnf: Vec<u32>) -> Self {
        Self { order, dnf }
    }

    /// Create a race result where every participant finished.
    pub fn from_order(order: Vec<u32>) -> Self {
        Self {
            order,
            dnf: Vec::new(),
        }
    }

    /// Total number of listed participants (`order.len() + dnf.len()`).
    pub fn participant_count(&self) -> usize {
        self.order.len() + self.dnf.len()
    }
}

/// Errors returned by rating configuration, validation, and race updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RatingError {
    /// `k_factor` is not finite or is `<= 0.0`.
    InvalidKFactor,
    /// `provisional_k` is not finite or is `<= 0.0`.
    InvalidProvisionalK,
    /// `scale` is not finite or is `<= 0.0`.
    InvalidScale,
    /// `initial` rating is not finite (`NaN` or infinite).
    InvalidInitialRating,
    /// A driver rating or computed delta is not finite.
    NonFiniteRating,
    /// A race has fewer than 2 participants across `order` and `dnf`.
    TooFewParticipants,
    /// The given driver ID appears more than once across `order` and `dnf`.
    DuplicateDriver(u32),
}

impl fmt::Display for RatingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RatingError::InvalidKFactor => {
                write!(f, "elo_rating: k_factor must be finite and positive")
            }
            RatingError::InvalidProvisionalK => {
                write!(f, "elo_rating: provisional_k must be finite and positive")
            }
            RatingError::InvalidScale => {
                write!(f, "elo_rating: scale must be finite and positive")
            }
            RatingError::InvalidInitialRating => {
                write!(f, "elo_rating: initial rating must be finite")
            }
            RatingError::NonFiniteRating => {
                write!(f, "elo_rating: rating or delta is not finite")
            }
            RatingError::TooFewParticipants => {
                write!(f, "elo_rating: race requires at least 2 participants")
            }
            RatingError::DuplicateDriver(id) => {
                write!(f, "elo_rating: duplicate driver id {id} in race result")
            }
        }
    }
}

impl std::error::Error for RatingError {}

/// Canonicalize `-0.0` to `+0.0` so zero ratings and deltas have a single representation.
#[inline]
fn normalize_zero(x: f64) -> f64 {
    if x == 0.0 { 0.0 } else { x }
}

/// Logistic expected score for `rating_a` against `rating_b` given validated finite inputs
/// and `scale > 0.0`.
#[inline]
fn expected_score_unchecked(rating_a: f64, rating_b: f64, scale: f64) -> f64 {
    let exponent = (rating_b - rating_a) / scale;
    // 10^309 overflows f64 to +inf (so 1/(1+inf) = 0.0); 10^-309 underflows to 0.0 (so 1/(1+0) = 1.0).
    // Clamping avoids libm edge-case divergence across platforms without losing f64 precision.
    if exponent >= 309.0 {
        0.0
    } else if exponent <= -309.0 {
        1.0
    } else {
        1.0 / (1.0 + 10.0_f64.powf(exponent))
    }
}

/// Compute the pairwise Elo expected score for driver A against driver B:
/// `E = 1 / (1 + 10^((rating_b - rating_a) / scale))`.
pub fn expected_score(rating_a: f64, rating_b: f64, scale: f64) -> Result<f64, RatingError> {
    if !rating_a.is_finite() || !rating_b.is_finite() {
        return Err(RatingError::NonFiniteRating);
    }
    if !scale.is_finite() || scale <= 0.0 {
        return Err(RatingError::InvalidScale);
    }
    Ok(expected_score_unchecked(rating_a, rating_b, scale))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FinishRank {
    /// 0-based finish index in `RaceResult::order`.
    Finished(usize),
    /// Did not finish.
    Dnf,
}

#[inline]
fn pairwise_actual_score(a: FinishRank, b: FinishRank) -> f64 {
    match (a, b) {
        (FinishRank::Finished(ra), FinishRank::Finished(rb)) => {
            if ra < rb {
                1.0
            } else {
                0.0
            }
        }
        (FinishRank::Finished(_), FinishRank::Dnf) => 1.0,
        (FinishRank::Dnf, FinishRank::Finished(_)) => 0.0,
        (FinishRank::Dnf, FinishRank::Dnf) => 0.5,
    }
}

#[derive(Clone, Copy, Debug)]
struct ParticipantSnapshot {
    rank: FinishRank,
    pre_rating: f64,
    pre_races: u32,
    k: f64,
}

struct ComputedUpdates {
    deltas: BTreeMap<u32, f64>,
    next_entries: BTreeMap<u32, DriverRating>,
}

/// Deterministic table of multiplayer Elo driver ratings keyed by `driver_id`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RatingTable {
    config: RatingConfig,
    drivers: BTreeMap<u32, DriverRating>,
}

impl RatingTable {
    /// Create a new empty rating table after validating `config`.
    pub fn new(config: RatingConfig) -> Result<Self, RatingError> {
        config.validate()?;
        let normalized_config = RatingConfig {
            initial: normalize_zero(config.initial),
            ..config
        };
        Ok(Self {
            config: normalized_config,
            drivers: BTreeMap::new(),
        })
    }

    /// Return the active rating configuration.
    pub fn config(&self) -> &RatingConfig {
        &self.config
    }

    /// Borrow the underlying deterministic `BTreeMap` of driver ratings.
    pub fn drivers(&self) -> &BTreeMap<u32, DriverRating> {
        &self.drivers
    }

    /// Look up a driver's stored rating entry, if they have raced or been seeded.
    pub fn get(&self, driver_id: u32) -> Option<&DriverRating> {
        self.drivers.get(&driver_id)
    }

    /// Return a driver's current rating, or `config.initial` if not yet in the table.
    pub fn rating_of(&self, driver_id: u32) -> f64 {
        self.drivers
            .get(&driver_id)
            .map_or(self.config.initial, |entry| entry.rating)
    }

    /// Return a driver's completed race count, or `0` if not yet in the table.
    pub fn races_of(&self, driver_id: u32) -> u32 {
        self.drivers.get(&driver_id).map_or(0, |entry| entry.races)
    }

    /// Return `true` if the driver will use `provisional_k` in their next race.
    pub fn is_provisional(&self, driver_id: u32) -> bool {
        self.races_of(driver_id) < self.config.provisional_races
    }

    /// Return the effective K-factor that will be used for `driver_id` in their next race.
    pub fn effective_k(&self, driver_id: u32) -> f64 {
        self.config.effective_k(self.races_of(driver_id))
    }

    /// Insert or overwrite a driver's rating entry after validating that `entry.rating` is finite.
    pub fn set(&mut self, driver_id: u32, entry: DriverRating) -> Result<(), RatingError> {
        if !entry.rating.is_finite() {
            return Err(RatingError::NonFiniteRating);
        }
        self.drivers.insert(
            driver_id,
            DriverRating {
                rating: normalize_zero(entry.rating),
                races: entry.races,
            },
        );
        Ok(())
    }

    /// Number of drivers currently stored in the table.
    pub fn len(&self) -> usize {
        self.drivers.len()
    }

    /// Returns `true` if no drivers are stored in the table.
    pub fn is_empty(&self) -> bool {
        self.drivers.is_empty()
    }

    /// Deterministic iterator over `(driver_id, &DriverRating)` in ascending `driver_id` order.
    pub fn iter(&self) -> btree_map::Iter<'_, u32, DriverRating> {
        self.drivers.iter()
    }

    /// Return all stored drivers sorted by rating descending, breaking ties by `driver_id` ascending.
    pub fn leaderboard(&self) -> Vec<(u32, DriverRating)> {
        let mut rows: Vec<(u32, DriverRating)> = self
            .drivers
            .iter()
            .map(|(&id, &entry)| (id, entry))
            .collect();
        rows.sort_by(|a, b| {
            b.1.rating
                .total_cmp(&a.1.rating)
                .then_with(|| a.0.cmp(&b.0))
        });
        rows
    }

    /// Expected pairwise score of `driver_a` against `driver_b` using current (or initial) ratings.
    pub fn expected_score(&self, driver_a: u32, driver_b: u32) -> f64 {
        expected_score_unchecked(
            self.rating_of(driver_a),
            self.rating_of(driver_b),
            self.config.scale,
        )
    }

    /// Snapshot and validate all race participants in canonical `driver_id` order.
    fn snapshot_race(
        &self,
        result: &RaceResult,
    ) -> Result<BTreeMap<u32, ParticipantSnapshot>, RatingError> {
        self.config.validate()?;

        let mut participants = BTreeMap::new();

        for (pos, &driver_id) in result.order.iter().enumerate() {
            let snap = self.snapshot_driver(driver_id, FinishRank::Finished(pos))?;
            if participants.insert(driver_id, snap).is_some() {
                return Err(RatingError::DuplicateDriver(driver_id));
            }
        }

        for &driver_id in &result.dnf {
            let snap = self.snapshot_driver(driver_id, FinishRank::Dnf)?;
            if participants.insert(driver_id, snap).is_some() {
                return Err(RatingError::DuplicateDriver(driver_id));
            }
        }

        if participants.len() < 2 {
            return Err(RatingError::TooFewParticipants);
        }

        Ok(participants)
    }

    fn snapshot_driver(
        &self,
        driver_id: u32,
        rank: FinishRank,
    ) -> Result<ParticipantSnapshot, RatingError> {
        let (pre_rating, pre_races) = match self.drivers.get(&driver_id) {
            Some(entry) => (entry.rating, entry.races),
            None => (self.config.initial, 0),
        };
        if !pre_rating.is_finite() {
            return Err(RatingError::NonFiniteRating);
        }
        Ok(ParticipantSnapshot {
            rank,
            pre_rating,
            pre_races,
            k: self.config.effective_k(pre_races),
        })
    }

    /// Compute `(deltas, next_ratings)` atomically from a validated participant snapshot.
    fn compute_updates(
        &self,
        participants: &BTreeMap<u32, ParticipantSnapshot>,
    ) -> Result<ComputedUpdates, RatingError> {
        let denom = (participants.len() - 1) as f64;
        let mut deltas = BTreeMap::new();
        let mut next_entries = BTreeMap::new();

        // Iterating both outer and inner loops over the BTreeMap ensures summation order
        // depends only on driver IDs, never on DNF listing order or hash seeds.
        for (&id_i, snap_i) in participants {
            let mut score_diff_sum = 0.0_f64;
            for (&id_j, snap_j) in participants {
                if id_i == id_j {
                    continue;
                }
                let actual = pairwise_actual_score(snap_i.rank, snap_j.rank);
                let expected = expected_score_unchecked(
                    snap_i.pre_rating,
                    snap_j.pre_rating,
                    self.config.scale,
                );
                score_diff_sum += actual - expected;
            }

            let delta = normalize_zero((snap_i.k / denom) * score_diff_sum);
            let new_rating = normalize_zero(snap_i.pre_rating + delta);
            if !delta.is_finite() || !new_rating.is_finite() {
                return Err(RatingError::NonFiniteRating);
            }

            deltas.insert(id_i, delta);
            next_entries.insert(
                id_i,
                DriverRating {
                    rating: new_rating,
                    races: snap_i.pre_races.saturating_add(1),
                },
            );
        }

        Ok(ComputedUpdates {
            deltas,
            next_entries,
        })
    }

    /// Compute the rating deltas that `result` would produce without mutating the table.
    pub fn preview_race(&self, result: &RaceResult) -> Result<BTreeMap<u32, f64>, RatingError> {
        let participants = self.snapshot_race(result)?;
        let updates = self.compute_updates(&participants)?;
        Ok(updates.deltas)
    }

    /// Apply a race result simultaneously to all participants and return each participant's
    /// rating delta keyed by `driver_id`.
    ///
    /// On error, the table is left completely unmodified.
    pub fn record_race(&mut self, result: &RaceResult) -> Result<BTreeMap<u32, f64>, RatingError> {
        let participants = self.snapshot_race(result)?;
        let updates = self.compute_updates(&participants)?;

        for (driver_id, entry) in updates.next_entries {
            self.drivers.insert(driver_id, entry);
        }

        Ok(updates.deltas)
    }
}

impl<'a> IntoIterator for &'a RatingTable {
    type Item = (&'a u32, &'a DriverRating);
    type IntoIter = btree_map::Iter<'a, u32, DriverRating>;

    fn into_iter(self) -> Self::IntoIter {
        self.drivers.iter()
    }
}
