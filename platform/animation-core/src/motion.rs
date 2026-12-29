//! Clips bound to one skeleton: sampling without allocation, phase mapping
//! through sync markers, root motion and event positions.

use crate::AnimError;
use crate::clip::{SampledClip, TrackKeys, sample_track_quat, sample_track_vec3};
use crate::math::{Quat, Transform, Vec3};
use crate::mirror::Mirror;
use crate::recording::Recording;
use crate::skeleton::Skeleton;
use crate::turns::{self, Needed, needs};
use std::f64::consts::{PI, TAU};
use std::sync::Arc;

/// Planar rigid motion of a character: a translation in its own frame followed
/// by a turn about `+Y`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RootMotion {
    pub translation: Vec3,
    /// Radians about `+Y`. Not wrapped, so whole turns add up.
    pub yaw: f64,
}

impl Default for RootMotion {
    fn default() -> Self {
        Self::ZERO
    }
}

/// Rotates `v` by `yaw` radians about `+Y`.
pub fn rotate_yaw(yaw: f64, v: Vec3) -> Vec3 {
    let (s, c) = yaw.sin_cos();
    Vec3::new(c * v.x + s * v.z, v.y, c * v.z - s * v.x)
}

impl RootMotion {
    pub const ZERO: Self = Self {
        translation: Vec3::ZERO,
        yaw: 0.0,
    };

    /// This motion followed by `next`, which is expressed in the frame this one
    /// ends in. A character accumulates with `world = world.then(delta)`.
    pub fn then(self, next: Self) -> Self {
        Self {
            translation: self.translation + rotate_yaw(self.yaw, next.translation),
            yaw: self.yaw + next.yaw,
        }
    }

    pub fn inverse(self) -> Self {
        Self {
            translation: rotate_yaw(-self.yaw, -self.translation),
            yaw: -self.yaw,
        }
    }

    pub fn rotation(self) -> Quat {
        Quat::from_axis_angle(Vec3::Y, self.yaw)
    }

    /// The motion applied `count` times in a row.
    pub(crate) fn repeated(self, mut count: u64) -> Self {
        let mut power = self;
        let mut total = Self::ZERO;
        while count > 0 {
            if count & 1 == 1 {
                total = total.then(power);
            }
            power = power.then(power);
            count >>= 1;
        }
        total
    }

    pub(crate) fn lerp(self, other: Self, t: f64) -> Self {
        Self {
            translation: self.translation.lerp(other.translation, t),
            yaw: self.yaw + (other.yaw - self.yaw) * t,
        }
    }
}

/// Which parts of the root joint's movement leave the pose and move the
/// character instead. Horizontal translation is always taken; with `vertical`
/// the joint also stays at its rest height in the pose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootMotionDef {
    pub joint: String,
    pub vertical: bool,
    pub rotation: bool,
}

/// Maps the shared cycle phase onto one clip's time, piecewise linear between
/// sync markers. Without markers phase 0 is time 0.
#[derive(Debug, Clone)]
pub(crate) struct PhaseMap {
    pub duration: f64,
    pub looping: bool,
    /// `k + 1` increasing times for `k` segments; the last is the first plus
    /// one duration.
    times: Vec<f64>,
}

impl PhaseMap {
    fn new(duration: f64, looping: bool, markers: &[f64]) -> Self {
        let mut times: Vec<f64> = if markers.is_empty() {
            vec![0.0]
        } else {
            markers.to_vec()
        };
        // Markers arrive in rotated order, so wrap the ones before the first.
        let first = times[0];
        for t in &mut times {
            if *t < first {
                *t += duration;
            }
        }
        times.push(first + duration);
        Self {
            duration,
            looping,
            times,
        }
    }

    pub fn segments(&self) -> usize {
        self.times.len() - 1
    }

    fn segment(&self, phase: f64) -> (usize, f64) {
        let x = (phase - phase.floor()) * self.segments() as f64;
        let index = (x as usize).min(self.segments() - 1);
        (index, x - index as f64)
    }

