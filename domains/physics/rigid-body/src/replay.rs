use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use crate::body::{BodyDesc, BodyId, BodyKindSpec, Shape};
use crate::joints::JointKind;
use crate::settings::{Rigid31Settings, parse_strict_f64};
use crate::step::World;
use crate::{PhysicsError, Quat, Vec3, canonical_f64_bits, validate_finite_f64};

pub const STREAM_MAGIC: [u8; 4] = *b"R31T";
pub const STREAM_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq)]
pub struct R31tBodyMeta {
    pub id_raw: u64,
    pub kind: u8,
    pub mass: f64,
    pub inertia_local: [f64; 3],
}

#[derive(Debug, Clone, PartialEq)]
pub struct R31tHeader {
    pub version: u32,
    pub bodies: Vec<R31tBodyMeta>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct R31tBodyState {
    pub id_raw: u64,
    pub active: u8,
    pub pos: [f64; 3],
    pub quat: [f64; 4],
    pub lin_vel: [f64; 3],
    pub ang_vel: [f64; 3],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct R31tManifoldPoint {
    pub feature_id: u32,
    pub lambda_n: f64,
    pub lambda_t1: f64,
    pub lambda_t2: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct R31tManifold {
    pub body_a_raw: u64,
    pub body_b_raw: u64,
    pub points: Vec<R31tManifoldPoint>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct R31tJointState {
    pub joint_id: u64,
    pub kind: u8,
    pub warm_impulses: [f64; 5],
}

#[derive(Debug, Clone, PartialEq)]
pub struct R31tFrame {
    pub step: u64,
    pub bodies: Vec<R31tBodyState>,
    pub manifolds: Vec<R31tManifold>,
    pub joints: Vec<R31tJointState>,
}

#[derive(Debug, Clone)]
pub struct ReplayCompareStats {
    pub steps_compared: u64,
    pub total_bytes_a: u64,
    pub total_bytes_b: u64,
}

#[inline]
fn push_f64(buf: &mut Vec<u8>, v: f64) -> Result<(), PhysicsError> {
    let bits = canonical_f64_bits(v)?;
    buf.extend_from_slice(&bits.to_le_bytes());
    Ok(())
}

#[inline]
fn push_vec3(buf: &mut Vec<u8>, v: Vec3) -> Result<(), PhysicsError> {
    push_f64(buf, v.x)?;
    push_f64(buf, v.y)?;
    push_f64(buf, v.z)?;
    Ok(())
}

#[inline]
fn push_quat(buf: &mut Vec<u8>, q: Quat) -> Result<(), PhysicsError> {
    push_f64(buf, q.w)?;
    push_f64(buf, q.x)?;
    push_f64(buf, q.y)?;
    push_f64(buf, q.z)?;
    Ok(())
}

#[derive(Debug, Default)]
pub struct FrameEncoder {
    buf: Vec<u8>,
    body_refs: Vec<(u64, usize)>,
    manifold_refs: Vec<(u64, u64, usize)>,
    joint_refs: Vec<(u64, usize)>,
}

impl FrameEncoder {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(262_144),
            body_refs: Vec::with_capacity(1024),
            manifold_refs: Vec::with_capacity(1024),
            joint_refs: Vec::with_capacity(64),
        }
    }

    pub fn encode_header(&mut self, world: &World) -> Result<&[u8], PhysicsError> {
        self.buf.clear();
        self.body_refs.clear();
        for slot in 0..world.arena.slot_count() {
            if let Some(b) = world.arena.get_slot(slot) {
                self.body_refs.push((b.id.raw(), slot));
            }
        }
        self.body_refs.sort_unstable_by_key(|&(id, _)| id);

        self.buf.extend_from_slice(&STREAM_MAGIC);
        self.buf.extend_from_slice(&STREAM_VERSION.to_le_bytes());
        let count = u32::try_from(self.body_refs.len()).map_err(|_| PhysicsError::ResourceLimit {
            context: "body metadata count overflow".to_string(),
        })?;
        self.buf.extend_from_slice(&count.to_le_bytes());

        for &(id_raw, slot) in &self.body_refs {
            let b = world.arena.get_slot(slot).unwrap();
            self.buf.extend_from_slice(&id_raw.to_le_bytes());
            self.buf
                .push(if b.kind.is_dynamic() { 1u8 } else { 0u8 });
            push_f64(&mut self.buf, b.kind.mass())?;
            push_vec3(&mut self.buf, b.kind.inertia_local())?;
        }
        Ok(&self.buf)
    }

    pub fn encode_frame(&mut self, world: &World, step: u64) -> Result<&[u8], PhysicsError> {
        self.buf.clear();
        self.body_refs.clear();
        self.manifold_refs.clear();
        self.joint_refs.clear();

        self.buf.extend_from_slice(&step.to_le_bytes());

        for slot in 0..world.arena.slot_count() {
            if let Some(b) = world.arena.get_slot(slot) {
                self.body_refs.push((b.id.raw(), slot));
            }
        }
        self.body_refs.sort_unstable_by_key(|&(id, _)| id);
        let bcount = u32::try_from(self.body_refs.len()).map_err(|_| PhysicsError::ResourceLimit {
            context: "body count overflow".to_string(),
        })?;
        self.buf.extend_from_slice(&bcount.to_le_bytes());

        for &(id_raw, slot) in &self.body_refs {
            let b = world.arena.get_slot(slot).unwrap();
            self.buf.extend_from_slice(&id_raw.to_le_bytes());
            self.buf.push(u8::from(b.active));
            push_vec3(&mut self.buf, b.position)?;
            push_quat(&mut self.buf, b.orientation)?;
            push_vec3(&mut self.buf, b.linear_velocity)?;
            push_vec3(&mut self.buf, b.angular_velocity)?;
        }

        for (idx, m) in world.contacts.manifolds.iter().enumerate() {
            self.manifold_refs
                .push((m.body_a.raw(), m.body_b.raw(), idx));
        }
        self.manifold_refs
            .sort_unstable_by_key(|&(a, b, _)| (a, b));
        let mcount =
            u32::try_from(self.manifold_refs.len()).map_err(|_| PhysicsError::ResourceLimit {
                context: "manifold count overflow".to_string(),
            })?;
        self.buf.extend_from_slice(&mcount.to_le_bytes());

        for &(a_raw, b_raw, idx) in &self.manifold_refs {
            let m = &world.contacts.manifolds[idx];
            self.buf.extend_from_slice(&a_raw.to_le_bytes());
            self.buf.extend_from_slice(&b_raw.to_le_bytes());
            self.buf.push(m.point_count);
            for pt in &m.points[..m.point_count as usize] {
                self.buf.extend_from_slice(&pt.feature_id.to_le_bytes());
                push_f64(&mut self.buf, pt.lambda_n)?;
                push_f64(&mut self.buf, pt.lambda_t1)?;
                push_f64(&mut self.buf, pt.lambda_t2)?;
            }
        }

        let joints_vec: Vec<_> = world.joints.iter().collect();
        for (idx, j) in joints_vec.iter().enumerate() {
            self.joint_refs.push((j.id.raw(), idx));
        }
        self.joint_refs.sort_unstable_by_key(|&(id, _)| id);
        let jcount =
            u32::try_from(self.joint_refs.len()).map_err(|_| PhysicsError::ResourceLimit {
                context: "joint count overflow".to_string(),
            })?;
        self.buf.extend_from_slice(&jcount.to_le_bytes());

        for &(jid, idx) in &self.joint_refs {
            let j = joints_vec[idx];
            self.buf.extend_from_slice(&jid.to_le_bytes());
            let kind_tag = match j.kind {
                JointKind::Distance { .. } => 0u8,
                JointKind::Hinge { .. } => 1u8,
            };
            self.buf.push(kind_tag);
            for w in j.warm_impulses {
                push_f64(&mut self.buf, w)?;
            }
        }

        Ok(&self.buf)
    }

    pub fn write_header(
        &mut self,
        world: &World,
        out: &mut impl Write,
        bytes_written: &mut u64,
    ) -> Result<(), PhysicsError> {
        let max_bytes = world.settings.rigid31_max_output_bytes;
        let slice = self.encode_header(world)?;
        let next = bytes_written
            .checked_add(slice.len() as u64)
            .ok_or_else(|| PhysicsError::ResourceLimit {
                context: "output byte counter overflow".to_string(),
            })?;
        if next > max_bytes {
            return Err(PhysicsError::ResourceLimit {
                context: format!("output bytes {next} exceeds max_output_bytes {max_bytes}"),
            });
        }
        out.write_all(slice).map_err(|e| PhysicsError::Io {
            path: "<replay_stream>".to_string(),
            source: e,
        })?;
        *bytes_written = next;
        Ok(())
    }

    pub fn write_frame(
        &mut self,
        world: &World,
        step: u64,
        out: &mut impl Write,
        bytes_written: &mut u64,
    ) -> Result<(), PhysicsError> {
        let max_bytes = world.settings.rigid31_max_output_bytes;
        let slice = self.encode_frame(world, step)?;
        let next = bytes_written
            .checked_add(slice.len() as u64)
            .ok_or_else(|| PhysicsError::ResourceLimit {
                context: "output byte counter overflow".to_string(),
            })?;
        if next > max_bytes {
            return Err(PhysicsError::ResourceLimit {
                context: format!("output bytes {next} exceeds max_output_bytes {max_bytes}"),
            });
        }
        out.write_all(slice).map_err(|e| PhysicsError::Io {
            path: "<replay_stream>".to_string(),
            source: e,
        })?;
        *bytes_written = next;
        Ok(())
    }
}

pub fn serialize_world_snapshot(world: &World) -> Result<Vec<u8>, PhysicsError> {
    let mut enc = FrameEncoder::new();
    let mut out = Vec::new();
    let mut written = 0u64;
    enc.write_header(world, &mut out, &mut written)?;
    enc.write_frame(world, world.step_count, &mut out, &mut written)?;
    Ok(out)
}

fn read_exact_or_eof(r: &mut impl Read, buf: &mut [u8]) -> Result<bool, PhysicsError> {
    let mut read_total = 0usize;
    while read_total < buf.len() {
        match r.read(&mut buf[read_total..]) {
            Ok(0) => {
                if read_total == 0 {
                    return Ok(false);
                }
                return Err(PhysicsError::MalformedSyntax {
                    line: 0,
                    detail: format!(
                        "truncated R31T record: expected {} bytes, got {}",
                        buf.len(),
                        read_total
                    ),
                });
            }
            Ok(n) => read_total += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(PhysicsError::Io {
                    path: "<replay_stream>".to_string(),
                    source: e,
                });
            }
        }
    }
    Ok(true)
}

fn read_f64_le(bytes: &[u8], ctx: &str) -> Result<f64, PhysicsError> {
    let arr: [u8; 8] = bytes.try_into().unwrap();
    let v = f64::from_le_bytes(arr);
    validate_finite_f64(v, ctx)
}

pub fn read_stream_header(
    r: &mut impl Read,
    settings: &Rigid31Settings,
) -> Result<(R31tHeader, Vec<u8>), PhysicsError> {
    let mut fixed = [0u8; 12];
    if !read_exact_or_eof(r, &mut fixed)? {
        return Err(PhysicsError::EmptyInput);
    }
    if fixed[0..4] != STREAM_MAGIC {
        return Err(PhysicsError::MalformedSyntax {
            line: 0,
            detail: "invalid R31T stream magic".to_string(),
        });
    }
    let version = u32::from_le_bytes(fixed[4..8].try_into().unwrap());
    if version != STREAM_VERSION {
        return Err(PhysicsError::UnknownVersion(version as u64));
    }
    let body_count = u32::from_le_bytes(fixed[8..12].try_into().unwrap()) as usize;
    if body_count > settings.rigid31_max_bodies {
        return Err(PhysicsError::ResourceLimit {
            context: format!(
                "R31T header body_count {body_count} exceeds max_bodies {}",
                settings.rigid31_max_bodies
            ),
        });
    }

    let mut raw = Vec::with_capacity(12 + body_count * 41);
    raw.extend_from_slice(&fixed);
    let tail_len = body_count * 41;
    let start = raw.len();
    raw.resize(start + tail_len, 0);
    if tail_len > 0 && !read_exact_or_eof(r, &mut raw[start..])? {
        return Err(PhysicsError::MalformedSyntax {
            line: 0,
            detail: "truncated R31T header body metadata".to_string(),
        });
    }

    let mut bodies = Vec::with_capacity(body_count);
    for chunk in raw[12..].as_chunks::<41>().0 {
        let id_raw = u64::from_le_bytes(chunk[0..8].try_into().unwrap());
        let kind = chunk[8];
        if kind > 1 {
            return Err(PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("invalid R31T body kind {kind}"),
            });
        }
        let mass = read_f64_le(&chunk[9..17], "r31t.mass")?;
        let inertia_local = [
            read_f64_le(&chunk[17..25], "r31t.inertia.x")?,
            read_f64_le(&chunk[25..33], "r31t.inertia.y")?,
            read_f64_le(&chunk[33..41], "r31t.inertia.z")?,
        ];
        bodies.push(R31tBodyMeta {
            id_raw,
            kind,
            mass,
            inertia_local,
        });
    }

