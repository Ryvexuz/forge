//! How a server tells what a broken thing is like: which joints have given way, and where the
//! parts are that are large enough to matter. The computers of players break the same joints, so
//! they have the same parts. Crumbs fall there by themselves.

use std::collections::{BTreeMap, BTreeSet};

use destruction_kit::Marks;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_net::{BitReader, BitWriter, OutOfBits};

use super::super::breaking::{Blast, Outline};
use super::state::{Place, Read, Step, finite};

/// More joints or pieces than a model breaks into.
const MOST: u64 = 1 << 18;

/// How something broken is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Apart {
    joints: Marks,
    gone: Marks,
    /// The part that goes where the entity is, by its first piece.
    pub main: Option<u32>,
    /// Where the middles of other large parts are, by their first pieces.
    pub parts: BTreeMap<u32, Place>,
    thrown: Option<Thrown>,
    /// When something last gave way or was thrown.
    pub since: Step,
}

/// The last explosion that reached it, with the bits of its numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Thrown {
    count: u32,
    at: [u32; 3],
    radius: u32,
    speed: u32,
}

impl Apart {
    /// `before` is what was known a step ago.
    pub fn new(outline: Outline, before: Option<&Self>, step: Step) -> Self {
        let since = match before {
            _ if outline.fresh => step,
            Some(before) => before.since,
            // It was like that when the level began, or in a saved game.
            None => 0,
        };
        let small = |piece: usize| u32::try_from(piece).unwrap_or(u32::MAX);
        Self {
            joints: outline.joints,
            gone: outline.gone,
            main: outline.main.map(small),
            parts: (outline.parts.into_iter())
                .map(|(piece, middle)| (small(piece), Place::new(middle)))
                .collect(),
            thrown: outline.blast.map(|blast| Thrown {
                count: blast.count,
                at: blast.at.to_array().map(f32::to_bits),
                radius: blast.radius.to_bits(),
                speed: blast.speed.to_bits(),
            }),
            since,
        }
    }

    pub fn joints(&self) -> &Marks {
        &self.joints
    }

    pub fn gone(&self) -> &Marks {
        &self.gone
    }

    /// The parts that go where the server says.
    pub fn guided(&self) -> BTreeSet<usize> {
        let all = self.parts.keys().chain(&self.main);
        all.map(|piece| *piece as usize).collect()
    }

    /// An explosion that is not in `before`.
    pub fn new_blast(&self, before: Option<&Self>) -> Option<Blast> {
        let thrown = self.thrown?;
        let known = before.and_then(|before| before.thrown);
        (known != Some(thrown)).then(|| Blast {
            count: thrown.count,
            at: Vec3::from_array(thrown.at.map(f32::from_bits)),
            radius: f32::from_bits(thrown.radius),
            speed: f32::from_bits(thrown.speed),
        })
    }

    fn whole(joints: usize, pieces: usize) -> Self {
        Self {
            joints: Marks::new(joints),
            gone: Marks::new(pieces),
            main: None,
            parts: BTreeMap::new(),
            thrown: None,
            since: 0,
        }
    }

    /// Writes how it differs from `base`, or else from something whole.
    pub fn write(&self, out: &mut BitWriter, base: Option<&Self>) {
        let (joints, pieces) = (self.joints.len(), self.gone.len());
        let same = |base: &&Self| base.joints.len() == joints && base.gone.len() == pieces;
        let base = base.filter(same);
        // Always, so that it can be read by who has lost what it is compared with.
        out.varint(joints as u64, 6);
        out.varint(pieces as u64, 6);
        let whole = Self::whole(joints, pieces);
        let base = base.unwrap_or(&whole);
        out.signed(i64::from(self.since) - i64::from(base.since), 7);
        write_marks(out, &self.joints, &base.joints);
        write_marks(out, &self.gone, &base.gone);
        out.flag(self.main != base.main);
        if self.main != base.main {
            out.flag(self.main.is_some());
            out.varint(self.main.unwrap_or(0).into(), 5);
        }
        out.flag(self.thrown != base.thrown);
        if self.thrown != base.thrown {
            out.flag(self.thrown.is_some());
            if let Some(thrown) = self.thrown {
                out.varint(thrown.count.into(), 4);
                let numbers = thrown.at.into_iter().chain([thrown.radius, thrown.speed]);
                for number in numbers {
                    out.bits(number.into(), 32);
                }
            }
        }
        // New parts are near each other.
        let mut last = Place::new(Transform::IDENTITY);
        for (piece, place) in &self.parts {
            let known = base.parts.get(piece);
            if known != Some(place) {
                out.flag(true);
                out.varint((*piece).into(), 5);
                out.flag(true);
                place.write(out, known.unwrap_or(&last));
                last = *place;
            }
        }
        for piece in base.parts.keys().filter(|p| !self.parts.contains_key(p)) {
            out.flag(true);
            out.varint((*piece).into(), 5);
            out.flag(false);
        }
        out.flag(false);
    }