    /// Unwrapped clip time in seconds at an unwrapped phase.
    pub fn time(&self, phase: f64) -> f64 {
        if !self.looping {
            return phase.clamp(0.0, 1.0) * self.duration;
        }
        let (i, f) = self.segment(phase);
        phase.floor() * self.duration + self.times[i] + f * (self.times[i + 1] - self.times[i])
    }

    /// Seconds of clip time per unit of phase around `phase`.
    pub fn seconds_per_phase(&self, phase: f64) -> f64 {
        let (i, _) = self.segment(phase);
        (self.times[i + 1] - self.times[i]) * self.segments() as f64
    }

    /// Phase in `[0, 1)` (`[0, 1]` when not looping) of a time in the clip.
    pub fn phase_of(&self, time: f64) -> f64 {
        if !self.looping {
            return (time / self.duration).clamp(0.0, 1.0);
        }
        let t = if time < self.times[0] {
            time + self.duration
        } else {
            time
        };
        let i = self.times[..self.segments()]
            .iter()
            .rposition(|&m| m <= t)
            .unwrap_or(0);
        let f = (t - self.times[i]) / (self.times[i + 1] - self.times[i]);
        let phase = (i as f64 + f) / self.segments() as f64;
        phase - phase.floor()
    }
}

/// One event of a clip, placed in phase so that clips sharing a key agree on
/// which cycle an occurrence belongs to.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ClipEvent {
    pub key: u16,
    pub name: u16,
    /// Occurrence `n` sits at unwrapped phase `n + offset`.
    pub offset: f64,
}

#[derive(Debug, Clone)]
struct Channels {
    translation: Option<TrackKeys<Vec3>>,
    rotation: Option<TrackKeys<Quat>>,
    scale: Option<TrackKeys<Vec3>>,
}

/// Tracks with keys at the same times, as recordings and most tools have them. They are kept moment by
/// moment, so that a pose is in one place in memory, also in a recording of an hour.
#[derive(Debug, Clone)]
struct Takes {
    times: Vec<f64>,
    /// The joints of the places and of the turns.
    places: Vec<usize>,
    turns: Vec<usize>,
    /// For each time all places and then all turns.
    values: Vec<f32>,
}

/// So many tracks are worth it.
const TOGETHER: usize = 4;

impl Takes {
    /// Takes tracks with the same times out of `channels`. Those of `root` stay as exact as they are.
    fn gather(channels: &mut [(usize, Channels)], root: Option<usize>) -> Vec<Self> {
        fn times<T>(keys: Option<&TrackKeys<T>>) -> Option<Vec<f64>> {
            match keys? {
                TrackKeys::Linear(keys) if keys.len() > 1 => {
                    Some(keys.iter().map(|key| key.0).collect())
                }
                _ => None,
            }
        }
        let mut out: Vec<Self> = Vec::new();
        let mut add = |times: Vec<f64>, channel: usize, turns: bool| {
            let known = out.iter().position(|takes| takes.times == times);
            let known = known.unwrap_or_else(|| {
                out.push(Self {
                    times,
                    places: Vec::new(),
                    turns: Vec::new(),
                    values: Vec::new(),
                });
                out.len() - 1
            });
            let takes = &mut out[known];
            let joints = if turns {
                &mut takes.turns
            } else {
                &mut takes.places
            };
            joints.push(channel);
        };
        for (at, (joint, channel)) in channels.iter().enumerate() {
            if Some(*joint) == root {
                continue;
            }
            if let Some(times) = times(channel.translation.as_ref()) {
                add(times, at, false);
            }
            if let Some(times) = times(channel.rotation.as_ref()) {
                add(times, at, true);
            }
        }
        out.retain(|takes| takes.places.len() + takes.turns.len() >= TOGETHER);
        for takes in &mut out {
            let count = takes.times.len();
            let width = takes.width();
            takes.values = vec![0.0; count * width];
            let mut column = 0;
            let mut put = |from: &mut dyn Iterator<Item = [f64; 4]>, numbers: usize| {
                for (row, value) in from.enumerate() {
                    let row = &mut takes.values[row * width + column..][..numbers];
                    for (to, from) in row.iter_mut().zip(value) {
                        *to = from as f32;
                    }
                }
                column += numbers;
            };
            // Until now these are places in the list of channels.
            for place in &mut takes.places {
                let (joint, channel) = &mut channels[*place];
                if let Some(TrackKeys::Linear(keys)) = channel.translation.take() {
                    put(&mut keys.iter().map(|(_, v)| [v.x, v.y, v.z, 0.0]), 3);
                }
                *place = *joint;
            }
            for place in &mut takes.turns {
                let (joint, channel) = &mut channels[*place];
                if let Some(TrackKeys::Linear(keys)) = channel.rotation.take() {
                    let turns = keys.iter().map(|(_, q)| q.normalized());
                    put(&mut turns.map(|q| [q.x, q.y, q.z, q.w]), 4);
                }
                *place = *joint;
            }
        }
        out
    }

