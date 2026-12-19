//! Read-only part iteration, per-part diffs and CAD -> FEM -> Game round-trip
//! verification for a [`LiveDocument`] (GAP15-02, Node 5.2).
//!
//! Everything here reads the document without mutating it, so it is safe to call
//! inside an open transaction or a staged update: the result always reflects the
//! currently visible `parts` map and `AssetDb`.

use std::collections::{BTreeMap, BTreeSet};

use crate::{LiveDocument, PartGeometry, PhysicalAssetRecord};

/// Relative tolerance for the stored safety factor against
/// `yield_strength_pa / max_von_mises_pa`, matching `attach_verified`.
pub const SAFETY_FACTOR_REL_TOL: f64 = 1e-10;

/// How one part changed between two part maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartDiffKind {
    Added,
    Removed,
    Unchanged,
    Modified,
}

/// Field-level comparison of one part. Deltas are `None` for `Added` and
/// `Removed` parts so they are never conflated with a `0.0` change. Any `NaN`
/// operand counts as a change and propagates into the delta.
#[derive(Debug, Clone, PartialEq)]
pub struct PartDiff {
    pub part_id: String,
    pub kind: PartDiffKind,
    pub before_revision: Option<u64>,
    pub after_revision: Option<u64>,
    /// Geometry model, dimensions, mesh counts or source frame changed.
    pub geometry_changed: bool,
    pub material_changed: bool,
    /// FEM payload or the pinned FEM asset changed.
    pub fem_changed: bool,
    pub source_sha_changed: bool,
    pub manifest_sha_changed: bool,
    pub ownership_changed: bool,
    /// `after - before` mass.
    pub mass_delta_kg: Option<f64>,
    /// Largest elementwise `|after - before|` over the full 3x3 inertia tensor.
    pub max_inertia_abs_diff: Option<f64>,
    pub max_dim_abs_diff_m: Option<f64>,
    pub max_com_abs_diff_m: Option<f64>,
    /// Names of every differing field, in a fixed order.
    pub changed_fields: Vec<&'static str>,
}

/// Diff of two part maps in `BTreeMap` (part id) order.
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentDiff {
    pub diffs: Vec<PartDiff>,
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
    pub unchanged: usize,
}

impl DocumentDiff {
    /// `true` if any part was added, removed or modified.
    pub fn has_changes(&self) -> bool {
        self.added + self.removed + self.modified > 0
    }

    /// The diff for `part_id`, if it appears in either map.
    pub fn get(&self, part_id: &str) -> Option<&PartDiff> {
        self.diffs
            .binary_search_by(|d| d.part_id.as_str().cmp(part_id))
            .ok()
            .map(|i| &self.diffs[i])
    }
}

/// Largest `|a - b|` over paired values; `NaN` if any difference is `NaN`.
fn max_abs_diff(pairs: impl IntoIterator<Item = (f64, f64)>) -> f64 {
    let mut max = 0.0_f64;
    for (a, b) in pairs {
        let d = (a - b).abs();
        if d.is_nan() {
            return f64::NAN;
        }
        if d > max {
            max = d;
        }
    }
    max
}

fn max_abs_diff3(a: [f64; 3], b: [f64; 3]) -> f64 {
    max_abs_diff(a.into_iter().zip(b))
}

fn added_or_removed(part_id: &str, rec: &PhysicalAssetRecord, added: bool) -> PartDiff {
    PartDiff {
        part_id: part_id.to_string(),
        kind: if added {
            PartDiffKind::Added
        } else {
            PartDiffKind::Removed
        },
        before_revision: (!added).then_some(rec.revision),
        after_revision: added.then_some(rec.revision),
        geometry_changed: false,
        material_changed: false,
        fem_changed: false,
        source_sha_changed: false,
        manifest_sha_changed: false,
        ownership_changed: false,
        mass_delta_kg: None,
        max_inertia_abs_diff: None,
        max_dim_abs_diff_m: None,
        max_com_abs_diff_m: None,
        changed_fields: Vec::new(),
    }
}

