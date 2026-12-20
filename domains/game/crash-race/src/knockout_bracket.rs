//! Seeded single-elimination tournament bracket with byes.
//!
//! Pure deterministic logic with zero physics dependencies, no `HashMap` usage,
//! and no unsafe code.

use std::fmt;

/// Minimum supported number of entrants in a [`Bracket`].
const MIN_ENTRANTS: u32 = 2;

/// Maximum supported number of entrants in a [`Bracket`].
const MAX_ENTRANTS: u32 = 1024;

/// A slot inside a tournament [`Match`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// A resolved entrant identified by 1-based seed (`1..=entrants`).
    Seed(u32),
    /// A bye awarded against a top seed in round 0.
    Bye,
    /// Placeholder waiting for the winner of the referenced match ID.
    WinnerOf(usize),
    /// Unassigned slot.
    Empty,
}

/// A single match in a [`Bracket`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match {
    /// Consecutive 0-based match identifier in round-major order.
    pub id: usize,
    /// 0-based round index (`0` is the opening round).
    pub round: usize,
    /// First participant slot.
    pub a: Slot,
    /// Second participant slot.
    pub b: Slot,
    /// Winning seed once decided (or auto-advanced from a bye).
    pub winner: Option<u32>,
}

/// Errors returned when constructing or updating a [`Bracket`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BracketError {
    /// Fewer than 2 entrants were requested.
    TooFewEntrants,
    /// More than 1024 entrants were requested.
    TooManyEntrants,
    /// No match exists with the supplied ID.
    UnknownMatch,
    /// At least one slot in the match is not yet resolved to a [`Slot::Seed`].
    NotReady,
    /// Reported winner seed is not one of the match's two participants.
    InvalidWinner,
    /// Match already has a recorded winner (including auto-advanced byes).
    AlreadyDecided,
}

impl fmt::Display for BracketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BracketError::TooFewEntrants => {
                write!(
                    f,
                    "knockout_bracket: entrants must be at least {MIN_ENTRANTS}"
                )
            }
            BracketError::TooManyEntrants => {
                write!(
                    f,
                    "knockout_bracket: entrants must be at most {MAX_ENTRANTS}"
                )
            }
            BracketError::UnknownMatch => {
                write!(f, "knockout_bracket: unknown match id")
            }
            BracketError::NotReady => {
                write!(f, "knockout_bracket: match slots are not both resolved")
            }
            BracketError::InvalidWinner => {
                write!(
                    f,
                    "knockout_bracket: winner is not a participant in the match"
                )
            }
            BracketError::AlreadyDecided => {
                write!(f, "knockout_bracket: match is already decided")
            }
        }
    }
}

impl std::error::Error for BracketError {}

/// A seeded single-elimination tournament bracket padded to a power of two with byes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bracket {
    /// Bracket capacity (smallest power of two `>= entrants`).
    pub size: usize,
    /// Matches grouped by round index (`rounds[0]` is the opening round).
    pub rounds: Vec<Vec<Match>>,
}

/// Computes the standard single-elimination bracket seed order for a power-of-two `size`.
///
/// For `size == 8`, this returns `[1, 8, 4, 5, 2, 7, 3, 6]`.
///
/// Properties for any power-of-two `size >= 2`:
/// - Contains a permutation of `1..=size`.
/// - Each adjacent opening-round pair `(order[2*i], order[2*i + 1])` sums to `size + 1`.
/// - Seeds `1` and `2` lie in opposite halves (can only meet in the final).
/// - For `size >= 4`, seeds `1..=4` lie in distinct quarters.
///
/// Returns an empty `Vec` if `size` is zero, not a power of two, or exceeds `u32::MAX`.
pub fn seed_order(size: usize) -> Vec<u32> {
    if size == 0 || !size.is_power_of_two() || u32::try_from(size).is_err() {
        return Vec::new();
    }

    let mut order = Vec::with_capacity(size);
    order.push(1);

    while order.len() < size {
        let next_len = order.len() * 2;
        let pair_sum = next_len as u32 + 1;
        let mut next = Vec::with_capacity(next_len);
        for &seed in &order {
            next.push(seed);
            next.push(pair_sum - seed);
        }
        order = next;
    }

    order
}

