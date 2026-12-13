//! Rig project serialization and deterministic round-trip persistence.

use std::fmt;

use crate::skeleton::{Bone, Quat, Skeleton, Vec3};
use crate::walk::{ClipKey, WalkClip};
use crate::weights::{BoneInfluence, SkinWeightTable};

#[derive(Debug, Clone, PartialEq)]
pub struct RigProject {
    pub skeleton: Skeleton,
    pub weights: SkinWeightTable,
    pub clip: WalkClip,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectError {
    CorruptFormat(&'static str),
}

impl fmt::Display for ProjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CorruptFormat(m) => write!(f, "corrupt rig project: {m}"),
        }
    }
}

impl std::error::Error for ProjectError {}

impl RigProject {
    #[must_use]
    pub fn to_canonical_string(&self) -> String {
        let mut s = String::new();
        s.push_str("RIGPROJ_V1\n");
        s.push_str(&format!("REST_HEIGHT {:.17e}\n", self.skeleton.rest_height));
        s.push_str(&format!("BONES {}\n", self.skeleton.bones.len()));
        for b in &self.skeleton.bones {
            let p = b.parent.map_or(-1_isize, |v| v as isize);
            s.push_str(&format!(
                "BONE {} {} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e}\n",
                b.name,
                p,
                b.rest_local_pos.x,
                b.rest_local_pos.y,
                b.rest_local_pos.z,
                b.rest_local_rot.x,
                b.rest_local_rot.y,
                b.rest_local_rot.z,
                b.rest_local_rot.w,
                b.length
            ));
        }
        s.push_str(&format!("VERTICES {}\n", self.weights.vertex_count));
        for (vi, infs) in self.weights.influences.iter().enumerate() {
            s.push_str(&format!("W {vi} {}", infs.len()));
            for inf in infs {
                s.push_str(&format!(" {}:{:.17e}", inf.bone, inf.weight));
            }
            s.push('\n');
        }
        write_clip(&mut s, &self.clip);
        s
    }

    pub fn from_canonical_string(raw: &str) -> Result<Self, ProjectError> {
        let mut lines = raw.lines().filter(|line| !line.trim().is_empty());
        if lines.next() != Some("RIGPROJ_V1") {
            return Err(ProjectError::CorruptFormat("bad header"));
        }
        let height = row(&mut lines, "REST_HEIGHT", 2)?;
        let rest_height = parse_f(height[1])?;
        let count = parse_count(row(&mut lines, "BONES", 2)?[1], 4096)?;
        let mut bones = Vec::new();
        for _ in 0..count {
            let b = row(&mut lines, "BONE", 11)?;
            let parent = match b[2] {
                "-1" => None,
                value => Some(
                    value
                        .parse()
                        .map_err(|_| ProjectError::CorruptFormat("BONE parent"))?,
                ),
            };
            bones.push(Bone {
                name: b[1].to_owned(),
                parent,
                rest_local_pos: Vec3::new(parse_f(b[3])?, parse_f(b[4])?, parse_f(b[5])?),
                rest_local_rot: Quat {
                    x: parse_f(b[6])?,
                    y: parse_f(b[7])?,
                    z: parse_f(b[8])?,
                    w: parse_f(b[9])?,
                },
                length: parse_f(b[10])?,
            });
        }
        let skeleton = Skeleton { rest_height, bones };
        skeleton
            .validate(4096)
            .map_err(|_| ProjectError::CorruptFormat("invalid skeleton"))?;
        let vertex_count = parse_count(row(&mut lines, "VERTICES", 2)?[1], 1_000_000)?;
        let mut influences = Vec::new();
        for vi in 0..vertex_count {
            let line = lines
                .next()
                .ok_or(ProjectError::CorruptFormat("missing weight row"))?;
            let mut fields = line.split_whitespace();
            if fields.next() != Some("W") || fields.next().and_then(|v| v.parse().ok()) != Some(vi)
            {
                return Err(ProjectError::CorruptFormat("weight vertex index"));
            }
            let n = parse_count(
                fields
                    .next()
                    .ok_or(ProjectError::CorruptFormat("missing weight count"))?,
                count,
            )?;
            let mut list = Vec::new();
            let mut assigned = std::collections::BTreeSet::new();
            for _ in 0..n {
                let (index, w) = fields
                    .next()
                    .and_then(|v| v.split_once(':'))
                    .ok_or(ProjectError::CorruptFormat("weight pair"))?;
                let bone = index
                    .parse()
                    .map_err(|_| ProjectError::CorruptFormat("weight bone"))?;
                if !assigned.insert(bone) {
                    return Err(ProjectError::CorruptFormat("duplicate bone in weight row"));
                }
                list.push(BoneInfluence {
                    bone,
                    weight: parse_f(w)?,
                });
            }
            if fields.next().is_some() {
                return Err(ProjectError::CorruptFormat("extra influences"));
            }
            influences.push(list);
        }
        let weights = SkinWeightTable {
            vertex_count,
            bone_count: count,
            influences,
        };
        weights
            .validate(1e-6)
            .map_err(|_| ProjectError::CorruptFormat("invalid skin weights"))?;
        let clip = read_clip(lines)?;
        Ok(Self {
            skeleton,
            weights,
            clip,
        })
    }
}

