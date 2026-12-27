//! A figure as a few solid limbs, for physics that lets it fall down.
//!
//! What hangs on a joint of the skeleton makes one limb, and what is too small for one, such as a
//! finger, belongs to the limb it hangs on. Each limb gets a simple shape around its part of the
//! surface, a share of the weight, and how far it bends against the limb above it: knees and elbows
//! one way only, the others within a cone.

use foundation::vec::DVec3;
use scene::gltf::GlbDocument;

use super::guard::Guard;
use super::legs::Legs;
use super::{Figure, plain_name};
use crate::AnimError;
use crate::dangle::Capsule;
use crate::math::{Mat4, Quat, Vec3};
use crate::skeleton::Pose;

/// A limb is at least this long, as a part of the longest side of the figure.
const SMALLEST: f64 = 0.095;
/// More limbs than this cost much and look no better.
const MOST: usize = 24;
/// A part of the surface that sticks out of the shape on each side.
const SPIKES: f64 = 0.02;
/// Wider than high by this much is a board and not round.
const FLAT: f64 = 2.2;
/// Radians that a knee has to be bent at rest to say which way it bends.
const BENT: f64 = 0.14;
/// Joints this near to each other are at one place, as a part of the longest side of the figure.
const ONE_PLACE: f64 = 0.02;
/// How far a knee or an elbow bends, in radians.
const KNEE: f64 = 2.4;

/// A turn and a place.
pub type Placed = (Quat, Vec3);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LimbShape {
    /// Along y. `half` is from the middle to the round end, and at least the radius.
    Capsule { radius: f64, half: f64 },
    /// Half its sides.
    Box(Vec3),
}

impl LimbShape {
    /// The same as a capsule, for a shape at a place.
    pub fn capsule(self, (turn, at): Placed) -> Capsule {
        let (way, radius) = match self {
            Self::Capsule { radius, half } => (Vec3::Y * (half - radius), radius),
            Self::Box(half) => {
                // Along its longest side, and as thick as the next.
                let mut sides = [(half.x, Vec3::X), (half.y, Vec3::Y), (half.z, Vec3::Z)];
                sides.sort_by(|a, b| b.0.total_cmp(&a.0));
                let [(long, way), (radius, _), _] = sides;
                (way * (long - radius), radius)
            }
        };
        let way = turn.rotate_vec3(way);
        Capsule {
            ends: [at - way, at + way],
            radius,
        }
    }

    pub fn volume(self) -> f64 {
        use std::f64::consts::PI;
        match self {
            Self::Capsule { radius, half } => {
                PI * radius * radius * (2.0 * (half - radius) + radius * 4.0 / 3.0)
            }
            Self::Box(half) => 8.0 * half.x * half.y * half.z,
        }
    }
}

/// How a limb moves against the one it hangs on, in radians from how the model rests. Axes are in
/// the space of the model at rest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Bend {
    /// Turning left about the axis.
    Hinge { axis: Vec3, limits: [f64; 2] },
    /// Leans every way by `swing`, and turns about the axis by `twist` both ways.
    Cone { axis: Vec3, swing: f64, twist: f64 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Limb {
    /// The joint of the skeleton that it follows.
    pub joint: usize,
    /// The limb that it hangs on, which comes before it.
    pub parent: Option<usize>,
    pub shape: LimbShape,
    /// Part of the weight of the figure.
    pub share: f64,
    pub bend: Bend,
    /// Where the joint is in the model at rest.
    pub at: Vec3,
    /// From the joint to the middle of the shape.
    middle: Placed,
}

/// All limbs of a figure.
#[derive(Clone, Debug, PartialEq)]
pub struct Limbs {
    pub all: Vec<Limb>,
    /// Where the shapes are in the model at rest.
    pub rest: Vec<Placed>,
    /// Which way the figure looks.
    pub front: Vec3,
    pub guard: Guard,
    /// `None` for whoever does not go on two legs with knees and feet.
    pub legs: Option<Legs>,
    /// Joints above the first limb that are where its joint is, and how they are next to that.
    with_first: Vec<(usize, Placed)>,
}

/// Part of the surface: points in the model at rest, and how much surface each stands for.
pub(super) type Skin = Vec<(Vec3, f64)>;

/// What names say about a joint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Trunk,
    Neck,
    Head,
    /// Between the trunk and an arm.
    Collar,
    UpperArm,
    LowerArm,
    Hand,
    UpperLeg,
    LowerLeg,
    Foot,
    Other,
}

