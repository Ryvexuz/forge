//! What moves in a glTF file: its skeleton, its skins and its clips.
//!
//! A joint is any node that a skin or a clip moves, so doors and windmills without a skin have a
//! skeleton too.

use std::collections::BTreeMap;

use scene::gltf::{GlbDocument, GlbInterpolation, GlbTrack, GlbTrackValues};

use crate::AnimError;
use crate::clip::{CubicKey, SampledClip, SampledJointTrack, TrackKeys};
use crate::math::{Mat4, Quat, Transform, Vec3};
use crate::retarget::Retargeter;
use crate::skeleton::{Joint, Pose, Skeleton};

#[derive(Clone, Debug)]
pub struct Figure {
    /// Joints have names that differ.
    pub skeleton: Skeleton,
    /// For each joint, what of the nodes above the skeleton is not part of its topmost joint. That
    /// is only something if they stretch it unevenly. No clip moves them.
    above: Vec<Mat4>,
    /// The joints of all skins of the file, one skin after the other, with the matrix from the mesh
    /// at rest to the joint.
    skins: Vec<(usize, Mat4)>,
    pub clips: Vec<SampledClip>,
}

fn from_rows(rows: &[[f64; 4]; 4]) -> Mat4 {
    Mat4 {
        cols: std::array::from_fn(|c| std::array::from_fn(|r| rows[r][c])),
    }
}

fn vec3(v: [f32; 3]) -> Vec3 {
    Vec3::new(v[0].into(), v[1].into(), v[2].into())
}

fn quat(v: [f32; 4]) -> Quat {
    Quat::new(v[0].into(), v[1].into(), v[2].into(), v[3].into())
}

/// Nodes above the skeleton that go into its topmost joint, so that this one counts in metres with
/// y up, whatever the file does inside.
#[derive(Clone, Copy)]
struct Hanger {
    turn: Quat,
    at: Vec3,
    size: f64,
}

impl Hanger {
    /// `None` if a joint could not say the same.
    fn of(m: Mat4) -> Option<Self> {
        let side = |c: usize| {
            let [x, y, z, _] = m.cols[c];
            Vec3::new(x, y, z)
        };
        let (x, y, z) = (side(0), side(1), side(2));
        let size = x.length();
        let near = |a: f64, b: f64| (a - b).abs() <= 1e-4 * size * size;
        (size > 0.0
            && near(y.dot(y), size * size)
            && near(z.dot(z), size * size)
            && near(x.dot(y), 0.0)
            && near(y.dot(z), 0.0)
            && near(x.dot(z), 0.0)
            && x.cross(y).dot(z) > 0.0)
            .then(|| Self {
                turn: m.to_rotation_quat(),
                at: m.translation(),
                size,
            })
    }

    fn way(self, v: Vec3) -> Vec3 {
        self.turn.rotate_vec3(v * self.size)
    }
}

const NO_HANGER: Hanger = Hanger {
    turn: Quat::IDENTITY,
    at: Vec3::ZERO,
    size: 1.0,
};

fn keys<const N: usize, T: Copy>(
    track: &GlbTrack,
    values: &[[f32; N]],
    read: impl Fn([f32; N]) -> T,
    settle: impl Fn(T) -> T,
) -> TrackKeys<T> {
    let times = track.times.iter().map(|t| f64::from(*t));
    let plain = || {
        let values = values.iter().map(|v| settle(read(*v)));
        times.clone().zip(values).collect()
    };
    match track.interpolation {
        GlbInterpolation::Linear => TrackKeys::Linear(plain()),
        GlbInterpolation::Step => TrackKeys::Step(plain()),
        GlbInterpolation::CubicSpline => {
            let keys = values.as_chunks::<3>().0.iter().map(|key| CubicKey {
                in_tangent: read(key[0]),
                value: settle(read(key[1])),
                out_tangent: read(key[2]),
            });
            TrackKeys::CubicSpline(times.zip(keys).collect())
        }
    }
}

