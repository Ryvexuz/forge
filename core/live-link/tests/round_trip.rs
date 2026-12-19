//! `LiveDocument` part iteration, `PartDiff` and `RoundTripReport` (GAP15-02, Node 5.2).

use std::collections::BTreeMap;

use asset_db::AssetKind;
use live_link::{
    FemAnalysisPayload, LiveDocument, MaterialSpec, PartDiffKind, PartGeometry, PartProfile,
    PartRoundTripStatus, diff_part_maps,
};

fn fem_for(material: &MaterialSpec, vm_pa: f64) -> FemAnalysisPayload {
    FemAnalysisPayload {
        max_von_mises_pa: vm_pa,
        safety_factor: Some(material.yield_strength_pa / vm_pa),
        max_displacement_m: 1.2e-4,
        natural_freq_hz: Some(185.5),
    }
}

fn bracket() -> PartProfile {
    PartProfile::LBracket {
        length_m: 0.8,
        height_m: 0.1,
        depth_m: 0.06,
        thickness_m: 0.01,
    }
}

#[test]
fn empty_document_iteration_and_report() {
    let doc = LiveDocument::new();
    assert_eq!(doc.part_ids().count(), 0);
    assert_eq!(doc.iter_parts().count(), 0);
    assert!(doc.snapshot_parts().is_empty());

    let report = doc.round_trip_report();
    assert!(report.entries.is_empty());
    assert_eq!(
        (
            report.total_parts,
            report.bound_ready,
            report.proxy_only,
            report.unsupported,
            report.failed
        ),
        (0, 0, 0, 0, 0)
    );
    assert!(report.all_verified());

    let diff = doc.diff_since(&BTreeMap::new());
    assert!(diff.diffs.is_empty());
    assert_eq!(
        (diff.added, diff.removed, diff.modified, diff.unchanged),
        (0, 0, 0, 0)
    );
    assert!(!diff.has_changes());
}

#[test]
fn iter_parts_and_part_ids_are_btreemap_sorted_and_match_count() {
    let mut doc = LiveDocument::new();
    for name in ["zeta", "alpha", "mid", "Beta", "alpha_2"] {
        doc.publish_cad_part(name, [0.4, 0.2, 0.1], MaterialSpec::aluminum_6061(), 8, 12)
            .unwrap();
    }
    let ids: Vec<String> = doc.part_ids().map(str::to_string).collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted);
    assert_eq!(ids, ["Beta", "alpha", "alpha_2", "mid", "zeta"]);
    assert_eq!(ids.len(), doc.part_count());

    let pairs: Vec<_> = doc.iter_parts().collect();
    assert_eq!(pairs.len(), doc.part_count());
    for ((id, rec), expected) in pairs.iter().zip(&ids) {
        assert_eq!(id, expected);
        assert_eq!(rec.part_id, *id);
        assert_eq!(Some(*rec), doc.get_part(id));
    }

    let snap = doc.snapshot_parts();
    assert_eq!(snap.keys().cloned().collect::<Vec<_>>(), ids);
    for (id, rec) in doc.iter_parts() {
        assert_eq!(&snap[id], rec);
    }
    // A snapshot is a detached copy: later publications do not reach it.
    doc.publish_cad_part(
        "alpha",
        [0.5, 0.2, 0.1],
        MaterialSpec::aluminum_6061(),
        8,
        12,
    )
    .unwrap();
    assert_eq!(snap["alpha"].revision, 1);
    assert_eq!(doc.get_part("alpha").unwrap().revision, 2);

    let report = doc.round_trip_report();
    assert_eq!(
        report
            .entries
            .iter()
            .map(|e| e.part_id.clone())
            .collect::<Vec<_>>(),
        ids
    );
}

