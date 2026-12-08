use std::f64::consts::PI;
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use brep_kernel::brep::{Axis, EdgePredicate, SurfaceGeom};
use brep_kernel::config::{
    BrepConfig, create_exclusive_run_dir, discover_broadsword_root, open_safe_under_root,
};
use brep_kernel::error::CadError;
use brep_kernel::fillet::fillet_edge;
use brep_kernel::fixtures::{
    compare_against_reference_interval, read_fixture_utf8, verify_fixture_inventory,
};
use brep_kernel::math::dist3;
use brep_kernel::step::{export_step_solid, import_step_solid};

struct ScratchDirGuard(PathBuf);
impl Drop for ScratchDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn filleted_step_round_trip_preserves_geometry() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config = BrepConfig::load_from_crate_dir(&crate_dir).expect("load brep-kernel config");
    let discovered = discover_broadsword_root(&crate_dir, config.max_root_search_levels)
        .expect("discover broadsword root");
    let fixture_dir = config
        .resolve_fixture_dir(&crate_dir)
        .expect("resolve fixture_dir");
    let _inv = verify_fixture_inventory(&fixture_dir, &config).expect("verify fixtures");

    let a = config.primary_box_a_mm;
    let b = config.primary_box_b_mm;
    let l = config.primary_box_l_mm;
    let r = config.primary_fillet_radius_mm;

    let box_step =
        read_fixture_utf8(&fixture_dir, "box-mm.step", config.max_input_bytes).unwrap();
    let imported = import_step_solid(&box_step, &config).unwrap();
    let target_edge = imported
        .solid
        .select_edge(&EdgePredicate::AxisAlignedThrough {
            axis: Axis::Z,
            coord_a: a,
            coord_b: b,
            tol: config.length_tol_mm,
        })
        .unwrap();
    let filleted = fillet_edge(&imported.solid, target_edge, r, &config).unwrap();

    // Export to fresh unique run directory under scratch/node310-cad/
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let run_id = format!("test_exchange_{}_{}", std::process::id(), unique);
    let mut writer = create_exclusive_run_dir(
        &discovered.scratch_dir,
        &config.artifact_subdir,
        &run_id,
        config.max_output_bytes,
    )
    .expect("create exclusive run dir");
    let _guard = ScratchDirGuard(writer.run_dir().to_path_buf());

    let exported = export_step_solid(&filleted, &config).expect("export filleted solid");
    writer
        .write_exclusive_file("filleted_roundtrip.step", exported.as_bytes())
        .expect("write filleted_roundtrip.step");
    writer
        .publish_manifest_last("schema = 1\n")
        .expect("publish manifest last");

    // Re-read from disk and import with fresh parser context
    let mut f = open_safe_under_root(writer.run_dir(), "filleted_roundtrip.step").unwrap();
    let mut disk_step = String::new();
    f.read_to_string(&mut disk_step).unwrap();
    drop(f);

    let re = import_step_solid(&disk_step, &config).expect("reimport filleted STEP");
    assert!(re
        .schema
        .to_ascii_uppercase()
        .starts_with(&config.approved_schema));
    assert_eq!(re.unit_name, "mm");
    assert!((re.unit_scale_to_mm - 1.0).abs() < 1e-12);
    assert_eq!(re.root_count, 1);
    re.solid.validate(&config).expect("reimported solid valid");

    let counts = re.solid.surface_type_counts();
    assert_eq!(counts.planar, 6);
    assert_eq!(counts.cylindrical, 1);
    assert_eq!(counts.nurbs, 0);

    let cyl_face = re
        .solid
        .faces()
        .iter()
        .find(|face| matches!(face.surface, SurfaceGeom::Cylinder { .. }))
        .expect("cylindrical fillet face present");
    if let SurfaceGeom::Cylinder { radius, .. } = cyl_face.surface {
        assert!((radius - r).abs() <= config.length_tol_mm);
    }

    let witnesses = re
        .solid
        .tangency_witnesses_for_face(re.solid.face_handle(cyl_face.id))
        .unwrap();
    assert_eq!(witnesses.len(), 6);
    let max_normal_diff = witnesses
        .iter()
        .map(|w| w.normal_diff)
        .fold(0.0_f64, f64::max);
    assert!(max_normal_diff <= config.normal_tol);

    let bounds = re.solid.bounds().unwrap();
    assert!(dist3(bounds.min, [0.0, 0.0, 0.0]) <= config.length_tol_mm);
    assert!(dist3(bounds.max, [a, b, l]) <= config.length_tol_mm);

    let mp = re.solid.mass_properties().unwrap();
    let ref_vol = a * b * l - (1.0 - PI / 4.0) * r * r * l;
    let ref_area =
        2.0 * (a * b + a * l + b * l) + (PI / 2.0 - 2.0) * r * l - 2.0 * (1.0 - PI / 4.0) * r * r;
    compare_against_reference_interval(
        "fillet-roundtrip",
        "volume_mm3",
        mp.volume_mm3,
        ref_vol,
        0.0,
        config.volume_abs_tol_mm3,
        config.volume_rel_tol,
    )
    .unwrap();
    compare_against_reference_interval(
        "fillet-roundtrip",
        "surface_area_mm2",
        mp.surface_area_mm2,
        ref_area,
        0.0,
        config.area_abs_tol_mm2,
        config.area_rel_tol,
    )
    .unwrap();

    // Round-trip curved-solid.step with NURBS face preserved
    let curved_step =
        read_fixture_utf8(&fixture_dir, "curved-solid.step", config.max_input_bytes).unwrap();
    let curved_orig = import_step_solid(&curved_step, &config).unwrap();
    let curved_exported = export_step_solid(&curved_orig.solid, &config).unwrap();
    assert!(curved_exported.contains("RATIONAL_B_SPLINE_SURFACE"));
    let curved_re = import_step_solid(&curved_exported, &config).unwrap();
    assert_eq!(curved_re.solid.surface_type_counts().nurbs, 1);
    let c_mp = curved_re.solid.mass_properties().unwrap();
    compare_against_reference_interval(
        "curved-roundtrip",
        "volume_mm3",
        c_mp.volume_mm3,
        500.0 * PI,
        1e-9,
        config.volume_abs_tol_mm3,
        config.volume_rel_tol,
    )
    .unwrap();

    // Negative rejections on mutated round-trip text
    assert!(matches!(
        import_step_solid(&disk_step.replace("CLOSED_SHELL", "OPEN_SHELL"), &config),
        Err(CadError::TopologyError { .. })
    ));
    assert!(matches!(
        import_step_solid(&disk_step.replace("AUTOMOTIVE_DESIGN", "BAD_SCHEMA"), &config),
        Err(CadError::UnsupportedFormat { .. })
    ));

    println!(
        "exchange: vol_mm3={:.9} area_mm2={:.9} max_normal_diff={:.6e} curved_vol_mm3={:.9}",
        mp.volume_mm3, mp.surface_area_mm2, max_normal_diff, c_mp.volume_mm3
    );
}