impl Figure {
    /// `None` if nothing in the file moves. Skins count in the order of the document, so a
    /// document that goes to a renderer has to be the same one.
    pub fn from_gltf(document: &GlbDocument) -> Result<Option<Self>, AnimError> {
        let nodes = &document.nodes;
        let mut is_joint = vec![false; nodes.len()];
        for joint in document.skins.iter().flat_map(|skin| &skin.joints) {
            is_joint[*joint] = true;
        }
        for track in document.animations.iter().flat_map(|a| &a.tracks) {
            is_joint[track.node] |= !matches!(track.values, GlbTrackValues::MorphWeights(_));
        }
        // What lies between two joints is one too.
        let marked = is_joint.clone();
        for start in (0..nodes.len()).filter(|n| marked[*n]) {
            let above = |n: &usize| nodes[*n].parent;
            let way = || std::iter::successors(nodes[start].parent, above);
            if let Some(count) = way().position(|n| marked[n]) {
                way().take(count).for_each(|n| is_joint[n] = true);
            }
        }

        // Parents come first.
        let depth = |n: usize| std::iter::successors(Some(n), |n| nodes[*n].parent).count();
        let mut order: Vec<(usize, usize)> = (0..nodes.len())
            .filter(|n| is_joint[*n])
            .map(|n| (depth(n), n))
            .collect();
        if order.is_empty() {
            return Ok(None);
        }
        order.sort_unstable();
        let mut joint_of = vec![usize::MAX; nodes.len()];
        for (joint, (_, node)) in order.iter().enumerate() {
            joint_of[*node] = joint;
        }

        let mut joints: Vec<Joint> = Vec::with_capacity(order.len());
        let mut above: Vec<Mat4> = Vec::with_capacity(order.len());
        let mut hangers: Vec<Hanger> = Vec::with_capacity(order.len());
        let mut taken = std::collections::BTreeSet::new();
        for &(_, node) in &order {
            let known = &nodes[node];
            let base = known.name.clone().unwrap_or_else(|| format!("node {node}"));
            let mut name = base.clone();
            let mut copy = 2;
            while !taken.insert(name.clone()) {
                name = format!("{base} ({copy})");
                copy += 1;
            }
            let parent = known.parent.map(|n| joint_of[n]);
            let parent = parent.filter(|joint| *joint != usize::MAX);
            let outer = known.parent.filter(|_| parent.is_none());
            let outer = outer.map_or(Mat4::IDENTITY, |n| from_rows(&nodes[n].world_matrix));
            let hanger = Hanger::of(outer);
            above.push(match (parent, hanger) {
                (Some(joint), _) => above[joint],
                (None, Some(_)) => Mat4::IDENTITY,
                (None, None) => outer,
            });
            let hanger = hanger.unwrap_or(NO_HANGER);
            hangers.push(hanger);
            joints.push(Joint {
                name,
                parent,
                rest: Transform {
                    translation: hanger.at + hanger.way(vec3(known.place.translation)),
                    rotation: (hanger.turn * quat(known.place.rotation).normalized()).normalized(),
                    scale: vec3(known.place.scale) * hanger.size,
                },
                inverse_bind: Mat4::IDENTITY,
            });
        }
        let mut skins = Vec::new();
        for skin in &document.skins {
            for (node, bind) in skin.joints.iter().zip(&skin.inverse_bind) {
                skins.push((joint_of[*node], from_rows(bind)));
            }
        }

        let mut names = std::collections::BTreeSet::new();
        let mut clips = Vec::new();
        for (index, animation) in document.animations.iter().enumerate() {
            let mut tracks: Vec<Option<SampledJointTrack>> = vec![None; joints.len()];
            let mut duration = 0.0_f64;
            for track in &animation.tracks {
                let end = track.times.last().copied().unwrap_or(0.0);
                duration = duration.max(end.into());
                let Some(slot) = tracks.get_mut(joint_of[track.node]) else {
                    continue;
                };
                let slot = slot.get_or_insert_with(|| SampledJointTrack {
                    joint_name: joints[joint_of[track.node]].name.clone(),
                    translation: None,
                    rotation: None,
                    scale: None,
                });
                let hanger = hangers[joint_of[track.node]];
                match &track.values {
                    GlbTrackValues::Translation(v) => {
                        let way = |v| hanger.way(vec3(v));
                        slot.translation = Some(keys(track, v, way, |v| hanger.at + v));
                    }
                    GlbTrackValues::Rotation(v) => {
                        let turn = |v| hanger.turn * quat(v);
                        slot.rotation = Some(keys(track, v, turn, Quat::normalized));
                    }
                    GlbTrackValues::Scale(v) => {
                        let scale = |v| vec3(v) * hanger.size;
                        slot.scale = Some(keys(track, v, scale, |v| v));
                    }
                    GlbTrackValues::MorphWeights(_) => {}
                }
            }
            let base = match &animation.name {
                Some(name) => name.clone(),
                None => format!("clip {index}"),
            };
            let mut name = base.clone();
            let mut copy = 2;
            while !names.insert(name.clone()) {
                name = format!("{base} ({copy})");
                copy += 1;
            }
            clips.push(SampledClip {
                name,
                duration,
                tracks: tracks.into_iter().flatten().collect(),
            });
        }
        Ok(Some(Self {
            skeleton: Skeleton::new(joints)?,
            above,
            skins,
            clips,
        }))
    }