    Ok((R31tHeader { version, bodies }, raw))
}

pub fn read_step_frame(
    r: &mut impl Read,
    settings: &Rigid31Settings,
) -> Result<Option<(R31tFrame, Vec<u8>)>, PhysicsError> {
    let mut prefix = [0u8; 12];
    if !read_exact_or_eof(r, &mut prefix)? {
        return Ok(None);
    }
    let step = u64::from_le_bytes(prefix[0..8].try_into().unwrap());
    let body_count = u32::from_le_bytes(prefix[8..12].try_into().unwrap()) as usize;
    if body_count > settings.rigid31_max_bodies {
        return Err(PhysicsError::ResourceLimit {
            context: format!(
                "R31T frame body_count {body_count} exceeds max_bodies {}",
                settings.rigid31_max_bodies
            ),
        });
    }

    let mut raw = Vec::with_capacity(12 + body_count * 113 + 128);
    raw.extend_from_slice(&prefix);

    let bodies_bytes = body_count * 113;
    let b_start = raw.len();
    raw.resize(b_start + bodies_bytes, 0);
    if bodies_bytes > 0 && !read_exact_or_eof(r, &mut raw[b_start..])? {
        return Err(PhysicsError::MalformedSyntax {
            line: 0,
            detail: format!("truncated R31T body records at step {step}"),
        });
    }

    let mut bodies = Vec::with_capacity(body_count);
    for chunk in raw[b_start..].as_chunks::<113>().0 {
        let id_raw = u64::from_le_bytes(chunk[0..8].try_into().unwrap());
        let active = chunk[8];
        if active > 1 {
            return Err(PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("invalid active flag {active}"),
            });
        }
        let pos = [
            read_f64_le(&chunk[9..17], "r31t.pos.x")?,
            read_f64_le(&chunk[17..25], "r31t.pos.y")?,
            read_f64_le(&chunk[25..33], "r31t.pos.z")?,
        ];
        let quat = [
            read_f64_le(&chunk[33..41], "r31t.quat.w")?,
            read_f64_le(&chunk[41..49], "r31t.quat.x")?,
            read_f64_le(&chunk[49..57], "r31t.quat.y")?,
            read_f64_le(&chunk[57..65], "r31t.quat.z")?,
        ];
        let lin_vel = [
            read_f64_le(&chunk[65..73], "r31t.lin_vel.x")?,
            read_f64_le(&chunk[73..81], "r31t.lin_vel.y")?,
            read_f64_le(&chunk[81..89], "r31t.lin_vel.z")?,
        ];
        let ang_vel = [
            read_f64_le(&chunk[89..97], "r31t.ang_vel.x")?,
            read_f64_le(&chunk[97..105], "r31t.ang_vel.y")?,
            read_f64_le(&chunk[105..113], "r31t.ang_vel.z")?,
        ];
        bodies.push(R31tBodyState {
            id_raw,
            active,
            pos,
            quat,
            lin_vel,
            ang_vel,
        });
    }

    let mut m_hdr = [0u8; 4];
    if !read_exact_or_eof(r, &mut m_hdr)? {
        return Err(PhysicsError::MalformedSyntax {
            line: 0,
            detail: format!("truncated manifold count at step {step}"),
        });
    }
    raw.extend_from_slice(&m_hdr);
    let m_count = u32::from_le_bytes(m_hdr) as usize;
    if m_count > settings.rigid31_max_pairs {
        return Err(PhysicsError::ResourceLimit {
            context: format!(
                "R31T manifold_count {m_count} exceeds max_pairs {}",
                settings.rigid31_max_pairs
            ),
        });
    }

    let mut manifolds = Vec::with_capacity(m_count.min(1024));
    for _ in 0..m_count {
        let mut mh = [0u8; 17];
        if !read_exact_or_eof(r, &mut mh)? {
            return Err(PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("truncated manifold header at step {step}"),
            });
        }
        raw.extend_from_slice(&mh);
        let body_a_raw = u64::from_le_bytes(mh[0..8].try_into().unwrap());
        let body_b_raw = u64::from_le_bytes(mh[8..16].try_into().unwrap());
        let pcount = mh[16] as usize;
        if pcount > 4 {
            return Err(PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("manifold point_count {pcount} > 4"),
            });
        }
        let pts_len = pcount * 28;
        let p_start = raw.len();
        raw.resize(p_start + pts_len, 0);
        if pts_len > 0 && !read_exact_or_eof(r, &mut raw[p_start..])? {
            return Err(PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("truncated manifold points at step {step}"),
            });
        }
        let mut points = Vec::with_capacity(pcount);
        for pc in raw[p_start..].as_chunks::<28>().0 {
            points.push(R31tManifoldPoint {
                feature_id: u32::from_le_bytes(pc[0..4].try_into().unwrap()),
                lambda_n: read_f64_le(&pc[4..12], "r31t.lambda_n")?,
                lambda_t1: read_f64_le(&pc[12..20], "r31t.lambda_t1")?,
                lambda_t2: read_f64_le(&pc[20..28], "r31t.lambda_t2")?,
            });
        }
        manifolds.push(R31tManifold {
            body_a_raw,
            body_b_raw,
            points,
        });
    }

    let mut j_hdr = [0u8; 4];
    if !read_exact_or_eof(r, &mut j_hdr)? {
        return Err(PhysicsError::MalformedSyntax {
            line: 0,
            detail: format!("truncated joint count at step {step}"),
        });
    }
    raw.extend_from_slice(&j_hdr);
    let j_count = u32::from_le_bytes(j_hdr) as usize;
    if j_count > settings.rigid31_max_joints {
        return Err(PhysicsError::ResourceLimit {
            context: format!(
                "R31T joint_count {j_count} exceeds max_joints {}",
                settings.rigid31_max_joints
            ),
        });
    }

    let j_bytes = j_count * 49;
    let j_start = raw.len();
    raw.resize(j_start + j_bytes, 0);
    if j_bytes > 0 && !read_exact_or_eof(r, &mut raw[j_start..])? {
        return Err(PhysicsError::MalformedSyntax {
            line: 0,
            detail: format!("truncated joint records at step {step}"),
        });
    }

    let mut joints = Vec::with_capacity(j_count);
    for jc in raw[j_start..].as_chunks::<49>().0 {
        let joint_id = u64::from_le_bytes(jc[0..8].try_into().unwrap());
        let kind = jc[8];
        if kind > 1 {
            return Err(PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("invalid R31T joint kind {kind}"),
            });
        }
        let warm_impulses = [
            read_f64_le(&jc[9..17], "r31t.joint.w0")?,
            read_f64_le(&jc[17..25], "r31t.joint.w1")?,
            read_f64_le(&jc[25..33], "r31t.joint.w2")?,
            read_f64_le(&jc[33..41], "r31t.joint.w3")?,
            read_f64_le(&jc[41..49], "r31t.joint.w4")?,
        ];
        joints.push(R31tJointState {
            joint_id,
            kind,
            warm_impulses,
        });
    }

    Ok(Some((
        R31tFrame {
            step,
            bodies,
            manifolds,
            joints,
        },
        raw,
    )))
}

