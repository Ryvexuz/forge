use std::f64::consts::{FRAC_1_SQRT_2, PI};
use std::path::PathBuf;

use brep_kernel::config::BrepConfig;
use brep_kernel::error::CadError;
use brep_kernel::fixtures::{
    compare_against_reference_interval, read_fixture_utf8, verify_fixture_inventory,
};
use brep_kernel::math::{dist3, dot3, norm3};
use brep_kernel::nurbs::NurbsSurface;
use brep_kernel::step::{
    export_step_nurbs_surface, import_step_nurbs_surface, import_step_solid,
};

/// Independent analytic evaluation of the canonical rational quadratic Bezier
/// quarter-cylinder patch `u in [0, 1], v in [0, 1]` with `R=10, H=20`:
///   W(u)   = (1-u)^2 + 2*w1*u*(1-u) + u^2, w1 = 1/sqrt(2)
///   A_x(u) = R * ((1-u)^2 + 2*w1*u*(1-u))
///   A_y(u) = R * (2*w1*u*(1-u) + u^2)
///   S(u,v) = (A_x(u)/W(u), A_y(u)/W(u), H*v) = (R cos(theta(u)), R sin(theta(u)), H*v)
fn analytic_quarter_cylinder(u: f64, v: f64, r: f64, h: f64) -> ([f64; 3], [f64; 3], [f64; 3], [f64; 3]) {
    let w1 = FRAC_1_SQRT_2;
    let om = 1.0 - u;
    let b0 = om * om;
    let b1 = 2.0 * u * om;
    let b2 = u * u;

    let db0 = -2.0 * om;
    let db1 = 2.0 * (1.0 - 2.0 * u);
    let db2 = 2.0 * u;

    let w = b0 + w1 * b1 + b2;
    let dw = db0 + w1 * db1 + db2;

    let ax = r * (b0 + w1 * b1);
    let ay = r * (w1 * b1 + b2);
    let dax = r * (db0 + w1 * db1);
    let day = r * (w1 * db1 + db2);

    let x = ax / w;
    let y = ay / w;
    let z = h * v;

    let theta = y.atan2(x);
    let (sin_t, cos_t) = theta.sin_cos();
    let point = [r * cos_t, r * sin_t, z];

    let dx_du = (dax * w - ax * dw) / (w * w);
    let dy_du = (day * w - ay * dw) / (w * w);
    let du = [dx_du, dy_du, 0.0];
    let dv = [0.0, 0.0, h];
    let normal = [cos_t, sin_t, 0.0];
    (point, du, dv, normal)
}

