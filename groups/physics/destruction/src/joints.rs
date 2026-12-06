//! Weld/bolt joint threshold failure and connected component extraction.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use crate::config::DestructionConfig;
use crate::handoff::{RigidWorldState, WeldJoint};

#[derive(Debug, Clone, PartialEq)]
pub struct ComponentAggregate {
    pub body_ids: Vec<u64>,
    pub total_mass: f64,
    pub com: crate::voronoi::Vec3,
    pub linear_momentum: crate::voronoi::Vec3,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JointError {
    InvalidThreshold,
    MissingBody,
    MissingJoint(u64),
    JointCapExceeded,
}

impl fmt::Display for JointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidThreshold => write!(f, "invalid non-finite or non-positive joint threshold"),
            Self::MissingBody => write!(f, "joint references missing body"),
            Self::MissingJoint(id) => write!(f, "missing joint id {id}"),
            Self::JointCapExceeded => write!(f, "joint count exceeds max_joints"),
        }
    }
}

impl std::error::Error for JointError {}

pub fn add_weld_joint(
    world: &mut RigidWorldState,
    body_a: u64,
    body_b: u64,
    force_threshold: f64,
    torque_threshold: f64,
    cfg: &DestructionConfig,
) -> Result<u64, JointError> {
    if world.joints.len() >= cfg.max_joints {
        return Err(JointError::JointCapExceeded);
    }
    if body_a == body_b || !world.bodies.contains_key(&body_a) || !world.bodies.contains_key(&body_b) {
        return Err(JointError::MissingBody);
    }
    if !force_threshold.is_finite()
        || force_threshold <= 0.0
        || !torque_threshold.is_finite()
        || torque_threshold <= 0.0
    {
        return Err(JointError::InvalidThreshold);
    }
    let id = world.next_id;
    world.next_id += 1;
    world.joints.insert(
        id,
        WeldJoint {
            id,
            body_a,
            body_b,
            force_threshold,
            torque_threshold,
            broken: false,
        },
    );
    Ok(id)
}

/// Applies `(joint_id, applied_force, applied_torque)` atomically; `applied >= threshold` breaks joint.
pub fn evaluate_joint_failures(
    world: &mut RigidWorldState,
    loads: &[(u64, f64, f64)],
) -> Result<Vec<u64>, JointError> {
    for &(jid, f, t) in loads {
        if !world.joints.contains_key(&jid) {
            return Err(JointError::MissingJoint(jid));
        }
        if !f.is_finite() || f < 0.0 || !t.is_finite() || t < 0.0 {
            return Err(JointError::InvalidThreshold);
        }
    }
    let mut newly_broken = Vec::new();
    for &(jid, f, t) in loads {
        let j = world.joints.get_mut(&jid).ok_or(JointError::MissingJoint(jid))?;
        if !j.broken && (f >= j.force_threshold || t >= j.torque_threshold) {
            j.broken = true;
            newly_broken.push(jid);
        }
    }
    Ok(newly_broken)
}

/// Extracts deterministically ordered connected components over unbroken weld/bolt joints.
#[must_use]
pub fn connected_components(world: &RigidWorldState) -> Vec<ComponentAggregate> {
    let mut adj: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for &id in world.bodies.keys() {
        adj.insert(id, Vec::new());
    }
    for j in world.joints.values() {
        if !j.broken
            && adj.contains_key(&j.body_a)
            && adj.contains_key(&j.body_b)
        {
            adj.get_mut(&j.body_a).unwrap().push(j.body_b);
            adj.get_mut(&j.body_b).unwrap().push(j.body_a);
        }
    }
    let mut visited = BTreeSet::new();
    let mut out = Vec::new();
    for &start in world.bodies.keys() {
        if !visited.insert(start) {
            continue;
        }
        let mut q = VecDeque::new();
        q.push_back(start);
        let mut comp = Vec::new();
        while let Some(u) = q.pop_front() {
            comp.push(u);
            if let Some(nbrs) = adj.get(&u) {
                for &v in nbrs {
                    if visited.insert(v) {
                        q.push_back(v);
                    }
                }
            }
        }
        comp.sort_unstable();
        let mut m_tot = 0.0_f64;
        let mut mr = crate::voronoi::Vec3::ZERO;
        let mut p_tot = crate::voronoi::Vec3::ZERO;
        for &bid in &comp {
            let b = &world.bodies[&bid];
            m_tot += b.mass;
            mr = mr + b.pos * b.mass;
            p_tot = p_tot + b.vel * b.mass;
        }
        let com = if m_tot > 0.0 { mr * (1.0 / m_tot) } else { crate::voronoi::Vec3::ZERO };
        out.push(ComponentAggregate {
            body_ids: comp,
            total_mass: m_tot,
            com,
            linear_momentum: p_tot,
        });
    }
    out
}