fn role(name: &str) -> Role {
    let name = plain_name(name);
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    if has(&["forearm", "lowerarm", "lowarm", "elbow"]) {
        Role::LowerArm
    } else if has(&["hand", "wrist"]) {
        Role::Hand
    } else if has(&["thigh", "upleg", "upperleg"]) {
        Role::UpperLeg
    } else if has(&["calf", "shin", "lowerleg", "lowleg", "knee"]) {
        Role::LowerLeg
    } else if has(&["foot", "ankle"]) {
        Role::Foot
    } else if has(&["head"]) {
        Role::Head
    } else if has(&[
        "pelvis", "hips", "spine", "chest", "torso", "abdomen", "waist",
    ]) {
        Role::Trunk
    } else if has(&["neck"]) {
        Role::Neck
    } else if has(&["clavicle", "shoulder", "collar"]) {
        Role::Collar
    } else if has(&["arm"]) {
        Role::UpperArm
    } else if has(&["leg"]) {
        Role::LowerLeg
    } else {
        Role::Other
    }
}

/// Turns of all joints of a pose, and where they are. Sizes count for the places only.
pub(super) fn placed(figure: &Figure, pose: &Pose) -> Result<Vec<Placed>, AnimError> {
    let worlds = figure.skeleton.compute_world_transforms(pose)?;
    let mut out: Vec<Placed> = Vec::with_capacity(worlds.len());
    for ((joint, local), world) in (figure.skeleton.joints.iter())
        .zip(&pose.locals)
        .zip(&worlds)
    {
        let above = joint.parent.map_or(Quat::IDENTITY, |parent| out[parent].0);
        out.push(((above * local.rotation).normalized(), world.translation()));
    }
    Ok(out)
}

fn unit(v: Vec3) -> Option<Vec3> {
    v.try_normalize(1e-9)
}

/// Any direction across another one.
fn across(v: Vec3) -> Vec3 {
    let other = if v.x.abs() < 0.8 { Vec3::X } else { Vec3::Y };
    unit(v.cross(other)).unwrap_or(Vec3::Z)
}

/// The surface that each joint moves most.
fn surface(figure: &Figure, document: &GlbDocument) -> Result<Vec<Skin>, AnimError> {
    let joints = figure.skeleton.joints.len();
    let mut out: Vec<Skin> = vec![Vec::new(); joints];
    let matrices = figure.skin_matrices(&figure.skeleton.rest_pose())?;
    let mut first = Vec::with_capacity(document.skins.len());
    let mut count = 0;
    for skin in &document.skins {
        first.push(count);
        count += skin.joints.len();
    }
    for node in &document.nodes {
        let (Some(mesh), Some(skin)) = (node.mesh, node.skin) else {
            continue;
        };
        for part in &document.meshes[mesh].primitives {
            let point = |vertex: usize| {
                let bound = part
                    .joints
                    .get(vertex)?
                    .iter()
                    .zip(part.weights.get(vertex)?);
                let (slot, _) = bound.max_by(|a, b| a.1.total_cmp(b.1))?;
                let slot = first[skin] + usize::from(*slot);
                let at = part.positions.get(vertex)?.map(f64::from);
                let at = matrices.get(slot)?.transform_point(DVec3::from_array(at));
                Some((figure.skins[slot].0, at))
            };
            for corners in part.indices.as_chunks::<3>().0 {
                let [Some(a), Some(b), Some(c)] = corners.map(|corner| point(corner as usize))
                else {
                    continue;
                };
                // Corners and middle weighed like this stand for the whole triangle.
                let size = (b.1 - a.1).cross(c.1 - a.1).length() / 24.0;
                let middle = (a.0, (a.1 + b.1 + c.1) * (1.0 / 3.0));
                for ((joint, at), size) in [(a, size), (b, size), (c, size), (middle, 9.0 * size)] {
                    if at.is_finite() && size > 0.0 {
                        out[joint].push((at, size));
                    }
                }
            }
        }
    }
    Ok(out)
}