#[test]
fn rational_surface_matches_independent_samples() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config = BrepConfig::load_from_crate_dir(&crate_dir).expect("load brep-kernel config");
    let fixture_dir = config
        .resolve_fixture_dir(&crate_dir)
        .expect("resolve fixture_dir");
    let _inv = verify_fixture_inventory(&fixture_dir, &config).expect("verify fixtures");

    let r = 10.0;
    let h = 20.0;

    // 1. Import quarter-cylinder.step as open rational NURBS surface (never as a Solid)
    let qc_step =
        read_fixture_utf8(&fixture_dir, "quarter-cylinder.step", config.max_input_bytes).unwrap();
    assert!(
        import_step_solid(&qc_step, &config).is_err(),
        "open NURBS surface fixture must NOT be imported as a Solid"
    );
    let qc_rep = import_step_nurbs_surface(&qc_step, &config)
        .expect("import quarter-cylinder.step surface");
    assert_eq!(qc_rep.unit_name, "mm");
    assert_eq!(qc_rep.surface.degree_u, 2);
    assert_eq!(qc_rep.surface.degree_v, 1);
    assert_eq!(qc_rep.surface.knots_u, vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0]);
    assert_eq!(qc_rep.surface.knots_v, vec![0.0, 0.0, 1.0, 1.0]);

    // 2. Construct canonical & repeated-knot subdivided quarter-cylinder patches
    let canonical = NurbsSurface::quarter_cylinder_patch(r, h, &config).unwrap();
    let subdivided = NurbsSurface::subdivided_quarter_cylinder_patch(r, h, &config).unwrap();
    assert_eq!(
        subdivided.knots_u,
        vec![0.0, 0.0, 0.0, 0.5, 0.5, 1.0, 1.0, 1.0]
    );

    // 3. Round-trip imported surface & subdivided surface through STEP without tessellation
    let exported_qc = export_step_nurbs_surface(&qc_rep.surface, &config).unwrap();
    assert!(exported_qc.contains("RATIONAL_B_SPLINE_SURFACE"));
    assert!(exported_qc.contains("B_SPLINE_SURFACE_WITH_KNOTS"));
    assert!(!exported_qc.contains("MANIFOLD_SOLID_BREP"));
    assert!(!exported_qc.contains("CLOSED_SHELL"));
    assert!(!exported_qc.contains("PLANE("));
    assert!(
        matches!(
            import_step_solid(&exported_qc, &config),
            Err(CadError::TopologyError { .. })
        ),
        "exported open NURBS surface must not import as Solid"
    );
    let roundtrip_qc = import_step_nurbs_surface(&exported_qc, &config).unwrap();

    let exported_sub = export_step_nurbs_surface(&subdivided, &config).unwrap();
    assert!(exported_sub.contains("RATIONAL_B_SPLINE_SURFACE"));
    let roundtrip_sub = import_step_nurbs_surface(&exported_sub, &config).unwrap();
    assert_eq!(roundtrip_sub.surface.knots_u, subdivided.knots_u);

    // 4. Sample interior, boundary, and repeated-knot parameters against analytic truth
    let u_samples = [0.0, 0.15, 0.25, 0.5, 0.75, 0.85, 1.0];
    let v_samples = [0.0, 0.2, 0.5, 0.8, 1.0];
    let mut max_pos_err = 0.0_f64;
    let mut max_du_err = 0.0_f64;
    let mut max_dv_err = 0.0_f64;
    let mut max_norm_err = 0.0_f64;

    for &u in &u_samples {
        for &v in &v_samples {
            let (ref_pt, ref_du, ref_dv, ref_n) = analytic_quarter_cylinder(u, v, r, h);
            for (label, surf) in [
                ("imported", &qc_rep.surface),
                ("canonical", &canonical),
                ("subdivided", &subdivided),
                ("roundtrip_qc", &roundtrip_qc.surface),
                ("roundtrip_sub", &roundtrip_sub.surface),
            ] {
                let pt = surf.evaluate(u, v).unwrap();
                let samp = surf.derivatives(u, v).unwrap();
                let pos_err = dist3(pt, ref_pt);
                let samp_pos_err = dist3(samp.point, ref_pt);
                let du_err = dist3(samp.du, ref_du);
                let dv_err = dist3(samp.dv, ref_dv);
                let n_err = dist3(samp.normal, ref_n);

                max_pos_err = max_pos_err.max(pos_err).max(samp_pos_err);
                max_du_err = max_du_err.max(du_err);
                max_dv_err = max_dv_err.max(dv_err);
                max_norm_err = max_norm_err.max(n_err);

                assert!(
                    pos_err <= config.length_tol_mm,
                    "{label} ({u},{v}) pos_err={pos_err}"
                );
                assert!(
                    samp_pos_err <= config.length_tol_mm,
                    "{label} ({u},{v}) samp_pos_err={samp_pos_err}"
                );
                assert!(
                    du_err <= 1e-9,
                    "{label} ({u},{v}) du_err={du_err}"
                );
                assert!(
                    dv_err <= 1e-9,
                    "{label} ({u},{v}) dv_err={dv_err}"
                );
                assert!(
                    n_err <= config.normal_tol,
                    "{label} ({u},{v}) n_err={n_err}"
                );
                assert!((norm3(samp.normal) - 1.0).abs() <= 1e-12);
                assert!(dot3(samp.du, samp.normal).abs() <= 1e-10);
                assert!(dot3(samp.dv, samp.normal).abs() <= 1e-10);
                // Radius check on cylinder
                let rad = (pt[0] * pt[0] + pt[1] * pt[1]).sqrt();
                assert!((rad - r).abs() <= config.length_tol_mm);
            }
        }
    }

    // 5. Verify curved-solid.step closed solid with rational NURBS face
    let curved_step =
        read_fixture_utf8(&fixture_dir, "curved-solid.step", config.max_input_bytes).unwrap();
    let curved_rep = import_step_solid(&curved_step, &config).unwrap();
    let counts = curved_rep.solid.surface_type_counts();
    assert_eq!(counts.nurbs, 1);
    assert_eq!(counts.planar, 4);
    let nurbs_face = curved_rep
        .solid
        .faces()
        .iter()
        .find(|f| matches!(f.surface, brep_kernel::brep::SurfaceGeom::Nurbs(_)))
        .unwrap();
    let fh = curved_rep.solid.face_handle(nurbs_face.id);
    let mid_pt = [r * FRAC_1_SQRT_2, r * FRAC_1_SQRT_2, 0.5 * h];
    let n_mid = curved_rep.solid.face_normal_at(fh, mid_pt).unwrap();
    let n_diff = dist3(n_mid, [FRAC_1_SQRT_2, FRAC_1_SQRT_2, 0.0]);
    assert!(n_diff <= config.normal_tol, "curved-solid normal diff={n_diff}");

    let c_mp = curved_rep.solid.mass_properties().unwrap();
    compare_against_reference_interval(
        "curved-solid",
        "volume_mm3",
        c_mp.volume_mm3,
        500.0 * PI,
        1e-9,
        config.volume_abs_tol_mm3,
        config.volume_rel_tol,
    )
    .unwrap();

    println!(
        "surface: max_pos_err={max_pos_err:.3e} max_du_err={max_du_err:.3e} max_dv_err={max_dv_err:.3e} max_norm_err={max_norm_err:.3e} curved_solid_vol={:.9}",
        c_mp.volume_mm3
    );
}
