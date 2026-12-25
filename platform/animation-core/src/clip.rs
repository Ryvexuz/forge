//! Animation clips, sampling, pose blending, and versioned text clip serialization.

use crate::AnimError;
use crate::math::{Quat, Transform, Vec3};
use crate::recording::Recording;
use crate::skeleton::{Pose, Skeleton};

/// Per-joint TRS keyframe channels.
#[derive(Debug, Clone, PartialEq)]
pub struct JointTrack {
    pub joint: usize,
    pub translation: Vec<(f64, Vec3)>,
    pub rotation: Vec<(f64, Quat)>,
    pub scale: Vec<(f64, Vec3)>,
}

/// Named skeletal animation clip.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationClip {
    pub name: String,
    pub duration: f64,
    pub tracks: Vec<JointTrack>,
}

impl AnimationClip {
    /// Samples the clip into a full pose using `skeleton.rest_pose()` for untracked channels.
    pub fn sample(&self, skeleton: &Skeleton, time: f64, looping: bool) -> Pose {
        let mut pose = skeleton.rest_pose();
        let t = if looping && self.duration > 0.0 {
            let m = time.rem_euclid(self.duration);
            if m == 0.0 && time > 0.0 { 0.0 } else { m }
        } else {
            time.clamp(0.0, self.duration.max(0.0))
        };

        for track in &self.tracks {
            if track.joint >= pose.locals.len() {
                continue;
            }
            let local = &mut pose.locals[track.joint];
            if !track.translation.is_empty() {
                local.translation = sample_vec3(&track.translation, t);
            }
            if !track.rotation.is_empty() {
                local.rotation = sample_quat(&track.rotation, t);
            }
            if !track.scale.is_empty() {
                local.scale = sample_vec3(&track.scale, t);
            }
        }
        pose
    }
}

fn sample_vec3(keys: &[(f64, Vec3)], t: f64) -> Vec3 {
    if keys.len() == 1 || t <= keys[0].0 {
        return keys[0].1;
    }
    let last = keys[keys.len() - 1];
    if t >= last.0 {
        return last.1;
    }
    let idx = keys.partition_point(|k| k.0 <= t);
    let (t0, v0) = keys[idx - 1];
    if t == t0 {
        return v0;
    }
    let (t1, v1) = keys[idx];
    if t == t1 {
        return v1;
    }
    let u = (t - t0) / (t1 - t0);
    v0.lerp(v1, u)
}

fn sample_quat(keys: &[(f64, Quat)], t: f64) -> Quat {
    if keys.len() == 1 || t <= keys[0].0 {
        return keys[0].1.normalized();
    }
    let last = keys[keys.len() - 1];
    if t >= last.0 {
        return last.1.normalized();
    }
    let idx = keys.partition_point(|k| k.0 <= t);
    let (t0, v0) = keys[idx - 1];
    if t == t0 {
        return v0.normalized();
    }
    let (t1, v1) = keys[idx];
    if t == t1 {
        return v1.normalized();
    }
    let u = (t - t0) / (t1 - t0);
    Quat::slerp(v0, v1, u)
}

/// Blends two compatible poses smoothly with exact endpoints (`0.0 -> a`, `1.0 -> b`).
pub fn blend_poses(a: &Pose, b: &Pose, weight: f64) -> Result<Pose, AnimError> {
    if a.locals.len() != b.locals.len() {
        return Err(AnimError::InvalidInput(format!(
            "cannot blend poses of different lengths: {} vs {}",
            a.locals.len(),
            b.locals.len()
        )));
    }
    if !weight.is_finite() {
        return Err(AnimError::NonFinite("blend weight is non-finite".into()));
    }
    if weight <= 0.0 {
        return Ok(a.clone());
    }
    if weight >= 1.0 {
        return Ok(b.clone());
    }
    let locals: Vec<Transform> = a
        .locals
        .iter()
        .zip(b.locals.iter())
        .map(|(ta, tb)| ta.lerp(*tb, weight))
        .collect();
    Ok(Pose { locals })
}

/// Serializes an `AnimationClip` into the deterministic `format=1` text representation.
pub fn serialize_clip(clip: &AnimationClip) -> String {
    let mut out = String::new();
    out.push_str("animation-clip format=1\n");
    out.push_str(&format!("name={}\n", clip.name));
    out.push_str(&format!("duration={}\n", clip.duration));
    out.push_str(&format!("tracks={}\n", clip.tracks.len()));
    for track in &clip.tracks {
        out.push_str(&format!("track {}\n", track.joint));
        for &(t, v) in &track.translation {
            out.push_str(&format!("T {} {} {} {}\n", t, v.x, v.y, v.z));
        }
        for &(t, q) in &track.rotation {
            out.push_str(&format!("R {} {} {} {} {}\n", t, q.x, q.y, q.z, q.w));
        }
        for &(t, s) in &track.scale {
            out.push_str(&format!("S {} {} {} {}\n", t, s.x, s.y, s.z));
        }
    }
    out
}

