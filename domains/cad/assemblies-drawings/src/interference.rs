//! Exact solid intersections for OCCT parts in a solved assembly.

use std::collections::BTreeMap;

use brep_kernel::error::CadError;
use brep_kernel::occt_native::{OcctMassProps, OcctShape};

use crate::math::{check_finite_f64, dot3, norm3, normalize3, scale3};
use crate::{AsmError, Mat3, PartId, Se3, SolvedAssembly, Vec3};

/// By default, report every positive volume and keep only its measurements.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct InterferenceOptions {
    /// Report only volumes strictly greater than this nonnegative threshold.
    pub min_overlap_volume_mm3: f64,
    /// Expand each world bounding box on all sides for candidate selection only.
    pub aabb_pad_mm: f64,
    /// Allow OCCT to parallelize each Boolean operation internally.
    pub run_parallel: bool,
    /// Keep the exact world-space intersection for inspection or export.
    pub retain_overlap_shapes: bool,
}

impl InterferenceOptions {
    pub fn validate(&self) -> Result<(), AsmError> {
        for (name, value) in [
            ("min_overlap_volume_mm3", self.min_overlap_volume_mm3),
            ("aabb_pad_mm", self.aabb_pad_mm),
        ] {
            if check_finite_f64(value, name)? < 0.0 {
                return Err(AsmError::InvalidInput {
                    context: "InterferenceOptions".into(),
                    detail: format!("{name} must be nonnegative, got {value}"),
                });
            }
        }
        Ok(())
    }
}

/// Combined overlap of a part pair, with unpadded world bounds in millimeters.
#[derive(Debug)]
pub struct PartInterference {
    pub part_a: PartId,
    pub part_b: PartId,
    pub overlap_volume_mm3: f64,
    pub bbox_min: Vec3,
    pub bbox_max: Vec3,
    pub overlap_shape: Option<OcctShape>,
}

#[derive(Debug, Default)]
pub struct InterferenceReport {
    /// Number of pairs whose world bounds warranted an exact intersection.
    pub candidate_pairs: usize,
    /// Sorted by `(part_a, part_b)`, with `part_a < part_b`.
    pub clashes: Vec<PartInterference>,
}

// For a validated rotation, the skew part is 2 sin(angle) times the axis.
// atan2 keeps the small angle information at both ends of [0, pi].
fn axis_angle(r: &Mat3) -> Result<Option<(Vec3, f64)>, AsmError> {
    let skew = [r[2][1] - r[1][2], r[0][2] - r[2][0], r[1][0] - r[0][1]];
    let cos = (r[0][0] + r[1][1] + r[2][2] - 1.0) * 0.5;
    let angle = (0.5 * norm3(skew)).atan2(cos);
    if angle < 1e-12 {
        return Ok(None);
    }

    let axis = if cos < 0.0 {
        // At pi the skew vanishes. The symmetric part minus cos(angle) I
        // equals (1 - cos(angle)) u u^T, i.e. R + I at pi. Take its
        // strongest column and use the skew to orient it away from pi.
        let mut k = 0;
        for i in 1..3 {
            if r[i][i] > r[k][k] {
                k = i;
            }
        }
        let mut column = std::array::from_fn(|i| (r[i][k] + r[k][i]) * 0.5);
        column[k] -= cos;
        if dot3(column, skew) < 0.0 {
            scale3(column, -1.0)
        } else {
            column
        }
    } else {
        skew
    };
    Ok(Some((normalize3(axis, "rotation axis")?, angle)))
}

struct WorldPart {
    id: PartId,
    shape: OcctShape,
    props: OcctMassProps,
}

fn validate_solid_volume(id: PartId, volume_mm3: f64) -> Result<(), AsmError> {
    if !volume_mm3.is_finite() || volume_mm3 <= 0.0 {
        return Err(AsmError::DegenerateGeometry {
            detail: format!(
                "OCCT part {id:?} needs a finite positive volume, got {volume_mm3} mm³"
            ),
        });
    }
    Ok(())
}

