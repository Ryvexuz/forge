use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::PI;
use std::fmt::Write as _;

use crate::assembly::{PartId, PartShape};
use crate::error::AsmError;
use crate::math::{Vec3, check_finite_f64, cross3, dot3, normalize3, sub3};
use crate::solver::SolvedAssembly;

/// Strict RFC 4180 CSV column headers emitted by [`BillOfMaterials::to_csv`] and expected by
/// [`BillOfMaterials::parse_csv`].
pub const BOM_CSV_HEADERS: [&str; 16] = [
    "item_no",
    "part_ids",
    "part_number",
    "name",
    "description",
    "material",
    "shape_kind",
    "quantity",
    "grounded_count",
    "envelope_x_mm",
    "envelope_y_mm",
    "envelope_z_mm",
    "unit_volume_mm3",
    "total_volume_mm3",
    "unit_mass_g",
    "total_mass_g",
];

/// Controls how part instances in a [`SolvedAssembly`] are grouped into [`BomRow`] entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum BomGrouping {
    /// Emit one BOM row per part instance, ordered deterministically by ascending [`PartId`].
    ByInstance,
    /// Group identical parts by canonical part key (non-empty `part_number`, or `name` when
    /// `part_number` is empty, together with `material`, `description`, `shape_kind`, quantized
    /// part-local envelope, quantized unit volume, and quantized unit mass).
    #[default]
    ByPartKey,
}

/// Engineering metadata attached to a [`PartId`] when generating a [`BillOfMaterials`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BomPartMetadata {
    pub part_number: String,
    pub material: String,
    pub description: String,
    /// Explicit per-part mass in grams. Must be finite and `>= 0.0` when `Some`.
    /// Takes precedence over `density_g_cm3` when both are provided.
    pub unit_mass_g: Option<f64>,
    /// Material density in `g/cm^3`. Must be finite and `>= 0.0` when `Some`.
    /// Used as `unit_mass_g = volume_mm3 * 1e-3 * density_g_cm3` when `unit_mass_g` is `None`.
    pub density_g_cm3: Option<f64>,
}

impl BomPartMetadata {
    /// Validate that optional numeric fields (`unit_mass_g`, `density_g_cm3`) are finite and `>= 0.0`.
    pub fn validate(&self) -> Result<(), AsmError> {
        if let Some(mass) = self.unit_mass_g {
            let m = check_finite_f64(mass, "BomPartMetadata.unit_mass_g")?;
            if m < 0.0 {
                return Err(AsmError::InvalidInput {
                    context: "BomPartMetadata.unit_mass_g".to_string(),
                    detail: format!("unit_mass_g must be >= 0.0, got {mass}"),
                });
            }
        }
        if let Some(density) = self.density_g_cm3 {
            let d = check_finite_f64(density, "BomPartMetadata.density_g_cm3")?;
            if d < 0.0 {
                return Err(AsmError::InvalidInput {
                    context: "BomPartMetadata.density_g_cm3".to_string(),
                    detail: format!("density_g_cm3 must be >= 0.0, got {density}"),
                });
            }
        }
        Ok(())
    }

    /// Resolve effective unit mass in grams for a part with the given `volume_mm3`.
    ///
    /// - Validates both `unit_mass_g` and `density_g_cm3` (finite and `>= 0.0`).
    /// - Returns `unit_mass_g` directly when `Some`.
    /// - Otherwise derives `volume_mm3 * 1e-3 * density_g_cm3` when `density_g_cm3` is `Some`.
    /// - Otherwise returns `None`.
    pub fn effective_unit_mass_g(&self, volume_mm3: f64) -> Result<Option<f64>, AsmError> {
        self.validate()?;
        let vol = check_finite_f64(volume_mm3, "BomPartMetadata::effective_unit_mass_g volume")?;
        if vol < 0.0 {
            return Err(AsmError::InvalidInput {
                context: "BomPartMetadata::effective_unit_mass_g".to_string(),
                detail: format!("volume_mm3 must be >= 0.0, got {vol}"),
            });
        }
        if let Some(mass) = self.unit_mass_g {
            return Ok(Some(check_finite_f64(mass, "BomPartMetadata.unit_mass_g")?));
        }
        if let Some(density) = self.density_g_cm3 {
            let derived = check_finite_f64(
                vol * 1e-3 * density,
                "BomPartMetadata derived unit_mass_g",
            )?;
            return Ok(Some(derived));
        }
        Ok(None)
    }
}

/// A single row in a [`BillOfMaterials`].
#[derive(Debug, Clone, PartialEq)]
pub struct BomRow {
    /// 1-based sequential item number in the BOM.
    pub item_no: usize,
    /// Sorted [`PartId`]s represented by this row.
    pub part_ids: Vec<PartId>,
    pub part_number: String,
    pub name: String,
    pub description: String,
    pub material: String,
    pub shape_kind: String,
    pub quantity: usize,
    pub grounded_count: usize,
    /// Part-local AABB dimensions `[dx, dy, dz]` in millimeters.
    pub envelope_mm: Vec3,
    pub unit_volume_mm3: f64,
    pub total_volume_mm3: f64,
    pub unit_mass_g: Option<f64>,
    pub total_mass_g: Option<f64>,
}