/// Parses a text `AnimationClip`, rejecting unknown format versions with `AnimError::UnsupportedVersion`.
pub fn parse_clip(text: &str) -> Result<AnimationClip, AnimError> {
    let mut lines = text.lines();
    let header = lines
        .next()
        .ok_or_else(|| AnimError::MalformedFormat("empty clip file".into()))?
        .trim();
    let ver_str = header
        .strip_prefix("animation-clip format=")
        .ok_or_else(|| AnimError::MalformedFormat("missing animation-clip header".into()))?;
    let version: u32 = ver_str
        .parse()
        .map_err(|_| AnimError::MalformedFormat(format!("invalid format number: {ver_str}")))?;
    if version != 1 {
        return Err(AnimError::UnsupportedVersion(version));
    }

    let mut name: Option<String> = None;
    let mut duration: Option<f64> = None;
    let mut expected_tracks: Option<usize> = None;
    let mut tracks: Vec<JointTrack> = Vec::new();

    for raw in lines {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(v) = line.strip_prefix("name=") {
            name = Some(v.to_owned());
        } else if let Some(v) = line.strip_prefix("duration=") {
            let d: f64 = v
                .parse()
                .map_err(|_| AnimError::MalformedFormat(format!("bad duration: {v}")))?;
            duration = Some(d);
        } else if let Some(v) = line.strip_prefix("tracks=") {
            let count: usize = v
                .parse()
                .map_err(|_| AnimError::MalformedFormat(format!("bad track count: {v}")))?;
            expected_tracks = Some(count);
        } else if let Some(rest) = line.strip_prefix("track ") {
            let joint: usize = rest
                .trim()
                .parse()
                .map_err(|_| AnimError::MalformedFormat(format!("bad track joint: {rest}")))?;
            tracks.push(JointTrack {
                joint,
                translation: Vec::new(),
                rotation: Vec::new(),
                scale: Vec::new(),
            });
        } else {
            let current = tracks
                .last_mut()
                .ok_or_else(|| AnimError::MalformedFormat("keyframe before track".into()))?;
            let parts: Vec<&str> = line.split_whitespace().collect();
            match parts.as_slice() {
                ["T", t, x, y, z] => {
                    current.translation.push((
                        parse_f64(t)?,
                        Vec3::new(parse_f64(x)?, parse_f64(y)?, parse_f64(z)?),
                    ));
                }
                ["R", t, x, y, z, w] => {
                    current.rotation.push((
                        parse_f64(t)?,
                        Quat::new(parse_f64(x)?, parse_f64(y)?, parse_f64(z)?, parse_f64(w)?),
                    ));
                }
                ["S", t, x, y, z] => {
                    current.scale.push((
                        parse_f64(t)?,
                        Vec3::new(parse_f64(x)?, parse_f64(y)?, parse_f64(z)?),
                    ));
                }
                _ => {
                    return Err(AnimError::MalformedFormat(format!(
                        "unrecognized line: {line}"
                    )));
                }
            }
        }
    }

    let name = name.ok_or_else(|| AnimError::MalformedFormat("missing name".into()))?;
    let duration = duration.ok_or_else(|| AnimError::MalformedFormat("missing duration".into()))?;
    if let Some(expected) = expected_tracks
        && expected != tracks.len()
    {
        return Err(AnimError::MalformedFormat(format!(
            "track count mismatch: declared {expected}, found {}",
            tracks.len()
        )));
    }
    Ok(AnimationClip {
        name,
        duration,
        tracks,
    })
}

fn parse_f64(s: &str) -> Result<f64, AnimError> {
    let val: f64 = s
        .parse()
        .map_err(|_| AnimError::MalformedFormat(format!("bad float: {s}")))?;
    if !val.is_finite() {
        return Err(AnimError::NonFinite(format!("non-finite float: {s}")));
    }
    Ok(val)
}

/// Keyframe interpolation mode matching glTF 2.0 animation samplers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterpolationMode {
    Linear,
    Step,
    CubicSpline,
}

/// Keyframe sample for cubic Hermite spline interpolation (`in_tangent`, `value`, `out_tangent`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicKey<T> {
    pub in_tangent: T,
    pub value: T,
    pub out_tangent: T,
}

/// Typed keyframe channel carrying its interpolation mode and samples.
#[derive(Debug, Clone, PartialEq)]
pub enum TrackKeys<T> {
    Linear(Vec<(f64, T)>),
    Step(Vec<(f64, T)>),
    CubicSpline(Vec<(f64, CubicKey<T>)>),
}