pub fn read_all_stream(
    r: &mut impl Read,
    settings: &Rigid31Settings,
) -> Result<(R31tHeader, Vec<R31tFrame>), PhysicsError> {
    let (hdr, _) = read_stream_header(r, settings)?;
    let mut frames = Vec::new();
    while let Some((frame, _)) = read_step_frame(r, settings)? {
        frames.push(frame);
        if frames.len() as u64 > settings.rigid31_max_steps {
            return Err(PhysicsError::ResourceLimit {
                context: "R31T stream exceeded max_steps".to_string(),
            });
        }
    }
    Ok((hdr, frames))
}

fn first_diff_index(a: &[u8], b: &[u8]) -> Option<usize> {
    let min_len = a.len().min(b.len());
    for i in 0..min_len {
        if a[i] != b[i] {
            return Some(i);
        }
    }
    if a.len() != b.len() {
        Some(min_len)
    } else {
        None
    }
}

pub fn compare_r31t_streams<R1: Read, R2: Read>(
    mut r1: R1,
    mut r2: R2,
    expected_steps: u64,
    settings: &Rigid31Settings,
) -> Result<ReplayCompareStats, PhysicsError> {
    let (_, hdr_a) = read_stream_header(&mut r1, settings)?;
    let (_, hdr_b) = read_stream_header(&mut r2, settings)?;
    if let Some(idx) = first_diff_index(&hdr_a, &hdr_b) {
        return Err(PhysicsError::ReplayMismatch {
            step: 0,
            byte_offset: idx as u64,
            detail: format!(
                "stream header mismatch (len_a={}, len_b={})",
                hdr_a.len(),
                hdr_b.len()
            ),
        });
    }

    let mut total_a = hdr_a.len() as u64;
    let mut total_b = hdr_b.len() as u64;
    let mut raw_a = Vec::with_capacity(262_144);
    let mut raw_b = Vec::with_capacity(262_144);

    for expected_step in 0..expected_steps {
        let ok_a = read_raw_frame_into(&mut r1, settings, expected_step, &mut raw_a)?;
        let ok_b = read_raw_frame_into(&mut r2, settings, expected_step, &mut raw_b)?;
        match (ok_a, ok_b) {
            (Some(step_a), Some(step_b)) => {
                if step_a != expected_step || step_b != expected_step {
                    return Err(PhysicsError::ReplayMismatch {
                        step: expected_step,
                        byte_offset: total_a,
                        detail: format!(
                            "unexpected step number: got a={step_a}, b={step_b}"
                        ),
                    });
                }
                if raw_a != raw_b {
                    let idx = first_diff_index(&raw_a, &raw_b).unwrap_or(0);
                    return Err(PhysicsError::ReplayMismatch {
                        step: expected_step,
                        byte_offset: total_a + (idx as u64),
                        detail: format!(
                            "frame byte mismatch at step {expected_step} (len_a={}, len_b={})",
                            raw_a.len(),
                            raw_b.len()
                        ),
                    });
                }
                total_a += raw_a.len() as u64;
                total_b += raw_b.len() as u64;
            }
            (None, None) => {
                return Err(PhysicsError::ReplayMismatch {
                    step: expected_step,
                    byte_offset: total_a,
                    detail: format!(
                        "missing step {expected_step} of {expected_steps} (premature EOF in both streams)"
                    ),
                });
            }
            (Some(_), None) => {
                return Err(PhysicsError::ReplayMismatch {
                    step: expected_step,
                    byte_offset: total_a,
                    detail: format!(
                        "stream B truncated before step {expected_step} (stream A has {} bytes)",
                        raw_a.len()
                    ),
                });
            }
            (None, Some(_)) => {
                return Err(PhysicsError::ReplayMismatch {
                    step: expected_step,
                    byte_offset: total_b,
                    detail: format!(
                        "stream A truncated before step {expected_step} (stream B has {} bytes)",
                        raw_b.len()
                    ),
                });
            }
        }
    }

    // Reject trailing unread garbage bytes on either stream
    let mut tail_a = [0u8; 1];
    let mut tail_b = [0u8; 1];
    let extra_a = r1.read(&mut tail_a).map_err(|e| PhysicsError::Io {
        path: "<replay_stream_a>".to_string(),
        source: e,
    })?;
    let extra_b = r2.read(&mut tail_b).map_err(|e| PhysicsError::Io {
        path: "<replay_stream_b>".to_string(),
        source: e,
    })?;
    if extra_a > 0 || extra_b > 0 {
        return Err(PhysicsError::ReplayMismatch {
            step: expected_steps,
            byte_offset: total_a,
            detail: format!("trailing unread bytes after step {expected_steps}"),
        });
    }

    Ok(ReplayCompareStats {
        steps_compared: expected_steps,
        total_bytes_a: total_a,
        total_bytes_b: total_b,
    })
}