    fn width(&self) -> usize {
        self.places.len() * 3 + self.turns.len() * 4
    }

    /// The last key that is not after a time, and how far it is from there to the next.
    fn between(&self, time: f64) -> (usize, f64) {
        let last = self.times.len() - 1;
        let (first, end) = (self.times[0], self.times[last]);
        if time <= first {
            return (0, 0.0);
        }
        if time >= end {
            return (last, 0.0);
        }
        // Keys mostly come at even times.
        let guess = ((time - first) / (end - first) * last as f64) as usize;
        let fits = |at: usize| self.times[at] <= time && time < self.times[at + 1];
        let near = guess.saturating_sub(1)..(guess + 2).min(last);
        let at = near.clone().find(|at| fits(*at));
        let at = at.unwrap_or_else(|| self.times.partition_point(|key| *key <= time) - 1);
        let (from, to) = (self.times[at], self.times[at + 1]);
        (at, (time - from) / (to - from))
    }

    fn sample(&self, time: f64, needed: Needed<'_>, out: &mut [Transform]) {
        let (at, part) = self.between(time);
        let width = self.width();
        let next = (at + 1).min(self.times.len() - 1);
        let row =
            |at: usize| self.values[at * width..(at + 1) * width].split_at(self.places.len() * 3);
        let (places, turns) = row(at);
        let (next_places, next_turns) = row(next);
        let both = places.as_chunks::<3>().0.iter();
        let both = both.zip(next_places.as_chunks::<3>().0);
        let both = self.places.iter().zip(both);
        for (joint, (a, b)) in both.filter(|(joint, _)| needs(needed, **joint)) {
            let [a, b] = [a, b].map(|v| Vec3::from_array(v.map(f64::from)));
            out[*joint].translation = a.lerp(b, part);
        }
        let both = [turns, next_turns].map(|row| row.as_chunks::<4>().0);
        turns::between_rows(&self.turns, both, part, needed, out);
    }
}

#[derive(Debug, Clone)]
struct RootTrack {
    joint: usize,
    vertical: bool,
    rotation: bool,
    /// Heading at each rotation key, unwrapped across keys.
    yaw_keys: Vec<(f64, f64)>,
    start_inverse: RootMotion,
    cycle: RootMotion,
}

/// What a clip knows of the joints of a skeleton. A clip and its mirrored one share it.
#[derive(Debug)]
pub(crate) struct Keys {
    recording: Option<Recording>,
    takes: Vec<Takes>,
    channels: Vec<(usize, Channels)>,
}

