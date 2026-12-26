//! What happens to the other things on a track when some are moved, trimmed or
//! put there: they stay and overlap, are pushed along, or make way.

use std::collections::BTreeSet;

use crate::film::{Chosen, Film, Item, Kind, Timed, list, list_mut};
use crate::ops::{self, Cut as _, SHORTEST, Side, before, groups, sort};
use crate::time::Clock;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Others {
    /// They stay, and clips that overlap go over into each other.
    #[default]
    Stay,
    /// Everything after goes along, so that the gaps stay as they are.
    Push,
    /// What is covered by something else is cut away.
    Replace,
}

impl Others {
    /// Makes room for chosen things that are new on their tracks.
    pub fn settle(
        self,
        film: &mut Film,
        chosen: &Chosen,
        clock: Clock,
        until: impl Fn(&Film, Item) -> Option<f64>,
    ) -> Chosen {
        match self {
            Self::Stay => chosen.clone(),
            Self::Push => make_room(film, chosen, clock, until),
            Self::Replace => replace(film, chosen, until),
        }
    }
}

/// The place of the first chosen thing on each track, and everything after it.
fn after<'a, T>(things: &'a mut [T], places: &[usize]) -> &'a mut [T] {
    let first = places.first().copied().unwrap_or(things.len());
    things.get_mut(first..).unwrap_or_default()
}

/// Moves everything chosen, and what comes after it on the same tracks. Nothing
/// gets to before what does not move, so all stays in its order.
pub fn push(film: &mut Film, chosen: &Chosen, clock: Clock, by: f64) -> Chosen {
    let mut least = f64::NEG_INFINITY;
    for (kind, role, places) in groups(chosen) {
        let Some(&first) = places.first() else {
            continue;
        };
        let room = list!(film, kind, role, list => {
            let before = first.checked_sub(1).and_then(|at| list.get(at));
            let before = before.map_or(0.0, |item| f64::from(item.at()));
            list.get(first).map(|item| before - f64::from(item.at()))
        });
        least = least.max(room.flatten().unwrap_or(least));
    }
    let frame = clock.seconds(1.0);
    for (id, places) in chosen.keys.curves() {
        let keys = film.curve(id).map_or(&[][..], |curve| &curve.0);
        if let Some(key) = places.first().and_then(|&first| keys.get(first)) {
            let before = places[0]
                .checked_sub(1)
                .map(|at| f64::from(keys[at].at) + frame);
            least = least.max(before.unwrap_or(0.0) - f64::from(key.at));
        }
    }
    let by = by.max(least.min(0.0));
    let moved = |at: f32| clock.tidy(f64::from(at) + by);
    for (kind, role, places) in groups(chosen) {
        list_mut!(film, kind, role, list => {
            for item in after(list, &places) {
                *item.at_mut() = moved(item.at());
            }
        });
    }
    for (id, places) in chosen.keys.curves() {
        if let Some(curve) = film.curve_mut(id) {
            for key in after(&mut curve.0, places) {
                key.at = moved(key.at);
            }
        }
    }
    chosen.clone()
}

/// Moves things that are in order by the same time, but none to before `floor`.
fn slide<T: Timed>(things: &mut [T], clock: Clock, by: f64, floor: f64) {
    let Some(first) = things.first() else {
        return;
    };
    let by = by.max((floor - f64::from(first.at())).min(0.0));
    for item in things {
        *item.at_mut() = clock.tidy(f64::from(item.at()) + by);
    }
}

/// Trims every chosen item, and moves what comes after it so that the gaps stay.
/// At its start too: it stays where it is and shows less of its beginning.
pub fn trim(
    film: &mut Film,
    chosen: &Chosen,
    clock: Clock,
    side: Side,
    to: impl Fn(f64) -> f64,
    until: impl Fn(Item) -> Option<f64>,
) -> Chosen {
    let least = clock.seconds(SHORTEST);
    for (kind, role, places) in groups(chosen) {
        if kind == Kind::Cut {
            // A cut has no length of its own.
            if side == Side::Start
                && let Some(start) = film.at(Item {
                    kind,
                    role,
                    at: places[0],
                })
            {
                let start = f64::from(start);
                let cuts = places.iter().map(|&at| Item { kind, role, at });
                let cuts = Chosen {
                    items: cuts.collect(),
                    ..Chosen::default()
                };
                push(film, &cuts, clock, to(start) - start);
            }
            continue;
        }
        let ends: Vec<(usize, f64)> = (places.iter())
            .filter_map(|&at| Some((at, ops::end(film, Item { kind, role, at }, &until)?)))
            .collect();
        list_mut!(film, kind, role, list => {
            for (at, end) in ends.into_iter().rev() {
                let Some(item) = list.get_mut(at) else {
                    continue;
                };
                let start = f64::from(item.at());
                let by = match side {
                    Side::Start => {
                        let to = to(start).min(end - least).max(start - before(item));
                        let by = f64::from(clock.tidy(to)) - start;
                        item.skip(by);
                        -by
                    }
                    Side::End => f64::from(clock.tidy(to(end).max(start + least))) - end,
                };
                item.set_length((end + by - start) as f32);
                slide(&mut list[at + 1..], clock, by, start);
            }
        });
    }
    Chosen {
        items: chosen.items.clone(),
        ..Chosen::default()
    }
}

/// Moves what comes after an item, because its end moved by this much.
pub fn follow(film: &mut Film, item: Item, clock: Clock, by: f64) {
    list_mut!(film, item.kind, item.role, list => {
        if let Some(start) = list.get(item.at).map(|item| f64::from(item.at())) {
            slide(&mut list[item.at + 1..], clock, by, start);
        }
    });
}