#[test]
fn round_trip_report_classifies_box_profile_proxy_and_unsupported_brep() {
    let mut doc = LiveDocument::new();
    let al = MaterialSpec::aluminum_6061();
    let steel = MaterialSpec::structural_steel();
    doc.publish_cad_part("box", [0.4, 0.2, 0.1], al.clone(), 8, 12)
        .unwrap();
    doc.attach_fem_result("box", fem_for(&al, 64.0e6)).unwrap();
    doc.sync_part_profile("bracket", None, &bracket(), steel.clone(), 2.0)
        .unwrap();
    doc.publish_cad_part("proxy", [0.5, 0.25, 0.08], al.clone(), 320, 612)
        .unwrap();
    doc.publish_brep(
        "organic",
        [120.0, 80.0, 40.0],
        steel.clone(),
        (512, 1020),
        PartGeometry::UnsupportedBrep,
        b"ISO-10303-21;\nEND-ISO-10303-21;\n",
    )
    .unwrap();
    doc.publish_simulation_box("sim", [1.0, 0.1, 0.1], steel, 8, 12)
        .unwrap();

    let report = doc.round_trip_report();
    assert_eq!(report.total_parts, 5);
    assert_eq!(report.bound_ready, 3, "{report:#?}");
    assert_eq!(report.proxy_only, 1);
    assert_eq!(report.unsupported, 1);
    assert_eq!(report.failed, 0);
    assert!(report.all_verified());
    assert_eq!(
        report.bound_ready + report.proxy_only + report.unsupported + report.failed,
        report.total_parts
    );

    let boxed = report.entry("box").unwrap();
    assert_eq!(boxed.status, PartRoundTripStatus::BoundReady);
    assert_eq!(boxed.geometry, PartGeometry::RectangularBox);
    assert!(boxed.has_fem);
    assert_eq!(boxed.revision, 2);
    assert_eq!(boxed.geometry_revision, 1);
    assert!((boxed.fem_safety_factor.unwrap() - 276.0 / 64.0).abs() < 1e-12);
    let pinned = doc.get_part("box").unwrap();
    assert_eq!(boxed.source_version, pinned.source.version);
    assert_eq!(boxed.source_sha256, pinned.source.payload_sha256);
    assert!(
        boxed.warnings.is_empty() && boxed.error.is_none(),
        "{boxed:#?}"
    );

    let profile = report.entry("bracket").unwrap();
    assert_eq!(profile.status, PartRoundTripStatus::BoundReady);
    assert_eq!(profile.geometry, PartGeometry::ExtrudedProfile);
    assert!(profile.has_fem);
    assert!(profile.warnings.is_empty(), "{profile:#?}");

    let proxy = report.entry("proxy").unwrap();
    assert_eq!(proxy.status, PartRoundTripStatus::ProxyOnly);
    assert!(proxy.error.is_none());
    assert!(
        proxy.warnings.iter().any(|w| w.contains("bounds proxy")),
        "{proxy:#?}"
    );

    let brep = report.entry("organic").unwrap();
    assert_eq!(brep.status, PartRoundTripStatus::UnsupportedShape);
    assert!(brep.error.is_none());
    assert!(!brep.status.is_failure());

    let sim = report.entry("sim").unwrap();
    assert_eq!(sim.status, PartRoundTripStatus::BoundReady);
    assert!(sim.simulation_owned);
    assert!(!sim.has_fem && sim.fem_safety_factor.is_none());
}