/// Complete Bill of Materials derived from a [`SolvedAssembly`].
///
/// `total_mass_g` is `Some(sum)` when every row has a known `total_mass_g` (including `Some(0.0)`
/// for an empty assembly), and `None` if any row lacks mass information.
#[derive(Debug, Clone, PartialEq)]
pub struct BillOfMaterials {
    pub assembly_title: String,
    pub rows: Vec<BomRow>,
    pub total_instances: usize,
    pub unique_items: usize,
    pub total_volume_mm3: f64,
    pub total_mass_g: Option<f64>,
}

/// Canonical shape kind label for a [`PartShape`].
pub fn part_shape_kind(shape: &PartShape) -> &'static str {
    match shape {
        PartShape::Box { .. } => "Box",
        PartShape::Cylinder { .. } => "Cylinder",
        PartShape::BrepMesh(_) => "BrepMesh",
    }
}

/// Compute exact part-local `(shape_kind, envelope_mm, volume_mm3)` for any [`PartShape`].
///
/// - `PartShape::Box { min, max }`: envelope `[max.x - min.x, max.y - min.y, max.z - min.z]`,
///   volume `dx * dy * dz`.
/// - `PartShape::Cylinder { origin, axis, radius, length }`: exact oriented cylinder AABB
///   `extent_i = length * |u_i| + 2 * radius * sqrt(max(0, 1 - u_i^2))` where `u = normalize(axis)`
///   (reduces to `[2*r, 2*r, length]` for Z-axis cylinders), volume `PI * r^2 * length`.
/// - `PartShape::BrepMesh(mesh)`: vertex AABB `max - min` and signed tetrahedral divergence volume
///   `|sum det(v0 - ref, v1 - ref, v2 - ref) / 6.0|`.
pub fn part_shape_geometry_metrics(shape: &PartShape) -> Result<(&'static str, Vec3, f64), AsmError> {
    shape.validate()?;
    match shape {
        PartShape::Box { min, max } => {
            let dx = check_finite_f64(max[0] - min[0], "PartShape::Box dx")?;
            let dy = check_finite_f64(max[1] - min[1], "PartShape::Box dy")?;
            let dz = check_finite_f64(max[2] - min[2], "PartShape::Box dz")?;
            let vol = check_finite_f64(dx * dy * dz, "PartShape::Box volume")?;
            Ok(("Box", [dx, dy, dz], vol))
        }
        PartShape::Cylinder {
            axis,
            radius,
            length,
            ..
        } => {
            let u = normalize3(*axis, "PartShape::Cylinder axis")?;
            let r = check_finite_f64(*radius, "PartShape::Cylinder radius")?;
            let l = check_finite_f64(*length, "PartShape::Cylinder length")?;
            let env = [
                check_finite_f64(
                    l * u[0].abs() + 2.0 * r * (1.0 - u[0] * u[0]).max(0.0).sqrt(),
                    "PartShape::Cylinder envelope[0]",
                )?,
                check_finite_f64(
                    l * u[1].abs() + 2.0 * r * (1.0 - u[1] * u[1]).max(0.0).sqrt(),
                    "PartShape::Cylinder envelope[1]",
                )?,
                check_finite_f64(
                    l * u[2].abs() + 2.0 * r * (1.0 - u[2] * u[2]).max(0.0).sqrt(),
                    "PartShape::Cylinder envelope[2]",
                )?,
            ];
            let vol = check_finite_f64(PI * r * r * l, "PartShape::Cylinder volume")?;
            Ok(("Cylinder", env, vol))
        }
        PartShape::BrepMesh(mesh) => {
            let (min, max) = mesh.bounds();
            let env = [
                check_finite_f64(max[0] - min[0], "PartShape::BrepMesh envelope[0]")?,
                check_finite_f64(max[1] - min[1], "PartShape::BrepMesh envelope[1]")?,
                check_finite_f64(max[2] - min[2], "PartShape::BrepMesh envelope[2]")?,
            ];
            let origin = mesh.vertices[0];
            let mut signed_vol_6 = 0.0_f64;
            for &[a, b, c] in &mesh.triangles {
                let v0 = sub3(mesh.vertices[a as usize], origin);
                let v1 = sub3(mesh.vertices[b as usize], origin);
                let v2 = sub3(mesh.vertices[c as usize], origin);
                signed_vol_6 += dot3(v0, cross3(v1, v2));
            }
            let vol = check_finite_f64((signed_vol_6 / 6.0).abs(), "PartShape::BrepMesh volume")?;
            Ok(("BrepMesh", env, vol))
        }
    }
}

/// Compute exact part-local AABB dimensions `[dx, dy, dz]` in mm for a [`PartShape`].
pub fn part_shape_envelope_mm(shape: &PartShape) -> Result<Vec3, AsmError> {
    let (_, env, _) = part_shape_geometry_metrics(shape)?;
    Ok(env)
}

/// Compute exact solid volume in `mm^3` for a [`PartShape`].
pub fn part_shape_volume_mm3(shape: &PartShape) -> Result<f64, AsmError> {
    let (_, _, vol) = part_shape_geometry_metrics(shape)?;
    Ok(vol)
}

