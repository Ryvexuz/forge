//! How somebody who falls protects themselves: the hands go to where the body is going to land, with
//! elbows that are ready to give way, and the head goes away from there.

use super::Figure;
use super::limbs::{Bend, Limb, Limbs, Placed, placed};
use crate::AnimError;
use crate::math::{Quat, Vec3};
use crate::skeleton::Pose;

/// How far elbows are bent, in radians, for arms that catch a body and do not break.
const ELBOW: f64 = 0.45;
/// How much the head leans away: 1 would be as much away from the ground as along the neck.
const TUCK: f64 = 0.7;
/// Whoever leans this far, as a sine, throws their arms out as far as it goes.
const THROWN: f64 = 0.3;
/// How much of the way there that is, and how much they go against the lean instead of aside.
const OUT: f64 = 0.65;
const AGAINST: f64 = 0.6;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Arm {
    upper: usize,
    /// What hangs on it, and how far that turns from the model at rest. Without one the arm is all
    /// of a piece.
    lower: Option<(usize, Quat)>,
    /// Where it ends when only that has turned.
    tip: Vec3,
}

/// The parts of a figure that protect the others.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Guard {
    arms: Vec<Arm>,
    head: Option<usize>,
}

/// How a limb is to be turned against the one that it hangs on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn {
    pub limb: usize,
    /// The turns of what it hangs on and of itself, seen from anywhere.
    pub pose: [Quat; 2],
}

impl Guard {
    /// `is_arm` and `is_head` know limbs by their names.
    pub(super) fn new(
        all: &[Limb],
        rest: &[Placed],
        is_arm: impl Fn(usize) -> bool,
        is_head: impl Fn(usize) -> bool,
    ) -> Self {
        let next = |of: usize| all.iter().position(|limb| limb.parent == Some(of));
        let upper = (0..all.len()).filter(|limb| is_arm(*limb) && all[*limb].parent.is_some());
        let arms = upper.map(|upper| {
            let lower = next(upper);
            let last = lower.and_then(next).or(lower).unwrap_or(upper);
            // As far behind the middle of the last limb as its joint is before that.
            let tip = rest[last].1 * 2.0 - all[last].at;
            let Some(lower) = lower else {
                return Arm {
                    upper,
                    lower: None,
                    tip,
                };
            };
            let bent = match all[lower].bend {
                // Elbows are straight where they begin, however the model holds its arms.
                Bend::Hinge { axis, limits } => {
                    Quat::from_axis_angle(axis, (limits[0] + ELBOW).min(limits[1]))
                }
                Bend::Cone { .. } => Quat::IDENTITY,
            };
            let elbow = all[lower].at;
            Arm {
                upper,
                lower: Some((lower, bent)),
                tip: elbow + bent.rotate_vec3(tip - elbow),
            }
        });
        Self {
            arms: arms.collect(),
            head: (0..all.len()).find(|limb| is_head(*limb) && all[*limb].parent.is_some()),
        }
    }

    /// What the arms hang on, which is what they catch. `None` for a figure that can do nothing.
    pub fn trunk(&self, limbs: &Limbs) -> Option<usize> {
        let first = self.arms.first().map(|arm| arm.upper).or(self.head)?;
        limbs.all[first].parent
    }

    /// Throws the arms of a pose out to the sides and against `lean`, which is how far the body
    /// leans over the ground, as a sine.
    pub fn throw_out(
        &self,
        limbs: &Limbs,
        figure: &Figure,
        pose: &mut Pose,
        lean: Vec3,
    ) -> Result<(), AnimError> {
        let part = (lean.length() / THROWN).min(1.0);
        let Some(way) = lean.try_normalize(1e-4) else {
            return Ok(());
        };
        let joints = placed(figure, pose)?;
        let middle = self.arms.iter().fold(Vec3::ZERO, |sum, arm| {
            sum + joints[limbs.all[arm.upper].joint].1
        }) * (1.0 / self.arms.len().max(1) as f64);
        for arm in &self.arms {
            let limb = &limbs.all[arm.upper];
            let (turn, at) = joints[limb.joint];
            let elbow = arm.lower.map_or(arm.tip, |(lower, _)| limbs.all[lower].at);
            let along =
                (turn * limbs.turned_at_rest(arm.upper).conjugate()).rotate_vec3(elbow - limb.at);
            let aside = Vec3::new(at.x - middle.x, 0.0, at.z - middle.z);
            let Some(aside) = aside.try_normalize(1e-6) else {
                continue;
            };
            // Part of the way there, about the axis that is across both.
            let (from, to) = (
                along * (1.0 / along.length().max(1e-9)),
                aside - way * AGAINST,
            );
            let across = from.cross(to);
            let angle = across.length().atan2(from.dot(to));
            let Some(axis) = across.try_normalize(1e-6) else {
                continue;
            };
            let thrown = Quat::from_axis_angle(axis, angle * OUT * part);
            let above = figure.skeleton.joints[limb.joint].parent;
            let above = above.map_or(Quat::IDENTITY, |above| joints[above].0);
            let local = &mut pose.locals[limb.joint];
            let turned = above.conjugate() * thrown * above;
            local.rotation = (turned * local.rotation).normalized();
        }
        Ok(())
    }

    /// How the limbs of a figure turn that is about to hit something at `place`, which it gets to by
    /// moving along `way`. `now` is where its limbs are, `size` how much larger it is than its
    /// model.
    pub fn turns(
        &self,
        limbs: &Limbs,
        now: &[Placed],
        (place, way): (Vec3, Vec3),
        size: f64,
    ) -> Vec<Turn> {
        let rest = |limb: usize| limbs.rest[limb];
        // How far a limb has turned since the model was at rest.
        let since = |limb: usize| now[limb].0 * rest(limb).0.conjugate();
        let joint = |limb: usize, above: usize| {
            let off = limbs.all[limb].at - rest(above).1;
            now[above].1 + since(above).rotate_vec3(off * size)
        };
        let mut out = Vec::with_capacity(2 * self.arms.len() + 1);
        let hung = self.arms.iter().filter_map(|arm| {
            let above = limbs.all[arm.upper].parent?;
            Some((arm, above, joint(arm.upper, above)))
        });
        let hung: Vec<_> = hung.collect();
        let sum = hung.iter().fold(Vec3::ZERO, |sum, (.., at)| sum + *at);
        let middle = sum * (1.0 / hung.len().max(1) as f64);
        for (arm, above, at) in hung {
            // Each hand lands on its own side.
            let to = place + (at - middle) - at;
            let along = since(above).rotate_vec3(arm.tip - limbs.all[arm.upper].at);
            let turn = Quat::from_rotation_arc(along, to) * since(above);
            out.push(Turn {
                limb: arm.upper,
                pose: [now[above].0, turn * rest(arm.upper).0],
            });
            let Some((lower, bent)) = arm.lower else {
                continue;
            };
            out.push(Turn {
                limb: lower,
                pose: [rest(arm.upper).0, bent * rest(lower).0],
            });
        }
        if let Some(head) = self.head
            && let Some(above) = limbs.all[head].parent
        {
            let along = since(above).rotate_vec3(rest(head).1 - limbs.all[head].at);
            let up = along.try_normalize(1e-9).unwrap_or(Vec3::Y);
            let turn = Quat::from_rotation_arc(up, up - way * TUCK) * since(above);
            out.push(Turn {
                limb: head,
                pose: [now[above].0, turn * rest(head).0],
            });
        }
        out
    }
}