#[derive(Debug, Clone)]
pub(crate) struct BoundClip {
    pub name: String,
    pub map: PhaseMap,
    /// Marker names in canonical rotation; empty without markers.
    pub signature: Vec<String>,
    pub events: Vec<ClipEvent>,
    pub rest: Vec<Transform>,
    keys: Arc<Keys>,
    mirror: Option<Arc<Mirror>>,
    root: Option<RootTrack>,
    /// Pose at time 0, the reference for clip-relative additive layers.
    pub start_pose: Vec<Transform>,
}

fn check_keys<T: Copy>(
    keys: &TrackKeys<T>,
    finite: impl Fn(T) -> bool,
    what: &str,
) -> Result<(), AnimError> {
    let mut previous = f64::NEG_INFINITY;
    let mut check = |t: f64, ok: bool| {
        if !t.is_finite() || !ok {
            return Err(AnimError::NonFinite(format!("{what}: non-finite key")));
        }
        if t < previous {
            return Err(AnimError::InvalidInput(format!(
                "{what}: key times are not in order"
            )));
        }
        previous = t;
        Ok(())
    };
    match keys {
        TrackKeys::Linear(k) | TrackKeys::Step(k) => {
            for &(t, v) in k {
                check(t, finite(v))?;
            }
        }
        TrackKeys::CubicSpline(k) => {
            for &(t, v) in k {
                check(
                    t,
                    finite(v.value) && finite(v.in_tangent) && finite(v.out_tangent),
                )?;
            }
        }
    }
    Ok(())
}

fn heading(q: Quat) -> f64 {
    wrap_angle(2.0 * q.y.atan2(q.w))
}

/// Wraps an angle into `(-pi, pi]`.
fn wrap_angle(a: f64) -> f64 {
    a - TAU * ((a - PI) / TAU).ceil()
}

impl Keys {
    /// `root` is the joint for root motion, whose keys stay as exact as they are.
    pub fn new(
        source: &SampledClip,
        skeleton: &Skeleton,
        root: Option<&RootMotionDef>,
    ) -> Result<Arc<Self>, AnimError> {
        let name = &source.name;
        if let Some(recording) = &source.recording
            && !recording.fits(skeleton.joints.len())
        {
            return Err(AnimError::InvalidInput(format!(
                "clip '{name}' was packed for another skeleton"
            )));
        }
        let mut channels = Vec::with_capacity(source.tracks.len());
        for track in &source.tracks {
            let joint = skeleton.joint_index(&track.joint_name).ok_or_else(|| {
                AnimError::InvalidInput(format!(
                    "clip '{name}' animates joint '{}' which the skeleton does not have",
                    track.joint_name
                ))
            })?;
            let what = format!("clip '{name}' joint '{}'", track.joint_name);
            for keys in [&track.translation, &track.scale].into_iter().flatten() {
                check_keys(keys, Vec3::is_finite, &what)?;
            }
            if let Some(keys) = &track.rotation {
                check_keys(keys, Quat::is_finite, &what)?;
            }
            channels.push((
                joint,
                Channels {
                    translation: track.translation.clone().filter(|k| !k.is_empty()),
                    rotation: track.rotation.clone().filter(|k| !k.is_empty()),
                    scale: track.scale.clone().filter(|k| !k.is_empty()),
                },
            ));
        }
        let root = root.and_then(|def| skeleton.joint_index(&def.joint));
        let takes = Takes::gather(&mut channels, root);
        channels.retain(|(_, channel)| {
            channel.translation.is_some() || channel.rotation.is_some() || channel.scale.is_some()
        });
        Ok(Arc::new(Self {
            recording: source.recording.clone(),
            takes,
            channels,
        }))
    }
}

/// How a graph uses the keys of a clip.
pub(crate) struct Use<'a> {
    pub name: &'a str,
    pub duration: f64,
    pub looping: bool,
    /// `(name, time)` in time order.
    pub markers: &'a [(String, f64)],
    pub root: Option<&'a RootMotionDef>,
    pub mirror: Option<&'a Arc<Mirror>>,
}

