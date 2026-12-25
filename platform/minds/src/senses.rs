//! Whom somebody sees and hears, and what is remembered of it.

use std::collections::BTreeMap;

use foundation::json_form::{Fields, Record};
use foundation::json_record;
use foundation::vec::Vec3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sight {
    /// Metres.
    pub range: f32,
    /// Degrees from one side to the other.
    pub angle: f32,
    /// Within this many metres it notices everybody, also behind its back.
    pub near: f32,
    /// Seconds in sight until it notices somebody at the end of its range. It is quicker the
    /// nearer they are.
    pub notice: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hearing {
    /// Times how far a noise carries.
    pub good: f32,
}

/// What a character can sense.
#[derive(Clone, Debug, PartialEq)]
pub struct SensesDef {
    /// Tags of those that count.
    pub of: Vec<String>,
    pub sight: Option<Sight>,
    pub hearing: Option<Hearing>,
    /// Seconds after which it forgets somebody of whom it senses nothing more.
    pub remember: f32,
}

impl Default for SensesDef {
    fn default() -> Self {
        Self {
            of: vec!["player".into()],
            sight: Some(Sight::default()),
            hearing: Some(Hearing::default()),
            remember: 8.0,
        }
    }
}

impl Default for Sight {
    fn default() -> Self {
        Self {
            range: 20.0,
            angle: 120.0,
            near: 1.5,
            notice: 0.4,
        }
    }
}

impl Default for Hearing {
    fn default() -> Self {
        Self { good: 1.0 }
    }
}

impl Record for Sight {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        let usual = Self::default();
        f.field("range", &mut self.range, &usual.range)?;
        f.field("angle", &mut self.angle, &usual.angle)?;
        f.field("near", &mut self.near, &usual.near)?;
        f.field("notice", &mut self.notice, &usual.notice)
    }
}
json_record!(Sight, Sight::default());

impl Record for Hearing {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.field("good", &mut self.good, &1.0)
    }
}
json_record!(Hearing, Hearing::default());

/// Somebody who may be sensed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seen {
    pub entity: u64,
    /// The middle of it.
    pub at: Vec3,
    /// How far up its head is from there.
    pub up: f32,
}

/// Something that can be heard as far as `loud` metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Noise {
    pub at: Vec3,
    pub loud: f32,
    pub by: Option<u64>,
}

/// What it knows of somebody.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Known {
    /// In sight right now.
    pub seen: bool,
    /// From 0 to 1. It has noticed them at 1, and then it stays there.
    pub sure: f32,
    /// Where they were the last time.
    pub at: Vec3,
    /// When that was.
    pub when: f64,
}

impl Known {
    pub fn noticed(&self) -> bool {
        self.sure >= 1.0
    }
}

/// What changed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum News {
    /// It sees somebody now that it did not see before.
    Sees(u64),
    /// Out of sight.
    Lost(u64),
    Hears {
        by: Option<u64>,
        at: Vec3,
    },
    Forgets(u64),
}

/// How many a character should make sure of at one look, if there is time.
pub const LOOKS: usize = 8;

/// The senses of one character.
#[derive(Clone, Debug, Default)]
pub struct Senses {
    known: BTreeMap<u64, Known>,
    /// Who was the last to have a turn.
    turn: u64,
}

impl Senses {
    /// Everybody it has noticed, by entity.
    pub fn known(&self) -> impl Iterator<Item = (u64, &Known)> {
        let all = self.known.iter().filter(|(_, known)| known.noticed());
        all.map(|(id, known)| (*id, known))
    }

    pub fn of(&self, entity: u64) -> Option<&Known> {
        self.known.get(&entity)
    }

    /// Whom it cares for most: `before` for as long as it sees them, else the nearest one in
    /// sight, else the one it sensed last.
    pub fn target(&self, from: Vec3, before: Option<u64>) -> Option<u64> {
        let stays = before.filter(|id| self.known().any(|(k, known)| k == *id && known.seen));
        stays.or_else(|| {
            let far = |known: &Known| (known.at - from).length();
            let all: Vec<_> = self.known().collect();
            let seen = all.iter().filter(|(_, known)| known.seen);
            let nearest = seen.min_by(|a, b| far(a.1).total_cmp(&far(b.1)));
            let latest = || all.iter().max_by(|a, b| a.1.when.total_cmp(&b.1.when));
            nearest.or_else(latest).map(|(id, _)| *id)
        })
    }

