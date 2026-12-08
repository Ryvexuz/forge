use std::fmt;

use rigid_body::settings::{Rigid31Settings, parse_strict_f64};
use rigid_body::{Aabb, PhysicsError, Quat, Vec3};

use super::{SectionedFixture, parse_quat_csv, parse_sectioned_fixture, parse_vec3_csv};

#[derive(Debug, Clone)]
pub struct StabilitySpec {
    pub box_count: usize,
    pub settle_steps: u64,
    pub observe_steps: u64,
    pub half_extents: Vec3,
    pub plane_normal: Vec3,
    pub plane_offset: f64,
    pub base_center: Vec3,
    pub step_y: f64,
    pub max_penetration_edges: f64,
    pub max_centre_drift_edges: f64,
    pub max_linear_speed: f64,
    pub max_angular_speed: f64,
}

impl StabilitySpec {
    pub fn from_settings(settings: &Rigid31Settings) -> Self {
        Self {
            box_count: settings.rigid31_box_count,
            settle_steps: settings.rigid31_settle_steps,
            observe_steps: settings.rigid31_observe_steps,
            half_extents: Vec3::splat(0.5),
            plane_normal: Vec3::Y,
            plane_offset: 0.0,
            base_center: Vec3::new(0.0, 0.5, 0.0),
            step_y: 1.0,
            max_penetration_edges: settings.rigid31_max_penetration_edges,
            max_centre_drift_edges: settings.rigid31_max_centre_drift_edges,
            max_linear_speed: settings.rigid31_max_linear_speed,
            max_angular_speed: settings.rigid31_max_angular_speed,
        }
    }

    pub fn intended_center(&self, index: usize) -> Vec3 {
        Vec3::new(
            self.base_center.x,
            self.base_center.y + (index as f64) * self.step_y,
            self.base_center.z,
        )
    }
}

#[derive(Debug, Clone)]
pub struct TraceBody {
    pub id: u64,
    pub pos: Vec3,
    pub orientation: Quat,
    pub half_extents: Vec3,
    pub lin_vel: Vec3,
    pub ang_vel: Vec3,
}

#[derive(Debug, Clone)]
pub struct TraceFrame {
    pub step: u64,
    pub bodies: Vec<TraceBody>,
}

#[derive(Debug, Clone)]
pub struct StabilityReport {
    pub steps_checked: u64,
    pub observe_steps_checked: u64,
    pub max_penetration: f64,
    pub max_drift: f64,
    pub max_linear_speed: f64,
    pub max_angular_speed: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StabilityFailure {
    EmptyTrace,
    TruncatedTrace {
        expected_steps: u64,
        actual_steps: u64,
    },
    MissingStep {
        expected: u64,
        got: u64,
    },
    MissingBody {
        step: u64,
        expected: usize,
        actual: usize,
    },
    NonFinite {
        step: u64,
        body_id: u64,
        field: &'static str,
    },
    OutOfOrder {
        step: u64,
        prev_id: u64,
        cur_id: u64,
    },
    ExcessPenetration {
        step: u64,
        body_a: u64,
        body_b: Option<u64>,
        depth: f64,
        limit: f64,
    },
    ExcessDrift {
        step: u64,
        body_id: u64,
        drift: f64,
        limit: f64,
    },
    ExcessSpeed {
        step: u64,
        body_id: u64,
        lin_speed: f64,
        ang_speed: f64,
        lin_limit: f64,
        ang_limit: f64,
    },
}

impl fmt::Display for StabilityFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyTrace => write!(f, "EmptyTrace: trace produced 0 steps"),
            Self::TruncatedTrace {
                expected_steps,
                actual_steps,
            } => write!(
                f,
                "TruncatedTrace: expected {expected_steps} steps, got {actual_steps}"
            ),
            Self::MissingStep { expected, got } => {
                write!(f, "MissingStep: expected step {expected}, got {got}")
            }
            Self::MissingBody {
                step,
                expected,
                actual,
            } => write!(
                f,
                "MissingBody at step {step}: expected {expected} bodies, got {actual}"
            ),
            Self::NonFinite {
                step,
                body_id,
                field,
            } => write!(
                f,
                "NonFinite at step {step} body {body_id} in field {field}"
            ),
            Self::OutOfOrder {
                step,
                prev_id,
                cur_id,
            } => write!(
                f,
                "OutOfOrder at step {step}: prev_id {prev_id} >= cur_id {cur_id}"
            ),
            Self::ExcessPenetration {
                step,
                body_a,
                body_b,
                depth,
                limit,
            } => write!(
                f,
                "ExcessPenetration at step {step} ({body_a}, {body_b:?}): depth={depth:.6} > limit={limit:.6}"
            ),
            Self::ExcessDrift {
                step,
                body_id,
                drift,
                limit,
            } => write!(
                f,
                "ExcessDrift at step {step} body {body_id}: drift={drift:.6} > limit={limit:.6}"
            ),
            Self::ExcessSpeed {
                step,
                body_id,
                lin_speed,
                ang_speed,
                lin_limit,
                ang_limit,
            } => write!(
                f,
                "ExcessSpeed at step {step} body {body_id}: lin={lin_speed:.6} (lim {lin_limit:.6}), ang={ang_speed:.6} (lim {ang_limit:.6})"
            ),
        }
    }
}