impl<T> TrackKeys<T> {
    /// Returns the interpolation mode of this channel.
    pub fn mode(&self) -> InterpolationMode {
        match self {
            Self::Linear(_) => InterpolationMode::Linear,
            Self::Step(_) => InterpolationMode::Step,
            Self::CubicSpline(_) => InterpolationMode::CubicSpline,
        }
    }

    /// Returns `true` if this channel contains no keyframes.
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Linear(keys) | Self::Step(keys) => keys.is_empty(),
            Self::CubicSpline(keys) => keys.is_empty(),
        }
    }

    /// Returns the number of keyframes in this channel.
    pub fn len(&self) -> usize {
        match self {
            Self::Linear(keys) | Self::Step(keys) => keys.len(),
            Self::CubicSpline(keys) => keys.len(),
        }
    }
}

/// Named-joint TRS keyframe channels with per-channel interpolation modes.
#[derive(Debug, Clone, PartialEq)]
pub struct SampledJointTrack {
    pub joint_name: String,
    pub translation: Option<TrackKeys<Vec3>>,
    pub rotation: Option<TrackKeys<Quat>>,
    pub scale: Option<TrackKeys<Vec3>>,
}

/// Skeletal animation clip preserving per-channel interpolation modes for glTF sampling.
#[derive(Debug, Clone, PartialEq)]
pub struct SampledClip {
    pub name: String,
    pub duration: f64,
    pub tracks: Vec<SampledJointTrack>,
    /// Tracks that were packed, for one skeleton. See [`crate::recording`].
    pub recording: Option<Recording>,
}

impl SampledClip {
    /// Converts a joint-indexed clip (linear keys) into the named-joint form.
    pub fn from_indexed(clip: &AnimationClip, skeleton: &Skeleton) -> Result<Self, AnimError> {
        fn linear<T: Copy>(keys: &[(f64, T)]) -> Option<TrackKeys<T>> {
            (!keys.is_empty()).then(|| TrackKeys::Linear(keys.to_vec()))
        }
        let mut tracks = Vec::with_capacity(clip.tracks.len());
        for track in &clip.tracks {
            let joint = skeleton.joints.get(track.joint).ok_or_else(|| {
                AnimError::InvalidInput(format!(
                    "clip '{}' animates joint {} which the skeleton does not have",
                    clip.name, track.joint
                ))
            })?;
            tracks.push(SampledJointTrack {
                joint_name: joint.name.clone(),
                translation: linear(&track.translation),
                rotation: linear(&track.rotation),
                scale: linear(&track.scale),
            });
        }
        Ok(Self {
            name: clip.name.clone(),
            duration: clip.duration,
            tracks,
            recording: None,
        })
    }

    /// Samples the clip into a full pose using `skeleton.rest_pose()` for untracked or unmatched channels.
    pub fn sample(&self, skeleton: &Skeleton, time: f64, looping: bool) -> Pose {
        let mut pose = skeleton.rest_pose();
        let t = if looping && self.duration > 0.0 {
            let m = time.rem_euclid(self.duration);
            if m == 0.0 && time > 0.0 { 0.0 } else { m }
        } else {
            time.clamp(0.0, self.duration.max(0.0))
        };
        let t = if t.is_finite() { t } else { 0.0 };

        if let Some(recording) = &self.recording
            && recording.fits(pose.locals.len())
        {
            recording.sample(t, &mut pose.locals);
        }

        // Tracks mostly come in the order of the joints, so the search goes on where the last one
        // ended.
        let (joints, mut from) = (&skeleton.joints, 0);
        for track in &self.tracks {
            let named = |joint: &usize| joints[*joint].name == track.joint_name;
            let Some(joint_idx) = (from..joints.len()).chain(0..from).find(named) else {
                continue;
            };
            from = joint_idx + 1;
            let Some(local) = pose.locals.get_mut(joint_idx) else {
                continue;
            };
            if let Some(keys) = &track.translation
                && !keys.is_empty()
            {
                local.translation = sample_track_vec3(keys, t);
            }
            if let Some(keys) = &track.rotation
                && !keys.is_empty()
            {
                local.rotation = sample_track_quat(keys, t);
            }
            if let Some(keys) = &track.scale
                && !keys.is_empty()
            {
                local.scale = sample_track_vec3(keys, t);
            }
        }
        pose
    }
}

pub(crate) fn sample_track_vec3(keys: &TrackKeys<Vec3>, t: f64) -> Vec3 {
    match keys {
        TrackKeys::Linear(k) => sample_vec3(k, t),
        TrackKeys::Step(k) => sample_step(k, t).unwrap_or(Vec3::ZERO),
        TrackKeys::CubicSpline(k) => sample_cubic_hermite_vec3(k, t),
    }
}