#[test]
fn round_trip_report_detects_stale_source_and_broken_fem_dependency_without_short_circuiting() {
    let mut doc = LiveDocument::new();
    let al = MaterialSpec::aluminum_6061();
    for name in ["a_stale", "b_fem", "c_both", "d_good"] {
        doc.publish_cad_part(name, [0.4, 0.2, 0.1], al.clone(), 8, 12)
            .unwrap();
        doc.attach_fem_result(name, fem_for(&al, 64.0e6)).unwrap();
    }
    let tamper_source = |doc: &mut LiveDocument, name: &str| {
        doc.db.upsert(
            format!("live://cad/{name}"),
            AssetKind::BrepPart,
            b"tampered outside the live link".to_vec(),
            BTreeMap::new(),
        );
    };
    let cut_fem_edge = |doc: &mut LiveDocument, name: &str| {
        let part = doc.get_part(name).unwrap().clone();
        let fem = part.fem_asset.as_ref().unwrap().id;
        assert!(doc.db.remove_dependency(fem, part.asset_id));
    };
    tamper_source(&mut doc, "a_stale");
    cut_fem_edge(&mut doc, "b_fem");
    tamper_source(&mut doc, "c_both");
    cut_fem_edge(&mut doc, "c_both");

    let report = doc.round_trip_report();
    assert_eq!(report.total_parts, 4);
    assert_eq!(report.failed, 3, "{report:#?}");
    assert_eq!(report.bound_ready, 1);
    assert!(!report.all_verified());

    let a = report.entry("a_stale").unwrap();
    assert_eq!(a.status, PartRoundTripStatus::StaleSource);
    assert!(
        a.error.as_deref().unwrap().contains("stale CAD source"),
        "{a:#?}"
    );
    assert!(a.status.is_failure());

    let b = report.entry("b_fem").unwrap();
    assert_eq!(b.status, PartRoundTripStatus::StaleFem);
    assert!(
        b.error
            .as_deref()
            .unwrap()
            .contains("broken FEM dependency"),
        "{b:#?}"
    );

    // Both findings are recorded for one part: the source wins, the FEM edge is kept.
    let c = report.entry("c_both").unwrap();
    assert_eq!(c.status, PartRoundTripStatus::StaleSource);
    assert!(
        c.warnings
            .iter()
            .any(|w| w.contains("broken FEM dependency")),
        "{c:#?}"
    );
    assert!(
        c.warnings.iter().any(|w| w.starts_with("verified_part")),
        "{c:#?}"
    );

    let d = report.entry("d_good").unwrap();
    assert_eq!(d.status, PartRoundTripStatus::BoundReady);
    assert!(d.error.is_none() && d.warnings.is_empty());

    // The report is read-only: running it twice gives the same answer.
    assert_eq!(doc.round_trip_report(), report);
}

