//! Verify the complete exchange through the native reader, editor and writer.
use std::f64::consts::PI;
use std::path::Path;

use brep_kernel::config::BrepConfig;
use brep_kernel::occt_native::{OcctShape, OcctShapeCounts, StepWriteSchema, StepWriteUnit};

fn check_solid(shape: &OcctShape, rounded: bool, cfg: &BrepConfig) {
    assert!(shape.is_valid().unwrap());
    let counts = shape.counts().unwrap();
    let mp = shape.mass_properties().unwrap();
    println!("rounded={rounded} {counts:?} {mp:?}");
    let (faces, edges, vertices) = if rounded { (7, 15, 10) } else { (6, 12, 8) };
    assert_eq!(
        counts,
        OcctShapeCounts {
            solids: 1,
            shells: 1,
            faces,
            edges,
            vertices,
            is_closed_solid: true,
        }
    );

    // Each end loses a square minus a quarter disk. Along the height, two
    // strips are replaced by a quarter-cylinder.
    let r = if rounded { 2.0 } else { 0.0 };
    let cap_loss = (1.0 - PI / 4.0) * r * r;
    let volume = 24_000.0 - cap_loss * 40.0;
    let area = 5_200.0 - 2.0 * cap_loss - (2.0 - PI / 2.0) * r * 40.0;
    assert!((mp.volume_mm3 - volume).abs() <= cfg.volume_abs_tol_mm3);
    assert!((mp.surface_area_mm2 - area).abs() <= cfg.area_abs_tol_mm2);
    for (i, extent) in [20.0, 30.0, 40.0].into_iter().enumerate() {
        assert!(mp.bbox_min[i].abs() <= cfg.length_tol_mm);
        assert!((mp.bbox_max[i] - extent).abs() <= cfg.length_tol_mm);
    }

    // All four vertical edges give the same counts, area and volume. Locate
    // both ends of the rounding independently using the trim vertices.
    if rounded {
        let mesh = shape.tessellate(0.01, 0.2, false, 1e-7).unwrap();
        for z in [0.0, 40.0] {
            let has = |x: f64, y: f64| {
                mesh.vertices
                    .iter()
                    .any(|p| (p.x - x).hypot(p.y - y).hypot(p.z - z) <= cfg.length_tol_mm)
            };
            assert!(!has(20.0, 30.0), "selected corner still present at z={z}");
            for (x, y) in [
                (18.0, 30.0),
                (20.0, 28.0),
                (0.0, 30.0),
                (20.0, 0.0),
                (0.0, 0.0),
            ] {
                assert!(has(x, y), "missing vertex ({x}, {y}, {z})");
            }
        }
    }
}

#[test]
fn fillet_selected_edge_on_import_and_reopen_ap214_in_mm() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cfg = BrepConfig::load_from_crate_dir(dir).unwrap();
    let fixtures = cfg.resolve_fixture_dir(dir).unwrap();
    for (file, unit) in [("box-mm.step", "millimetre"), ("box-m.step", "metre")] {
        let bytes = std::fs::read(fixtures.join(file)).unwrap();
        let input = OcctShape::from_step_bytes(&bytes, true).unwrap();
        println!("{file} unit={} roots={}", input.file_unit, input.root_count);
        assert_eq!(input.file_unit, unit);
        assert_eq!(input.root_count, 1);
        let shape = input.shape;
        check_solid(&shape, false, &cfg);

        let midpoint = [20.0, 30.0, 20.0];
        let fillet =
            |point, radius| shape.fillet_edge_by_midpoint(point, cfg.length_tol_mm, radius);
        assert!(fillet([10.0, 15.0, 20.0], 2.0).is_err());
        assert!(fillet(midpoint, 25.0).is_err());
        check_solid(&shape, false, &cfg);
        let edited = fillet(midpoint, 2.0).unwrap();
        check_solid(&edited, true, &cfg);

        let output = edited
            .to_step_bytes(StepWriteSchema::Ap214Is, StepWriteUnit::Mm)
            .unwrap();
        let text = std::str::from_utf8(&output).unwrap();
        assert!(text.contains("AUTOMOTIVE_DESIGN"));
        assert!(text.contains("SI_UNIT(.MILLI.,.METRE.)"));
        let reopened = OcctShape::from_step_bytes(&output, true).unwrap();
        println!(
            "AP214 bytes={} unit={} roots={}",
            output.len(),
            reopened.file_unit,
            reopened.root_count
        );
        assert_eq!(reopened.file_unit, "millimetre");
        assert_eq!(reopened.root_count, 1);
        check_solid(&reopened.shape, true, &cfg);
    }
}