fn obb_axes(q: Quat) -> [Vec3; 3] {
    let m = q.to_mat3();
    m.cols
}

/// Independent oriented-box vs half-space plane penetration depth.
/// Returns positive overlap depth in edges, or 0.0 if separated.
pub fn obb_plane_penetration(
    center: Vec3,
    orientation: Quat,
    half_extents: Vec3,
    plane_normal: Vec3,
    plane_offset: f64,
) -> f64 {
    let n = plane_normal.normalized_or_zero();
    let axes = obb_axes(orientation);
    let radius = half_extents.x * n.dot(axes[0]).abs()
        + half_extents.y * n.dot(axes[1]).abs()
        + half_extents.z * n.dot(axes[2]).abs();
    let signed_dist = n.dot(center) - plane_offset - radius;
    if signed_dist < 0.0 {
        -signed_dist
    } else {
        0.0
    }
}

/// Independent 15-axis Separating Axis Theorem (SAT) OBB-OBB penetration depth.
/// Returns minimum overlap depth > 0.0 when overlapping, or 0.0 when separated/touching.
pub fn obb_obb_penetration(
    c_a: Vec3,
    q_a: Quat,
    h_a: Vec3,
    c_b: Vec3,
    q_b: Quat,
    h_b: Vec3,
) -> f64 {
    if q_a.x == 0.0 && q_a.y == 0.0 && q_a.z == 0.0 && q_b.x == 0.0 && q_b.y == 0.0 && q_b.z == 0.0 {
        let ox = (h_a.x + h_b.x) - (c_b.x - c_a.x).abs();
        if ox <= 0.0 {
            return 0.0;
        }
        let oy = (h_a.y + h_b.y) - (c_b.y - c_a.y).abs();
        if oy <= 0.0 {
            return 0.0;
        }
        let oz = (h_a.z + h_b.z) - (c_b.z - c_a.z).abs();
        if oz <= 0.0 {
            return 0.0;
        }
        return ox.min(oy).min(oz);
    }
    let a = obb_axes(q_a);
    let b = obb_axes(q_b);
    let d = c_b - c_a;
    let mut min_overlap = f64::INFINITY;

    let mut test_axis = |axis: Vec3| -> bool {
        let len_sq = axis.norm_sq();
        if len_sq <= 1e-24 {
            return true; // parallel cross-axis; continue
        }
        let n = axis * (1.0 / len_sq.sqrt());
        let proj_a =
            h_a.x * n.dot(a[0]).abs() + h_a.y * n.dot(a[1]).abs() + h_a.z * n.dot(a[2]).abs();
        let proj_b =
            h_b.x * n.dot(b[0]).abs() + h_b.y * n.dot(b[1]).abs() + h_b.z * n.dot(b[2]).abs();
        let dist = n.dot(d).abs();
        let overlap = proj_a + proj_b - dist;
        if overlap <= 0.0 {
            return false;
        }
        if overlap < min_overlap {
            min_overlap = overlap;
        }
        true
    };

    for ax in a {
        if !test_axis(ax) {
            return 0.0;
        }
    }
    for bx in b {
        if !test_axis(bx) {
            return 0.0;
        }
    }
    for ax in a {
        for bx in b {
            if !test_axis(ax.cross(bx)) {
                return 0.0;
            }
        }
    }

    if min_overlap.is_finite() {
        min_overlap
    } else {
        0.0
    }
}