fn middle_of(skin: &Skin) -> Vec3 {
    let all: f64 = skin.iter().map(|(_, size)| size).sum();
    let sum = skin
        .iter()
        .fold(Vec3::ZERO, |sum, (at, size)| sum + *at * *size);
    sum * (1.0 / all.max(1e-12))
}

/// From where to where a surface reaches along a direction, without its spikes.
pub(super) fn reach(skin: &Skin, along: Vec3) -> [f64; 2] {
    let mut ways: Vec<(f64, f64)> = skin
        .iter()
        .map(|(at, size)| (at.dot(along), *size))
        .collect();
    ways.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let all: f64 = ways.iter().map(|(_, size)| size).sum();
    let end = |from_top: bool| {
        let mut left = all * SPIKES;
        let step = |at: usize| ways[if from_top { ways.len() - 1 - at } else { at }];
        let inside = (0..ways.len()).map(step).find(|(_, size)| {
            left -= size;
            left <= 0.0
        });
        inside.map_or(0.0, |(way, _)| way)
    };
    [end(false), end(true)]
}

/// Three directions across each other in which a surface reaches far, less far and least.
fn directions(skin: &Skin) -> [Vec3; 3] {
    let middle = middle_of(skin);
    let mut m = [[0.0_f64; 3]; 3];
    for (at, size) in skin {
        let v = (*at - middle).to_array();
        for (row, a) in m.iter_mut().zip(v) {
            for (cell, b) in row.iter_mut().zip(v) {
                *cell += a * b * size;
            }
        }
    }
    // Jacobi: turns the matrix until only its diagonal is left.
    let mut axes = [Vec3::X, Vec3::Y, Vec3::Z];
    for _ in 0..24 {
        for (p, q) in [(0, 1), (0, 2), (1, 2)] {
            if m[p][q].abs() < 1e-14 {
                continue;
            }
            let angle = 0.5 * (2.0 * m[p][q]).atan2(m[p][p] - m[q][q]);
            let (sin, cos) = angle.sin_cos();
            for row in &mut m {
                let (a, b) = (row[p], row[q]);
                (row[p], row[q]) = (a * cos + b * sin, b * cos - a * sin);
            }
            let (a, b) = (m[p], m[q]);
            for k in 0..3 {
                (m[p][k], m[q][k]) = (a[k] * cos + b[k] * sin, b[k] * cos - a[k] * sin);
            }
            let (a, b) = (axes[p], axes[q]);
            (axes[p], axes[q]) = (a * cos + b * sin, b * cos - a * sin);
        }
    }
    let long = |axis: &Vec3| {
        let [low, high] = reach(skin, *axis);
        high - low
    };
    axes.sort_by(|a, b| long(b).total_cmp(&long(a)));
    axes
}

/// A shape around a surface, and where it is.
fn fit(skin: &Skin, smallest: f64) -> (LimbShape, Placed) {
    let [long, wide, _] = directions(skin);
    // The capsule stands along y, and the three go round to the right.
    let axes = [wide, long, wide.cross(long)].map(|axis| unit(axis).unwrap_or(Vec3::Y));
    let ends = axes.map(|axis| reach(skin, axis));
    let half = ends.map(|[low, high]| ((high - low) * 0.5).max(smallest * 0.1));
    let middle = (axes.iter().zip(ends)).fold(Vec3::ZERO, |sum, (axis, [low, high])| {
        sum + *axis * ((low + high) * 0.5)
    });
    let shape = if half[0] > half[2] * FLAT {
        LimbShape::Box(Vec3::from_array(half))
    } else {
        let sum = skin.iter().fold((0.0, 0.0), |(sum, all), (at, size)| {
            let away = *at - middle;
            let away = away - axes[1] * away.dot(axes[1]);
            (sum + away.length() * size, all + size)
        });
        let radius = (sum.0 / sum.1).min(half[1]);
        LimbShape::Capsule {
            radius,
            half: half[1],
        }
    };
    let mut turn = Mat4::IDENTITY;
    for (column, axis) in turn.cols.iter_mut().zip(axes) {
        *column = [axis.x, axis.y, axis.z, 0.0];
    }
    (shape, (turn.to_rotation_quat().normalized(), middle))
}