fn read_raw_frame_into(
    r: &mut impl Read,
    settings: &Rigid31Settings,
    expected_step: u64,
    raw: &mut Vec<u8>,
) -> Result<Option<u64>, PhysicsError> {
    raw.clear();
    let mut prefix = [0u8; 12];
    if !read_exact_or_eof(r, &mut prefix)? {
        return Ok(None);
    }
    let step = u64::from_le_bytes(prefix[0..8].try_into().unwrap());
    let body_count = u32::from_le_bytes(prefix[8..12].try_into().unwrap()) as usize;
    if body_count > settings.rigid31_max_bodies {
        return Err(PhysicsError::ResourceLimit {
            context: format!(
                "R31T frame body_count {body_count} exceeds max_bodies {}",
                settings.rigid31_max_bodies
            ),
        });
    }
    raw.extend_from_slice(&prefix);

    let bodies_bytes = body_count * 113;
    let b_start = raw.len();
    raw.resize(b_start + bodies_bytes, 0);
    if bodies_bytes > 0 && !read_exact_or_eof(r, &mut raw[b_start..])? {
        return Err(PhysicsError::MalformedSyntax {
            line: 0,
            detail: format!("truncated R31T body records at step {expected_step}"),
        });
    }
    for chunk in raw[b_start..].as_chunks::<113>().0 {
        if chunk[8] > 1 {
            return Err(PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("invalid active flag {}", chunk[8]),
            });
        }
        for off in (9..113).step_by(8) {
            let v = f64::from_le_bytes(chunk[off..off + 8].try_into().unwrap());
            if !v.is_finite() {
                return Err(PhysicsError::NonFinite {
                    context: format!("R31T body float at step {expected_step}"),
                });
            }
        }
    }

    let mut m_hdr = [0u8; 4];
    if !read_exact_or_eof(r, &mut m_hdr)? {
        return Err(PhysicsError::MalformedSyntax {
            line: 0,
            detail: format!("truncated manifold count at step {expected_step}"),
        });
    }
    raw.extend_from_slice(&m_hdr);
    let m_count = u32::from_le_bytes(m_hdr) as usize;
    if m_count > settings.rigid31_max_pairs {
        return Err(PhysicsError::ResourceLimit {
            context: format!(
                "R31T manifold_count {m_count} exceeds max_pairs {}",
                settings.rigid31_max_pairs
            ),
        });
    }
    for _ in 0..m_count {
        let mut mh = [0u8; 17];
        if !read_exact_or_eof(r, &mut mh)? {
            return Err(PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("truncated manifold header at step {expected_step}"),
            });
        }
        raw.extend_from_slice(&mh);
        let pcount = mh[16] as usize;
        if pcount > 4 {
            return Err(PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("manifold point_count {pcount} > 4"),
            });
        }
        let pts_len = pcount * 28;
        let p_start = raw.len();
        raw.resize(p_start + pts_len, 0);
        if pts_len > 0 && !read_exact_or_eof(r, &mut raw[p_start..])? {
            return Err(PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("truncated manifold points at step {expected_step}"),
            });
        }
        for pc in raw[p_start..].as_chunks::<28>().0 {
            for off in [4usize, 12, 20] {
                let v = f64::from_le_bytes(pc[off..off + 8].try_into().unwrap());
                if !v.is_finite() {
                    return Err(PhysicsError::NonFinite {
                        context: format!("R31T manifold float at step {expected_step}"),
                    });
                }
            }
        }
    }

    let mut j_hdr = [0u8; 4];
    if !read_exact_or_eof(r, &mut j_hdr)? {
        return Err(PhysicsError::MalformedSyntax {
            line: 0,
            detail: format!("truncated joint count at step {expected_step}"),
        });
    }
    raw.extend_from_slice(&j_hdr);
    let j_count = u32::from_le_bytes(j_hdr) as usize;
    if j_count > settings.rigid31_max_joints {
        return Err(PhysicsError::ResourceLimit {
            context: format!(
                "R31T joint_count {j_count} exceeds max_joints {}",
                settings.rigid31_max_joints
            ),
        });
    }
    let j_bytes = j_count * 49;
    let j_start = raw.len();
    raw.resize(j_start + j_bytes, 0);
    if j_bytes > 0 && !read_exact_or_eof(r, &mut raw[j_start..])? {
        return Err(PhysicsError::MalformedSyntax {
            line: 0,
            detail: format!("truncated joint records at step {expected_step}"),
        });
    }
    for jc in raw[j_start..].as_chunks::<49>().0 {
        if jc[8] > 1 {
            return Err(PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("invalid R31T joint kind {}", jc[8]),
            });
        }
        for off in (9..49).step_by(8) {
            let v = f64::from_le_bytes(jc[off..off + 8].try_into().unwrap());
            if !v.is_finite() {
                return Err(PhysicsError::NonFinite {
                    context: format!("R31T joint float at step {expected_step}"),
                });
            }
        }
    }

    Ok(Some(step))
}