fn obb_world_aabb(center: Vec3, q: Quat, half_extents: Vec3) -> Aabb {
    let axes = obb_axes(q);
    let ex = half_extents.x * axes[0].x.abs()
        + half_extents.y * axes[1].x.abs()
        + half_extents.z * axes[2].x.abs();
    let ey = half_extents.x * axes[0].y.abs()
        + half_extents.y * axes[1].y.abs()
        + half_extents.z * axes[2].y.abs();
    let ez = half_extents.x * axes[0].z.abs()
        + half_extents.y * axes[1].z.abs()
        + half_extents.z * axes[2].z.abs();
    Aabb::from_center_half_extents(center, Vec3::new(ex, ey, ez))
}

pub fn judge_trace_stream<I>(
    frames: I,
    spec: &StabilitySpec,
) -> Result<StabilityReport, StabilityFailure>
where
    I: IntoIterator<Item = TraceFrame>,
{
    let total_expected = spec.settle_steps + spec.observe_steps;
    let mut expected_step = 0u64;
    let mut observe_steps_checked = 0u64;
    let mut max_penetration = 0.0f64;
    let mut max_drift = 0.0f64;
    let mut max_linear_speed = 0.0f64;
    let mut max_angular_speed = 0.0f64;

    let mut aabbs: Vec<(usize, Aabb)> = Vec::with_capacity(spec.box_count);

    for frame in frames {
        if frame.step != expected_step {
            return Err(StabilityFailure::MissingStep {
                expected: expected_step,
                got: frame.step,
            });
        }
        if frame.bodies.len() != spec.box_count {
            return Err(StabilityFailure::MissingBody {
                step: frame.step,
                expected: spec.box_count,
                actual: frame.bodies.len(),
            });
        }

        aabbs.clear();
        let mut prev_id: Option<u64> = None;

        for (idx, body) in frame.bodies.iter().enumerate() {
            if let Some(pid) = prev_id
                && pid >= body.id
            {
                return Err(StabilityFailure::OutOfOrder {
                    step: frame.step,
                    prev_id: pid,
                    cur_id: body.id,
                });
            }
            prev_id = Some(body.id);

            if !body.pos.is_finite() {
                return Err(StabilityFailure::NonFinite {
                    step: frame.step,
                    body_id: body.id,
                    field: "pos",
                });
            }
            if !body.orientation.is_finite() {
                return Err(StabilityFailure::NonFinite {
                    step: frame.step,
                    body_id: body.id,
                    field: "orientation",
                });
            }
            let qnorm = body.orientation.norm();
            if !qnorm.is_finite() || qnorm < 1e-6 {
                return Err(StabilityFailure::NonFinite {
                    step: frame.step,
                    body_id: body.id,
                    field: "orientation_norm",
                });
            }
            if !body.lin_vel.is_finite() {
                return Err(StabilityFailure::NonFinite {
                    step: frame.step,
                    body_id: body.id,
                    field: "lin_vel",
                });
            }
            if !body.ang_vel.is_finite() {
                return Err(StabilityFailure::NonFinite {
                    step: frame.step,
                    body_id: body.id,
                    field: "ang_vel",
                });
            }

            let q_unit = scale_quat(body.orientation, 1.0 / qnorm);
            let aabb = obb_world_aabb(body.pos, q_unit, body.half_extents);
            aabbs.push((idx, aabb));

            if frame.step >= spec.settle_steps {
                let plane_pen = obb_plane_penetration(
                    body.pos,
                    q_unit,
                    body.half_extents,
                    spec.plane_normal,
                    spec.plane_offset,
                );
                max_penetration = max_penetration.max(plane_pen);
                if plane_pen > spec.max_penetration_edges {
                    return Err(StabilityFailure::ExcessPenetration {
                        step: frame.step,
                        body_a: body.id,
                        body_b: None,
                        depth: plane_pen,
                        limit: spec.max_penetration_edges,
                    });
                }

                let intended = spec.intended_center(idx);
                let drift = (body.pos - intended).norm();
                max_drift = max_drift.max(drift);
                if drift > spec.max_centre_drift_edges {
                    return Err(StabilityFailure::ExcessDrift {
                        step: frame.step,
                        body_id: body.id,
                        drift,
                        limit: spec.max_centre_drift_edges,
                    });
                }

                let lin_speed = body.lin_vel.norm();
                let ang_speed = body.ang_vel.norm();
                max_linear_speed = max_linear_speed.max(lin_speed);
                max_angular_speed = max_angular_speed.max(ang_speed);
                if lin_speed > spec.max_linear_speed || ang_speed > spec.max_angular_speed {
                    return Err(StabilityFailure::ExcessSpeed {
                        step: frame.step,
                        body_id: body.id,
                        lin_speed,
                        ang_speed,
                        lin_limit: spec.max_linear_speed,
                        ang_limit: spec.max_angular_speed,
                    });
                }
            }
        }

        if frame.step >= spec.settle_steps {
            // Independent sweep along Y to evaluate all overlapping AABB pairs with full 15-axis SAT.
            aabbs.sort_by(|a, b| {
                a.1.min
                    .y
                    .partial_cmp(&b.1.min.y)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });

            for i in 0..aabbs.len() {
                let (idx_a, aabb_a) = aabbs[i];
                for &(idx_b, aabb_b) in &aabbs[(i + 1)..] {
                    if aabb_b.min.y > aabb_a.max.y {
                        break;
                    }
                    if !aabb_a.overlaps(aabb_b) {
                        continue;
                    }
                    let ba = &frame.bodies[idx_a];
                    let bb = &frame.bodies[idx_b];
                    let qa = scale_quat(ba.orientation, 1.0 / ba.orientation.norm());
                    let qb = scale_quat(bb.orientation, 1.0 / bb.orientation.norm());
                    let depth = obb_obb_penetration(
                        ba.pos,
                        qa,
                        ba.half_extents,
                        bb.pos,
                        qb,
                        bb.half_extents,
                    );
                    max_penetration = max_penetration.max(depth);
                    if depth > spec.max_penetration_edges {
                        return Err(StabilityFailure::ExcessPenetration {
                            step: frame.step,
                            body_a: ba.id,
                            body_b: Some(bb.id),
                            depth,
                            limit: spec.max_penetration_edges,
                        });
                    }
                }
            }
            observe_steps_checked += 1;
        }

        expected_step += 1;
        if expected_step == total_expected {
            break;
        }
    }

    if expected_step == 0 {
        return Err(StabilityFailure::EmptyTrace);
    }
    if expected_step < total_expected {
        return Err(StabilityFailure::TruncatedTrace {
            expected_steps: total_expected,
            actual_steps: expected_step,
        });
    }

    Ok(StabilityReport {
        steps_checked: expected_step,
        observe_steps_checked,
        max_penetration,
        max_drift,
        max_linear_speed,
        max_angular_speed,
    })
}