impl Bracket {
    /// Builds a seeded single-elimination bracket for `entrants` players (`2..=1024`).
    ///
    /// Pads the bracket size up to the next power of two, awarding byes strictly to the
    /// top seeds (`1..=(size - entrants)`). Byes are auto-advanced into the next round.
    pub fn new(entrants: u32) -> Result<Self, BracketError> {
        if entrants < MIN_ENTRANTS {
            return Err(BracketError::TooFewEntrants);
        }
        if entrants > MAX_ENTRANTS {
            return Err(BracketError::TooManyEntrants);
        }

        let size = (entrants as usize).next_power_of_two();
        let num_rounds = size.trailing_zeros() as usize;
        let order = seed_order(size);

        let mut rounds = Vec::with_capacity(num_rounds);
        let mut next_id = 0usize;

        // Round 0: seeded pairings with byes replacing seeds > entrants.
        let round0_len = size / 2;
        let mut round0 = Vec::with_capacity(round0_len);
        for i in 0..round0_len {
            let sa = order[2 * i];
            let sb = order[2 * i + 1];
            let a = if sa <= entrants {
                Slot::Seed(sa)
            } else {
                Slot::Bye
            };
            let b = if sb <= entrants {
                Slot::Seed(sb)
            } else {
                Slot::Bye
            };
            round0.push(Match {
                id: next_id,
                round: 0,
                a,
                b,
                winner: None,
            });
            next_id += 1;
        }
        rounds.push(round0);

        // Subsequent rounds reference winners from consecutive pairs in the prior round.
        for r in 1..num_rounds {
            let prev_len = rounds[r - 1].len();
            let cur_len = prev_len / 2;
            let mut cur_round = Vec::with_capacity(cur_len);
            for i in 0..cur_len {
                let left_id = rounds[r - 1][2 * i].id;
                let right_id = rounds[r - 1][2 * i + 1].id;
                cur_round.push(Match {
                    id: next_id,
                    round: r,
                    a: Slot::WinnerOf(left_id),
                    b: Slot::WinnerOf(right_id),
                    winner: None,
                });
                next_id += 1;
            }
            rounds.push(cur_round);
        }

        let mut bracket = Self { size, rounds };

        // Auto-advance any round-0 bye matches.
        for match_idx in 0..round0_len {
            let m = bracket.rounds[0][match_idx];
            let auto_winner = match (m.a, m.b) {
                (Slot::Seed(s), Slot::Bye) | (Slot::Bye, Slot::Seed(s)) => Some(s),
                _ => None,
            };
            if let Some(winner) = auto_winner {
                bracket.rounds[0][match_idx].winner = Some(winner);
                bracket.propagate_winner(0, match_idx, m.id, winner);
            }
        }

        Ok(bracket)
    }

    /// Reports the winner of `match_id` and propagates that seed into the next round.
    pub fn report(&mut self, match_id: usize, winner_seed: u32) -> Result<(), BracketError> {
        let Some((round_idx, match_idx)) = self.find_match(match_id) else {
            return Err(BracketError::UnknownMatch);
        };

        let m = self.rounds[round_idx][match_idx];
        if m.winner.is_some() {
            return Err(BracketError::AlreadyDecided);
        }

        let (Slot::Seed(sa), Slot::Seed(sb)) = (m.a, m.b) else {
            return Err(BracketError::NotReady);
        };

        if winner_seed != sa && winner_seed != sb {
            return Err(BracketError::InvalidWinner);
        }

        self.rounds[round_idx][match_idx].winner = Some(winner_seed);
        self.propagate_winner(round_idx, match_idx, match_id, winner_seed);
        Ok(())
    }

    /// Returns ascending IDs of all undecided matches whose two slots are both resolved seeds.
    pub fn ready_matches(&self) -> Vec<usize> {
        let mut ready = Vec::new();
        for round in &self.rounds {
            for m in round {
                if m.winner.is_none() && matches!((m.a, m.b), (Slot::Seed(_), Slot::Seed(_))) {
                    ready.push(m.id);
                }
            }
        }
        ready.sort_unstable();
        ready
    }

    /// Returns the champion seed once the final match has been decided.
    pub fn champion(&self) -> Option<u32> {
        self.rounds
            .last()
            .and_then(|final_round| final_round.first())
            .and_then(|final_match| final_match.winner)
    }

    /// Returns the total number of rounds in the bracket.
    pub fn num_rounds(&self) -> usize {
        self.rounds.len()
    }

    fn find_match(&self, match_id: usize) -> Option<(usize, usize)> {
        for (round_idx, round) in self.rounds.iter().enumerate() {
            for (match_idx, m) in round.iter().enumerate() {
                if m.id == match_id {
                    return Some((round_idx, match_idx));
                }
            }
        }
        None
    }

    fn propagate_winner(
        &mut self,
        round_idx: usize,
        match_idx: usize,
        match_id: usize,
        winner: u32,
    ) {
        if let Some(next_round) = self.rounds.get_mut(round_idx + 1)
            && let Some(next_match) = next_round.get_mut(match_idx / 2)
        {
            if next_match.a == Slot::WinnerOf(match_id) {
                next_match.a = Slot::Seed(winner);
            } else if next_match.b == Slot::WinnerOf(match_id) {
                next_match.b = Slot::Seed(winner);
            }
        }
    }
}