struct EvaluatedInstance {
    part_id: PartId,
    grounded: bool,
    part_number: String,
    name: String,
    description: String,
    material: String,
    shape_kind: &'static str,
    envelope_mm: Vec3,
    unit_volume_mm3: f64,
    unit_mass_g: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PartGroupKey {
    has_empty_part_number: bool,
    part_number: String,
    key_name: String,
    material: String,
    description: String,
    shape_kind: &'static str,
    envelope_q: [i128; 3],
    unit_volume_q: i128,
    unit_mass_q: Option<i128>,
}

#[inline]
fn quantize_f64(v: f64) -> i128 {
    let clean = if v == 0.0 { 0.0 } else { v };
    (clean * 1e6).round() as i128
}

impl EvaluatedInstance {
    fn group_key(&self) -> PartGroupKey {
        let has_empty_part_number = self.part_number.trim().is_empty();
        PartGroupKey {
            has_empty_part_number,
            part_number: self.part_number.clone(),
            key_name: if has_empty_part_number {
                self.name.clone()
            } else {
                String::new()
            },
            material: self.material.clone(),
            description: self.description.clone(),
            shape_kind: self.shape_kind,
            envelope_q: [
                quantize_f64(self.envelope_mm[0]),
                quantize_f64(self.envelope_mm[1]),
                quantize_f64(self.envelope_mm[2]),
            ],
            unit_volume_q: quantize_f64(self.unit_volume_mm3),
            unit_mass_q: self.unit_mass_g.map(quantize_f64),
        }
    }
}

impl BillOfMaterials {
    /// Build a deterministic [`BillOfMaterials`] from a [`SolvedAssembly`] and optional per-part
    /// metadata.
    ///
    /// - Validates every metadata entry in `metadata` and every part shape in `solved.parts`.
    /// - Rejects duplicate [`PartId`] entries in `solved.parts`.
    /// - Assigns 1-based `item_no` in deterministic row order:
    ///   - [`BomGrouping::ByInstance`]: sorted by ascending [`PartId`].
    ///   - [`BomGrouping::ByPartKey`]: grouped by canonical part key (non-empty `part_number`, or
    ///     `name` when `part_number` is empty, plus `material`, `description`, `shape_kind`,
    ///     quantized envelope, quantized unit volume, and quantized unit mass), sorted
    ///     deterministically with numbered parts before unnumbered parts.
    /// - `total_mass_g` is `Some(sum)` when every row has a known mass (and `Some(0.0)` for an
    ///   empty assembly), or `None` if any row has `total_mass_g == None`.
    pub fn from_solved_assembly(
        solved: &SolvedAssembly,
        title: impl Into<String>,
        metadata: &BTreeMap<PartId, BomPartMetadata>,
        grouping: BomGrouping,
    ) -> Result<Self, AsmError> {
        for meta in metadata.values() {
            meta.validate()?;
        }

        let mut seen_ids = BTreeSet::new();
        let mut instances = Vec::with_capacity(solved.parts.len());

        for part in &solved.parts {
            if !seen_ids.insert(part.id) {
                return Err(AsmError::InvalidInput {
                    context: "BillOfMaterials::from_solved_assembly".to_string(),
                    detail: format!("duplicate PartId({}) in solved assembly", part.id.0),
                });
            }
            if part.name.trim().is_empty() {
                return Err(AsmError::InvalidInput {
                    context: "BillOfMaterials::from_solved_assembly".to_string(),
                    detail: format!("PartId({}) has empty name", part.id.0),
                });
            }

            let (shape_kind, envelope_mm, unit_volume_mm3) =
                part_shape_geometry_metrics(&part.shape)?;
            let meta = metadata.get(&part.id);
            let unit_mass_g = match meta {
                Some(m) => m.effective_unit_mass_g(unit_volume_mm3)?,
                None => None,
            };

            instances.push(EvaluatedInstance {
                part_id: part.id,
                grounded: part.grounded,
                part_number: meta.map(|m| m.part_number.clone()).unwrap_or_default(),
                name: part.name.clone(),
                description: meta.map(|m| m.description.clone()).unwrap_or_default(),
                material: meta.map(|m| m.material.clone()).unwrap_or_default(),
                shape_kind,
                envelope_mm,
                unit_volume_mm3,
                unit_mass_g,
            });
        }

        // Canonical ascending PartId ordering before grouping guarantees deterministic
        // representative fields and sorted `part_ids` inside every merged row.
        instances.sort_by_key(|inst| inst.part_id);

        let rows = match grouping {
            BomGrouping::ByInstance => instances
                .into_iter()
                .enumerate()
                .map(|(idx, inst)| BomRow {
                    item_no: idx + 1,
                    part_ids: vec![inst.part_id],
                    part_number: inst.part_number,
                    name: inst.name,
                    description: inst.description,
                    material: inst.material,
                    shape_kind: inst.shape_kind.to_string(),
                    quantity: 1,
                    grounded_count: usize::from(inst.grounded),
                    envelope_mm: inst.envelope_mm,
                    unit_volume_mm3: inst.unit_volume_mm3,
                    total_volume_mm3: inst.unit_volume_mm3,
                    unit_mass_g: inst.unit_mass_g,
                    total_mass_g: inst.unit_mass_g,
                })
                .collect::<Vec<_>>(),
            BomGrouping::ByPartKey => {
                let mut groups: BTreeMap<PartGroupKey, Vec<EvaluatedInstance>> = BTreeMap::new();
                for inst in instances {
                    groups.entry(inst.group_key()).or_default().push(inst);
                }
                let mut out = Vec::with_capacity(groups.len());
                for (idx, (_, group)) in groups.into_iter().enumerate() {
                    let first = &group[0];
                    let quantity = group.len();
                    let grounded_count = group.iter().filter(|i| i.grounded).count();
                    let part_ids: Vec<PartId> = group.iter().map(|i| i.part_id).collect();
                    let total_volume_mm3 = check_finite_f64(
                        group.iter().map(|i| i.unit_volume_mm3).sum(),
                        "BomRow.total_volume_mm3",
                    )?;
                    let total_mass_g = if group.iter().all(|i| i.unit_mass_g.is_some()) {
                        let sum: f64 = group.iter().filter_map(|i| i.unit_mass_g).sum();
                        Some(check_finite_f64(sum, "BomRow.total_mass_g")?)
                    } else {
                        None
                    };
                    out.push(BomRow {
                        item_no: idx + 1,
                        part_ids,
                        part_number: first.part_number.clone(),
                        name: first.name.clone(),
                        description: first.description.clone(),
                        material: first.material.clone(),
                        shape_kind: first.shape_kind.to_string(),
                        quantity,
                        grounded_count,
                        envelope_mm: first.envelope_mm,
                        unit_volume_mm3: first.unit_volume_mm3,
                        total_volume_mm3,
                        unit_mass_g: first.unit_mass_g,
                        total_mass_g,
                    });
                }
                out
            }
        };

        let total_instances: usize = rows.iter().map(|r| r.quantity).sum();
        let unique_items = rows.len();
        let total_volume_mm3 = check_finite_f64(
            rows.iter().map(|r| r.total_volume_mm3).sum(),
            "BillOfMaterials.total_volume_mm3",
        )?;
        let total_mass_g = if rows.is_empty() {
            Some(0.0)
        } else if rows.iter().all(|r| r.total_mass_g.is_some()) {
            let sum: f64 = rows.iter().filter_map(|r| r.total_mass_g).sum();
            Some(check_finite_f64(sum, "BillOfMaterials.total_mass_g")?)
        } else {
            None
        };

        Ok(Self {
            assembly_title: title.into(),
            rows,
            total_instances,
            unique_items,
            total_volume_mm3,
            total_mass_g,
        })
    }