trait QuatScale {
    fn scale_unit(self, s: f64) -> Self;
}

impl QuatScale for Quat {
    #[inline]
    fn scale_unit(self, s: f64) -> Self {
        Self::new(self.w * s, self.x * s, self.y * s, self.z * s)
    }
}

// Helper operator wrapper avoiding orphan impl of Mul<f64> on Quat in tests
#[inline]
fn scale_quat(q: Quat, s: f64) -> Quat {
    q.scale_unit(s)
}

#[derive(Debug, Clone)]
pub struct RestTraceSpec {
    pub spec: StabilitySpec,
}

impl RestTraceSpec {
    pub fn from_fixture_text(
        text: &str,
        settings: &Rigid31Settings,
    ) -> Result<Self, PhysicsError> {
        let parsed: SectionedFixture = parse_sectioned_fixture(text, settings.rigid31_max_steps as usize)?;
        let trace_sec = parsed
            .sections
            .iter()
            .find(|(n, _)| n == "trace")
            .ok_or_else(|| PhysicsError::MissingSetting {
                key: "trace".to_string(),
            })?;
        let map = &trace_sec.1;
        let get_u64 = |k: &str| -> Result<u64, PhysicsError> {
            let s = map.get(k).ok_or_else(|| PhysicsError::MissingSetting {
                key: k.to_string(),
            })?;
            s.parse::<u64>().map_err(|_| PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("invalid u64 for '{k}': '{s}'"),
            })
        };
        let box_count = usize::try_from(get_u64("box_count")?).map_err(|_| {
            PhysicsError::ResourceLimit {
                context: "box_count overflow".to_string(),
            }
        })?;
        if box_count != settings.rigid31_box_count {
            return Err(PhysicsError::OutOfBand {
                field: "box_count".to_string(),
                detail: format!(
                    "rest.trace box_count {box_count} != settings {}",
                    settings.rigid31_box_count
                ),
            });
        }
        let settle_steps = get_u64("settle_steps")?;
        let observe_steps = get_u64("observe_steps")?;
        let half_extent = parse_strict_f64(
            map.get("half_extent")
                .ok_or_else(|| PhysicsError::MissingSetting {
                    key: "half_extent".to_string(),
                })?,
            "half_extent",
        )?;
        let plane_normal = parse_vec3_csv(
            map.get("plane_normal")
                .ok_or_else(|| PhysicsError::MissingSetting {
                    key: "plane_normal".to_string(),
                })?,
            "plane_normal",
        )?;
        let plane_offset = parse_strict_f64(
            map.get("plane_offset")
                .ok_or_else(|| PhysicsError::MissingSetting {
                    key: "plane_offset".to_string(),
                })?,
            "plane_offset",
        )?;
        let base_center = parse_vec3_csv(
            map.get("base_center")
                .ok_or_else(|| PhysicsError::MissingSetting {
                    key: "base_center".to_string(),
                })?,
            "base_center",
        )?;
        let step_y = parse_strict_f64(
            map.get("step_y")
                .ok_or_else(|| PhysicsError::MissingSetting {
                    key: "step_y".to_string(),
                })?,
            "step_y",
        )?;