impl BoundClip {
    pub fn new(keys: &Arc<Keys>, skeleton: &Skeleton, usage: &Use) -> Result<Self, AnimError> {
        let name = usage.name.to_owned();
        let (duration, markers) = (usage.duration, usage.markers);
        if !duration.is_finite() || duration <= 0.0 {
            return Err(AnimError::InvalidInput(format!(
                "clip '{name}': duration must be positive, got {duration}"
            )));
        }

        // Start the marker cycle at the lexicographically smallest rotation, so
        // every clip with the same markers agrees on where phase 0 is.
        let count = markers.len();
        let rotated = |r: usize| (0..count).map(move |i| &markers[(r + i) % count].0);
        let start = (0..count)
            .min_by(|&a, &b| rotated(a).cmp(rotated(b)))
            .unwrap_or(0);
        let signature: Vec<String> = rotated(start).cloned().collect();
        let marker_times: Vec<f64> = (0..count).map(|i| markers[(start + i) % count].1).collect();

        let mut clip = Self {
            name,
            map: PhaseMap::new(duration, usage.looping, &marker_times),
            signature,
            events: Vec::new(),
            rest: skeleton.joints.iter().map(|j| j.rest).collect(),
            keys: keys.clone(),
            mirror: usage.mirror.cloned(),
            root: None,
            start_pose: Vec::new(),
        };

        if let Some(def) = usage.root {
            let joint = skeleton.joint_index(&def.joint).ok_or_else(|| {
                AnimError::InvalidInput(format!(
                    "root_motion: the skeleton has no joint '{}'",
                    def.joint
                ))
            })?;
            if skeleton.joints[joint].parent.is_some() {
                return Err(AnimError::InvalidInput(format!(
                    "root_motion: joint '{}' has a parent; root motion needs a root joint",
                    def.joint
                )));
            }
            if (usage.mirror).is_some_and(|mirror| mirror.other(joint) != joint) {
                return Err(AnimError::InvalidInput(format!(
                    "root_motion: joint '{}' has another side, so it cannot be mirrored",
                    def.joint
                )));
            }
            clip.bind_root(joint, def.vertical, def.rotation);
        }
        let mut start_pose = clip.rest.clone();
        clip.sample(0.0, None, &mut start_pose);
        clip.start_pose = start_pose;
        Ok(clip)
    }

    fn bind_root(&mut self, joint: usize, vertical: bool, rotation: bool) {
        let keys = self
            .keys
            .channels
            .iter()
            .filter(|(j, _)| *j == joint)
            .find_map(|(_, c)| c.rotation.as_ref());
        let raw: Vec<(f64, Quat)> = match keys {
            Some(TrackKeys::Linear(k) | TrackKeys::Step(k)) => k.clone(),
            Some(TrackKeys::CubicSpline(k)) => k.iter().map(|&(t, v)| (t, v.value)).collect(),
            None => vec![(0.0, self.rest[joint].rotation)],
        };
        let mirror = self.mirror.as_ref();
        let mut yaw_keys: Vec<(f64, f64)> = Vec::with_capacity(raw.len());
        for (t, q) in raw {
            let q = mirror.map_or(q, |mirror| mirror.rotation(joint, q));
            let h = heading(q.normalized());
            let unwrapped = yaw_keys
                .last()
                .map_or(h, |&(_, last)| last + wrap_angle(h - last));
            yaw_keys.push((t, unwrapped));
        }
        self.root = Some(RootTrack {
            joint,
            vertical,
            rotation,
            yaw_keys,
            start_inverse: RootMotion::ZERO,
            cycle: RootMotion::ZERO,
        });
        let start = self.root_frame(0.0).inverse();
        let cycle = start.then(self.root_frame(self.map.duration));
        if let Some(root) = &mut self.root {
            root.start_inverse = start;
            root.cycle = cycle;
        }
    }