impl Figure {
    /// `None` for a figure without a surface to put shapes around, or one that is squeezed by what
    /// is above its skeleton. `document` is the one that this was made of.
    pub fn limbs(&self, document: &GlbDocument) -> Result<Option<Limbs>, AnimError> {
        self.limbs_without(document, |_| false)
    }

    /// Like [`Self::limbs`], as if the figure had no surface on some of its joints: a body without
    /// its cape and its hair.
    pub fn limbs_without(
        &self,
        document: &GlbDocument,
        without: impl Fn(usize) -> bool,
    ) -> Result<Option<Limbs>, AnimError> {
        if self.above.iter().any(|above| *above != Mat4::IDENTITY) {
            return Ok(None);
        }
        let joints = &self.skeleton.joints;
        let rest = placed(self, &self.skeleton.rest_pose())?;
        let mut skins = surface(self, document)?;
        for (joint, skin) in skins.iter_mut().enumerate() {
            if without(joint) {
                skin.clear();
            }
        }
        let points = || skins.iter().flatten().map(|(at, _)| *at);
        let Some(first) = points().next() else {
            return Ok(None);
        };
        let (low, high) = points().fold((first, first), |(low, high), at| {
            let pick = |a: Vec3, b: Vec3, f: fn(f64, f64) -> f64| {
                Vec3::new(f(a.x, b.x), f(a.y, b.y), f(a.z, b.z))
            };
            (pick(low, at, f64::min), pick(high, at, f64::max))
        });
        let size = (high - low).to_array().into_iter().fold(0.0, f64::max);
        if size <= 0.0 {
            return Ok(None);
        }

        let mut smallest = size * SMALLEST;
        let (owner, skins) = loop {
            let (owner, skins) = self.gather(&skins, &rest, smallest);
            if skins.iter().filter(|skin| !skin.is_empty()).count() <= MOST {
                break (owner, skins);
            }
            smallest *= 1.25;
        };
        let mut index = vec![None; joints.len()];
        let mut all: Vec<Limb> = Vec::new();
        for joint in 0..joints.len() {
            if owner[joint] != Some(joint) {
                continue;
            }
            let above = joints[joint].parent.and_then(|parent| owner[parent]);
            index[joint] = Some(all.len());
            let (shape, at) = fit(&skins[joint], smallest);
            let back = rest[joint].0.conjugate();
            all.push(Limb {
                joint,
                parent: above.and_then(|above| index[above]),
                shape,
                share: shape.volume(),
                bend: Bend::Cone {
                    axis: Vec3::Y,
                    swing: 0.0,
                    twist: 0.0,
                },
                at: rest[joint].1,
                middle: (
                    (back * at.0).normalized(),
                    back.rotate_vec3(at.1 - rest[joint].1),
                ),
            });
        }
        let weight: f64 = all.iter().map(|limb| limb.share).sum();
        for limb in &mut all {
            limb.share /= weight;
        }
        let middles: Vec<Vec3> = all
            .iter()
            .map(|limb| middle_of(&skins[limb.joint]))
            .collect();
        let (front, shins) = self.bends(&mut all, &middles, low.y);
        let legs = Legs::new(&self.skeleton, &rest, (&all, &skins), &shins, low.y, front);
        // The skeletons of 3ds Max have a joint of their own above the pelvis, at the same place.
        let with_first = all.first().map_or_else(Vec::new, |first| {
            let (turn, at) = rest[first.joint];
            let back = turn.conjugate();
            std::iter::successors(joints[first.joint].parent, |above| joints[*above].parent)
                .map(|above| (above, rest[above]))
                .take_while(|(_, own)| (own.1 - at).length() < size * ONE_PLACE)
                .map(|(above, own)| (above, (back * own.0, back.rotate_vec3(own.1 - at))))
                .collect()
        });
        let rest: Vec<Placed> = all
            .iter()
            .map(|limb| limb.shape_at(rest[limb.joint]))
            .collect();
        let is = |limb: usize, one: Role| role(&joints[all[limb].joint].name) == one;
        let is_arm = |limb| is(limb, Role::UpperArm);
        let guard = Guard::new(&all, &rest, is_arm, |limb| is(limb, Role::Head));
        Ok(Some(Limbs {
            all,
            rest,
            front,
            guard,
            legs,
            with_first,
        }))
    }