    /// What goes before the place of a joint in the skeleton to have it in the model.
    pub fn above(&self, joint: usize) -> Mat4 {
        self.above.get(joint).copied().unwrap_or(Mat4::IDENTITY)
    }

    /// For each joint of each skin, the matrix that takes the mesh at rest to where `pose` has it.
    pub fn skin_matrices(&self, pose: &Pose) -> Result<Vec<Mat4>, AnimError> {
        let world = self.skeleton.compute_world_transforms(pose)?;
        let place =
            |&(joint, bind): &(usize, Mat4)| self.above[joint].mul_mat(world[joint]).mul_mat(bind);
        Ok(self.skins.iter().map(place).collect())
    }
}

/// Times per second at which a clip is taken over to another skeleton.
const RATE: f64 = 60.0;

/// What a joint is called without what differs between programs.
fn plain_name(name: &str) -> String {
    let name = name.rsplit(':').next().unwrap_or(name);
    let letters = name.chars().filter(|c| !matches!(c, '_' | '-' | '.' | ' '));
    letters.flat_map(char::to_lowercase).collect()
}

/// A skeleton in metres and without scales, as [`Retargeter`] takes it, with the way there and
/// back.
struct Plain {
    skeleton: Skeleton,
    /// For a joint without a parent, where it hangs, and for each joint, the size of what hangs on
    /// its parent.
    above: Vec<(Quat, Vec3)>,
    size: Vec<f64>,
}

impl Plain {
    fn new(figure: &Figure) -> Self {
        let from = &figure.skeleton.joints;
        let mut out = Self {
            skeleton: figure.skeleton.clone(),
            above: Vec::with_capacity(from.len()),
            size: Vec::with_capacity(from.len()),
        };
        for (i, joint) in from.iter().enumerate() {
            let (above, size) = match joint.parent {
                Some(parent) => {
                    let scale = from[parent].rest.scale;
                    let own = (scale.x * scale.y * scale.z).abs().cbrt();
                    ((Quat::IDENTITY, Vec3::ZERO), out.size[parent] * own)
                }
                None => {
                    let above = figure.above[i];
                    let side = |c: usize| {
                        let [x, y, z, _] = above.cols[c];
                        Vec3::new(x, y, z).length()
                    };
                    let size = (side(0) * side(1) * side(2)).cbrt();
                    ((above.to_rotation_quat(), above.translation()), size)
                }
            };
            out.above.push(above);
            out.size.push(size);
        }
        let mut rest = figure.skeleton.rest_pose();
        out.flatten(&mut rest);
        for (joint, local) in out.skeleton.joints.iter_mut().zip(rest.locals) {
            joint.rest = local;
        }
        out
    }

