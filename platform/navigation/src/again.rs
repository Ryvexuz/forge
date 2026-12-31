//! What is remembered of how a tile was built, so that the next change to it costs less.
//!
//! Where play changes the ground it mostly does so again: rubble comes to rest, a door closes, a
//! crate is pushed on. Then only the triangles that are new are cut into columns, and only
//! columns near them look for places to stand and for what is in the way. All that depends on
//! nothing further away, so the tile is the same to the last bit as one built from nothing.

use std::sync::Arc;

use crate::build::{Grid, Triangle};
use crate::field::{Cut, Earlier, Field, Spot};
use crate::room::Room;
use crate::types::Volume;

/// How many columns beside a changed one can tell the difference: a place looks at the column
/// next to it, and that at the ground that goes on from there.
const REACH: usize = 2;

/// The triangles of one source over a tile: a hash of them, and how many there are.
#[derive(Clone, Copy)]
pub(crate) struct Part {
    pub hash: u64,
    pub count: usize,
}

/// A tile as it was built last, up to where every place hands on what is closest to it.
pub(crate) struct Workings {
    parts: Vec<(u64, Arc<Cut>)>,
    start: Vec<u32>,
    spots: Vec<Spot>,
    /// Volumes that block the way.
    blocked: Vec<Volume>,
    /// What each place found beside it.
    beside: Room,
}

/// Which columns are changed, or lie so close to one that they have to look again.
fn widened(changed: &[bool], width: usize) -> Vec<bool> {
    let mut wide = vec![false; changed.len()];
    for (at, _) in changed.iter().enumerate().filter(|(_, changed)| **changed) {
        let (x, z) = (at % width, at / width);
        let last = (x + REACH).min(width - 1);
        for row in z.saturating_sub(REACH)..=(z + REACH).min(width - 1) {
            wide[row * width + x.saturating_sub(REACH)..=row * width + last].fill(true);
        }
    }
    wide
}

/// The columns over a tile and what is closest to each place there. `parts` are the sources that
/// `triangles` come from, one after the other.
pub(crate) fn lay(
    low: [f32; 2],
    width: usize,
    grid: &Grid,
    triangles: &[Triangle],
    parts: &[Part],
    volumes: &[&Volume],
    before: Option<&Workings>,
) -> (Field, Room, Workings) {
    let mut changed = vec![false; width * width];
    // Those that stayed do so in the same order.
    let mut left = before.map_or(&[][..], |before| &before.parts);
    let mut first = 0;
    let mut cuts = Vec::with_capacity(parts.len());
    for part in parts {
        let own = &triangles[first..first + part.count];
        first += part.count;
        let same = left.iter().position(|(hash, _)| *hash == part.hash);
        let cut = if let Some(at) = same {
            left[..at]
                .iter()
                .for_each(|(_, cut)| cut.touch(&mut changed));
            let cut = left[at].1.clone();
            left = &left[at + 1..];
            cut
        } else {
            let mut cut = Cut::new(low, width, grid, own);
            cut.touch(&mut changed);
            // It is kept for the next time.
            cut.shrink();
            Arc::new(cut)
        };
        cuts.push((part.hash, cut));
    }
    left.iter().for_each(|(_, cut)| cut.touch(&mut changed));

    let all: Vec<&Cut> = cuts.iter().map(|(_, cut)| &**cut).collect();
    let earlier = before.map(|before| Earlier {
        start: &before.start,
        spots: &before.spots,
        changed: &changed,
    });
    let mut field = Field::of(low, width, grid, &all, earlier.as_ref());
    let spots = field.spots.clone();
    field.join(grid, triangles, volumes);

    let blocked = volumes.iter().filter(|volume| volume.area.is_none());
    let blocked: Vec<&Volume> = blocked.copied().collect();
    let wide = widened(&changed, width);
    let known = before.filter(|before| before.blocked.iter().eq(blocked.iter().copied()));
    let known = known.map(|before| {
        let earlier = Earlier {
            start: &before.start,
            spots: &before.spots,
            changed: &wide,
        };
        (earlier, &before.beside)
    });
    let beside = Room::beside(&field, grid, grid.agent_radius, triangles, &blocked, known);
    let mut room = beside.clone();
    room.spread(&field, grid.agent_radius);
    let workings = Workings {
        parts: cuts,
        start: field.start.clone(),
        spots,
        blocked: blocked.into_iter().cloned().collect(),
        beside,
    };
    (field, room, workings)
}