#[test]
fn diff_since_reports_added_removed_unchanged_and_modified_mass_inertia_material_fem() {
    let mut doc = LiveDocument::new();
    let al = MaterialSpec::aluminum_6061();
    let steel = MaterialSpec::structural_steel();
    let dims = [0.4, 0.2, 0.1];
    doc.publish_cad_part("fem_part", dims, al.clone(), 8, 12)
        .unwrap();
    doc.publish_cad_part("mat_part", dims, steel.clone(), 8, 12)
        .unwrap();
    doc.publish_cad_part("same", dims, al.clone(), 8, 12)
        .unwrap();

    doc.begin_transaction();
    doc.publish_cad_part("temp", dims, al.clone(), 8, 12)
        .unwrap();
    let with_temp = doc.snapshot_parts();
    doc.rollback_transaction().unwrap();
    let removed = doc.diff_since(&with_temp);
    assert_eq!((removed.removed, removed.unchanged), (1, 3));
    let temp = removed.get("temp").unwrap();
    assert_eq!(temp.kind, PartDiffKind::Removed);
    assert_eq!((temp.before_revision, temp.after_revision), (Some(1), None));
    assert_eq!(temp.mass_delta_kg, None);
    assert_eq!(temp.max_inertia_abs_diff, None);
    assert_eq!(temp.max_dim_abs_diff_m, None);
    assert_eq!(temp.max_com_abs_diff_m, None);

    let baseline = doc.snapshot_parts();
    doc.attach_fem_result("fem_part", fem_for(&al, 64.0e6))
        .unwrap();
    doc.publish_cad_part("mat_part", dims, al.clone(), 8, 12)
        .unwrap();
    doc.publish_cad_part("new_part", dims, al.clone(), 8, 12)
        .unwrap();

    let diff = doc.diff_since(&baseline);
    assert_eq!(
        (diff.added, diff.removed, diff.modified, diff.unchanged),
        (1, 0, 2, 1)
    );
    assert!(diff.has_changes());
    assert_eq!(
        diff.diffs
            .iter()
            .map(|d| d.part_id.as_str())
            .collect::<Vec<_>>(),
        ["fem_part", "mat_part", "new_part", "same"]
    );

    let added = diff.get("new_part").unwrap();
    assert_eq!(added.kind, PartDiffKind::Added);
    assert_eq!(
        (added.before_revision, added.after_revision),
        (None, Some(1))
    );
    assert_eq!(added.mass_delta_kg, None);

    let same = diff.get("same").unwrap();
    assert_eq!(same.kind, PartDiffKind::Unchanged);
    assert!(same.changed_fields.is_empty());
    assert_eq!(same.mass_delta_kg, Some(0.0));
    assert_eq!(same.max_inertia_abs_diff, Some(0.0));
    assert_eq!(same.max_dim_abs_diff_m, Some(0.0));
    assert_eq!(same.max_com_abs_diff_m, Some(0.0));

    let fem = diff.get("fem_part").unwrap();
    assert_eq!(fem.kind, PartDiffKind::Modified);
    assert!(fem.fem_changed);
    assert!(!fem.material_changed && !fem.geometry_changed && !fem.source_sha_changed);
    assert_eq!(
        (fem.before_revision, fem.after_revision),
        (Some(1), Some(2))
    );
    assert_eq!(fem.changed_fields, ["revision", "fem", "fem_asset"]);
    assert_eq!(fem.mass_delta_kg, Some(0.0));

    let mat = diff.get("mat_part").unwrap();
    assert_eq!(mat.kind, PartDiffKind::Modified);
    assert!(mat.material_changed && mat.source_sha_changed && mat.manifest_sha_changed);
    assert!(!mat.geometry_changed && !mat.fem_changed && !mat.ownership_changed);
    let volume = 0.4 * 0.2 * 0.1;
    let expected_mass_delta = volume * (al.density_kg_m3 - steel.density_kg_m3);
    assert!((mat.mass_delta_kg.unwrap() - expected_mass_delta).abs() < 1e-9);
    let before = &baseline["mat_part"].phys;
    let after = &doc.get_part("mat_part").unwrap().phys;
    let expected_inertia = (0..3)
        .map(|i| (after.inertia_diag[i] - before.inertia_diag[i]).abs())
        .fold(0.0, f64::max);
    assert!(expected_inertia > 0.0);
    assert_eq!(mat.max_inertia_abs_diff, Some(expected_inertia));
    assert_eq!(mat.max_dim_abs_diff_m, Some(0.0));
    for field in [
        "mass_kg",
        "inertia",
        "material",
        "source_sha256",
        "geometry_revision",
    ] {
        assert!(
            mat.changed_fields.contains(&field),
            "{field} missing in {mat:#?}"
        );
    }

    // The diff is pure: the same inputs give the same output.
    assert_eq!(diff_part_maps(&baseline, &doc.snapshot_parts()), diff);
}

#[test]
fn diff_part_maps_detects_geometry_and_ownership_changes_and_handles_revision_replay() {
    let steel = MaterialSpec::structural_steel();
    let mut cad = LiveDocument::new();
    cad.publish_cad_part("p", [1.0, 0.1, 0.1], steel.clone(), 8, 12)
        .unwrap();
    let mut sim = LiveDocument::new();
    sim.publish_simulation_box("p", [1.0, 0.1, 0.1], steel.clone(), 8, 12)
        .unwrap();

    let owner = diff_part_maps(&cad.snapshot_parts(), &sim.snapshot_parts());
    let d = owner.get("p").unwrap();
    assert_eq!(d.kind, PartDiffKind::Modified);
    assert!(d.ownership_changed);
    assert!(d.changed_fields.contains(&"simulation_owned"));
    assert!(!d.material_changed);

    // Geometry: same id, new dimensions, new mesh.
    let rev1 = cad.snapshot_parts();
    cad.publish_cad_part("p", [1.2, 0.1, 0.1], steel.clone(), 320, 612)
        .unwrap();
    let rev2 = cad.snapshot_parts();
    let g = diff_part_maps(&rev1, &rev2);
    let d = g.get("p").unwrap();
    assert!(d.geometry_changed && !d.ownership_changed && !d.material_changed);
    assert!((d.max_dim_abs_diff_m.unwrap() - 0.2).abs() < 1e-12);
    assert!(d.mass_delta_kg.unwrap() > 0.0);
    for field in ["geometry", "dimensions_m", "mesh", "revision"] {
        assert!(
            d.changed_fields.contains(&field),
            "{field} missing in {d:#?}"
        );
    }
    assert_eq!((d.before_revision, d.after_revision), (Some(1), Some(2)));

    // Replay: diffing toward the older snapshot reports a revision regression,
    // and replaying identical records is unchanged.
    let back = diff_part_maps(&rev2, &rev1);
    let d = back.get("p").unwrap();
    assert_eq!(d.kind, PartDiffKind::Modified);
    assert_eq!((d.before_revision, d.after_revision), (Some(2), Some(1)));
    assert!(d.mass_delta_kg.unwrap() < 0.0);
    let replay = diff_part_maps(&rev2, &cad.snapshot_parts());
    assert_eq!((replay.unchanged, replay.modified), (1, 0));

    // NaN is never silently equal, even against itself.
    let mut poisoned = rev2.clone();
    poisoned.get_mut("p").unwrap().phys.mass_kg = f64::NAN;
    poisoned.get_mut("p").unwrap().phys.center_of_mass[1] = f64::NAN;
    let n = diff_part_maps(&poisoned, &poisoned);
    let d = n.get("p").unwrap();
    assert_eq!(d.kind, PartDiffKind::Modified);
    assert!(d.changed_fields.contains(&"mass_kg"));
    assert!(d.changed_fields.contains(&"center_of_mass"));
    assert!(d.mass_delta_kg.unwrap().is_nan());
    assert!(d.max_com_abs_diff_m.unwrap().is_nan());
    assert_eq!(d.max_inertia_abs_diff, Some(0.0));
}