    fn flatten(&self, pose: &mut Pose) {
        for (i, local) in pose.locals.iter_mut().enumerate() {
            let (turn, at) = self.above[i];
            local.translation = at + turn.rotate_vec3(local.translation * self.size[i]);
            local.rotation = (turn * local.rotation).normalized();
            local.scale = Vec3::ONE;
        }
    }

    /// Lets the figure stand with its lowest joint on the ground.
    fn put_down(&mut self, lift: f64) {
        let lowest = self.heights().into_iter().fold(f64::INFINITY, f64::min);
        for (joint, above) in self.skeleton.joints.iter_mut().zip(&mut self.above) {
            if joint.parent.is_none() {
                joint.rest.translation.y += lift - lowest;
                above.1.y += lift - lowest;
            }
        }
    }

    fn heights(&self) -> Vec<f64> {
        let world = self
            .skeleton
            .compute_world_transforms(&self.skeleton.rest_pose());
        // The rest pose always fits.
        let world = world.unwrap_or_default();
        world.into_iter().map(|m| m.translation().y).collect()
    }

    /// The way back from [`Self::flatten`] for one joint.
    fn unflatten(&self, i: usize, local: Transform) -> (Vec3, Quat) {
        let (turn, at) = self.above[i];
        let back = turn.conjugate();
        let size = if self.size[i] > 0.0 {
            self.size[i]
        } else {
            1.0
        };
        (
            back.rotate_vec3(local.translation - at) * (1.0 / size),
            (back * local.rotation).normalized(),
        )
    }
}

