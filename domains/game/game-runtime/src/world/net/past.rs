//! Where things were a moment ago, for shots at what a player saw.

use std::collections::{BTreeMap, VecDeque};

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::EntityId;

use super::state::Step;

/// Where a body was.
pub type Pose = (Vec3, Quat);

/// The moment in which a player saw the others.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sight {
    /// The step, and part of a step, that was on the screen.
    pub step: f64,
    /// The player gets a snapshot in the steps that leave this rest when divided by the steps
    /// between two snapshots, and sees straight lines in between.
    pub rest: Step,
}

#[derive(Debug, Default)]
pub struct Past {
    /// Steps between two snapshots.
    interval: Step,
    /// How many steps are kept.
    limit: Step,
    now: Step,
    /// Places after the steps in which something moved, oldest first. Whoever is not here is where
    /// it was all the time.
    trails: BTreeMap<EntityId, VecDeque<(Step, Pose)>>,
}

impl Past {
    pub fn new(interval: Step, limit: Step) -> Self {
        Self {
            interval: interval.max(1),
            limit,
            ..Self::default()
        }
    }

    /// `moved` are the bodies that moved in `step`, from where and to where.
    pub fn record(
        &mut self,
        step: Step,
        moved: impl Iterator<Item = (EntityId, Transform, Transform)>,
    ) {
        self.now = step;
        for (id, from, to) in moved {
            let pose = |at: Transform| (at.translation, at.rotation);
            let trail = self.trails.entry(id).or_default();
            if trail.is_empty() {
                trail.push_back((step.saturating_sub(1), pose(from)));
            }
            trail.push_back((step, pose(to)));
        }
        let oldest = step.saturating_sub(self.limit + self.interval);
        self.trails.retain(|_, trail| {
            while trail.get(1).is_some_and(|(step, _)| *step <= oldest) {
                trail.pop_front();
            }
            trail.back().is_some_and(|(step, _)| *step > oldest)
        });
    }

    pub fn forget(&mut self, id: EntityId) {
        self.trails.remove(&id);
    }

    /// What moved, where a player saw it. Never further back than the limit.
    pub fn poses(&self, sight: Sight) -> Vec<(EntityId, Pose)> {
        let earliest = f64::from(self.now.saturating_sub(self.limit));
        let seen = sight.step.clamp(earliest, f64::from(self.now));
        let step = seen.floor() as Step;
        let since = (step + self.interval - sight.rest % self.interval) % self.interval;
        let first = step.saturating_sub(since);
        let second = (first + self.interval).min(self.now);
        let part = if second > first {
            ((seen - f64::from(first)) / f64::from(second - first)).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let trails = self.trails.iter();
        trails
            .filter_map(|(id, trail)| {
                let (a, b) = (at(trail, first)?, at(trail, second)?);
                Some((*id, (a.0.lerp(b.0, part), a.1.slerp(b.1, part))))
            })
            .collect()
    }

    /// Where something was so many steps ago, if it has moved since.
    pub fn before(&self, id: EntityId, steps: Step) -> Option<Pose> {
        at(self.trails.get(&id)?, self.now.saturating_sub(steps))
    }
}

fn at(trail: &VecDeque<(Step, Pose)>, step: Step) -> Option<Pose> {
    let known = trail.iter().rev().find(|(at, _)| *at <= step);
    known.or(trail.front()).map(|(_, pose)| *pose)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn x(x: f32) -> Transform {
        Transform::new(Vec3::new(x, 0.0, 0.0), Quat::IDENTITY, Vec3::ONE)
    }

    fn seen(past: &Past, step: f64, rest: Step) -> Option<f32> {
        let poses = past.poses(Sight { step, rest });
        poses.first().map(|(_, pose)| pose.0.x)
    }

    #[test]
    fn things_are_where_the_snapshots_showed_them() {
        let mut past = Past::new(3, 20);
        // One metre more in every step, with a pause.
        let place = |step: Step| {
            if step < 60 {
                step.min(40) as f32
            } else {
                step as f32 - 20.0
            }
        };
        for step in 1..=70 {
            let (from, to) = (place(step - 1), place(step));
            let moved = (from != to).then(|| (5, x(from), x(to)));
            past.record(step, moved.into_iter());
        }
        assert_eq!(seen(&past, 66.0, 0), Some(46.0));
        assert_eq!(seen(&past, 64.5, 1), Some(44.5));
        // The snapshots of step 58 and 61 have a straight line between them, whatever happened.
        let expected = 40.0 + 1.0 * (59.5 - 58.0) / 3.0;
        assert!((seen(&past, 59.5, 1).unwrap() - expected).abs() < 1e-5);
        assert_eq!(seen(&past, 55.0, 1), Some(40.0));
        // Nobody looks into the future or too far back.
        assert_eq!(seen(&past, 500.0, 0), Some(50.0));
        assert_eq!(seen(&past, 10.0, 0), Some(40.0));

        past.forget(5);
        assert_eq!(seen(&past, 66.0, 0), None);
    }

    #[test]
    fn what_stands_still_is_forgotten() {
        let mut past = Past::new(2, 10);
        past.record(1, [(5, x(0.0), x(1.0))].into_iter());
        for step in 2..=12 {
            past.record(step, std::iter::empty());
            assert!(seen(&past, 0.0, 0).is_some(), "{step}");
        }
        past.record(13, std::iter::empty());
        assert_eq!(seen(&past, 0.0, 0), None);
    }
}