enum PipeMsg {
    Chunk(Vec<u8>),
    Eof,
    IoErr(io::Error),
}

struct BoundedPipeReader {
    rx: Receiver<PipeMsg>,
    cur: Vec<u8>,
    pos: usize,
    eof: bool,
    deadline: Instant,
    child: Child,
    exited_at: Option<Instant>,
    pipe_drain_grace: Duration,
}

impl BoundedPipeReader {
    fn new(mut child: mut_child_box::ChildHandle, deadline: Instant) -> Self {
        let (tx, rx) = mpsc::sync_channel::<PipeMsg>(16);
        let stdout = child.stdout.take().expect("stdout piped");
        let _handle = thread::spawn(move || {
            let mut reader = BufReader::with_capacity(256 * 1024, stdout);
            loop {
                let mut buf = vec![0u8; 64 * 1024];
                match reader.read(&mut buf) {
                    Ok(0) => {
                        let _ = tx.send(PipeMsg::Eof);
                        break;
                    }
                    Ok(n) => {
                        buf.truncate(n);
                        if tx.send(PipeMsg::Chunk(buf)).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        let _ = tx.send(PipeMsg::IoErr(e));
                        break;
                    }
                }
            }
        });
        Self {
            rx,
            cur: Vec::new(),
            pos: 0,
            eof: false,
            deadline,
            child: child.child,
            exited_at: None,
            pipe_drain_grace: Duration::from_millis(400),
        }
    }

    fn kill_and_wait(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

mod mut_child_box {
    use std::process::{Child, ChildStdout};
    pub struct ChildHandle {
        pub child: Child,
        pub stdout: Option<ChildStdout>,
    }
}

impl Read for BoundedPipeReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while self.pos >= self.cur.len() {
            if self.eof {
                return Ok(0);
            }
            let now = Instant::now();
            if now >= self.deadline {
                self.kill_and_wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "replay_probe exceeded probe_timeout_seconds",
                ));
            }
            if self.exited_at.is_none()
                && let Ok(Some(_status)) = self.child.try_wait()
            {
                self.exited_at = Some(now);
            }
            if let Some(ex) = self.exited_at
                && now.duration_since(ex) >= self.pipe_drain_grace
            {
                self.kill_and_wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "child exited while pipe remained open (grandchild pipe retention)",
                ));
            }

            let wait = self
                .deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(50));
            match self.rx.recv_timeout(wait) {
                Ok(PipeMsg::Chunk(c)) => {
                    self.cur = c;
                    self.pos = 0;
                }
                Ok(PipeMsg::Eof) => {
                    self.eof = true;
                    return Ok(0);
                }
                Ok(PipeMsg::IoErr(e)) => return Err(e),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    self.eof = true;
                    return Ok(0);
                }
            }
        }

        let avail = &self.cur[self.pos..];
        let n = avail.len().min(out.len());
        out[..n].copy_from_slice(&avail[..n]);
        self.pos += n;
        Ok(n)
    }
}