    /// Joints that are no limbs of their own, however long they are: collar bones, and a neck that
    /// the arms hang on. All of that is part of the chest, or one arm would hang on something else
    /// than the other.
    fn shoulders(&self) -> Vec<bool> {
        let joints = &self.skeleton.joints;
        let roles: Vec<Role> = joints.iter().map(|joint| role(&joint.name)).collect();
        let mut carries = vec![false; joints.len()];
        // Children come after what they hang on.
        for joint in (0..joints.len()).rev() {
            if let Some(parent) = joints[joint].parent {
                carries[parent] |= carries[joint] || roles[joint] == Role::UpperArm;
            }
        }
        (roles.iter().zip(carries))
            .map(|(role, carries)| carries && matches!(role, Role::Collar | Role::Neck))
            .collect()
    }

    /// The joint whose limb each joint belongs to, and the surface of every limb. What is short
    /// goes to what it hangs on.
    fn gather(
        &self,
        skins: &[Skin],
        rest: &[Placed],
        smallest: f64,
    ) -> (Vec<Option<usize>>, Vec<Skin>) {
        let joints = &self.skeleton.joints;
        let mut skins = skins.to_vec();
        let mut stays = vec![false; joints.len()];
        let shoulders = self.shoulders();
        // Children come after what they hang on.
        for joint in (0..joints.len()).rev() {
            if skins[joint].is_empty() {
                continue;
            }
            let away = middle_of(&skins[joint]) - rest[joint].1;
            let along = unit(away).unwrap_or(Vec3::Y);
            let [low, high] = reach(&skins[joint], along);
            match joints[joint].parent {
                Some(parent) if high - low < smallest || shoulders[joint] => {
                    let small = std::mem::take(&mut skins[joint]);
                    skins[parent].extend(small);
                }
                _ => stays[joint] = true,
            }
        }
        let mut owner: Vec<Option<usize>> = Vec::with_capacity(joints.len());
        for (joint, stays) in stays.into_iter().enumerate() {
            let above = joints[joint].parent.and_then(|parent| owner[parent]);
            owner.push(if stays { Some(joint) } else { above });
        }
        (owner, skins)
    }