    /// Serialize this BOM as strict RFC 4180 CSV with LF (`\n`) line endings.
    ///
    /// Columns match [`BOM_CSV_HEADERS`]. Fields containing `,`, `"`, `\n`, or `\r` are enclosed
    /// in double quotes with internal `"` escaped as `""`. `part_ids` are serialized as
    /// semicolon-separated `u64` values (e.g. `1;2;3`). Optional masses are serialized as empty
    /// fields when `None`.
    pub fn to_csv(&self) -> String {
        let mut out = String::new();
        out.push_str(&BOM_CSV_HEADERS.join(","));
        out.push('\n');

        for row in &self.rows {
            let mut part_ids_str = String::new();
            for (i, pid) in row.part_ids.iter().enumerate() {
                if i > 0 {
                    part_ids_str.push(';');
                }
                let _ = write!(&mut part_ids_str, "{}", pid.0);
            }

            let fields: [String; 16] = [
                row.item_no.to_string(),
                part_ids_str,
                row.part_number.clone(),
                row.name.clone(),
                row.description.clone(),
                row.material.clone(),
                row.shape_kind.clone(),
                row.quantity.to_string(),
                row.grounded_count.to_string(),
                format_csv_f64(row.envelope_mm[0]),
                format_csv_f64(row.envelope_mm[1]),
                format_csv_f64(row.envelope_mm[2]),
                format_csv_f64(row.unit_volume_mm3),
                format_csv_f64(row.total_volume_mm3),
                row.unit_mass_g.map(format_csv_f64).unwrap_or_default(),
                row.total_mass_g.map(format_csv_f64).unwrap_or_default(),
            ];

            for (i, field) in fields.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_csv_field(&mut out, field);
            }
            out.push('\n');
        }
        out
    }