fn row<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
    tag: &'static str,
    len: usize,
) -> Result<Vec<&'a str>, ProjectError> {
    let fields: Vec<_> = lines
        .next()
        .ok_or(ProjectError::CorruptFormat(tag))?
        .split_whitespace()
        .take(len + 1)
        .collect();
    if fields.len() != len || fields[0] != tag {
        return Err(ProjectError::CorruptFormat(tag));
    }
    Ok(fields)
}

fn parse_count(field: &str, limit: usize) -> Result<usize, ProjectError> {
    field
        .parse()
        .ok()
        .filter(|n| (1..=limit).contains(n))
        .ok_or(ProjectError::CorruptFormat("invalid record count"))
}

pub(crate) fn write_clip(s: &mut String, clip: &WalkClip) {
    s.push_str(&format!("CLIP {:.17e} {}\n", clip.period, clip.keys.len()));
    for k in &clip.keys {
        s.push_str(&format!(
            "KEY {:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e}\n",
            k.time,
            k.pelvis_offset.x,
            k.pelvis_offset.y,
            k.pelvis_offset.z,
            k.spine_twist,
            k.arm_swing_l,
            k.arm_swing_r,
            k.foot_l_z,
            k.foot_r_z
        ));
    }
}

pub(crate) fn read_clip<'a>(
    mut lines: impl Iterator<Item = &'a str>,
) -> Result<WalkClip, ProjectError> {
    let header = row(&mut lines, "CLIP", 3)?;
    let period = parse_f(header[1])?;
    if period <= 0.0 {
        return Err(ProjectError::CorruptFormat("clip period"));
    }
    let n = parse_count(header[2], 1_000_000)?;
    let mut keys = Vec::new();
    for _ in 0..n {
        let k = row(&mut lines, "KEY", 10)?;
        keys.push(ClipKey {
            time: parse_f(k[1])?,
            pelvis_offset: Vec3::new(parse_f(k[2])?, parse_f(k[3])?, parse_f(k[4])?),
            spine_twist: parse_f(k[5])?,
            arm_swing_l: parse_f(k[6])?,
            arm_swing_r: parse_f(k[7])?,
            foot_l_z: parse_f(k[8])?,
            foot_r_z: parse_f(k[9])?,
        });
    }
    if lines.next().is_some() {
        return Err(ProjectError::CorruptFormat("extra clip records"));
    }
    if keys.len() < 5
        || keys[0].time != 0.0
        || keys.last().is_none_or(|key| key.time != period)
        || keys.windows(2).any(|pair| pair[0].time >= pair[1].time)
    {
        return Err(ProjectError::CorruptFormat("invalid gait key times"));
    }
    Ok(WalkClip { period, keys })
}

fn parse_f(raw: &str) -> Result<f64, ProjectError> {
    let v: f64 = raw
        .parse()
        .map_err(|_| ProjectError::CorruptFormat("bad float"))?;
    if !v.is_finite() {
        return Err(ProjectError::CorruptFormat("non-finite float"));
    }
    Ok(v)
}