    /// Finds out how each limb bends. Returns where the front of the figure is, and the limbs below
    /// a knee.
    fn bends(&self, all: &mut [Limb], middles: &[Vec3], ground: f64) -> (Vec3, Vec<usize>) {
        let roles: Vec<Role> = (all.iter())
            .map(|limb| role(&self.skeleton.joints[limb.joint].name))
            .collect();
        let below: Vec<Vec<usize>> = (0..all.len())
            .map(|limb| {
                let hangs = |other: &usize| all[*other].parent == Some(limb);
                (0..all.len()).filter(hangs).collect()
            })
            .collect();
        let highest = all.iter().map(|limb| limb.at.y).fold(ground, f64::max);
        // The two places that make up a limb: its joint and where the next one hangs on it.
        let end = |limb: usize| match below[limb][..] {
            [next] => all[next].at,
            _ => middles[limb],
        };
        let along = |limb: usize| unit(end(limb) - all[limb].at).unwrap_or(-Vec3::Y);

        let above = |limb: usize| all[limb].parent.map(|parent| roles[parent]);
        let by_name = |limb: usize| {
            matches!(
                (above(limb), roles[limb]),
                (Some(Role::UpperLeg), Role::LowerLeg) | (Some(Role::UpperArm), Role::LowerArm)
            )
        };
        let named = (0..all.len()).any(by_name);
        // Legs and arms come in pairs, unlike a neck or a tail.
        let paired = |limb: usize| {
            let near = (highest - ground) * 0.03;
            (0..all.len()).any(|other| {
                let off = all[other].at - all[limb].at;
                all[other].parent != all[limb].parent
                    && off.y.abs() < near
                    && off.length() > near
                    && below[other].len() == below[limb].len()
            })
        };
        // Without names it is the second of two or three limbs that hang on each other.
        let by_place = |limb: usize| {
            let Some(upper) = all[limb].parent else {
                return false;
            };
            let Some(trunk) = all[upper].parent else {
                return false;
            };
            let ends = match below[limb][..] {
                [] => true,
                [last] => below[last].is_empty(),
                _ => false,
            };
            below[trunk].len() > 1 && below[upper].len() == 1 && ends && paired(limb)
        };
        let knees: Vec<bool> = (0..all.len())
            .map(|limb| if named { by_name(limb) } else { by_place(limb) })
            .collect();
        let is_leg = |limb: usize| match roles[limb] {
            Role::LowerLeg => true,
            Role::LowerArm => false,
            _ => end(limb).y < ground + (highest - ground) * 0.3,
        };

        // Toes point to the front.
        let mut front = Vec3::ZERO;
        for limb in 0..all.len() {
            let foot = match all[limb].parent {
                Some(parent) if knees[parent] => is_leg(parent),
                _ => roles[limb] == Role::Foot,
            };
            if foot {
                let toes = middles[limb] - all[limb].at;
                front += Vec3::new(toes.x, 0.0, toes.z);
            }
        }
        // Otherwise it looks where things in a level look.
        let front = unit(front).unwrap_or(-Vec3::Z);

        let bends: Vec<Bend> = (0..all.len())
            .map(|limb| {
                let axis = along(limb);
                let Some(parent) = all[limb].parent else {
                    return Bend::Cone {
                        axis,
                        swing: 0.0,
                        twist: 0.0,
                    };
                };
                if knees[limb] {
                    let upper = unit(all[limb].at - all[parent].at).unwrap_or(axis);
                    let to = if is_leg(limb) { -front } else { front };
                    let bent = upper.cross(axis);
                    let angle = bent.length().atan2(upper.dot(axis));
                    // Where the lower part goes when it bends on in the same direction.
                    let goes = unit(bent).map(|bent| bent.cross(axis));
                    if let (Some(bent), Some(goes)) = (unit(bent), goes)
                        && angle > BENT
                        && (!named || goes.dot(to) > 0.0)
                    {
                        return Bend::Hinge {
                            axis: bent,
                            limits: [-angle, KNEE - angle],
                        };
                    }
                    let to = to - axis * to.dot(axis);
                    let axis = unit(axis.cross(to)).unwrap_or_else(|| across(axis));
                    return Bend::Hinge {
                        axis,
                        limits: [-0.05, KNEE],
                    };
                }
                let (swing, twist) = match roles[limb] {
                    _ if knees[parent] => (0.7, 0.3),
                    Role::Trunk | Role::Neck => (0.35, 0.3),
                    Role::Head => (0.7, 0.7),
                    Role::UpperArm => (1.6, 0.8),
                    Role::UpperLeg => (1.1, 0.4),
                    Role::Hand | Role::Foot => (0.7, 0.3),
                    // Legs and arms that have only one limb, and everything unknown.
                    Role::LowerArm | Role::LowerLeg | Role::Collar | Role::Other => (0.9, 0.5),
                };
                Bend::Cone { axis, swing, twist }
            })
            .collect();
        let shins = (0..all.len()).filter(|limb| knees[*limb] && is_leg(*limb));
        let shins = shins.collect();
        for (limb, bend) in all.iter_mut().zip(bends) {
            limb.bend = bend;
        }
        (front, shins)
    }
}

impl Limb {
    pub(super) fn shape_at(&self, joint: Placed) -> Placed {
        (
            (joint.0 * self.middle.0).normalized(),
            joint.1 + joint.0.rotate_vec3(self.middle.1),
        )
    }

    pub(super) fn joint_at(&self, shape: Placed) -> Placed {
        let turn = (shape.0 * self.middle.0.conjugate()).normalized();
        (turn, shape.1 - turn.rotate_vec3(self.middle.1))
    }
}

impl Limbs {
    /// Where the shapes are in the model for a pose of the figure.
    pub fn placed(&self, figure: &Figure, pose: &Pose) -> Result<Vec<Placed>, AnimError> {
        let joints = placed(figure, pose)?;
        let all = self.all.iter();
        Ok(all.map(|limb| limb.shape_at(joints[limb.joint])).collect())
    }