fn spawn_stderr_drain(stderr: Option<std::process::ChildStderr>) -> Receiver<String> {
    let (tx, rx) = mpsc::sync_channel::<String>(1);
    if let Some(err_stream) = stderr {
        let _handle = thread::spawn(move || {
            let mut buf = Vec::new();
            let mut limited = err_stream.take(65_536);
            let _ = limited.read_to_end(&mut buf);
            let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
        });
    } else {
        let _ = tx.send(String::new());
    }
    rx
}

pub fn compare_probe_streams(
    probe_exe: &Path,
    args_a: &[&str],
    args_b: &[&str],
    work_dir: &Path,
    expected_steps: u64,
    timeout_seconds: u64,
    settings: &Rigid31Settings,
) -> Result<ReplayCompareStats, PhysicsError> {
    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);

    let mut child_a = Command::new(probe_exe)
        .args(args_a)
        .current_dir(work_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| PhysicsError::Io {
            path: probe_exe.display().to_string(),
            source: e,
        })?;

    let mut child_b = match Command::new(probe_exe)
        .args(args_b)
        .current_dir(work_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = child_a.kill();
            let _ = child_a.wait();
            return Err(PhysicsError::Io {
                path: probe_exe.display().to_string(),
                source: e,
            });
        }
    };

    let stdout_a = child_a.stdout.take();
    let stdout_b = child_b.stdout.take();
    let stderr_rx_a = spawn_stderr_drain(child_a.stderr.take());
    let stderr_rx_b = spawn_stderr_drain(child_b.stderr.take());

    let mut reader_a = BoundedPipeReader::new(
        mut_child_box::ChildHandle {
            child: child_a,
            stdout: stdout_a,
        },
        deadline,
    );
    let mut reader_b = BoundedPipeReader::new(
        mut_child_box::ChildHandle {
            child: child_b,
            stdout: stdout_b,
        },
        deadline,
    );

    let cmp_res = compare_r31t_streams(&mut reader_a, &mut reader_b, expected_steps, settings);

    if let Err(err) = cmp_res {
        reader_a.kill_and_wait();
        reader_b.kill_and_wait();
        let err_a = stderr_rx_a
            .recv_timeout(Duration::from_millis(50))
            .unwrap_or_default();
        let err_b = stderr_rx_b
            .recv_timeout(Duration::from_millis(50))
            .unwrap_or_default();
        return match err {
            PhysicsError::Io { source, .. } if source.kind() == io::ErrorKind::TimedOut => {
                Err(PhysicsError::ProcessFailure {
                    detail: format!("{source}; stderr_a='{err_a}'; stderr_b='{err_b}'"),
                })
            }
            other => {
                // Check if child actually failed with non-zero status on empty/broken stream
                if matches!(other, PhysicsError::EmptyInput) && (!err_a.is_empty() || !err_b.is_empty()) {
                    Err(PhysicsError::ProcessFailure {
                        detail: format!("probe process failed: stderr_a='{err_a}'; stderr_b='{err_b}'"),
                    })
                } else {
                    Err(other)
                }
            }
        };
    }

    let status_a = reader_a.child.wait().map_err(|e| PhysicsError::Io {
        path: probe_exe.display().to_string(),
        source: e,
    })?;
    let status_b = reader_b.child.wait().map_err(|e| PhysicsError::Io {
        path: probe_exe.display().to_string(),
        source: e,
    })?;
    if !status_a.success() || !status_b.success() {
        let err_a = stderr_rx_a
            .recv_timeout(Duration::from_millis(100))
            .unwrap_or_default();
        let err_b = stderr_rx_b
            .recv_timeout(Duration::from_millis(100))
            .unwrap_or_default();
        return Err(PhysicsError::ProcessFailure {
            detail: format!(
                "child exited non-zero: status_a={status_a}, status_b={status_b}, stderr_a='{err_a}', stderr_b='{err_b}'"
            ),
        });
    }

    cmp_res
}

#[derive(Debug, Clone)]
pub struct ScheduledImpulse {
    pub tick: u64,
    pub body_index_id: u64,
    pub impulse: Vec3,
    pub offset: Vec3,
}

#[derive(Debug, Clone)]
pub struct LoadedScene {
    pub world: World,
    pub scene_id_to_body: BTreeMap<u64, BodyId>,
    pub default_dt: f64,
}

fn parse_csv3(raw: &str, field: &str) -> Result<Vec3, PhysicsError> {
    let p: Vec<&str> = raw.split(',').collect();
    if p.len() != 3 {
        return Err(PhysicsError::MalformedSyntax {
            line: 0,
            detail: format!("expected 3 floats for '{field}', got '{raw}'"),
        });
    }
    Ok(Vec3::new(
        parse_strict_f64(p[0].trim(), field)?,
        parse_strict_f64(p[1].trim(), field)?,
        parse_strict_f64(p[2].trim(), field)?,
    ))
}

fn parse_csv4_quat(raw: &str, field: &str) -> Result<Quat, PhysicsError> {
    let p: Vec<&str> = raw.split(',').collect();
    if p.len() != 4 {
        return Err(PhysicsError::MalformedSyntax {
            line: 0,
            detail: format!("expected 4 floats for '{field}', got '{raw}'"),
        });
    }
    Quat::new(
        parse_strict_f64(p[0].trim(), field)?,
        parse_strict_f64(p[1].trim(), field)?,
        parse_strict_f64(p[2].trim(), field)?,
        parse_strict_f64(p[3].trim(), field)?,
    )
    .try_normalized(field)
}

pub type SectionMap = (BTreeMap<String, String>, Vec<(String, BTreeMap<String, String>)>);