#[test]
fn round_trip_report_inside_rolled_back_transaction_reflects_restored_state() {
    let mut doc = LiveDocument::new();
    let al = MaterialSpec::aluminum_6061();
    doc.publish_cad_part("a", [0.4, 0.2, 0.1], al.clone(), 8, 12)
        .unwrap();
    doc.attach_fem_result("a", fem_for(&al, 64.0e6)).unwrap();
    let before_report = doc.round_trip_report();
    let before_parts = doc.snapshot_parts();
    assert!(before_report.all_verified());

    doc.begin_transaction();
    doc.publish_cad_part("a", [0.6, 0.2, 0.1], al.clone(), 8, 12)
        .unwrap();
    doc.publish_cad_part("b", [0.5, 0.25, 0.08], al.clone(), 320, 612)
        .unwrap();
    // Tamper inside the transaction: the report sees it, the rollback undoes it.
    doc.db.upsert(
        "live://cad/a",
        AssetKind::BrepPart,
        b"tampered inside tx".to_vec(),
        BTreeMap::new(),
    );
    assert!(doc.in_transaction());
    let inside = doc.round_trip_report();
    assert_eq!(inside.total_parts, 2);
    assert_eq!(inside.proxy_only, 1);
    assert_eq!(inside.failed, 1);
    let a = inside.entry("a").unwrap();
    assert_eq!(a.status, PartRoundTripStatus::StaleSource);
    assert_eq!(a.revision, 3);
    assert!(!a.has_fem);
    let diff = doc.diff_since(&before_parts);
    assert_eq!((diff.added, diff.modified), (1, 1));
    assert!(diff.get("a").unwrap().fem_changed && diff.get("a").unwrap().geometry_changed);

    doc.rollback_transaction().unwrap();
    assert!(!doc.in_transaction());
    let after = doc.round_trip_report();
    assert_eq!(after, before_report);
    assert!(after.all_verified());
    assert_eq!(after.entry("a").unwrap().revision, 2);
    let diff = doc.diff_since(&before_parts);
    assert!(!diff.has_changes());
    assert_eq!(diff.unchanged, 1);
    assert_eq!(doc.snapshot_parts(), before_parts);

    // A failed staged update leaves the report untouched as well.
    let rejected: Result<(), live_link::LiveLinkError> = doc.stage_update(|staged| {
        staged.publish_cad_part("c", [0.1, 0.1, 0.1], al.clone(), 8, 12)?;
        assert_eq!(staged.round_trip_report().total_parts, 2);
        Err(live_link::LiveLinkError::NoActiveTransaction)
    });
    assert!(rejected.is_err());
    assert_eq!(doc.round_trip_report(), before_report);
}