    /// Parse strict RFC 4180 CSV produced by [`BillOfMaterials::to_csv`] back into [`BomRow`]s.
    ///
    /// Tolerates either LF (`\n`) or CRLF (`\r\n`) record endings on input while rejecting
    /// malformed CSV: empty input, bad headers, unclosed quotes, unescaped quotes inside unquoted
    /// fields, stray characters after a closing quote, bare `\r` outside quotes, wrong column
    /// counts, invalid or duplicate `item_no` / `part_ids`, inconsistent `quantity` /
    /// `grounded_count` / optional mass presence, and non-finite or negative numeric values.
    pub fn parse_csv(csv: &str) -> Result<Vec<BomRow>, AsmError> {
        if csv.is_empty() {
            return Err(AsmError::InvalidInput {
                context: "BillOfMaterials::parse_csv".to_string(),
                detail: "CSV input is empty".to_string(),
            });
        }

        let records = parse_rfc4180_records(csv)?;
        let Some(header) = records.first() else {
            return Err(AsmError::InvalidInput {
                context: "BillOfMaterials::parse_csv".to_string(),
                detail: "CSV input has no header row".to_string(),
            });
        };

        if header.len() != BOM_CSV_HEADERS.len()
            || header
                .iter()
                .zip(BOM_CSV_HEADERS.iter())
                .any(|(got, expected)| got != expected)
        {
            return Err(AsmError::InvalidInput {
                context: "BillOfMaterials::parse_csv".to_string(),
                detail: format!(
                    "CSV header mismatch: expected {BOM_CSV_HEADERS:?}, got {header:?}"
                ),
            });
        }

        let mut rows = Vec::with_capacity(records.len().saturating_sub(1));
        let mut seen_item_nos = BTreeSet::new();

        for (idx, rec) in records.iter().skip(1).enumerate() {
            let row_num = idx + 2; // 1-based record index (header is record 1)
            if rec.len() != BOM_CSV_HEADERS.len() {
                return Err(AsmError::InvalidInput {
                    context: "BillOfMaterials::parse_csv".to_string(),
                    detail: format!(
                        "record {row_num} has {} columns, expected {}",
                        rec.len(),
                        BOM_CSV_HEADERS.len()
                    ),
                });
            }

            let item_no = parse_positive_usize(&rec[0], row_num, "item_no")?;
            if !seen_item_nos.insert(item_no) {
                return Err(AsmError::InvalidInput {
                    context: "BillOfMaterials::parse_csv".to_string(),
                    detail: format!("record {row_num} has duplicate item_no {item_no}"),
                });
            }

            let part_ids = parse_part_ids(&rec[1], row_num)?;
            let part_number = rec[2].clone();
            let name = rec[3].clone();
            if name.trim().is_empty() {
                return Err(AsmError::InvalidInput {
                    context: "BillOfMaterials::parse_csv".to_string(),
                    detail: format!("record {row_num} has empty name"),
                });
            }
            let description = rec[4].clone();
            let material = rec[5].clone();
            let shape_kind = rec[6].clone();
            if shape_kind.trim().is_empty() {
                return Err(AsmError::InvalidInput {
                    context: "BillOfMaterials::parse_csv".to_string(),
                    detail: format!("record {row_num} has empty shape_kind"),
                });
            }

            let quantity = parse_positive_usize(&rec[7], row_num, "quantity")?;
            if quantity != part_ids.len() {
                return Err(AsmError::InvalidInput {
                    context: "BillOfMaterials::parse_csv".to_string(),
                    detail: format!(
                        "record {row_num} quantity ({quantity}) does not match part_ids count ({})",
                        part_ids.len()
                    ),
                });
            }

            let grounded_count = parse_nonneg_usize(&rec[8], row_num, "grounded_count")?;
            if grounded_count > quantity {
                return Err(AsmError::InvalidInput {
                    context: "BillOfMaterials::parse_csv".to_string(),
                    detail: format!(
                        "record {row_num} grounded_count ({grounded_count}) exceeds quantity ({quantity})"
                    ),
                });
            }

            let env_x = parse_nonneg_finite_f64(&rec[9], row_num, "envelope_x_mm")?;
            let env_y = parse_nonneg_finite_f64(&rec[10], row_num, "envelope_y_mm")?;
            let env_z = parse_nonneg_finite_f64(&rec[11], row_num, "envelope_z_mm")?;
            let unit_volume_mm3 = parse_nonneg_finite_f64(&rec[12], row_num, "unit_volume_mm3")?;
            let total_volume_mm3 = parse_nonneg_finite_f64(&rec[13], row_num, "total_volume_mm3")?;
            let unit_mass_g = parse_opt_nonneg_finite_f64(&rec[14], row_num, "unit_mass_g")?;
            let total_mass_g = parse_opt_nonneg_finite_f64(&rec[15], row_num, "total_mass_g")?;

            if unit_mass_g.is_some() != total_mass_g.is_some() {
                return Err(AsmError::InvalidInput {
                    context: "BillOfMaterials::parse_csv".to_string(),
                    detail: format!(
                        "record {row_num} must specify both unit_mass_g and total_mass_g or neither"
                    ),
                });
            }

            rows.push(BomRow {
                item_no,
                part_ids,
                part_number,
                name,
                description,
                material,
                shape_kind,
                quantity,
                grounded_count,
                envelope_mm: [env_x, env_y, env_z],
                unit_volume_mm3,
                total_volume_mm3,
                unit_mass_g,
                total_mass_g,
            });
        }

        Ok(rows)
    }
}

fn format_csv_f64(v: f64) -> String {
    let clean = if v == 0.0 { 0.0 } else { v };
    format!("{clean}")
}

fn write_csv_field(out: &mut String, field: &str) {
    let needs_quotes = field
        .bytes()
        .any(|b| matches!(b, b',' | b'"' | b'\n' | b'\r'));
    if !needs_quotes {
        out.push_str(field);
        return;
    }
    out.push('"');
    for ch in field.chars() {
        if ch == '"' {
            out.push('"');
            out.push('"');
        } else {
            out.push(ch);
        }
    }
    out.push('"');
}