pub fn parse_scene_sections(
    text: &str,
    max_cases: usize,
) -> Result<SectionMap, PhysicsError> {
    if text.trim().is_empty() {
        return Err(PhysicsError::EmptyInput);
    }
    for (idx, ch) in text.chars().enumerate() {
        if matches!(
            ch,
            '\r' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
        ) {
            return Err(PhysicsError::MalformedSyntax {
                line: idx + 1,
                detail: "forbidden non-LF line break".to_string(),
            });
        }
    }
    let mut header = BTreeMap::new();
    let mut sections = Vec::new();
    let mut sec_names = BTreeSet::new();
    let mut cur: Option<(String, BTreeMap<String, String>)> = None;

    for (idx, raw) in text.split('\n').enumerate() {
        let line_num = idx + 1;
        let t = raw.trim_matches([' ', '\t']);
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t.starts_with('[') {
            if !t.ends_with(']') {
                return Err(PhysicsError::MalformedSyntax {
                    line: line_num,
                    detail: "unclosed section".to_string(),
                });
            }
            if let Some(prev) = cur.take() {
                sections.push(prev);
            }
            let name = t[1..t.len() - 1].trim().to_string();
            if name.is_empty() || !sec_names.insert(name.clone()) {
                return Err(PhysicsError::DuplicateKey {
                    key: format!("section:{name}"),
                });
            }
            cur = Some((name, BTreeMap::new()));
            continue;
        }
        let Some((rk, rv)) = t.split_once('=') else {
            return Err(PhysicsError::MalformedSyntax {
                line: line_num,
                detail: "expected 'key = value'".to_string(),
            });
        };
        let k = rk.trim_matches([' ', '\t']).to_string();
        let mut v = rv.trim_matches([' ', '\t']);
        if v.starts_with('"') && v.ends_with('"') && v.len() >= 2 {
            v = &v[1..v.len() - 1];
        }
        let target = match cur.as_mut() {
            Some((_, m)) => m,
            None => &mut header,
        };
        if target.contains_key(&k) {
            return Err(PhysicsError::DuplicateKey { key: k });
        }
        target.insert(k, v.to_string());
    }
    if let Some(last) = cur.take() {
        sections.push(last);
    }

    let schema: u64 = header
        .get("schema")
        .ok_or_else(|| PhysicsError::MissingSetting {
            key: "schema".to_string(),
        })?
        .parse()
        .map_err(|_| PhysicsError::MalformedSyntax {
            line: 0,
            detail: "invalid schema".to_string(),
        })?;
    if schema != 1 {
        return Err(PhysicsError::UnknownVersion(schema));
    }
    let declared: usize = header
        .get("declared_cases")
        .ok_or_else(|| PhysicsError::MissingSetting {
            key: "declared_cases".to_string(),
        })?
        .parse()
        .map_err(|_| PhysicsError::MalformedSyntax {
            line: 0,
            detail: "invalid declared_cases".to_string(),
        })?;
    if declared == 0 || declared > max_cases {
        return Err(PhysicsError::ResourceLimit {
            context: format!("declared_cases {declared} out of [1, {max_cases}]"),
        });
    }

    Ok((header, sections))
}

pub fn load_scene_from_text(
    text: &str,
    settings: &Rigid31Settings,
) -> Result<LoadedScene, PhysicsError> {
    let (_, sections) = parse_scene_sections(text, settings.rigid31_max_bodies)?;
    let mut id_map = BTreeMap::new();

    if let Some((_, sc)) = sections.iter().find(|(n, _)| n == "case:stack1000") {
        let get = |k: &str| -> Result<&str, PhysicsError> {
            sc.get(k)
                .map(String::as_str)
                .ok_or_else(|| PhysicsError::MissingSetting { key: k.to_string() })
        };
        let box_count: usize = get("box_count")?
            .parse()
            .map_err(|_| PhysicsError::MalformedSyntax {
                line: 0,
                detail: "bad box_count".to_string(),
            })?;
        if box_count == 0 || box_count > settings.rigid31_max_bodies {
            return Err(PhysicsError::ResourceLimit {
                context: format!("stack1000 box_count {box_count} exceeds max_bodies"),
            });
        }
        let half_extent = parse_strict_f64(get("half_extent")?, "half_extent")?;
        let mass = parse_strict_f64(get("mass")?, "mass")?;
        let restitution = parse_strict_f64(get("restitution")?, "restitution")?;
        let friction = parse_strict_f64(get("friction")?, "friction")?;
        let gravity = parse_csv3(get("gravity")?, "gravity")?;
        let plane_normal = parse_csv3(get("plane_normal")?, "plane_normal")?;
        let plane_offset = parse_strict_f64(get("plane_offset")?, "plane_offset")?;
        let base_center = parse_csv3(get("base_center")?, "base_center")?;
        let step_y = parse_strict_f64(get("step_y")?, "step_y")?;

        let mut world = World::new_determinism_oracle(settings.clone(), gravity)?;
        let mut plane = BodyDesc::static_plane(plane_normal, plane_offset);
        plane.restitution = restitution;
        plane.friction = friction;
        let pid = world.add_body(&plane)?;
        id_map.insert(0, pid);

        let he = Vec3::splat(half_extent);
        for i in 0..box_count {
            let mut b = BodyDesc::dynamic_box(
                mass,
                he,
                Vec3::new(base_center.x, base_center.y + (i as f64) * step_y, base_center.z),
            );
            b.restitution = restitution;
            b.friction = friction;
            let bid = world.add_body(&b)?;
            id_map.insert((i as u64) + 1, bid);
        }

        return Ok(LoadedScene {
            world,
            scene_id_to_body: id_map,
            default_dt: settings.rigid31_step_seconds,
        });
    }

    let (_, wmap) = sections
        .iter()
        .find(|(n, _)| n == "world")
        .ok_or_else(|| PhysicsError::MissingSetting {
            key: "world".to_string(),
        })?;
    let gravity = parse_csv3(
        wmap.get("gravity").map(String::as_str).ok_or_else(|| {
            PhysicsError::MissingSetting {
                key: "gravity".to_string(),
            }
        })?,
        "gravity",
    )?;
    let dt = parse_strict_f64(
        wmap.get("dt").map(String::as_str).ok_or_else(|| {
            PhysicsError::MissingSetting {
                key: "dt".to_string(),
            }
        })?,
        "dt",
    )?;
    let _ = settings.validate_dt(dt)?;

    let mut world = World::new_determinism_oracle(settings.clone(), gravity)?;

    for (sec_name, bmap) in &sections {
        if !sec_name.starts_with("body:") {
            continue;
        }
        let get = |k: &str| -> Result<&str, PhysicsError> {
            bmap.get(k)
                .map(String::as_str)
                .ok_or_else(|| PhysicsError::MissingSetting { key: k.to_string() })
        };
        let scene_id: u64 = get("id")?
            .parse()
            .map_err(|_| PhysicsError::MalformedSyntax {
                line: 0,
                detail: "bad body id".to_string(),
            })?;
        let kind_str = get("kind")?;
        let half = parse_csv3(get("half_extents")?, "half_extents")?;
        let pos = parse_csv3(get("pos")?, "pos")?;
        let quat = parse_csv4_quat(get("quat")?, "quat")?;
        let restitution = parse_strict_f64(get("restitution")?, "restitution")?;
        let friction = parse_strict_f64(get("friction")?, "friction")?;

        let (kind, lin_vel, ang_vel) = if kind_str == "dynamic" {
            let mass = parse_strict_f64(get("mass")?, "mass")?;
            let lv = parse_csv3(get("lin_vel")?, "lin_vel")?;
            let av = parse_csv3(get("ang_vel")?, "ang_vel")?;
            (
                BodyKindSpec::Dynamic {
                    mass,
                    inertia_local: None,
                },
                lv,
                av,
            )
        } else if kind_str == "static" {
            (BodyKindSpec::Static, Vec3::ZERO, Vec3::ZERO)
        } else {
            return Err(PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("unknown body kind '{kind_str}'"),
            });
        };

        let desc = BodyDesc {
            kind,
            shape: Shape::Box { half_extents: half },
            position: pos,
            orientation: quat,
            linear_velocity: lin_vel,
            angular_velocity: ang_vel,
            restitution,
            friction,
            active: true,
        };
        let bid = world.add_body(&desc)?;
        if id_map.insert(scene_id, bid).is_some() {
            return Err(PhysicsError::DuplicateKey {
                key: format!("body.id:{scene_id}"),
            });
        }
    }

    for (sec_name, jmap) in &sections {
        if !sec_name.starts_with("joint:") {
            continue;
        }
        let get = |k: &str| -> Result<&str, PhysicsError> {
            jmap.get(k)
                .map(String::as_str)
                .ok_or_else(|| PhysicsError::MissingSetting { key: k.to_string() })
        };
        let kind_str = get("kind")?;
        let sa: u64 = get("body_a")?
            .parse()
            .map_err(|_| PhysicsError::MalformedSyntax {
                line: 0,
                detail: "bad joint body_a".to_string(),
            })?;
        let sb: u64 = get("body_b")?
            .parse()
            .map_err(|_| PhysicsError::MalformedSyntax {
                line: 0,
                detail: "bad joint body_b".to_string(),
            })?;
        let body_a = *id_map
            .get(&sa)
            .ok_or(PhysicsError::StaleHandle { id: sa })?;
        let body_b = *id_map
            .get(&sb)
            .ok_or(PhysicsError::StaleHandle { id: sb })?;
        let la = parse_csv3(get("local_anchor_a")?, "local_anchor_a")?;
        let lb = parse_csv3(get("local_anchor_b")?, "local_anchor_b")?;

        let jkind = match kind_str {
            "distance" => JointKind::Distance {
                body_a,
                body_b,
                local_anchor_a: la,
                local_anchor_b: lb,
                target_distance: parse_strict_f64(get("target_distance")?, "target_distance")?,
            },
            "hinge" => JointKind::Hinge {
                body_a,
                body_b,
                local_anchor_a: la,
                local_anchor_b: lb,
                local_axis_a: parse_csv3(get("local_axis_a")?, "local_axis_a")?,
                local_axis_b: parse_csv3(get("local_axis_b")?, "local_axis_b")?,
            },
            other => {
                return Err(PhysicsError::MalformedSyntax {
                    line: 0,
                    detail: format!("unknown joint kind '{other}'"),
                });
            }
        };
        world.add_joint(jkind)?;
    }

    Ok(LoadedScene {
        world,
        scene_id_to_body: id_map,
        default_dt: dt,
    })
}