impl Figure {
    /// Takes a clip of another figure over to this one. `joints` pairs names of joints there with
    /// those here; what is not in it goes by [`GraphDef::joints`](crate::graph_def::GraphDef).
    pub fn adopt(
        &self,
        clip: &SampledClip,
        from: &Self,
        joints: &BTreeMap<String, String>,
    ) -> Result<SampledClip, AnimError> {
        let (theirs, ours) = (&from.skeleton.joints, &self.skeleton.joints);
        if joints.is_empty() && self.shares_skeleton(from) {
            let mut out = clip.clone();
            // What this figure does not have hangs on nothing here.
            out.tracks
                .retain(|track| self.skeleton.joint_index(&track.joint_name).is_some());
            return Ok(out);
        }
        for name in joints.values() {
            if self.skeleton.joint_index(name).is_none() {
                return Err(AnimError::InvalidInput(format!(
                    "`joints` names `{name}`, which the figure does not have"
                )));
            }
        }
        let mut pairs: Vec<Option<usize>> = vec![None; ours.len()];
        for (at, joint) in theirs.iter().enumerate() {
            let here = match joints.get(&joint.name) {
                Some(name) => self.skeleton.joint_index(name),
                None => {
                    let plain = plain_name(&joint.name);
                    let same = |other: &Joint| {
                        plain_name(&other.name) == plain
                            && !joints.values().any(|n| *n == other.name)
                    };
                    ours.iter().position(same)
                }
            };
            // The first of several goes, which is the one closest to the root.
            if let Some(slot) = here.map(|here| &mut pairs[here]) {
                slot.get_or_insert(at);
            }
        }
        // The hips are where the mapped joints first part.
        let mut branches = vec![0; ours.len()];
        for i in (0..ours.len()).filter(|i| pairs[*i].is_some()) {
            let mut above = ours[i].parent;
            while let Some(parent) = above {
                if pairs[parent].is_some() {
                    branches[parent] += 1;
                    break;
                }
                above = ours[parent].parent;
            }
        }
        let mapped = || (0..ours.len()).filter(|i| pairs[*i].is_some());
        let hips = mapped()
            .find(|i| branches[*i] > 1)
            .or_else(|| mapped().next());
        let Some((hips, from_hips)) = hips.and_then(|hips| Some((hips, pairs[hips]?))) else {
            let name = |joints: &[Joint]| joints.first().map_or(String::new(), |j| j.name.clone());
            return Err(AnimError::InvalidInput(format!(
                "the clip `{}` was made for another skeleton, and no joint has the same name \
                 (`{}` there, `{}` here); say with `joints` which belong together",
                clip.name,
                name(theirs),
                name(ours),
            )));
        };

        let (mut source, mut target) = (Plain::new(from), Plain::new(self));
        source.put_down(0.0);
        target.put_down(0.0);
        let least = source.heights()[from_hips].min(target.heights()[hips]);
        if least < 1e-3 {
            // Nothing stands below the hips to measure the figures by.
            source.put_down(1.0);
            target.put_down(1.0);
        }
        let names: Vec<(&str, &str)> = (mapped())
            .filter_map(|i| Some((theirs[pairs[i]?].name.as_str(), ours[i].name.as_str())))
            .collect();
        let hips_names = (theirs[from_hips].name.as_str(), ours[hips].name.as_str());
        let mut retargeter =
            Retargeter::new(&source.skeleton, &target.skeleton, &names, Some(hips_names))?;
        retargeter.match_stance();

        let travels = |i: usize| {
            pairs[i].is_some() && {
                let mut below = Some(hips);
                std::iter::from_fn(|| {
                    let now = below?;
                    below = ours[now].parent;
                    Some(now)
                })
                .any(|n| n == i)
            }
        };
        let frames = (clip.duration * RATE).ceil().max(1.0) as usize;
        let mut turns: Vec<Vec<(f64, Quat)>> = vec![Vec::new(); ours.len()];
        let mut ways: Vec<Vec<(f64, Vec3)>> = vec![Vec::new(); ours.len()];
        let mut pose = target.skeleton.rest_pose();
        for frame in 0..=frames {
            let time = clip.duration * frame as f64 / frames as f64;
            let mut there = clip.sample(&from.skeleton, time, false);
            source.flatten(&mut there);
            retargeter.apply(&there, &mut pose)?;
            for i in mapped() {
                let (way, turn) = target.unflatten(i, pose.locals[i]);
                turns[i].push((time, turn));
                if travels(i) {
                    ways[i].push((time, way));
                }
            }
        }
        let tracks = mapped().map(|i| SampledJointTrack {
            joint_name: ours[i].name.clone(),
            translation: travels(i).then(|| TrackKeys::Linear(std::mem::take(&mut ways[i]))),
            rotation: Some(TrackKeys::Linear(std::mem::take(&mut turns[i]))),
            scale: None,
        });
        Ok(SampledClip {
            name: clip.name.clone(),
            duration: clip.duration,
            tracks: tracks.collect(),
        })
    }

    /// Whether clips fit both figures as they are.
    fn shares_skeleton(&self, other: &Self) -> bool {
        let same = |a: &Joint, i: usize| {
            let Some(j) = other.skeleton.joint_index(&a.name) else {
                return true;
            };
            let b = &other.skeleton.joints[j];
            let parent = |figure: &Self, joint: &Joint| {
                joint.parent.map(|p| figure.skeleton.joints[p].name.clone())
            };
            let near = |a: Vec3, b: Vec3| (a - b).length() <= 1e-3 * (a.length() + b.length());
            let above = |figure: &Self, i: usize| match figure.skeleton.joints[i].parent {
                Some(_) => Mat4::IDENTITY,
                None => figure.above[i],
            };
            let (x, y) = (above(self, i), above(other, j));
            parent(self, a) == parent(other, b)
                && near(a.rest.translation, b.rest.translation)
                && near(a.rest.scale, b.rest.scale)
                && a.rest.rotation.angle_between(b.rest.rotation) < 2e-3
                && (0..4).all(|c| (0..4).all(|r| (x.cols[c][r] - y.cols[c][r]).abs() < 1e-3))
        };
        let ours = &self.skeleton.joints;
        let any = ours
            .iter()
            .any(|j| other.skeleton.joint_index(&j.name).is_some());
        any && ours.iter().enumerate().all(|(i, joint)| same(joint, i))
    }
}
