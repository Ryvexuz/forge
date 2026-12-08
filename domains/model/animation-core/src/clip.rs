//! Animation clips, sampling, pose blending, and versioned text clip serialization.

use crate::math::{Quat, Transform, Vec3};
use crate::skeleton::{Pose, Skeleton};
use crate::AnimError;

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
            if m == 0.0 && time > 0.0 {
                0.0
            } else {
                m
            }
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
                    )))
                }
            }
        }
    }

    let name = name.ok_or_else(|| AnimError::MalformedFormat("missing name".into()))?;
    let duration = duration.ok_or_else(|| AnimError::MalformedFormat("missing duration".into()))?;
    if let Some(expected) = expected_tracks {
        if expected != tracks.len() {
            return Err(AnimError::MalformedFormat(format!(
                "track count mismatch: declared {expected}, found {}",
                tracks.len()
            )));
        }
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