        let spec = StabilitySpec {
            box_count,
            settle_steps,
            observe_steps,
            half_extents: Vec3::splat(half_extent),
            plane_normal,
            plane_offset,
            base_center,
            step_y,
            max_penetration_edges: settings.rigid31_max_penetration_edges,
            max_centre_drift_edges: settings.rigid31_max_centre_drift_edges,
            max_linear_speed: settings.rigid31_max_linear_speed,
            max_angular_speed: settings.rigid31_max_angular_speed,
        };

        // Verify all explicit checkpoints in rest.trace match the analytic lattice
        let mut checkpoint_count = 0usize;
        for (name, cmap) in &parsed.sections {
            if !name.starts_with("checkpoint:") {
                continue;
            }
            checkpoint_count += 1;
            let step: u64 = cmap
                .get("step")
                .ok_or_else(|| PhysicsError::MissingSetting {
                    key: "step".to_string(),
                })?
                .parse()
                .map_err(|_| PhysicsError::MalformedSyntax {
                    line: 0,
                    detail: "invalid checkpoint step".to_string(),
                })?;
            let body_index: usize = cmap
                .get("body_index")
                .ok_or_else(|| PhysicsError::MissingSetting {
                    key: "body_index".to_string(),
                })?
                .parse()
                .map_err(|_| PhysicsError::MalformedSyntax {
                    line: 0,
                    detail: "invalid checkpoint body_index".to_string(),
                })?;
            if step >= settle_steps + observe_steps || body_index >= box_count {
                return Err(PhysicsError::OutOfBand {
                    field: name.clone(),
                    detail: "checkpoint out of trace range".to_string(),
                });
            }
            let pos = parse_vec3_csv(
                cmap.get("pos").ok_or_else(|| PhysicsError::MissingSetting {
                    key: "pos".to_string(),
                })?,
                "pos",
            )?;
            let quat = parse_quat_csv(
                cmap.get("quat")
                    .ok_or_else(|| PhysicsError::MissingSetting {
                        key: "quat".to_string(),
                    })?,
                "quat",
            )?;
            let lin_vel = parse_vec3_csv(
                cmap.get("lin_vel")
                    .ok_or_else(|| PhysicsError::MissingSetting {
                        key: "lin_vel".to_string(),
                    })?,
                "lin_vel",
            )?;
            let ang_vel = parse_vec3_csv(
                cmap.get("ang_vel")
                    .ok_or_else(|| PhysicsError::MissingSetting {
                        key: "ang_vel".to_string(),
                    })?,
                "ang_vel",
            )?;
            let expected_pos = spec.intended_center(body_index);
            if (pos - expected_pos).norm() > 1e-12
                || (quat.w - 1.0).abs() > 1e-12
                || lin_vel.norm() > 1e-12
                || ang_vel.norm() > 1e-12
            {
                return Err(PhysicsError::OutOfBand {
                    field: name.clone(),
                    detail: "checkpoint deviates from analytic resting lattice".to_string(),
                });
            }
        }
        if checkpoint_count == 0 {
            return Err(PhysicsError::MissingSetting {
                key: "checkpoint".to_string(),
            });
        }

        Ok(Self { spec })
    }

    pub fn iter_frames(&self) -> impl Iterator<Item = TraceFrame> + '_ {
        let total = self.spec.settle_steps + self.spec.observe_steps;
        (0..total).map(move |step| {
            let bodies = (0..self.spec.box_count)
                .map(|i| TraceBody {
                    id: (i as u64) + 1,
                    pos: self.spec.intended_center(i),
                    orientation: Quat::IDENTITY,
                    half_extents: self.spec.half_extents,
                    lin_vel: Vec3::ZERO,
                    ang_vel: Vec3::ZERO,
                })
                .collect();
            TraceFrame { step, bodies }
        })
    }
}