pub fn load_inputs_from_text(
    text: &str,
    settings: &Rigid31Settings,
) -> Result<Vec<ScheduledImpulse>, PhysicsError> {
    let (_, sections) = parse_scene_sections(text, settings.rigid31_max_steps as usize)?;
    let mut impulses = Vec::new();
    for (sec_name, imap) in &sections {
        if !sec_name.starts_with("impulse:") {
            continue;
        }
        let get = |k: &str| -> Result<&str, PhysicsError> {
            imap.get(k)
                .map(String::as_str)
                .ok_or_else(|| PhysicsError::MissingSetting { key: k.to_string() })
        };
        let tick: u64 = get("tick")?
            .parse()
            .map_err(|_| PhysicsError::MalformedSyntax {
                line: 0,
                detail: "bad impulse tick".to_string(),
            })?;
        let body_index_id: u64 =
            get("body_id")?
                .parse()
                .map_err(|_| PhysicsError::MalformedSyntax {
                    line: 0,
                    detail: "bad impulse body_id".to_string(),
                })?;
        let impulse = parse_csv3(get("impulse")?, "impulse")?;
        let offset = parse_csv3(get("offset")?, "offset")?;
        impulses.push(ScheduledImpulse {
            tick,
            body_index_id,
            impulse,
            offset,
        });
    }
    impulses.sort_by_key(|i| (i.tick, i.body_index_id));
    Ok(impulses)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn compare_r31t_streams_rejects_identical_corrupted_records() {
        let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let settings = Rigid31Settings::load_from_crate_dir(crate_dir).unwrap();
        let mut world = World::new_determinism_oracle(settings.clone(), Vec3::ZERO).unwrap();
        let a = world
            .add_body(&BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::ZERO))
            .unwrap();
        let b = world
            .add_body(&BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::new(0.5, 0.0, 0.0)))
            .unwrap();
        world
            .add_joint(JointKind::Distance {
                body_a: a,
                body_b: b,
                local_anchor_a: Vec3::ZERO,
                local_anchor_b: Vec3::ZERO,
                target_distance: 0.5,
            })
            .unwrap();
        world.step(settings.rigid31_step_seconds).unwrap();

        let snap = serialize_world_snapshot(&world).unwrap();
        let hdr_len = 12 + 2 * 41;

        // 1. Corrupt body active flag to 2 in both streams
        let mut bad_active = snap.clone();
        bad_active[hdr_len + 12 + 8] = 2;
        assert!(matches!(
            compare_r31t_streams(
                Cursor::new(&bad_active),
                Cursor::new(&bad_active),
                1,
                &settings
            ),
            Err(PhysicsError::MalformedSyntax { .. })
        ));

        // 2. Corrupt manifold lambda_n to NaN in both streams
        let m_start = hdr_len + 12 + 2 * 113;
        let mut bad_nan = snap.clone();
        bad_nan[m_start + 4 + 17 + 4..m_start + 4 + 17 + 12]
            .copy_from_slice(&f64::NAN.to_le_bytes());
        assert!(matches!(
            compare_r31t_streams(Cursor::new(&bad_nan), Cursor::new(&bad_nan), 1, &settings),
            Err(PhysicsError::NonFinite { .. })
        ));

        // 3. Corrupt joint kind to 2 in both streams
        let j_start = snap.len() - 49;
        let mut bad_jkind = snap.clone();
        bad_jkind[j_start + 8] = 2;
        assert!(matches!(
            compare_r31t_streams(
                Cursor::new(&bad_jkind),
                Cursor::new(&bad_jkind),
                1,
                &settings
            ),
            Err(PhysicsError::MalformedSyntax { .. })
        ));
    }
}