fn compare_parts(part_id: &str, a: &PhysicalAssetRecord, b: &PhysicalAssetRecord) -> PartDiff {
    let mut fields: Vec<&'static str> = Vec::new();
    let mut mark = |changed: bool, name: &'static str| {
        if changed {
            fields.push(name);
        }
        changed
    };

    mark(a.part_id != b.part_id, "part_id");
    mark(a.revision != b.revision, "revision");
    mark(
        a.geometry_revision != b.geometry_revision,
        "geometry_revision",
    );
    let geometry_kind = mark(a.geometry != b.geometry, "geometry");
    // Float arrays compare with IEEE `!=`, so a NaN is always reported as a change.
    let dims = mark(a.dimensions_m != b.dimensions_m, "dimensions_m");
    let mesh = mark(
        (a.mesh_vertices, a.mesh_triangles) != (b.mesh_vertices, b.mesh_triangles),
        "mesh",
    );
    let frame = mark(a.source_frame != b.source_frame, "source_frame");
    let ownership_changed = mark(a.simulation_owned != b.simulation_owned, "simulation_owned");
    mark(a.asset_id != b.asset_id, "asset_id");
    mark(a.source.version != b.source.version, "source_version");
    let source_sha_changed = mark(
        a.source.payload_sha256 != b.source.payload_sha256,
        "source_sha256",
    );
    let manifest_sha_changed = mark(
        a.source.manifest_sha256 != b.source.manifest_sha256,
        "manifest_sha256",
    );
    mark(
        a.source.metadata != b.source.metadata
            || a.source.uri != b.source.uri
            || a.source.kind != b.source.kind
            || a.source.id != b.source.id,
        "source_metadata",
    );
    mark(
        a.phys.unit != b.phys.unit || a.phys.up_axis != b.phys.up_axis,
        "unit_axis",
    );
    mark(a.phys.mass_kg != b.phys.mass_kg, "mass_kg");
    mark(a.phys.volume_m3 != b.phys.volume_m3, "volume_m3");
    mark(
        a.phys.center_of_mass != b.phys.center_of_mass,
        "center_of_mass",
    );
    let (ta, tb) = (a.phys.inertia_tensor(), b.phys.inertia_tensor());
    mark(ta != tb, "inertia");
    let material_changed = mark(a.phys.material != b.phys.material, "material");
    let fem_payload = mark(a.fem != b.fem, "fem");
    let fem_asset = mark(a.fem_asset != b.fem_asset, "fem_asset");

    let kind = if fields.is_empty() {
        PartDiffKind::Unchanged
    } else {
        PartDiffKind::Modified
    };
    PartDiff {
        part_id: part_id.to_string(),
        kind,
        before_revision: Some(a.revision),
        after_revision: Some(b.revision),
        geometry_changed: geometry_kind || dims || mesh || frame,
        material_changed,
        fem_changed: fem_payload || fem_asset,
        source_sha_changed,
        manifest_sha_changed,
        ownership_changed,
        mass_delta_kg: Some(b.phys.mass_kg - a.phys.mass_kg),
        max_inertia_abs_diff: Some(max_abs_diff(
            ta.iter()
                .flatten()
                .copied()
                .zip(tb.iter().flatten().copied()),
        )),
        max_dim_abs_diff_m: Some(max_abs_diff3(a.dimensions_m, b.dimensions_m)),
        max_com_abs_diff_m: Some(max_abs_diff3(a.phys.center_of_mass, b.phys.center_of_mass)),
        changed_fields: fields,
    }
}

/// Compare two part maps. Diffs are emitted in sorted part-id order over the
/// union of both key sets. A record replayed to an older revision (for example
/// after a rollback) is `Modified` with `before_revision > after_revision`.
pub fn diff_part_maps(
    before: &BTreeMap<String, PhysicalAssetRecord>,
    after: &BTreeMap<String, PhysicalAssetRecord>,
) -> DocumentDiff {
    let ids: BTreeSet<&str> = before
        .keys()
        .chain(after.keys())
        .map(String::as_str)
        .collect();
    let mut out = DocumentDiff {
        diffs: Vec::with_capacity(ids.len()),
        added: 0,
        removed: 0,
        modified: 0,
        unchanged: 0,
    };
    for id in ids {
        let diff = match (before.get(id), after.get(id)) {
            (None, Some(b)) => added_or_removed(id, b, true),
            (Some(a), None) => added_or_removed(id, a, false),
            (Some(a), Some(b)) => compare_parts(id, a, b),
            (None, None) => unreachable!("id comes from one of the maps"),
        };
        match diff.kind {
            PartDiffKind::Added => out.added += 1,
            PartDiffKind::Removed => out.removed += 1,
            PartDiffKind::Modified => out.modified += 1,
            PartDiffKind::Unchanged => out.unchanged += 1,
        }
        out.diffs.push(diff);
    }
    out
}

