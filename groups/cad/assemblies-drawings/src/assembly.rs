use std::collections::BTreeSet;

use crate::error::AsmError;
use crate::math::{
    Se3, Vec3, check_finite_f64, check_vec3_finite, dot3, normalize3, scale3, sub3,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PartId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MateId(pub u64);

#[derive(Debug, Clone, PartialEq)]
pub enum PartShape {
    Box { min: Vec3, max: Vec3 },
    /// Cylinder whose base circle center in part-local coordinates is `origin`,
    /// extending along `normalize(axis)` to `origin + length * normalize(axis)` (`radius > 0`, `length > 0`).
    Cylinder {
        origin: Vec3,
        axis: Vec3,
        radius: f64,
        length: f64,
    },
}

impl PartShape {
    pub fn validate(&self) -> Result<(), AsmError> {
        match self {
            Self::Box { min, max } => {
                let min = check_vec3_finite(*min, "PartShape::Box min")?;
                let max = check_vec3_finite(*max, "PartShape::Box max")?;
                for i in 0..3 {
                    if max[i] <= min[i] {
                        return Err(AsmError::DegenerateGeometry {
                            detail: format!(
                                "Box min[{i}]={} must be < max[{i}]={}",
                                min[i], max[i]
                            ),
                        });
                    }
                }
                Ok(())
            }
            Self::Cylinder {
                origin,
                axis,
                radius,
                length,
            } => {
                check_vec3_finite(*origin, "PartShape::Cylinder origin")?;
                let _ = normalize3(*axis, "PartShape::Cylinder axis")?;
                let r = check_finite_f64(*radius, "PartShape::Cylinder radius")?;
                let l = check_finite_f64(*length, "PartShape::Cylinder length")?;
                if r <= 0.0 || l <= 0.0 {
                    return Err(AsmError::DegenerateGeometry {
                        detail: format!(
                            "Cylinder radius ({r}) and length ({l}) must be > 0"
                        ),
                    });
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RigidPart {
    pub id: PartId,
    pub name: String,
    pub grounded: bool,
    pub initial_pose: Se3,
    pub shape: PartShape,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalDatum {
    pub point: Vec3,
    pub axis: Vec3,            // normalized unit direction
    pub ref_dir: Option<Vec3>, // unit vector orthogonal to axis (for Revolute angle locking)
}

impl LocalDatum {
    pub fn new(point: Vec3, axis: Vec3) -> Result<Self, AsmError> {
        let point = check_vec3_finite(point, "LocalDatum::new point")?;
        let axis = normalize3(axis, "LocalDatum::new axis")?;
        Ok(Self {
            point,
            axis,
            ref_dir: None,
        })
    }

    pub fn with_ref(point: Vec3, axis: Vec3, ref_dir: Vec3) -> Result<Self, AsmError> {
        let point = check_vec3_finite(point, "LocalDatum::with_ref point")?;
        let axis = normalize3(axis, "LocalDatum::with_ref axis")?;
        let ref_u = normalize3(ref_dir, "LocalDatum::with_ref ref_dir")?;
        let dot = dot3(axis, ref_u);
        if dot.abs() > 1e-4 {
            return Err(AsmError::InvalidInput {
                context: "LocalDatum::with_ref".to_string(),
                detail: format!(
                    "ref_dir must be orthogonal to axis (|axis · ref_dir| = {:.3e})",
                    dot.abs()
                ),
            });
        }
        let ref_ortho = normalize3(
            sub3(ref_u, scale3(axis, dot)),
            "LocalDatum::with_ref ortho",
        )?;
        Ok(Self {
            point,
            axis,
            ref_dir: Some(ref_ortho),
        })
    }

    pub fn validate(&self) -> Result<(), AsmError> {
        check_vec3_finite(self.point, "LocalDatum point")?;
        let axis_u = normalize3(self.axis, "LocalDatum axis")?;
        if (dot3(self.axis, self.axis).sqrt() - 1.0).abs() > 1e-6 {
            return Err(AsmError::InvalidInput {
                context: "LocalDatum".to_string(),
                detail: "datum axis must be unit length".to_string(),
            });
        }
        if let Some(ref_dir) = self.ref_dir {
            let ref_u = normalize3(ref_dir, "LocalDatum ref_dir")?;
            if (dot3(ref_dir, ref_dir).sqrt() - 1.0).abs() > 1e-6 {
                return Err(AsmError::InvalidInput {
                    context: "LocalDatum".to_string(),
                    detail: "datum ref_dir must be unit length".to_string(),
                });
            }
            let d = dot3(axis_u, ref_u).abs();
            if d > 1e-4 {
                return Err(AsmError::InvalidInput {
                    context: "LocalDatum".to_string(),
                    detail: format!("datum ref_dir not orthogonal to axis (dot={d:.3e})"),
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoincidentAlignment {
    Aligned, // n_a · n_b = +1
    Opposed, // n_a · n_b = -1 (mating faces touching face-to-face)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DistanceMode {
    PointToPoint, // ||p_b - p_a|| = distance (1 scalar eq)
    PlaneOffset,  // (p_b - p_a)·n_a = distance AND n_a || n_b (3 scalar eqs)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MateKind {
    Coincident {
        datum_a: LocalDatum,
        datum_b: LocalDatum,
        alignment: CoincidentAlignment,
    },
    Concentric {
        datum_a: LocalDatum,
        datum_b: LocalDatum,
    },
    Distance {
        datum_a: LocalDatum,
        datum_b: LocalDatum,
        distance_mm: f64,
        mode: DistanceMode,
    },
    Revolute {
        datum_a: LocalDatum,
        datum_b: LocalDatum,
        angle_rad: Option<f64>,
    },
    Slider {
        datum_a: LocalDatum,
        datum_b: LocalDatum,
        offset_mm: Option<f64>,
    },
}

impl MateKind {
    pub fn equation_count(&self) -> usize {
        match self {
            Self::Coincident { .. } => 3,
            Self::Concentric { .. } => 4,
            Self::Distance {
                mode: DistanceMode::PointToPoint,
                ..
            } => 1,
            Self::Distance {
                mode: DistanceMode::PlaneOffset,
                ..
            } => 3,
            Self::Revolute {
                angle_rad: None, ..
            } => 5,
            Self::Revolute {
                angle_rad: Some(_),
                ..
            } => 6,
            Self::Slider {
                offset_mm: None, ..
            } => 5,
            Self::Slider {
                offset_mm: Some(_),
                ..
            } => 6,
        }
    }

    pub fn validate(&self) -> Result<(), AsmError> {
        match self {
            Self::Coincident {
                datum_a, datum_b, ..
            }
            | Self::Concentric { datum_a, datum_b } => {
                datum_a.validate()?;
                datum_b.validate()?;
            }
            Self::Distance {
                datum_a,
                datum_b,
                distance_mm,
                mode,
            } => {
                datum_a.validate()?;
                datum_b.validate()?;
                let d = check_finite_f64(*distance_mm, "MateKind::Distance distance_mm")?;
                if *mode == DistanceMode::PointToPoint && d <= 0.0 {
                    return Err(AsmError::InvalidInput {
                        context: "add_mate".to_string(),
                        detail: format!(
                            "DistanceMode::PointToPoint requires distance_mm > 0.0, got {d}"
                        ),
                    });
                }
            }
            Self::Revolute {
                datum_a,
                datum_b,
                angle_rad,
            } => {
                datum_a.validate()?;
                datum_b.validate()?;
                if let Some(theta) = angle_rad {
                    check_finite_f64(*theta, "MateKind::Revolute angle_rad")?;
                    if datum_a.ref_dir.is_none() || datum_b.ref_dir.is_none() {
                        return Err(AsmError::InvalidInput {
                            context: "add_mate".to_string(),
                            detail: "Revolute with angle_rad: Some(_) requires ref_dir on both datums".to_string(),
                        });
                    }
                }
            }
            Self::Slider {
                datum_a,
                datum_b,
                offset_mm,
            } => {
                datum_a.validate()?;
                datum_b.validate()?;
                if let Some(s) = offset_mm {
                    check_finite_f64(*s, "MateKind::Slider offset_mm")?;
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mate {
    pub id: MateId,
    pub part_a: PartId,
    pub part_b: PartId,
    pub kind: MateKind,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Assembly {
    pub parts: Vec<RigidPart>,
    pub mates: Vec<Mate>,
}

impl Assembly {
    pub fn new() -> Self {
        Self {
            parts: Vec::new(),
            mates: Vec::new(),
        }
    }

    pub fn add_part(&mut self, part: RigidPart) -> Result<(), AsmError> {
        if part.name.trim().is_empty() {
            return Err(AsmError::InvalidInput {
                context: "add_part".to_string(),
                detail: "part name must not be empty".to_string(),
            });
        }
        part.initial_pose.validate()?;
        part.shape.validate()?;
        if self.parts.iter().any(|p| p.id == part.id) {
            return Err(AsmError::InvalidInput {
                context: "add_part".to_string(),
                detail: format!("duplicate PartId({})", part.id.0),
            });
        }
        self.parts.push(part);
        Ok(())
    }

    pub fn add_mate(&mut self, mate: Mate) -> Result<(), AsmError> {
        if mate.part_a == mate.part_b {
            return Err(AsmError::InvalidInput {
                context: "add_mate".to_string(),
                detail: format!("self-mate on PartId({}) is forbidden", mate.part_a.0),
            });
        }
        let part_ids: BTreeSet<PartId> = self.parts.iter().map(|p| p.id).collect();
        if !part_ids.contains(&mate.part_a) {
            return Err(AsmError::InvalidInput {
                context: "add_mate".to_string(),
                detail: format!("unknown part_a PartId({})", mate.part_a.0),
            });
        }
        if !part_ids.contains(&mate.part_b) {
            return Err(AsmError::InvalidInput {
                context: "add_mate".to_string(),
                detail: format!("unknown part_b PartId({})", mate.part_b.0),
            });
        }
        if self.mates.iter().any(|m| m.id == mate.id) {
            return Err(AsmError::InvalidInput {
                context: "add_mate".to_string(),
                detail: format!("duplicate MateId({})", mate.id.0),
            });
        }
        mate.kind.validate()?;
        self.mates.push(mate);
        Ok(())
    }
}