    /// Reads what was written against `base`.
    pub fn read(input: &mut BitReader<'_>, base: Option<&Self>) -> Read<Self> {
        let (joints, pieces) = (input.varint(6)?, input.varint(6)?);
        if joints > MOST || pieces > MOST {
            return Err(OutOfBits);
        }
        let (joints, pieces) = (joints as usize, pieces as usize);
        let base = base.filter(|base| base.joints.len() == joints && base.gone.len() == pieces);
        let mut out = base.map_or_else(|| Self::whole(joints, pieces), Self::clone);
        let since = i64::from(out.since).checked_add(input.signed(7)?);
        let since = since.and_then(|since| Step::try_from(since).ok());
        out.since = since.ok_or(OutOfBits)?;
        read_marks(input, &mut out.joints)?;
        read_marks(input, &mut out.gone)?;
        let piece = |input: &mut BitReader<'_>| -> Read<u32> {
            u32::try_from(input.varint(5)?).map_err(|_| OutOfBits)
        };
        if input.flag()? {
            let there = input.flag()?;
            let main = piece(input)?;
            out.main = there.then_some(main);
        }
        if input.flag()? {
            out.thrown = None;
            if input.flag()? {
                let count = u32::try_from(input.varint(4)?).map_err(|_| OutOfBits)?;
                let mut number = || Read::Ok(finite(input.f32()?)?.to_bits());
                out.thrown = Some(Thrown {
                    count,
                    at: [number()?, number()?, number()?],
                    radius: number()?,
                    speed: number()?,
                });
            }
        }
        let mut last = Place::new(Transform::IDENTITY);
        while input.flag()? {
            let piece = piece(input)?;
            if input.flag()? {
                last = Place::read(input, out.parts.get(&piece).unwrap_or(&last))?;
                out.parts.insert(piece, last);
            } else {
                out.parts.remove(&piece);
            }
        }
        Ok(out)
    }
}

/// Either the numbers of what differs or a bit for each, whichever is shorter.
fn write_marks(out: &mut BitWriter, now: &Marks, base: &Marks) {
    let mut list = BitWriter::new();
    let mut last = 0;
    let mut count = 0_u64;
    for at in (0..now.len()).filter(|&at| now.get(at) != base.get(at)) {
        list.varint((at - last) as u64, 3);
        last = at;
        count += 1;
    }
    let short = list.len() < now.len();
    out.flag(short);
    if short {
        out.varint(count, 4);
        out.append(&list);
    } else {
        for at in 0..now.len() {
            out.flag(now.get(at));
        }
    }
}

fn read_marks(input: &mut BitReader<'_>, marks: &mut Marks) -> Read<()> {
    if !input.flag()? {
        for at in 0..marks.len() {
            marks.set(at, input.flag()?);
        }
        return Ok(());
    }
    let mut at = 0_usize;
    for _ in 0..input.varint(4)? {
        let step = usize::try_from(input.varint(3)?).map_err(|_| OutOfBits)?;
        at = at.checked_add(step).ok_or(OutOfBits)?;
        if !marks.set(at, !marks.get(at)) {
            return Err(OutOfBits);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use foundation::quat::Quat;
    use foundation::rng::Rng;

    use super::*;

    fn outline(rng: &mut Rng, broken: f32, parts: usize) -> Outline {
        let mut marks = |len, share: f32| {
            let mut out = Marks::new(len);
            for at in 0..len {
                out.set(at, rng.next_f32_unit() < share);
            }
            out
        };
        let (joints, gone) = (marks(700, broken), marks(200, broken * 0.3));
        let mut part = || rng.next_f32_unit() * 6.0 - 3.0;
        let mut place = || {
            let at = Vec3::new(part(), part(), part());
            let turn = Quat::from_xyzw([part(), part(), part(), 1.0]).normalize_or_identity(1e-9);
            Transform::new(at, turn, Vec3::ONE)
        };
        let parts = (0..parts).map(|n| (n * 3, place())).collect();
        Outline {
            joints,
            gone,
            main: (broken > 0.2).then_some(7),
            parts,
            blast: (broken > 0.4).then_some(Blast {
                count: 2,
                at: Vec3::new(1.0, 2.0, 3.0),
                radius: 4.0,
                speed: 5.0,
            }),
            fresh: true,
        }
    }

    #[test]
    fn what_is_broken_arrives_whatever_it_is_compared_with() {
        let mut rng = Rng::from_seed(5);
        let all: Vec<Apart> = [(0.0, 0), (0.01, 1), (0.3, 12), (0.5, 30), (1.0, 100)]
            .iter()
            .enumerate()
            .map(|(n, &(broken, parts))| {
                Apart::new(outline(&mut rng, broken, parts), None, 100 * n as Step)
            })
            .collect();
        for now in &all {
            for base in all.iter().map(Some).chain([None]) {
                let mut out = BitWriter::new();
                now.write(&mut out, base);
                let bytes = out.into_bytes();
                assert!(bytes.len() < 1800, "{}", bytes.len());
                let mut input = BitReader::new(&bytes);
                assert_eq!(Apart::read(&mut input, base).as_ref(), Ok(now));
                assert!(input.left() < 8);
                // Whatever is cut off or changed is an error or something else, no panic.
                for cut in 0..bytes.len() {
                    let _ = Apart::read(&mut BitReader::new(&bytes[..cut]), base);
                    let mut wrong = bytes.clone();
                    wrong[cut] ^= 1 << (cut % 8);
                    let _ = Apart::read(&mut BitReader::new(&wrong), base);
                }
            }
        }
        // A part that rolls is a few bytes.
        let mut moved = all[3].clone();
        let place = moved.parts.get_mut(&6).unwrap();
        let mut there = place.transform();
        there.translation.x += 0.05;
        *place = Place::new(there);
        let mut out = BitWriter::new();
        moved.write(&mut out, Some(&all[3]));
        assert!(out.len() < 90, "{} bits", out.len());
    }

    #[test]
    fn a_model_of_a_million_joints_is_refused() {
        let mut out = BitWriter::new();
        out.varint(1 << 40, 6);
        out.varint(3, 6);
        assert!(Apart::read(&mut BitReader::new(out.as_bytes()), None).is_err());
    }
}