    /// Looks around from `eyes` towards `ahead`, `dt` seconds after the last time. `clear` says
    /// whether nothing is between two points but the entity, and is asked for at most `most` others:
    /// half of them are the nearest, and the rest take turns.
    pub fn look(
        &mut self,
        def: &SensesDef,
        (eyes, ahead): (Vec3, Vec3),
        (now, dt, most): (f64, f32, usize),
        others: impl IntoIterator<Item = Seen>,
        mut clear: impl FnMut(Vec3, Vec3, u64) -> bool,
    ) -> Vec<News> {
        let mut news = Vec::new();
        let mut unseen: Vec<u64> = (self.known.iter())
            .filter_map(|(id, known)| known.seen.then_some(*id))
            .collect();
        let narrow = def
            .sight
            .map_or(1.0, |sight| (sight.angle / 2.0).to_radians().cos());
        let mut near: Vec<(f32, Seen)> = Vec::new();
        let sight = def.sight.unwrap_or_default();
        for other in others.into_iter().filter(|_| def.sight.is_some()) {
            let way = other.at - eyes;
            let far = way.length();
            // Whoever is seen already is not lost at the very end of the range.
            let before = self
                .known
                .get(&other.entity)
                .is_some_and(|known| known.seen);
            let range = sight.range * if before { 1.1 } else { 1.0 };
            let inside = sight.angle >= 360.0 || way.dot(ahead) >= narrow * far;
            if far <= range && (far <= sight.near || inside) {
                near.push((far, other));
            }
        }
        for (_, later) in self.take_turns(&mut near, most.max(2)) {
            // Nobody looked, so it goes on as before.
            if let Some(known) = self.known.get_mut(&later.entity)
                && (known.seen || !known.noticed())
            {
                (known.at, known.when) = (later.at, now);
            }
            unseen.retain(|id| *id != later.entity);
        }
        for (far, other) in near {
            let head = other.at + Vec3::Y * other.up;
            if !clear(eyes, other.at, other.entity) && !clear(eyes, head, other.entity) {
                continue;
            }
            unseen.retain(|id| *id != other.entity);
            let known = self.known.entry(other.entity).or_insert(Known {
                seen: false,
                sure: 0.0,
                at: other.at,
                when: now,
            });
            (known.at, known.when) = (other.at, now);
            if !known.noticed() {
                let takes = sight.notice * (far / sight.range).clamp(0.05, 1.0);
                known.sure = if takes <= dt {
                    1.0
                } else {
                    known.sure + dt / takes
                };
            }
            if known.noticed() && !known.seen {
                news.push(News::Sees(other.entity));
            }
            known.seen = known.noticed();
        }
        for gone in unseen {
            if let Some(known) = self.known.get_mut(&gone) {
                known.seen = false;
                news.push(News::Lost(gone));
            }
        }
        self.known.retain(|id, known| {
            if !known.noticed() && known.when < now {
                // Only a glimpse, and it fades.
                known.sure -= dt / 2.0;
                return known.sure > 0.0;
            }
            let stays = known.seen || now - known.when < f64::from(def.remember);
            if !stays {
                news.push(News::Forgets(*id));
            }
            stays
        });
        news
    }

    /// Leaves those that are looked at now, and returns the others.
    fn take_turns(&mut self, near: &mut Vec<(f32, Seen)>, most: usize) -> Vec<(f32, Seen)> {
        if near.len() <= most {
            return Vec::new();
        }
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut rest = near.split_off(most / 2);
        rest.sort_by_key(|(_, seen)| seen.entity);
        let next = rest.partition_point(|(_, seen)| seen.entity <= self.turn);
        let turn = next % rest.len();
        rest.rotate_left(turn);
        near.extend(rest.drain(..most - most / 2));
        self.turn = near.last().map_or(0, |(_, seen)| seen.entity);
        rest
    }

    /// Whether it hears a noise. Something in between makes that half as loud.
    pub fn hear(
        &mut self,
        def: &SensesDef,
        ears: Vec3,
        now: f64,
        noise: &Noise,
        clear: impl FnOnce(Vec3, Vec3) -> bool,
    ) -> Option<News> {
        let good = def.hearing?.good;
        let far = (noise.at - ears).length();
        let carries = noise.loud * good;
        if far > carries || (far > carries / 2.0 && !clear(ears, noise.at)) {
            return None;
        }
        if let Some(by) = noise.by {
            let known = self.known.entry(by).or_insert(Known {
                seen: false,
                sure: 0.0,
                at: noise.at,
                when: now,
            });
            known.sure = 1.0;
            if !known.seen {
                (known.at, known.when) = (noise.at, now);
            }
        }
        Some(News::Hears {
            by: noise.by,
            at: noise.at,
        })
    }

    /// Somebody made themselves known in another way, such as with a blow.
    pub fn feel(&mut self, by: u64, at: Vec3, now: f64) {
        let seen = self.known.get(&by).is_some_and(|known| known.seen);
        let known = Known {
            seen,
            sure: 1.0,
            at,
            when: now,
        };
        self.known.insert(by, known);
    }