pub(crate) fn sample_track_quat(keys: &TrackKeys<Quat>, t: f64) -> Quat {
    match keys {
        TrackKeys::Linear(k) => sample_quat(k, t),
        TrackKeys::Step(k) => sample_step(k, t).map_or(Quat::IDENTITY, Quat::normalized),
        TrackKeys::CubicSpline(k) => sample_cubic_hermite_quat(k, t),
    }
}

fn sample_step<T: Copy>(keys: &[(f64, T)], t: f64) -> Option<T> {
    if keys.is_empty() {
        return None;
    }
    if keys.len() == 1 || t <= keys[0].0 || t.is_nan() {
        return Some(keys[0].1);
    }
    let last = keys[keys.len() - 1];
    if t >= last.0 {
        return Some(last.1);
    }
    let idx = keys.partition_point(|k| k.0 <= t).max(1);
    Some(keys[idx - 1].1)
}

/// Evaluates a glTF 2.0 cubic Hermite spline for `Vec3` keyframes.
///
/// Returns `Vec3::ZERO` if `keys` is empty, clamps to endpoint values outside the key range,
/// and evaluates:
/// `p(u) = (2u^3 - 3u^2 + 1) * v0 + dt * (u^3 - 2u^2 + u) * out_tangent0 + (-2u^3 + 3u^2) * v1 + dt * (u^3 - u^2) * in_tangent1`.
pub fn sample_cubic_hermite_vec3(keys: &[(f64, CubicKey<Vec3>)], t: f64) -> Vec3 {
    if keys.is_empty() {
        return Vec3::ZERO;
    }
    if keys.len() == 1 || t <= keys[0].0 || t.is_nan() {
        return keys[0].1.value;
    }
    let last = keys[keys.len() - 1];
    if t >= last.0 {
        return last.1.value;
    }
    let idx = keys.partition_point(|k| k.0 <= t).max(1);
    let (t0, k0) = keys[idx - 1];
    if t == t0 {
        return k0.value;
    }
    let (t1, k1) = keys[idx];
    if t == t1 {
        return k1.value;
    }
    let dt = t1 - t0;
    if dt <= 0.0 {
        return k0.value;
    }
    let u = (t - t0) / dt;
    let u2 = u * u;
    let u3 = u2 * u;
    let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
    let h10 = dt * (u3 - 2.0 * u2 + u);
    let h01 = -2.0 * u3 + 3.0 * u2;
    let h11 = dt * (u3 - u2);
    k0.value * h00 + k0.out_tangent * h10 + k1.value * h01 + k1.in_tangent * h11
}

/// Evaluates a glTF 2.0 cubic Hermite spline for `Quat` keyframes component-wise in `(x, y, z, w)`
/// and normalizes the result.
///
/// Falls back to `v0.normalized()` (or `Quat::IDENTITY` if `v0` is degenerate) when the interpolated
/// quaternion has near-zero or non-finite length, and returns `Quat::IDENTITY` if `keys` is empty.
pub fn sample_cubic_hermite_quat(keys: &[(f64, CubicKey<Quat>)], t: f64) -> Quat {
    if keys.is_empty() {
        return Quat::IDENTITY;
    }
    if keys.len() == 1 || t <= keys[0].0 || t.is_nan() {
        return keys[0].1.value.normalized();
    }
    let last = keys[keys.len() - 1];
    if t >= last.0 {
        return last.1.value.normalized();
    }
    let idx = keys.partition_point(|k| k.0 <= t).max(1);
    let (t0, k0) = keys[idx - 1];
    if t == t0 {
        return k0.value.normalized();
    }
    let (t1, k1) = keys[idx];
    if t == t1 {
        return k1.value.normalized();
    }
    let dt = t1 - t0;
    if dt <= 0.0 {
        return k0.value.normalized();
    }
    let u = (t - t0) / dt;
    let u2 = u * u;
    let u3 = u2 * u;
    let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
    let h10 = dt * (u3 - 2.0 * u2 + u);
    let h01 = -2.0 * u3 + 3.0 * u2;
    let h11 = dt * (u3 - u2);
    let x = h00 * k0.value.x + h10 * k0.out_tangent.x + h01 * k1.value.x + h11 * k1.in_tangent.x;
    let y = h00 * k0.value.y + h10 * k0.out_tangent.y + h01 * k1.value.y + h11 * k1.in_tangent.y;
    let z = h00 * k0.value.z + h10 * k0.out_tangent.z + h01 * k1.value.z + h11 * k1.in_tangent.z;
    let w = h00 * k0.value.w + h10 * k0.out_tangent.w + h01 * k1.value.w + h11 * k1.in_tangent.w;
    Quat::new(x, y, z, w)
        .0
        .try_normalize(1e-12)
        .map_or_else(|| k0.value.normalized(), Quat)
}
