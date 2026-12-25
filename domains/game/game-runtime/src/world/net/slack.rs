//! How a server tells where the limbs of a limp figure are. The computers of players show them
//! there and do not let them fall by themselves, so that a body lies in the same place for
//! everybody.

use foundation::transform::Transform;
use game_net::{BitReader, BitWriter, OutOfBits};

use super::super::limp::MOST_LIMBS;
use super::state::{Place, Read, Step, finite, read_step};

/// A figure that is or was limp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slack {
    /// When it last fell or got up.
    pub since: Step,
    /// Seconds in which it goes back to its animation, as bits.
    blend: u32,
    /// Where the limbs are in the world. None are left when it is up again.
    limbs: Vec<Place>,
}

impl Slack {
    /// `before` is what was known a step ago, and `step` is this one, or 0 for what nobody has
    /// seen in another way. A figure without `limbs` got up, in `blend` seconds.
    pub fn new(limbs: &[Transform], blend: f32, before: Option<&Self>, step: Step) -> Self {
        let since = match before {
            Some(before) if before.is_limp() != limbs.is_empty() => before.since,
            _ => step,
        };
        Self {
            since,
            blend: blend.to_bits(),
            limbs: limbs.iter().map(|limb| Place::new(*limb)).collect(),
        }
    }

    pub fn is_limp(&self) -> bool {
        !self.limbs.is_empty()
    }

    pub fn blend(&self) -> f32 {
        f32::from_bits(self.blend)
    }

    pub fn limbs(&self) -> impl Iterator<Item = Transform> + '_ {
        self.limbs.iter().map(Place::transform)
    }

    pub fn moved_from(&self, other: &Self) -> bool {
        self.limbs != other.limbs
    }

    /// Writes how it differs from `base`.
    pub fn write(&self, out: &mut BitWriter, base: Option<&Self>) {
        out.varint(self.since.into(), 8);
        out.varint(self.limbs.len() as u64, 5);
        if self.limbs.is_empty() {
            out.bits(self.blend.into(), 32);
        }
        // Limbs are near each other.
        let mut last = Place::new(Transform::IDENTITY);
        for (index, limb) in self.limbs.iter().enumerate() {
            let known = base.and_then(|base| base.limbs.get(index));
            limb.write(out, known.unwrap_or(&last));
            last = *limb;
        }
    }

    pub fn read(input: &mut BitReader<'_>, base: Option<&Self>) -> Read<Self> {
        let since = read_step(input)?;
        let count = input.varint(5)? as usize;
        if count > MOST_LIMBS {
            return Err(OutOfBits);
        }
        let blend = if count == 0 {
            finite(f32::from_bits(input.bits(32)? as u32))?
        } else {
            0.0
        };
        let mut last = Place::new(Transform::IDENTITY);
        let mut limbs = Vec::with_capacity(count);
        for index in 0..count {
            let known = base.and_then(|base| base.limbs.get(index));
            last = Place::read(input, known.unwrap_or(&last))?;
            limbs.push(last);
        }
        Ok(Self {
            since,
            blend: blend.max(0.0).to_bits(),
            limbs,
        })
    }
}

#[cfg(test)]
mod tests {
    use foundation::quat::Quat;
    use foundation::vec::Vec3;

    use super::*;

    fn lying(count: usize, moved: f32) -> Vec<Transform> {
        let limb = |n: usize| {
            let at = Vec3::new(40.0 + n as f32 * 0.2 + moved, 0.3, -7.0);
            let turn = Quat::from_axis_angle(Vec3::Z, n as f32 * 0.4 + moved);
            Transform::new(at, turn, Vec3::ONE)
        };
        (0..count).map(limb).collect()
    }

    #[test]
    fn limbs_arrive_whatever_they_are_compared_with() {
        let first = Slack::new(&lying(16, 0.0), 0.0, None, 0);
        let next = Slack::new(&lying(16, 0.05), 0.0, Some(&first), 91);
        let up = Slack::new(&[], 0.4, Some(&next), 200);
        let again = Slack::new(&lying(16, 1.0), 0.4, Some(&up), 300);
        assert_eq!((first.since, next.since), (0, 0));
        assert_eq!((up.since, again.since), (200, 300));
        assert_eq!((up.is_limp(), up.blend()), (false, 0.4));
        let all = [first, next, up, again];
        for now in &all {
            for base in all.iter().map(Some).chain([None]) {
                let mut out = BitWriter::new();
                now.write(&mut out, base);
                let bytes = out.into_bytes();
                let read = Slack::read(&mut BitReader::new(&bytes), base).unwrap();
                assert!(!now.moved_from(&read), "{now:?} {read:?}");
                assert_eq!((read.since, read.is_limp()), (now.since, now.is_limp()));
            }
        }
        let bits = |now: &Slack, base| {
            let mut out = BitWriter::new();
            now.write(&mut out, base);
            out.len()
        };
        let size = bits(&all[1], Some(&all[0]));
        assert!(size < 16 * 64, "{size}");
    }

    #[test]
    fn a_figure_of_a_thousand_limbs_is_refused() {
        let mut out = BitWriter::new();
        out.varint(3, 8);
        out.varint(1000, 5);
        let bytes = out.into_bytes();
        assert!(Slack::read(&mut BitReader::new(&bytes), None).is_err());
    }
}