    /// Forgets those that are gone.
    pub fn keep(&mut self, there: impl Fn(u64) -> bool) {
        self.known.retain(|entity, _| there(*entity));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AHEAD: Vec3 = Vec3::new(0.0, 0.0, -1.0);

    fn at(entity: u64, x: f32, z: f32) -> Seen {
        Seen {
            entity,
            at: Vec3::new(x, 1.0, z),
            up: 0.7,
        }
    }

    fn look(senses: &mut Senses, now: f64, others: &[Seen], wall: bool) -> Vec<News> {
        let eyes = (Vec3::new(0.0, 1.7, 0.0), AHEAD);
        let all = others.iter().copied();
        senses.look(
            &SensesDef::default(),
            eyes,
            (now, 0.1, LOOKS),
            all,
            |_, _, _| !wall,
        )
    }

    #[test]
    fn a_crowd_is_looked_at_in_turns() {
        let def = SensesDef::default();
        let mut senses = Senses::default();
        let crowd: Vec<Seen> = (0..60)
            .map(|n| Seen {
                entity: n + 1,
                at: Vec3::new((n % 6) as f32 - 2.5, 0.0, -5.0 - (n / 6) as f32),
                up: 0.8,
            })
            .collect();
        let mut asked = 0;
        let mut look = |senses: &mut Senses, step: u32, hidden: u64| {
            let mut most = 0;
            let time = (f64::from(step) * 0.1, 0.1, LOOKS);
            let news = senses.look(
                &def,
                (Vec3::ZERO, AHEAD),
                time,
                crowd.iter().copied(),
                |_, _, who| {
                    most += 1;
                    who != hidden
                },
            );
            asked = asked.max(most);
            news
        };
        for step in 0..80 {
            look(&mut senses, step, 0);
        }
        assert_eq!(senses.known().filter(|(_, known)| known.seen).count(), 60);
        // One of those at the back is missed as soon as it has its turn.
        let mut lost = Vec::new();
        for step in 80..95 {
            lost.extend(look(&mut senses, step, 57));
        }
        assert_eq!(lost, [News::Lost(57)]);
        assert!(asked <= 2 * LOOKS, "{asked}");
    }

    #[test]
    fn somebody_is_noticed_ahead_and_lost_behind_a_wall() {
        let mut senses = Senses::default();
        // Behind its back, and too far away.
        assert!(
            look(
                &mut senses,
                0.0,
                &[at(1, 0.0, 5.0), at(2, 0.0, -21.0)],
                false
            )
            .is_empty()
        );
        assert_eq!(senses.known().count(), 0);
        // At the end of its sight it takes nearly 0.4 seconds, and near by no time.
        let there = [at(3, 0.0, -19.0), at(4, 0.0, -2.0)];
        assert_eq!(look(&mut senses, 0.1, &there, false), [News::Sees(4)]);
        assert!(look(&mut senses, 0.2, &there, false).is_empty());
        assert!(look(&mut senses, 0.3, &there, false).is_empty());
        assert_eq!(look(&mut senses, 0.4, &there, false), [News::Sees(3)]);
        assert_eq!(senses.target(Vec3::ZERO, None), Some(4));
        assert_eq!(senses.target(Vec3::ZERO, Some(3)), Some(3));
        let lost = look(&mut senses, 0.5, &there, true);
        assert_eq!(lost, [News::Lost(3), News::Lost(4)]);
        assert_eq!(senses.of(3).unwrap().when, 0.4);
        assert!(look(&mut senses, 8.3, &[], false).is_empty());
        let over = look(&mut senses, 8.5, &[], false);
        assert_eq!(over, [News::Forgets(3), News::Forgets(4)]);
        assert_eq!(senses.target(Vec3::ZERO, Some(3)), None);
    }

    #[test]
    fn a_glimpse_is_not_enough() {
        let mut senses = Senses::default();
        let far = [at(3, 0.0, -19.0)];
        assert!(look(&mut senses, 0.0, &far, false).is_empty());
        for step in 1..20 {
            assert!(look(&mut senses, f64::from(step) * 0.1, &[], false).is_empty());
        }
        assert!(senses.of(3).is_none());
    }

    #[test]
    fn a_noise_carries_less_through_walls() {
        let def = SensesDef::default();
        let mut senses = Senses::default();
        let noise = |z: f32| Noise {
            at: Vec3::new(0.0, 0.0, z),
            loud: 10.0,
            by: Some(7),
        };
        let ears = Vec3::ZERO;
        assert!(
            senses
                .hear(&def, ears, 0.0, &noise(11.0), |_, _| true)
                .is_none()
        );
        assert!(
            senses
                .hear(&def, ears, 0.0, &noise(6.0), |_, _| false)
                .is_none()
        );
        assert!(
            senses
                .hear(&def, ears, 1.0, &noise(4.0), |_, _| panic!("near enough"))
                .is_some()
        );
        assert_eq!(senses.target(ears, None), Some(7));
        let known = *senses.of(7).unwrap();
        assert!(!known.seen && known.noticed());
        let deaf = SensesDef {
            hearing: None,
            ..def
        };
        assert!(
            senses
                .hear(&deaf, ears, 1.0, &noise(1.0), |_, _| true)
                .is_none()
        );
    }
}