    fn root_local(&self, joint: usize, time: f64) -> Transform {
        let mut local = self.rest[joint];
        for (j, c) in &self.keys.channels {
            if *j == joint {
                apply(c, time, &mut local);
            }
        }
        // The root is its own other side.
        match &self.mirror {
            Some(mirror) => mirror.joint(joint, local),
            None => local,
        }
    }

    /// The joint that moves like another one in this clip.
    pub fn other_side(&self, joint: usize) -> usize {
        (self.mirror.as_ref()).map_or(joint, |mirror| mirror.other(joint))
    }

    /// The part of the root joint that moves the character, at a clip time in
    /// `[0, duration]`.
    fn root_frame(&self, time: f64) -> RootMotion {
        let Some(root) = &self.root else {
            return RootMotion::ZERO;
        };
        let local = self.root_local(root.joint, time);
        let y = if root.vertical {
            local.translation.y
        } else {
            0.0
        };
        let yaw = if root.rotation {
            let keys = &root.yaw_keys;
            let i = keys.partition_point(|k| k.0 <= time);
            let hint = if i == 0 {
                keys[0].1
            } else if i == keys.len() {
                keys[i - 1].1
            } else {
                let (t0, a) = keys[i - 1];
                let (t1, b) = keys[i];
                a + (b - a) * (time - t0) / (t1 - t0)
            };
            hint + wrap_angle(heading(local.rotation) - hint)
        } else {
            0.0
        };
        RootMotion {
            translation: Vec3::new(local.translation.x, y, local.translation.z),
            yaw,
        }
    }

    /// Character movement between two unwrapped clip times, `from <= to`.
    pub fn root_delta(&self, from: f64, to: f64) -> RootMotion {
        let Some(root) = &self.root else {
            return RootMotion::ZERO;
        };
        let d = self.map.duration;
        let split = |t: f64| {
            if self.map.looping {
                let n = (t / d).floor();
                (n, (t - n * d).clamp(0.0, d))
            } else {
                (0.0, t.clamp(0.0, d))
            }
        };
        let (n0, r0) = split(from);
        let (n1, r1) = split(to);
        let at = |r: f64| root.start_inverse.then(self.root_frame(r));
        at(r0)
            .inverse()
            .then(root.cycle.repeated((n1 - n0).max(0.0) as u64))
            .then(at(r1))
    }

    /// Writes the pose at an unwrapped clip time, with root motion removed. Joints that are not
    /// needed may have anything, if the other side of each needed one is needed, too.
    pub fn sample(&self, time: f64, needed: Needed<'_>, out: &mut [Transform]) {
        let d = self.map.duration;
        let t = if self.map.looping {
            time.rem_euclid(d)
        } else {
            time.clamp(0.0, d)
        };
        out.copy_from_slice(&self.rest);
        if let Some(recording) = &self.keys.recording {
            recording.sample(t, out);
        }
        for takes in &self.keys.takes {
            takes.sample(t, needed, out);
        }
        for (joint, c) in &self.keys.channels {
            if needs(needed, *joint) {
                apply(c, t, &mut out[*joint]);
            }
        }
        if let Some(mirror) = &self.mirror {
            mirror.pose(out);
        }
        if let Some(root) = &self.root {
            let frame = self.root_frame(t);
            let local = &mut out[root.joint];
            local.translation = rotate_yaw(-frame.yaw, local.translation - frame.translation);
            if root.vertical {
                local.translation.y += self.rest[root.joint].translation.y;
            }
            if frame.yaw != 0.0 {
                local.rotation = Quat::from_axis_angle(Vec3::Y, -frame.yaw) * local.rotation;
            }
        }
    }
}

fn apply(c: &Channels, time: f64, local: &mut Transform) {
    if let Some(keys) = &c.translation {
        local.translation = sample_track_vec3(keys, time);
    }
    if let Some(keys) = &c.rotation {
        local.rotation = sample_track_quat(keys, time);
    }
    if let Some(keys) = &c.scale {
        local.scale = sample_track_vec3(keys, time);
    }
}