impl WorldPart {
    fn place(id: PartId, local: &OcctShape, pose: &Se3) -> Result<Self, AsmError> {
        pose.validate()?;
        let error = |e: CadError| AsmError::DegenerateGeometry {
            detail: format!("OCCT part {id:?}: {e}"),
        };
        // The bridge checks shell closure, free faces and BRep validity together.
        let counts = local.counts().map_err(error)?;
        if counts.solids == 0 || !counts.is_closed_solid {
            return Err(AsmError::DegenerateGeometry {
                detail: format!("OCCT part {id:?} must contain only valid closed solids"),
            });
        }
        let mut shape = match axis_angle(&pose.rotation)? {
            Some((axis, angle)) => local.rotate([0.0; 3], axis, angle),
            None => local.try_clone(),
        }
        .map_err(error)?;
        if pose.translation != [0.0; 3] {
            shape = shape.translate(pose.translation).map_err(error)?;
        }
        let props = shape.mass_properties().map_err(error)?;
        validate_solid_volume(id, props.volume_mm3)?;
        Ok(Self { id, shape, props })
    }

    fn bounds_intersect(&self, other: &Self, pad: f64) -> bool {
        let (a, b) = (&self.props, &other.props);
        (0..3).all(|i| {
            a.bbox_min[i] - pad <= b.bbox_max[i] + pad && b.bbox_min[i] - pad <= a.bbox_max[i] + pad
        })
    }

    fn intersection(
        &self,
        other: &Self,
        options: &InterferenceOptions,
    ) -> Result<Option<PartInterference>, CadError> {
        let overlap = self.shape.common(&other.shape, options.run_parallel)?;
        // A disjoint or touching pair may have a void box in OCCT.
        if overlap.counts()?.solids == 0 {
            return Ok(None);
        }
        let props = overlap.mass_properties()?;
        if props.volume_mm3 <= options.min_overlap_volume_mm3 {
            return Ok(None);
        }
        Ok(Some(PartInterference {
            part_a: self.id,
            part_b: other.id,
            overlap_volume_mm3: props.volume_mm3,
            bbox_min: props.bbox_min,
            bbox_max: props.bbox_max,
            overlap_shape: options.retain_overlap_shapes.then_some(overlap),
        }))
    }
}

/// Check each pair of solved parts using caller-supplied, part-local OCCT solids.
/// Every part needs a pose and a shape. Extra shapes are ignored.
/// Each shape must contain valid closed solids with finite, positive total volume.
pub fn check_occt_assembly_interference(
    solved: &SolvedAssembly,
    shapes: &BTreeMap<PartId, &OcctShape>,
    options: &InterferenceOptions,
) -> Result<InterferenceReport, AsmError> {
    options.validate()?;
    let mut parts = Vec::with_capacity(solved.parts.len());
    for part in &solved.parts {
        let id = part.id;
        let missing = |what: &str| AsmError::InvalidInput {
            context: "check_occt_assembly_interference".into(),
            detail: format!("missing {what} for {id:?}"),
        };
        let pose = solved.poses.get(&id).ok_or_else(|| missing("pose"))?;
        let shape = shapes.get(&id).ok_or_else(|| missing("OCCT shape"))?;
        parts.push(WorldPart::place(id, shape, pose)?);
    }
    parts.sort_unstable_by_key(|part| part.id);
    if let Some(pair) = parts.windows(2).find(|pair| pair[0].id == pair[1].id) {
        return Err(AsmError::InvalidInput {
            context: "check_occt_assembly_interference".into(),
            detail: format!("duplicate part {:?}", pair[0].id),
        });
    }

    let mut report = InterferenceReport::default();
    for (i, a) in parts.iter().enumerate() {
        for b in &parts[i + 1..] {
            if !a.bounds_intersect(b, options.aabb_pad_mm) {
                continue;
            }
            report.candidate_pairs += 1;
            let overlap = a
                .intersection(b, options)
                .map_err(|e| AsmError::DegenerateGeometry {
                    detail: format!("OCCT intersection of {:?} and {:?}: {e}", a.id, b.id),
                })?;
            if let Some(clash) = overlap {
                report.clashes.push(clash);
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_positive_and_non_finite_solid_volumes_identify_the_part() {
        for volume in [-1.0, 0.0, f64::NEG_INFINITY, f64::INFINITY, f64::NAN] {
            let err = validate_solid_volume(PartId(7), volume).unwrap_err();
            assert!(matches!(err, AsmError::DegenerateGeometry { .. }), "{err}");
            assert!(err.to_string().contains("PartId(7)"), "{err}");
            assert!(err.to_string().contains("volume"), "{err}");
        }
    }
}