fn parse_rfc4180_records(input: &str) -> Result<Vec<Vec<String>>, AsmError> {
    let mut chars = input.chars().peekable();
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut current_record: Vec<String> = Vec::new();
    let mut expecting_field = false;
    let mut line_no: usize = 1;

    while chars.peek().is_some() || expecting_field {
        let mut field = String::new();
        let next = chars.peek().copied();

        match next {
            None => {
                // Only reachable when `expecting_field` is true (trailing comma at EOF).
                current_record.push(field);
                records.push(std::mem::take(&mut current_record));
                expecting_field = false;
            }
            Some('"') => {
                // Quoted field
                chars.next();
                let open_line = line_no;
                let mut closed = false;
                while let Some(ch) = chars.next() {
                    if ch == '"' {
                        if chars.peek() == Some(&'"') {
                            chars.next();
                            field.push('"');
                        } else {
                            closed = true;
                            break;
                        }
                    } else {
                        if ch == '\n' {
                            line_no += 1;
                        }
                        field.push(ch);
                    }
                }
                if !closed {
                    return Err(AsmError::InvalidInput {
                        context: "BillOfMaterials::parse_csv".to_string(),
                        detail: format!("unclosed quoted field starting at line {open_line}"),
                    });
                }
                current_record.push(field);

                match chars.peek().copied() {
                    Some(',') => {
                        chars.next();
                        expecting_field = true;
                    }
                    Some('\n') => {
                        chars.next();
                        line_no += 1;
                        records.push(std::mem::take(&mut current_record));
                        expecting_field = false;
                    }
                    Some('\r') => {
                        chars.next();
                        if chars.next() != Some('\n') {
                            return Err(AsmError::InvalidInput {
                                context: "BillOfMaterials::parse_csv".to_string(),
                                detail: format!("bare CR after quoted field at line {line_no}"),
                            });
                        }
                        line_no += 1;
                        records.push(std::mem::take(&mut current_record));
                        expecting_field = false;
                    }
                    None => {
                        records.push(std::mem::take(&mut current_record));
                        expecting_field = false;
                    }
                    Some(other) => {
                        return Err(AsmError::InvalidInput {
                            context: "BillOfMaterials::parse_csv".to_string(),
                            detail: format!(
                                "unexpected character `{other}` after closing quote at line {line_no}"
                            ),
                        });
                    }
                }
            }
            Some(_) => {
                // Unquoted field
                let mut record_ended = false;
                let mut saw_comma = false;
                while let Some(ch) = chars.next() {
                    match ch {
                        ',' => {
                            saw_comma = true;
                            break;
                        }
                        '\n' => {
                            line_no += 1;
                            record_ended = true;
                            break;
                        }
                        '\r' => {
                            if chars.next() != Some('\n') {
                                return Err(AsmError::InvalidInput {
                                    context: "BillOfMaterials::parse_csv".to_string(),
                                    detail: format!(
                                        "bare CR in unquoted field at line {line_no}"
                                    ),
                                });
                            }
                            line_no += 1;
                            record_ended = true;
                            break;
                        }
                        '"' => {
                            return Err(AsmError::InvalidInput {
                                context: "BillOfMaterials::parse_csv".to_string(),
                                detail: format!(
                                    "unescaped quote inside unquoted field at line {line_no}"
                                ),
                            });
                        }
                        _ => field.push(ch),
                    }
                }
                current_record.push(field);
                if saw_comma {
                    expecting_field = true;
                } else if record_ended || chars.peek().is_none() {
                    records.push(std::mem::take(&mut current_record));
                    expecting_field = false;
                }
            }
        }
    }

    Ok(records)
}

fn parse_positive_usize(s: &str, row_num: usize, col: &str) -> Result<usize, AsmError> {
    let v = parse_nonneg_usize(s, row_num, col)?;
    if v == 0 {
        return Err(AsmError::InvalidInput {
            context: "BillOfMaterials::parse_csv".to_string(),
            detail: format!("record {row_num} column `{col}` must be >= 1, got 0"),
        });
    }
    Ok(v)
}

fn parse_nonneg_usize(s: &str, row_num: usize, col: &str) -> Result<usize, AsmError> {
    s.parse::<usize>().map_err(|err| AsmError::InvalidInput {
        context: "BillOfMaterials::parse_csv".to_string(),
        detail: format!("record {row_num} invalid `{col}` value `{s}`: {err}"),
    })
}

fn parse_part_ids(s: &str, row_num: usize) -> Result<Vec<PartId>, AsmError> {
    if s.is_empty() {
        return Err(AsmError::InvalidInput {
            context: "BillOfMaterials::parse_csv".to_string(),
            detail: format!("record {row_num} has empty `part_ids`"),
        });
    }
    let mut ids = Vec::new();
    let mut seen = BTreeSet::new();
    for tok in s.split(';') {
        if tok.is_empty() {
            return Err(AsmError::InvalidInput {
                context: "BillOfMaterials::parse_csv".to_string(),
                detail: format!("record {row_num} has empty token in `part_ids`: `{s}`"),
            });
        }
        let raw = tok.parse::<u64>().map_err(|err| AsmError::InvalidInput {
            context: "BillOfMaterials::parse_csv".to_string(),
            detail: format!("record {row_num} invalid PartId `{tok}`: {err}"),
        })?;
        let pid = PartId(raw);
        if !seen.insert(pid) {
            return Err(AsmError::InvalidInput {
                context: "BillOfMaterials::parse_csv".to_string(),
                detail: format!("record {row_num} has duplicate PartId({})", pid.0),
            });
        }
        ids.push(pid);
    }
    Ok(ids)
}