/// Round-trip classification of one part. Listed from most to least severe
/// failure, then the non-failing classes.
#[derive(Debug, Clone, PartialEq)]
pub enum PartRoundTripStatus {
    /// Binds to a `BoundGameBody` that re-validates against the document.
    BoundReady,
    /// Legacy bounds preview: spawns a rigid-body descriptor but never binds.
    ProxyOnly,
    /// `UnsupportedBrep`: the CAD export is kept, no rigid body is produced.
    UnsupportedShape,
    /// The pinned CAD source no longer matches the `AssetDb`.
    StaleSource,
    /// The pinned FEM asset, its dependency edge or its provenance is stale.
    StaleFem,
    /// The record carries non-finite or non-positive physics, or a FEM payload
    /// that disagrees with the material.
    InvalidPhysics(String),
}

impl PartRoundTripStatus {
    /// `true` for the statuses counted under `RoundTripReport::failed`.
    pub fn is_failure(&self) -> bool {
        matches!(
            self,
            Self::StaleSource | Self::StaleFem | Self::InvalidPhysics(_)
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PartRoundTripEntry {
    pub part_id: String,
    pub revision: u64,
    pub geometry_revision: u64,
    pub geometry: PartGeometry,
    pub simulation_owned: bool,
    pub has_fem: bool,
    pub fem_safety_factor: Option<f64>,
    pub source_version: u64,
    pub source_sha256: String,
    pub status: PartRoundTripStatus,
    /// Every non-primary finding, including the proxy notice.
    pub warnings: Vec<String>,
    /// The finding that decided a failing `status`.
    pub error: Option<String>,
}

/// Per-part CAD -> FEM -> Game verification in part-id order. Every part is
/// checked, and every check runs for each part; nothing short-circuits.
#[derive(Debug, Clone, PartialEq)]
pub struct RoundTripReport {
    pub entries: Vec<PartRoundTripEntry>,
    pub total_parts: usize,
    pub bound_ready: usize,
    pub proxy_only: usize,
    pub unsupported: usize,
    pub failed: usize,
}

impl RoundTripReport {
    /// `true` when no part is stale or physically invalid. Proxies and
    /// unsupported shapes are classifications, not failures.
    pub fn all_verified(&self) -> bool {
        self.failed == 0
    }

    pub fn entry(&self, part_id: &str) -> Option<&PartRoundTripEntry> {
        self.entries
            .binary_search_by(|e| e.part_id.as_str().cmp(part_id))
            .ok()
            .map(|i| &self.entries[i])
    }
}

/// Failure findings, ordered by severity rank (lower is more severe).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Severity {
    StaleSource,
    StaleFem,
    InvalidPhysics,
}

fn positive_finite(v: f64) -> bool {
    v.is_finite() && v > 0.0
}

impl LiveDocument {
    /// Part ids in sorted (`BTreeMap`) order.
    pub fn part_ids(&self) -> impl Iterator<Item = &str> {
        self.parts.keys().map(String::as_str)
    }

    /// `(part_id, record)` pairs in sorted (`BTreeMap`) order.
    pub fn iter_parts(&self) -> impl Iterator<Item = (&str, &PhysicalAssetRecord)> {
        self.parts.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Clone of the visible part records only; the `AssetDb` and transaction
    /// stack are never copied.
    pub fn snapshot_parts(&self) -> BTreeMap<String, PhysicalAssetRecord> {
        self.parts.clone()
    }

    /// Diff `baseline` (usually an earlier `snapshot_parts`) against the
    /// currently visible parts.
    pub fn diff_since(&self, baseline: &BTreeMap<String, PhysicalAssetRecord>) -> DocumentDiff {
        diff_part_maps(baseline, &self.parts)
    }

    /// Verify every part's CAD source, FEM pin, physics and game binding.
    pub fn round_trip_report(&self) -> RoundTripReport {
        let mut report = RoundTripReport {
            entries: Vec::with_capacity(self.parts.len()),
            total_parts: self.parts.len(),
            bound_ready: 0,
            proxy_only: 0,
            unsupported: 0,
            failed: 0,
        };
        for (id, rec) in &self.parts {
            let entry = self.round_trip_entry(id, rec);
            match entry.status {
                PartRoundTripStatus::BoundReady => report.bound_ready += 1,
                PartRoundTripStatus::ProxyOnly => report.proxy_only += 1,
                PartRoundTripStatus::UnsupportedShape => report.unsupported += 1,
                _ => report.failed += 1,
            }
            report.entries.push(entry);
        }
        report
    }

    fn round_trip_entry(&self, id: &str, rec: &PhysicalAssetRecord) -> PartRoundTripEntry {
        let mut failures: Vec<(Severity, String)> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();

        // CAD source pin.
        if rec.part_id != id {
            failures.push((
                Severity::InvalidPhysics,
                format!("record part_id '{}' differs from key '{id}'", rec.part_id),
            ));
        }
        match self.db.source_revision(rec.asset_id) {
            Err(e) => failures.push((
                Severity::StaleSource,
                format!("CAD source revision unavailable: {e}"),
            )),
            Ok(current) if current != rec.source => failures.push((
                Severity::StaleSource,
                format!(
                    "stale CAD source: pinned version {} sha256 {}, current version {} sha256 {}",
                    rec.source.version,
                    rec.source.payload_sha256,
                    current.version,
                    current.payload_sha256
                ),
            )),
            Ok(_) => {}
        }
        if rec.source.id != rec.asset_id || rec.source.uri != format!("live://cad/{id}") {
            failures.push((
                Severity::StaleSource,
                "CAD source pin names a different asset".to_string(),
            ));
        }
        let provenance = rec.source_metadata();
        for key in ["source_sha256", "source_manifest_sha256"] {
            if provenance.get(key).is_none_or(|v| v.is_empty()) {
                failures.push((Severity::StaleSource, format!("missing provenance {key}")));
            }
        }

        // FEM pin, dependency edge and provenance.
        match (&rec.fem, &rec.fem_asset) {
            (None, None) => {}
            (Some(_), None) | (None, Some(_)) => failures.push((
                Severity::StaleFem,
                "FEM payload and FEM asset pin disagree".to_string(),
            )),
            (Some(_), Some(asset)) => {
                if self.db.get(asset.id) != Some(asset) {
                    failures.push((
                        Severity::StaleFem,
                        format!("stale FEM asset: pinned version {}", asset.version),
                    ));
                }
                let deps = self.db.dependencies(asset.id);
                if deps != [rec.asset_id] {
                    failures.push((
                        Severity::StaleFem,
                        format!(
                            "broken FEM dependency: expected [{}], found {:?}",
                            rec.asset_id.0,
                            deps.iter().map(|d| d.0).collect::<Vec<_>>()
                        ),
                    ));
                }
                for (key, expected) in &provenance {
                    if !key.starts_with("source_") {
                        continue;
                    }
                    if asset.metadata.get(key) != Some(expected) {
                        failures.push((
                            Severity::StaleFem,
                            format!("FEM provenance {key} does not match the CAD source"),
                        ));
                    }
                }
                if asset.metadata.get("geometry_revision")
                    != Some(&rec.geometry_revision.to_string())
                {
                    failures.push((
                        Severity::StaleFem,
                        "FEM geometry_revision does not match the part".to_string(),
                    ));
                }
            }
        }
        if let Some(fem) = &rec.fem {
            if let Err(e) = fem.validate() {
                failures.push((Severity::InvalidPhysics, e.to_string()));
            }
            if let Some(sf) = fem.safety_factor {
                let expected = rec.phys.material.yield_strength_pa / fem.max_von_mises_pa;
                let diff = (sf - expected).abs();
                // A NaN on either side is a disagreement, never a match.
                if !expected.is_finite() || diff.is_nan() || diff > expected * SAFETY_FACTOR_REL_TOL
                {
                    failures.push((
                        Severity::InvalidPhysics,
                        format!("FEM safety factor {sf} disagrees with material ({expected})"),
                    ));
                }
            }
        }

        // Physics finiteness and positivity.
        if let Err(e) = rec.phys.material.validate() {
            failures.push((Severity::InvalidPhysics, e.to_string()));
        }
        if !positive_finite(rec.phys.mass_kg) {
            failures.push((
                Severity::InvalidPhysics,
                "mass must be positive finite".into(),
            ));
        }
        if !positive_finite(rec.phys.volume_m3) {
            failures.push((
                Severity::InvalidPhysics,
                "volume must be positive finite".into(),
            ));
        }
        if !rec.phys.inertia_diag.iter().all(|v| positive_finite(*v))
            || !rec
                .phys
                .inertia_tensor()
                .iter()
                .flatten()
                .all(|v| v.is_finite())
        {
            failures.push((
                Severity::InvalidPhysics,
                "inertia must be finite with positive diagonal".into(),
            ));
        }
        if !rec.dimensions_m.iter().all(|v| positive_finite(*v)) {
            failures.push((
                Severity::InvalidPhysics,
                "dimensions must be positive finite".into(),
            ));
        }
        if !rec.phys.center_of_mass.iter().all(|v| v.is_finite()) {
            failures.push((
                Severity::InvalidPhysics,
                "center of mass must be finite".into(),
            ));
        }

        // Document-level verification and game binding, exactly as consumers see it.
        if let Err(e) = self.verified_part(id) {
            warnings.push(format!("verified_part: {e}"));
        }
        let geometry_status = match rec.geometry {
            PartGeometry::UnsupportedBrep => {
                if self.spawn_game_body(id).is_ok() {
                    failures.push((
                        Severity::InvalidPhysics,
                        "unsupported B-rep spawned a rigid body".into(),
                    ));
                }
                warnings.push("unsupported B-rep: no rigid body is produced".into());
                PartRoundTripStatus::UnsupportedShape
            }
            PartGeometry::BoundsProxy => {
                if let Err(e) = self.spawn_game_body(id) {
                    warnings.push(format!("spawn_game_body: {e}"));
                }
                warnings.push(
                    "bounds proxy: rigid body uses estimated box bounds and cannot bind".into(),
                );
                PartRoundTripStatus::ProxyOnly
            }
            PartGeometry::RectangularBox | PartGeometry::ExtrudedProfile => {
                match self.spawn_bound_game_body(id) {
                    Ok(body) => {
                        if let Err(e) = self.validate_game_body(&body) {
                            failures.push((
                                Severity::InvalidPhysics,
                                format!("validate_game_body: {e}"),
                            ));
                        }
                    }
                    Err(e) => {
                        // Expected when the source or FEM pin is already stale.
                        if failures.is_empty() {
                            failures.push((
                                Severity::InvalidPhysics,
                                format!("spawn_bound_game_body: {e}"),
                            ));
                        } else {
                            warnings.push(format!("spawn_bound_game_body: {e}"));
                        }
                    }
                }
                PartRoundTripStatus::BoundReady
            }
        };

        // The most severe finding decides the status; the rest become warnings.
        let primary = failures
            .iter()
            .enumerate()
            .min_by_key(|(i, (sev, _))| (*sev, *i))
            .map(|(i, _)| i);
        let (status, error) = match primary {
            Some(i) => {
                let (sev, msg) = failures.remove(i);
                let status = match sev {
                    Severity::StaleSource => PartRoundTripStatus::StaleSource,
                    Severity::StaleFem => PartRoundTripStatus::StaleFem,
                    Severity::InvalidPhysics => PartRoundTripStatus::InvalidPhysics(msg.clone()),
                };
                (status, Some(msg))
            }
            None => (geometry_status, None),
        };
        let mut all_warnings: Vec<String> = failures.into_iter().map(|(_, m)| m).collect();
        all_warnings.extend(warnings);

        PartRoundTripEntry {
            part_id: id.to_string(),
            revision: rec.revision,
            geometry_revision: rec.geometry_revision,
            geometry: rec.geometry,
            simulation_owned: rec.simulation_owned,
            has_fem: rec.fem.is_some(),
            fem_safety_factor: rec.fem.as_ref().and_then(|f| f.safety_factor),
            source_version: rec.source.version,
            source_sha256: rec.source.payload_sha256.clone(),
            status,
            warnings: all_warnings,
            error,
        }
    }
}
