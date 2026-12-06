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
        s.push_str(&format!(
            "CLIP {:.17e} {}\n",
            self.clip.period,
            self.clip.keys.len()
        ));
        for k in &self.clip.keys {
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
        s
    }

    pub fn from_canonical_string(raw: &str) -> Result<Self, ProjectError> {
        let mut lines = raw.lines();
        if lines.next() != Some("RIGPROJ_V1") {
            return Err(ProjectError::CorruptFormat("bad header"));
        }
        let mut rest_height = 0.0_f64;
        let mut bones = Vec::new();
        let mut influences = Vec::new();
        let mut period = 0.0_f64;
        let mut keys = Vec::new();

        for line in lines {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.is_empty() {
                continue;
            }
            match parts[0] {
                "REST_HEIGHT" => {
                    rest_height = parse_f(parts.get(1))?;
                }
                "BONES" | "VERTICES" | "CLIP" => {
                    if parts[0] == "CLIP" {
                        period = parse_f(parts.get(1))?;
                    }
                }
                "BONE" => {
                    if parts.len() != 11 {
                        return Err(ProjectError::CorruptFormat("BONE field count"));
                    }
                    let parent_raw: isize = parts[2]
                        .parse()
                        .map_err(|_| ProjectError::CorruptFormat("BONE parent"))?;
                    let parent = if parent_raw < 0 {
                        None
                    } else {
                        Some(parent_raw as usize)
                    };
                    bones.push(Bone {
                        name: parts[1].to_string(),
                        parent,
                        rest_local_pos: Vec3::new(parse_f(Some(&parts[3]))?, parse_f(Some(&parts[4]))?, parse_f(Some(&parts[5]))?),
                        rest_local_rot: Quat {
                            x: parse_f(Some(&parts[6]))?,
                            y: parse_f(Some(&parts[7]))?,
                            z: parse_f(Some(&parts[8]))?,
                            w: parse_f(Some(&parts[9]))?,
                        },
                        length: parse_f(Some(&parts[10]))?,
                    });
                }
                "W" => {
                    if parts.len() < 3 {
                        return Err(ProjectError::CorruptFormat("W field count"));
                    }
                    let count: usize = parts[2]
                        .parse()
                        .map_err(|_| ProjectError::CorruptFormat("W count"))?;
                    if parts.len() != 3 + count {
                        return Err(ProjectError::CorruptFormat("W items mismatch"));
                    }
                    let mut list = Vec::with_capacity(count);
                    for tok in &parts[3..] {
                        let (b_str, w_str) = tok
                            .split_once(':')
                            .ok_or(ProjectError::CorruptFormat("W pair"))?;
                        let bone: usize = b_str
                            .parse()
                            .map_err(|_| ProjectError::CorruptFormat("W bone"))?;
                        let weight = parse_f(Some(&w_str))?;
                        list.push(BoneInfluence { bone, weight });
                    }
                    influences.push(list);
                }
                "KEY" => {
                    if parts.len() != 10 {
                        return Err(ProjectError::CorruptFormat("KEY field count"));
                    }
                    keys.push(ClipKey {
                        time: parse_f(Some(&parts[1]))?,
                        pelvis_offset: Vec3::new(
                            parse_f(Some(&parts[2]))?,
                            parse_f(Some(&parts[3]))?,
                            parse_f(Some(&parts[4]))?,
                        ),
                        spine_twist: parse_f(Some(&parts[5]))?,
                        arm_swing_l: parse_f(Some(&parts[6]))?,
                        arm_swing_r: parse_f(Some(&parts[7]))?,
                        foot_l_z: parse_f(Some(&parts[8]))?,
                        foot_r_z: parse_f(Some(&parts[9]))?,
                    });
                }
                _ => return Err(ProjectError::CorruptFormat("unknown record")),
            }
        }

        if bones.is_empty() || influences.is_empty() || keys.is_empty() {
            return Err(ProjectError::CorruptFormat("missing project sections"));
        }
        Ok(Self {
            skeleton: Skeleton { rest_height, bones },
            weights: SkinWeightTable {
                vertex_count: influences.len(),
                bone_count: influences.iter().flatten().map(|i| i.bone + 1).max().unwrap_or(1).max(14),
                influences,
            },
            clip: WalkClip { period, keys },
        })
    }
}

fn parse_f(s: Option<&&str>) -> Result<f64, ProjectError> {
    let raw = s.ok_or(ProjectError::CorruptFormat("missing float"))?;
    let v: f64 = raw
        .parse()
        .map_err(|_| ProjectError::CorruptFormat("bad float"))?;
    if !v.is_finite() {
        return Err(ProjectError::CorruptFormat("non-finite float"));
    }
    Ok(v)
}