fn parse_nonneg_finite_f64(s: &str, row_num: usize, col: &str) -> Result<f64, AsmError> {
    let raw = s.parse::<f64>().map_err(|err| AsmError::InvalidInput {
        context: "BillOfMaterials::parse_csv".to_string(),
        detail: format!("record {row_num} invalid `{col}` value `{s}`: {err}"),
    })?;
    if !raw.is_finite() {
        return Err(AsmError::NonFinite {
            context: format!("BillOfMaterials::parse_csv record {row_num} `{col}`: {s}"),
        });
    }
    if raw < 0.0 || raw.is_sign_negative() {
        return Err(AsmError::InvalidInput {
            context: "BillOfMaterials::parse_csv".to_string(),
            detail: format!("record {row_num} `{col}` must be >= 0.0, got `{s}`"),
        });
    }
    Ok(if raw == 0.0 { 0.0 } else { raw })
}

fn parse_opt_nonneg_finite_f64(
    s: &str,
    row_num: usize,
    col: &str,
) -> Result<Option<f64>, AsmError> {
    if s.is_empty() {
        return Ok(None);
    }
    parse_nonneg_finite_f64(s, row_num, col).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assembly::{BrepMeshData, RigidPart};
    use crate::math::Se3;

    fn make_unit_cube_mesh(offset: Vec3, scale: Vec3) -> BrepMeshData {
        let [ox, oy, oz] = offset;
        let [sx, sy, sz] = scale;
        let vertices = vec![
            [ox, oy, oz],
            [ox + sx, oy, oz],
            [ox + sx, oy + sy, oz],
            [ox, oy + sy, oz],
            [ox, oy, oz + sz],
            [ox + sx, oy, oz + sz],
            [ox + sx, oy + sy, oz + sz],
            [ox, oy + sy, oz + sz],
        ];
        let triangles = vec![
            [0, 2, 1],
            [0, 3, 2],
            [4, 5, 6],
            [4, 6, 7],
            [0, 1, 5],
            [0, 5, 4],
            [2, 3, 7],
            [2, 7, 6],
            [1, 2, 6],
            [1, 6, 5],
            [3, 0, 4],
            [3, 4, 7],
        ];
        BrepMeshData::from_mesh(vertices, triangles).expect("valid cube mesh")
    }

    fn solved_from_parts(parts: Vec<RigidPart>) -> SolvedAssembly {
        let poses = parts.iter().map(|p| (p.id, p.initial_pose)).collect();
        SolvedAssembly {
            parts,
            poses,
            residual_inf: 0.0,
            residual_l2: 0.0,
            iterations: 0,
            equation_count: 0,
            moving_dof_count: 0,
        }
    }

    #[test]
    fn shape_metrics_box_cylinder_brep_mesh() {
        let b = PartShape::Box {
            min: [-10.0, 5.0, 0.0],
            max: [30.0, 25.0, 12.0],
        };
        let (kind, env, vol) = part_shape_geometry_metrics(&b).expect("box metrics");
        assert_eq!(kind, "Box");
        assert_eq!(env, [40.0, 20.0, 12.0]);
        assert!((vol - 9600.0).abs() < 1e-12);

        let cyl_z = PartShape::Cylinder {
            origin: [1.0, 2.0, 3.0],
            axis: [0.0, 0.0, 2.0],
            radius: 5.0,
            length: 40.0,
        };
        let (kind, env, vol) = part_shape_geometry_metrics(&cyl_z).expect("cyl z metrics");
        assert_eq!(kind, "Cylinder");
        assert!((env[0] - 10.0).abs() < 1e-12);
        assert!((env[1] - 10.0).abs() < 1e-12);
        assert!((env[2] - 40.0).abs() < 1e-12);
        assert!((vol - PI * 25.0 * 40.0).abs() < 1e-9);

        let cyl_x = PartShape::Cylinder {
            origin: [0.0, 0.0, 0.0],
            axis: [1.0, 0.0, 0.0],
            radius: 3.0,
            length: 15.0,
        };
        let (_, env_x, _) = part_shape_geometry_metrics(&cyl_x).expect("cyl x metrics");
        assert!((env_x[0] - 15.0).abs() < 1e-12);
        assert!((env_x[1] - 6.0).abs() < 1e-12);
        assert!((env_x[2] - 6.0).abs() < 1e-12);

        let mesh = PartShape::BrepMesh(make_unit_cube_mesh([1000.0, -500.0, 250.0], [10.0, 20.0, 30.0]));
        let (kind, env, vol) = part_shape_geometry_metrics(&mesh).expect("mesh metrics");
        assert_eq!(kind, "BrepMesh");
        assert!((env[0] - 10.0).abs() < 1e-12);
        assert!((env[1] - 20.0).abs() < 1e-12);
        assert!((env[2] - 30.0).abs() < 1e-12);
        assert!((vol - 6000.0).abs() < 1e-9);
    }

    #[test]
    fn metadata_validation_and_mass_derivation() {
        let mut meta = BomPartMetadata {
            part_number: "PN-1".to_string(),
            material: "6061-T6".to_string(),
            description: "Block".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(2.7),
        };
        let derived = meta.effective_unit_mass_g(10_000.0).expect("derived mass");
        assert_eq!(derived, Some(27.0));

        meta.unit_mass_g = Some(30.0);
        let explicit = meta.effective_unit_mass_g(10_000.0).expect("explicit mass");
        assert_eq!(explicit, Some(30.0));

        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.001] {
            let bad_mass = BomPartMetadata {
                unit_mass_g: Some(bad),
                ..Default::default()
            };
            assert!(bad_mass.validate().is_err());

            let bad_density = BomPartMetadata {
                density_g_cm3: Some(bad),
                ..Default::default()
            };
            assert!(bad_density.validate().is_err());
        }
    }

    #[test]
    fn grouping_and_csv_round_trip() {
        let parts = vec![
            RigidPart {
                id: PartId(2),
                name: "Bolt_B".to_string(),
                grounded: false,
                initial_pose: Se3::identity(),
                shape: PartShape::Cylinder {
                    origin: [0.0, 0.0, 0.0],
                    axis: [0.0, 0.0, 1.0],
                    radius: 3.0,
                    length: 20.0,
                },
            },
            RigidPart {
                id: PartId(1),
                name: "Bolt_A".to_string(),
                grounded: true,
                initial_pose: Se3::identity(),
                shape: PartShape::Cylinder {
                    origin: [0.0, 0.0, 0.0],
                    axis: [0.0, 0.0, 1.0],
                    radius: 3.0,
                    length: 20.0,
                },
            },
        ];
        let solved = solved_from_parts(parts);
        let mut metadata = BTreeMap::new();
        let bolt_meta = BomPartMetadata {
            part_number: "ISO-4762,M6".to_string(),
            material: "A2-70".to_string(),
            description: "Socket \"Hex\"\nCap Screw".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(7.9),
        };
        metadata.insert(PartId(1), bolt_meta.clone());
        metadata.insert(PartId(2), bolt_meta);

        let grouped = BillOfMaterials::from_solved_assembly(
            &solved,
            "TestAsm",
            &metadata,
            BomGrouping::ByPartKey,
        )
        .expect("grouped bom");
        assert_eq!(grouped.unique_items, 1);
        assert_eq!(grouped.total_instances, 2);
        assert_eq!(grouped.rows[0].item_no, 1);
        assert_eq!(grouped.rows[0].part_ids, vec![PartId(1), PartId(2)]);
        assert_eq!(grouped.rows[0].quantity, 2);
        assert_eq!(grouped.rows[0].grounded_count, 1);

        let csv = grouped.to_csv();
        assert!(!csv.contains("\r\n"));
        let parsed = BillOfMaterials::parse_csv(&csv).expect("parse csv");
        assert_eq!(parsed, grouped.rows);

        // CRLF tolerance on input record endings (without altering embedded LF inside quotes)
        let crlf_meta = BomPartMetadata {
            part_number: "ISO-4762,M6".to_string(),
            material: "A2-70".to_string(),
            description: "Socket \"Hex\" Cap Screw".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(7.9),
        };
        let mut metadata2 = BTreeMap::new();
        metadata2.insert(PartId(1), crlf_meta.clone());
        metadata2.insert(PartId(2), crlf_meta);
        let grouped2 = BillOfMaterials::from_solved_assembly(
            &solved,
            "TestAsm",
            &metadata2,
            BomGrouping::ByPartKey,
        )
        .expect("grouped bom 2");
        let crlf_csv = grouped2.to_csv().replace('\n', "\r\n");
        let parsed_crlf = BillOfMaterials::parse_csv(&crlf_csv).expect("parse crlf csv");
        assert_eq!(parsed_crlf, grouped2.rows);
    }

    #[test]
    fn parse_csv_rejects_malformed_inputs() {
        let header = BOM_CSV_HEADERS.join(",");
        assert!(BillOfMaterials::parse_csv("").is_err());
        assert!(BillOfMaterials::parse_csv("wrong,header\n").is_err());
        // Unclosed quote
        let unclosed = format!("{header}\n1,1,\"PN,Name,Desc,Mat,Box,1,0,1,1,1,1,1,,\n");
        assert!(BillOfMaterials::parse_csv(&unclosed).is_err());
        // Wrong column count
        let short = format!("{header}\n1,1,PN,Name\n");
        assert!(BillOfMaterials::parse_csv(&short).is_err());
        // Negative / NaN values
        let neg = format!("{header}\n1,1,PN,Name,Desc,Mat,Box,1,0,1,1,1,-5.0,1,,\n");
        assert!(BillOfMaterials::parse_csv(&neg).is_err());
        let nan = format!("{header}\n1,1,PN,Name,Desc,Mat,Box,1,0,1,1,1,NaN,1,,\n");
        assert!(BillOfMaterials::parse_csv(&nan).is_err());
        // Unescaped quote inside unquoted field
        let bad_q = format!("{header}\n1,1,PN,Na\"me,Desc,Mat,Box,1,0,1,1,1,1,1,,\n");
        assert!(BillOfMaterials::parse_csv(&bad_q).is_err());
        // Trailing garbage after closing quote
        let trailing = format!("{header}\n1,1,\"PN\"x,Name,Desc,Mat,Box,1,0,1,1,1,1,1,,\n");
        assert!(BillOfMaterials::parse_csv(&trailing).is_err());
    }
}