/// Takes out chosen items and moves what comes after them to where they were.
/// Keys are only taken out.
pub fn close(film: &mut Film, chosen: &Chosen, clock: Clock, until: impl Fn(Item) -> Option<f64>) {
    for (kind, role, places) in groups(chosen) {
        let count = list!(film, kind, role, list => list.len()).unwrap_or(0);
        let end = |at: usize| ops::end(film, Item { kind, role, at }, &until);
        let ends: Vec<Option<f64>> = (0..count).map(end).collect();
        list_mut!(film, kind, role, list => {
            for &at in places.iter().rev() {
                let Some(item) = list.get(at) else {
                    continue;
                };
                let start = f64::from(item.at());
                let end = ends[at].unwrap_or(start);
                // Only the time that nothing else fills is taken out.
                let filled = ends[..at].iter().flatten().fold(start, |a, b| a.max(*b));
                let next = list.get(at + 1).map_or(end, |next| f64::from(next.at()));
                let free = (end.min(next) - filled).max(0.0);
                list.remove(at);
                slide(&mut list[at..], clock, -free, 0.0);
            }
        });
    }
    let keys = Chosen {
        items: BTreeSet::new(),
        keys: chosen.keys.clone(),
    };
    ops::remove(film, &keys);
}

/// Makes room for chosen items that were put among others: what begins at the
/// same time or later goes to after them.
fn make_room(
    film: &mut Film,
    chosen: &Chosen,
    clock: Clock,
    until: impl Fn(&Film, Item) -> Option<f64>,
) -> Chosen {
    let mut now = Chosen {
        items: BTreeSet::new(),
        keys: chosen.keys.clone(),
    };
    for (kind, role, places) in groups(chosen) {
        let ends = places.iter().map(|&at| Item { kind, role, at });
        let ends = ends.filter_map(|item| ops::end(film, item, |item| until(film, item)));
        let end = ends.fold(0.0, f64::max);
        let sorted = list_mut!(film, kind, role, list => {
            let start = places.first().and_then(|&at| list.get(at)).map(Timed::at);
            let start = start.unwrap_or(0.0);
            let by = (end - f64::from(start)).max(0.0);
            for (at, item) in list.iter_mut().enumerate() {
                if item.at() >= start && places.binary_search(&at).is_err() {
                    *item.at_mut() = clock.tidy(f64::from(item.at()) + by);
                }
            }
            sort(list)
        });
        let sorted = sorted.unwrap_or_default();
        let places = places.iter().filter_map(|&at| sorted.get(at));
        now.items.extend(places.map(|&at| Item { kind, role, at }));
    }
    now
}

/// Cuts away what chosen items cover of others on their tracks.
pub fn replace(
    film: &mut Film,
    chosen: &Chosen,
    until: impl Fn(&Film, Item) -> Option<f64>,
) -> Chosen {
    let mut now = Chosen {
        items: BTreeSet::new(),
        keys: chosen.keys.clone(),
    };
    for (kind, role, places) in groups(chosen) {
        if matches!(kind, Kind::Cut | Kind::Mark | Kind::Note) {
            // They have no length that something could cover.
            now.items
                .extend(places.iter().map(|&at| Item { kind, role, at }));
            continue;
        }
        let count = list!(film, kind, role, list => list.len()).unwrap_or(0);
        let end = |at: usize| ops::end(film, Item { kind, role, at }, |item| until(film, item));
        let ends: Vec<Option<f64>> = (0..count).map(end).collect();
        let picked = list_mut!(film, kind, role, list => {
            let start = |at: usize| list.get(at).map(|item| f64::from(item.at()));
            let covers = places.iter().filter_map(|&at| Some((start(at)?, (*ends.get(at)?)?)));
            let covers: Vec<(f64, f64)> = covers.collect();
            let mut all = Vec::with_capacity(list.len());
            for (at, item) in std::mem::take(list).into_iter().enumerate() {
                let stays = places.binary_search(&at).is_ok();
                let Some(end) = ends[at].filter(|_| !stays) else {
                    all.push((stays, item));
                    continue;
                };
                let whole = (f64::from(item.at()), end);
                let mut parts = vec![whole];
                for &(from, to) in &covers {
                    parts = (parts.into_iter())
                        .flat_map(|(a, b)| [(a, b.min(from)), (a.max(to), b)])
                        .filter(|(a, b)| b - a > 1e-4)
                        .collect();
                }
                for part in parts {
                    let mut rest = item.clone();
                    if part.0 != whole.0 {
                        rest.skip(part.0 - whole.0);
                        *rest.at_mut() = part.0 as f32;
                        rest.cut(Side::Start);
                    }
                    if part.1 != whole.1 {
                        rest.cut(Side::End);
                    }
                    if part != whole {
                        rest.set_length((part.1 - part.0) as f32);
                    }
                    all.push((false, rest));
                }
            }
            all.sort_by(|a, b| a.1.at().total_cmp(&b.1.at()));
            let picked = all.iter().enumerate().filter(|(_, (stays, _))| *stays);
            let picked: Vec<usize> = picked.map(|(at, _)| at).collect();
            list.extend(all.into_iter().map(|(_, item)| item));
            picked
        });
        let picked = picked.unwrap_or_default().into_iter();
        now.items.extend(picked.map(|at| Item { kind, role, at }));
    }
    now
}

#[cfg(test)]
#[path = "others_tests.rs"]
mod tests;
