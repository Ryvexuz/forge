//! Movements that are bent so that they end where a game wants them to.
//!
//! A clip of somebody who climbs a wall fits one height. A *warp* is a stretch of such a clip, and
//! the game says where the figure, or one of its joints, is to be at the end of that. What is
//! missing is spread over what the clip does anyway: height while it rises, width while it goes
//! along, and a turn while it turns. So it does not slide while it stands.

use crate::AnimError;
use crate::graph::AnimGraph;
use crate::math::{Transform, Vec3};
use crate::motion::{BoundClip, RootMotion, rotate_yaw};
use crate::skeleton::Skeleton;
use std::f64::consts::{PI, TAU};
use std::sync::Arc;

/// Moments per second at which the way through a stretch is measured.
const RATE: f64 = 60.0;
/// Metres per second along and up and radians per second that count although nothing moves, so what
/// is missing is made up for also by a clip that stays where it is.
const STILL: [f64; 3] = [0.05, 0.05, 0.1];
/// A step that ends so many seconds before the end is at the end. Times are sums of many steps.
const CLOSE: f64 = 1e-9;

#[derive(Debug)]
pub(crate) struct Warp {
    pub name: String,
    pub clip: usize,
    from: f64,
    to: f64,
    /// How much it went along, up and round since the start, moment by moment.
    done: Vec<[f64; 3]>,
    /// Where what is to arrive is at the end, seen from the figure.
    arrives: Vec3,
}

impl Warp {
    pub fn new(
        name: &str,
        (clip, bound): (usize, &BoundClip),
        [from, to]: [f64; 2],
        joint: Option<usize>,
        skeleton: &Skeleton,
    ) -> Result<Self, AnimError> {
        let bad = |message: String| Err(AnimError::InvalidInput(message));
        if bound.map.looping {
            return bad(format!("clip \"{}\" loops, so it never ends", bound.name));
        }
        let length = bound.map.duration;
        if !(from >= 0.0 && from < to && to <= length) {
            return bad(format!(
                "\"from\" {from} and \"to\" {to} must follow each other within the {length} s of the clip"
            ));
        }
        let count = ((to - from) * RATE).ceil().max(1.0) as usize;
        let step = (to - from) / count as f64;
        let mut sum = [0.0; 3];
        let mut done = vec![sum];
        for i in 0..count {
            let start = from + step * i as f64;
            let RootMotion { translation, yaw } = bound.root_delta(start, start + step);
            let parts = [
                translation.x.hypot(translation.z),
                translation.y.abs(),
                yaw.abs(),
            ];
            for ((sum, part), still) in sum.iter_mut().zip(parts).zip(STILL) {
                *sum += part + still * step;
            }
            done.push(sum);
        }
        let mut arrives = Vec3::ZERO;
        if let Some(joint) = joint {
            let mut pose = vec![Transform::IDENTITY; skeleton.joints.len()];
            bound.sample(to, None, &mut pose);
            let mut at = Some(joint);
            while let Some(joint) = at {
                let Transform {
                    translation,
                    rotation,
                    scale,
                } = pose[joint];
                let sized = Vec3::new(
                    arrives.x * scale.x,
                    arrives.y * scale.y,
                    arrives.z * scale.z,
                );
                arrives = translation + rotation.rotate_vec3(sized);
                at = skeleton.joints[joint].parent;
            }
        }
        Ok(Self {
            name: name.to_owned(),
            clip,
            from,
            to,
            done,
            arrives,
        })
    }

    /// Whether some of it lies between two times of its clip.
    pub fn is_between(&self, from: f64, to: f64) -> bool {
        from < self.to - CLOSE && to > self.from + CLOSE
    }

    /// Whether both have a moment in common, other than that one begins where the other one ends.
    pub fn meets(&self, other: &Self) -> bool {
        self.is_between(other.from, other.to)
    }

    fn done(&self, time: f64) -> [f64; 3] {
        let last = self.done.len() - 1;
        let at = (time - self.from) / (self.to - self.from) * last as f64;
        let at = at.clamp(0.0, last as f64);
        let i = (at as usize).min(last - 1);
        let part = at - i as f64;
        std::array::from_fn(|k| self.done[i][k] + (self.done[i + 1][k] - self.done[i][k]) * part)
    }

    /// Of what is left of it at a time, the part that is over at a later one.
    fn share(&self, from: f64, to: f64) -> [f64; 3] {
        let (from, to, end) = (self.done(from), self.done(to), self.done(self.to));
        std::array::from_fn(|k| {
            let left = end[k] - from[k];
            if left > 0.0 {
                ((to[k] - from[k]) / left).clamp(0.0, 1.0)
            } else {
                1.0
            }
        })
    }
}

/// A stretch of a clip that a figure went through in its last step.
#[derive(Debug, Clone)]
pub struct Warping {
    pub(crate) graph: Arc<AnimGraph>,
    /// By its place in the graph.
    pub(crate) warp: usize,
    /// The times of the clip at which the step began and ended.
    pub(crate) step: [f64; 2],
    pub(crate) root: RootMotion,
}

impl Warping {
    fn warp(&self) -> &Warp {
        &self.graph.warps[self.warp]
    }

    /// What the graph calls it.
    pub fn name(&self) -> &str {
        &self.warp().name
    }

    /// Whether the step went to its end, or past it.
    pub fn ends(&self) -> bool {
        self.step[1] >= self.warp().to - CLOSE
    }

    /// The movement of the last step instead of [`crate::animator::Animator::root_motion`], for a figure that is
    /// to end at `place` and turned by `yaw`. Both are as seen from where it was before the step.
    pub fn toward(&self, place: Vec3, yaw: Option<f64>) -> RootMotion {
        let [from, to] = self.step;
        let warp = self.warp();
        let clip = &self.graph.clips[warp.clip];
        let left = clip.root_delta(from, warp.to);
        let missing = yaw.map_or(0.0, |yaw| {
            let more = yaw - left.yaw;
            (more + PI).rem_euclid(TAU) - PI
        });
        let end = RootMotion {
            translation: place - rotate_yaw(left.yaw + missing, warp.arrives),
            yaw: left.yaw + missing,
        };
        if self.ends() {
            return end.then(clip.root_delta(warp.to, to.max(warp.to)));
        }
        let [along, up, round] = warp.share(from, to);
        let far = end.translation - left.translation;
        RootMotion {
            translation: self.root.translation
                + Vec3::new(far.x * along, far.y * up, far.z * along),
            yaw: self.root.yaw + missing * round,
        }
    }
}