    /// How the joint of a limb is turned in the model at rest.
    pub(super) fn turned_at_rest(&self, limb: usize) -> Quat {
        self.all[limb].joint_at(self.rest[limb]).0
    }

    /// The limb that is closest to a place.
    pub fn nearest(&self, shapes: &[Placed], at: Vec3) -> usize {
        let away = |(limb, (turn, middle)): (&Limb, &Placed)| {
            let v = turn.conjugate().rotate_vec3(at - *middle);
            match limb.shape {
                LimbShape::Capsule { radius, half } => {
                    let straight = half - radius;
                    let along = v.y - v.y.clamp(-straight, straight);
                    Vec3::new(v.x, along, v.z).length() - radius
                }
                LimbShape::Box(half) => {
                    let off = |v: f64, half: f64| v.abs() - half;
                    let [x, y, z] = [off(v.x, half.x), off(v.y, half.y), off(v.z, half.z)];
                    let out = Vec3::new(x.max(0.0), y.max(0.0), z.max(0.0)).length();
                    out + x.max(y).max(z).min(0.0)
                }
            }
        };
        let all = self.all.iter().zip(shapes).map(away).enumerate();
        let nearest = all.min_by(|a, b| a.1.total_cmp(&b.1));
        nearest.map_or(0, |(limb, _)| limb)
    }

    /// The axis of a knee or an elbow in the space of the figure, and how far it is bent from how
    /// the model rests. `None` for what does not bend like that.
    pub fn hinge(&self, limb: usize, shapes: &[Placed]) -> Option<(Vec3, f64)> {
        let one = self.all.get(limb)?;
        let (Bend::Hinge { axis, .. }, Some(parent)) = (one.bend, one.parent) else {
            return None;
        };
        let since = |limb: usize| Some(shapes.get(limb)?.0 * self.rest[limb].0.conjugate());
        let (above, own) = (since(parent)?, since(limb)?);
        let bent = above.conjugate() * own;
        let sine = Vec3::new(bent.x, bent.y, bent.z).dot(axis);
        let angle = 2.0 * (sine * bent.w.signum()).atan2(bent.w.abs());
        Some((above.rotate_vec3(axis), angle))
    }

    /// Turns a pose so that the limbs are at `shapes`. Bones keep their length, so what hangs on
    /// another limb is only turned. Joints without a limb keep their place in what they hang on,
    /// except for those that are where the first limb begins: they stay with it.
    pub fn pose(
        &self,
        figure: &Figure,
        shapes: &[Placed],
        pose: &mut Pose,
    ) -> Result<(), AnimError> {
        let joints = &figure.skeleton.joints;
        if pose.locals.len() != joints.len() || shapes.len() != self.all.len() {
            return Err(AnimError::InvalidInput(
                "limbs: they do not belong to this pose".to_owned(),
            ));
        }
        let mut limb_of = vec![None; joints.len()];
        for (at, limb) in self.all.iter().enumerate() {
            limb_of[limb.joint] = Some(at);
        }
        let mut worlds: Vec<(Quat, Mat4)> = Vec::with_capacity(joints.len());
        for (i, joint) in joints.iter().enumerate() {
            let (turn, above) = joint
                .parent
                .map_or((Quat::IDENTITY, Mat4::IDENTITY), |parent| worlds[parent]);
            let local = &mut pose.locals[i];
            if let Some((_, own)) = self.with_first.iter().find(|(joint, _)| *joint == i) {
                let first = self.all[0].joint_at(shapes[0]);
                local.rotation = (turn.conjugate() * first.0 * own.0).normalized();
                let at = first.1 + first.0.rotate_vec3(own.1);
                local.translation = above.inverse()?.transform_point(at);
            } else if let Some(limb) = limb_of[i] {
                let limb: (&Limb, Placed) = (&self.all[limb], shapes[limb]);
                let wanted = limb.0.joint_at(limb.1);
                local.rotation = (turn.conjugate() * wanted.0).normalized();
                if limb.0.parent.is_none() {
                    local.translation = above.inverse()?.transform_point(wanted.1);
                }
            }
            worlds.push((
                (turn * local.rotation).normalized(),
                above.mul_mat(local.to_matrix()),
            ));
        }
        Ok(())
    }
}
