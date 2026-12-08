use std::collections::BTreeSet;
use std::f64::consts::PI;
use std::path::PathBuf;

use brep_kernel::brep::{
    Axis, EdgePredicate, FaceId, FacePredicate, SketchPlaneFrame, Solid, SolidId, SurfaceGeom,
    TopoRole,
};
use brep_kernel::config::BrepConfig;
use brep_kernel::error::CadError;
use brep_kernel::fillet::{chamfer_edge, fillet_edge};
use brep_kernel::math::dist3;
use brep_kernel::nurbs::{NurbsCurve, NurbsSurface};
use brep_kernel::step::{export_step_solid, import_step_solid};

fn load_cfg() -> BrepConfig {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    BrepConfig::load_from_crate_dir(&crate_dir).expect("load brep-kernel config")
}

fn indep_find_span(n: usize, p: usize, u: f64, knots: &[f64]) -> usize {
    if u >= knots[n + 1] {
        let mut s = n;
        while s > p && (knots[s] - knots[s + 1]).abs() == 0.0 {
            s -= 1;
        }
        return s;
    }
    if u <= knots[p] {
        let mut s = p;
        while s < n && (knots[s] - knots[s + 1]).abs() == 0.0 {
            s += 1;
        }
        return s;
    }
    for i in p..=n {
        if u >= knots[i] && u < knots[i + 1] {
            return i;
        }
    }
    n
}

fn indep_basis(span: usize, u: f64, p: usize, knots: &[f64]) -> Vec<f64> {
    let mut b = vec![0.0; p + 1];
    b[0] = 1.0;
    for k in 1..=p {
        let mut next = vec![0.0; p + 1];
        for r in 0..=k {
            let idx = span - k + r;
            if r > 0 {
                let d1 = knots[idx + k] - knots[idx];
                if d1 > 0.0 {
                    next[r] += b[r - 1] * (u - knots[idx]) / d1;
                }
            }
            if r < k {
                let d2 = knots[idx + k + 1] - knots[idx + 1];
                if d2 > 0.0 {
                    next[r] += b[r] * (knots[idx + k + 1] - u) / d2;
                }
            }
        }
        b = next;
    }
    b
}

fn indep_eval_surface(surf: &NurbsSurface, u: f64, v: f64) -> [f64; 3] {
    let nu = surf.poles.len() - 1;
    let nv = surf.poles[0].len() - 1;
    let su = indep_find_span(nu, surf.degree_u, u, &surf.knots_u);
    let sv = indep_find_span(nv, surf.degree_v, v, &surf.knots_v);
    let bu = indep_basis(su, u, surf.degree_u, &surf.knots_u);
    let bv = indep_basis(sv, v, surf.degree_v, &surf.knots_v);
    let mut num = [0.0; 3];
    let mut den = 0.0;
    for (iu, &bu_val) in bu.iter().enumerate().take(surf.degree_u + 1) {
        for (iv, &bv_val) in bv.iter().enumerate().take(surf.degree_v + 1) {
            let i = su - surf.degree_u + iu;
            let j = sv - surf.degree_v + iv;
            let w = bu_val * bv_val * surf.weights[i][j];
            num[0] += w * surf.poles[i][j][0];
            num[1] += w * surf.poles[i][j][1];
            num[2] += w * surf.poles[i][j][2];
            den += w;
        }
    }
    [num[0] / den, num[1] / den, num[2] / den]
}

#[test]
fn non_uniform_repeated_knot_nurbs_matches_independent_and_fd() {
    let cfg = load_cfg();
    let knots_u = vec![0.0, 0.0, 0.0, 0.0, 0.25, 0.25, 0.7, 1.5, 1.5, 1.5, 1.5];
    let knots_v = vec![-2.0, -2.0, -2.0, 0.0, 0.0, 3.0, 3.0, 3.0];
    let mut poles = vec![vec![[0.0; 3]; 5]; 7];
    let mut weights = vec![vec![1.0; 5]; 7];
    for i in 0..7 {
        for j in 0..5 {
            let x = (i as f64) * 3.0;
            let y = (j as f64) * 2.5;
            let z = 1.5 * ((i as f64) * 0.4).sin() + 0.8 * ((j as f64) * 0.7).cos();
            poles[i][j] = [x, y, z];
            weights[i][j] = 0.5 + 0.3 * (((i * 3 + j) % 5) as f64);
        }
    }
    let surf = NurbsSurface::new(3, 2, knots_u, knots_v, poles, weights, &cfg).unwrap();
    let ((umin, umax), (vmin, vmax)) = surf.domain();
    let h = 1e-6;

    for &u in &[umin, 0.1, 0.25, 0.4, 0.7, 1.1, umax] {
        for &v in &[vmin, -1.0, 0.0, 1.5, vmax] {
            let p_ref = indep_eval_surface(&surf, u, v);
            let p_got = surf.evaluate(u, v).unwrap();
            let s_got = surf.derivatives(u, v).unwrap();
            assert!(dist3(p_ref, p_got) < 1e-13);
            assert!(dist3(p_ref, s_got.point) < 1e-13);

            let du_fd = if (u - umin).abs() < 1e-12
                || (u - 0.25).abs() < 1e-12
                || (u - 0.7).abs() < 1e-12
            {
                let p0 = indep_eval_surface(&surf, u, v);
                let p1 = indep_eval_surface(&surf, u + h, v);
                let p2 = indep_eval_surface(&surf, u + 2.0 * h, v);
                [
                    (-3.0 * p0[0] + 4.0 * p1[0] - p2[0]) / (2.0 * h),
                    (-3.0 * p0[1] + 4.0 * p1[1] - p2[1]) / (2.0 * h),
                    (-3.0 * p0[2] + 4.0 * p1[2] - p2[2]) / (2.0 * h),
                ]
            } else if (u - umax).abs() < 1e-12 {
                let p0 = indep_eval_surface(&surf, u, v);
                let p1 = indep_eval_surface(&surf, u - h, v);
                let p2 = indep_eval_surface(&surf, u - 2.0 * h, v);
                [
                    (3.0 * p0[0] - 4.0 * p1[0] + p2[0]) / (2.0 * h),
                    (3.0 * p0[1] - 4.0 * p1[1] + p2[1]) / (2.0 * h),
                    (3.0 * p0[2] - 4.0 * p1[2] + p2[2]) / (2.0 * h),
                ]
            } else {
                let pm = indep_eval_surface(&surf, u - h, v);
                let pp = indep_eval_surface(&surf, u + h, v);
                [
                    (pp[0] - pm[0]) / (2.0 * h),
                    (pp[1] - pm[1]) / (2.0 * h),
                    (pp[2] - pm[2]) / (2.0 * h),
                ]
            };

            let dv_fd = if (v - vmin).abs() < 1e-12 || v.abs() < 1e-12 {
                let p0 = indep_eval_surface(&surf, u, v);
                let p1 = indep_eval_surface(&surf, u, v + h);
                let p2 = indep_eval_surface(&surf, u, v + 2.0 * h);
                [
                    (-3.0 * p0[0] + 4.0 * p1[0] - p2[0]) / (2.0 * h),
                    (-3.0 * p0[1] + 4.0 * p1[1] - p2[1]) / (2.0 * h),
                    (-3.0 * p0[2] + 4.0 * p1[2] - p2[2]) / (2.0 * h),
                ]
            } else if (v - vmax).abs() < 1e-12 {
                let p0 = indep_eval_surface(&surf, u, v);
                let p1 = indep_eval_surface(&surf, u, v - h);
                let p2 = indep_eval_surface(&surf, u, v - 2.0 * h);
                [
                    (3.0 * p0[0] - 4.0 * p1[0] + p2[0]) / (2.0 * h),
                    (3.0 * p0[1] - 4.0 * p1[1] + p2[1]) / (2.0 * h),
                    (3.0 * p0[2] - 4.0 * p1[2] + p2[2]) / (2.0 * h),
                ]
            } else {
                let pm = indep_eval_surface(&surf, u, v - h);
                let pp = indep_eval_surface(&surf, u, v + h);
                [
                    (pp[0] - pm[0]) / (2.0 * h),
                    (pp[1] - pm[1]) / (2.0 * h),
                    (pp[2] - pm[2]) / (2.0 * h),
                ]
            };

            assert!(dist3(s_got.du, du_fd) < 1e-6);
            assert!(dist3(s_got.dv, dv_fd) < 1e-6);
        }
    }
}

#[test]
fn non_90_deg_dihedral_fillet_chamfer_and_step_roundtrip() {
    let cfg = load_cfg();
    let r_hex = 20.0;
    let l_hex = 15.0;
    let hex_pts: Vec<[f64; 2]> = (0..6)
        .map(|k| {
            let ang = (k as f64) * PI / 3.0;
            [r_hex * ang.cos(), r_hex * ang.sin()]
        })
        .collect();
    let hex =
        Solid::extrude_profile_on_plane(SketchPlaneFrame::xy(), &hex_pts, l_hex, 1, 1, &cfg)
            .unwrap();
    let hex_base_vol = 1.5 * 3.0_f64.sqrt() * r_hex * r_hex * l_hex;

    let eh120 = hex
        .select_edge(&EdgePredicate::AxisAlignedThrough {
            axis: Axis::Z,
            coord_a: r_hex,
            coord_b: 0.0,
            tol: 1e-6,
        })
        .unwrap();
    let r_fil = 2.0;
    let hex_fil = fillet_edge(&hex, eh120, r_fil, &cfg).unwrap();
    let alpha120 = 2.0 * PI / 3.0;
    let cut_fil_120 =
        (1.0 / (alpha120 / 2.0).tan() - (PI - alpha120) / 2.0) * r_fil * r_fil * l_hex;
    let mp120 = hex_fil.mass_properties().unwrap();
    assert!((mp120.volume_mm3 - (hex_base_vol - cut_fil_120)).abs() < 1e-8);

    let fh120 = hex_fil
        .select_face(&FacePredicate::SemanticTagMatch {
            feature_id: 0,
            role: TopoRole::FilletCyl(0),
            local_id: 0,
        })
        .unwrap();
    for w in hex_fil.tangency_witnesses_for_face(fh120).unwrap() {
        assert!(w.normal_diff <= cfg.normal_tol);
    }

    let eh120_opp = hex_fil
        .select_edge(&EdgePredicate::AxisAlignedThrough {
            axis: Axis::Z,
            coord_a: -r_hex,
            coord_b: 0.0,
            tol: 1e-6,
        })
        .unwrap();
    let c_dist = 1.5;
    let hex_cham = chamfer_edge(&hex_fil, eh120_opp, c_dist, &cfg).unwrap();
    let cut_cham_120 = 0.5 * c_dist * c_dist * alpha120.sin() * l_hex;
    let cmp120 = hex_cham.mass_properties().unwrap();
    assert!((cmp120.volume_mm3 - (hex_base_vol - cut_fil_120 - cut_cham_120)).abs() < 1e-8);

    let step_s = export_step_solid(&hex_cham, &cfg).unwrap();
    let re = import_step_solid(&step_s, &cfg).unwrap();
    assert!((re.solid.mass_properties().unwrap().volume_mm3 - cmp120.volume_mm3).abs() < 1e-8);
}

#[test]
fn step_hostile_sense_units_deep_chain_and_topology_rejections() {
    let cfg = load_cfg();
    let box_s = Solid::box_mm(20.0, 30.0, 40.0, &cfg).unwrap();
    let base_step = export_step_solid(&box_s, &cfg).unwrap();

    // 1. ADVANCED_FACE same_sense = .F.
    let mut flipped_faces = box_s.faces().to_vec();
    for f in &mut flipped_faces {
        if let SurfaceGeom::Plane {
            origin,
            normal,
            ref_dir,
        } = f.surface
        {
            f.surface = SurfaceGeom::Plane {
                origin,
                normal: [-normal[0], -normal[1], -normal[2]],
                ref_dir,
            };
            f.same_sense = false;
        }
    }
    let flipped_solid = Solid::from_parts(
        SolidId(99),
        1,
        box_s.vertices().to_vec(),
        box_s.edges().to_vec(),
        flipped_faces,
        &cfg,
    )
    .unwrap();
    let flipped_step = export_step_solid(&flipped_solid, &cfg).unwrap();
    assert!(flipped_step.contains(",.F.)"));
    let re_flipped = import_step_solid(&flipped_step, &cfg).unwrap();
    assert!((re_flipped.solid.mass_properties().unwrap().volume_mm3 - 24000.0).abs() < 1e-9);

    // 2. EDGE_CURVE same_sense = .F. on CIRCLE
    let box_fil = fillet_edge(
        &box_s,
        box_s
            .select_edge(&EdgePredicate::AxisAlignedThrough {
                axis: Axis::Z,
                coord_a: 20.0,
                coord_b: 30.0,
                tol: 1e-6,
            })
            .unwrap(),
        2.0,
        &cfg,
    )
    .unwrap();
    let fil_step = export_step_solid(&box_fil, &cfg).unwrap();
    let mut circ_axis_ids = BTreeSet::new();
    for line in fil_step.lines() {
        if line.contains("=CIRCLE(") {
            let after = line.split('#').nth(2).unwrap().split(',').next().unwrap();
            let ax_id: u64 = after.parse().unwrap();
            for l2 in fil_step.lines() {
                if l2.starts_with(&format!("#{ax_id}=AXIS2_PLACEMENT_3D(")) {
                    let dir_id_str = l2.split('#').nth(3).unwrap().split(',').next().unwrap();
                    circ_axis_ids.insert(dir_id_str.to_string());
                }
            }
        }
    }
    let mut ec_circ_flipped = String::new();
    for line in fil_step.lines() {
        let mut out_line = line.to_string();
        let id_str = line
            .strip_prefix('#')
            .and_then(|s| s.split('=').next())
            .unwrap_or("");
        if circ_axis_ids.contains(id_str) && line.contains("DIRECTION(") {
            out_line = out_line
                .replace("(0.,0.,1.)", "(0.,0.,-1.)")
                .replace("(0,0,1)", "(0,0,-1)");
        } else if line.contains("=EDGE_CURVE(") {
            for l2 in fil_step.lines() {
                if l2.contains("=CIRCLE(") {
                    let cid = l2.strip_prefix('#').and_then(|s| s.split('=').next()).unwrap();
                    if line.contains(&format!("#{cid},.T.);")) {
                        out_line = line.replace(",.T.);", ",.F.);");
                    }
                }
            }
        }
        ec_circ_flipped.push_str(&out_line);
        ec_circ_flipped.push('\n');
    }
    let re_cf = import_step_solid(&ec_circ_flipped, &cfg).unwrap();
    let exp_fil_vol = 24000.0 - (1.0 - PI / 4.0) * 4.0 * 40.0;
    assert!((re_cf.solid.mass_properties().unwrap().volume_mm3 - exp_fil_vol).abs() < 1e-8);

    // 3. PLANE_ANGLE_UNIT vs LENGTH_UNIT SI_UNIT & CONVERSION_BASED_UNIT('INCH')
    let bad_len_rad = base_step.replace(
        "( LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT(.MILLI.,.METRE.) )",
        "( LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT($,.RADIAN.) )",
    );
    assert!(import_step_solid(&bad_len_rad, &cfg).is_err());

    let inch_step = base_step.replace(
        "( LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT(.MILLI.,.METRE.) )",
        "CONVERSION_BASED_UNIT('INCH',#9999)",
    );
    assert!(matches!(
        import_step_solid(&inch_step, &cfg),
        Err(CadError::UnsupportedFormat { .. })
    ));

    // 4. Deep nested #ref chain (2000 entities)
    let mut chain = String::new();
    for k in 10000_u64..12000_u64 {
        chain.push_str(&format!("#{k}=SHAPE_REPRESENTATION('',(#{}));\n", k + 1));
    }
    chain.push_str("#12000=CARTESIAN_POINT('',(0.,0.,0.));\n");
    let deep_step = base_step.replace(
        "ENDSEC;\nEND-ISO-10303-21;",
        &format!("{chain}ENDSEC;\nEND-ISO-10303-21;"),
    );
    assert!(import_step_solid(&deep_step, &cfg).is_ok());

    // 5. Non-manifold / same-orientation edge solid rejection
    let mut three_use_faces = box_s.faces().to_vec();
    let mut extra_f = three_use_faces[0].clone();
    extra_f.id = FaceId(99);
    three_use_faces.push(extra_f);
    assert!(matches!(
        Solid::from_parts(
            SolidId(101),
            1,
            box_s.vertices().to_vec(),
            box_s.edges().to_vec(),
            three_use_faces,
            &cfg,
        ),
        Err(CadError::TopologyError { .. })
    ));

    // 6. Concave edge chamfer rejection + immutability
    let l_solid = Solid::extrude_profile_on_plane(
        SketchPlaneFrame::xy(),
        &[
            [0.0, 0.0],
            [20.0, 0.0],
            [20.0, 10.0],
            [10.0, 10.0],
            [10.0, 20.0],
            [0.0, 20.0],
        ],
        10.0,
        1,
        1,
        &cfg,
    )
    .unwrap();
    let l_snap = l_solid.clone();
    let concave_h = l_solid
        .select_edge(&EdgePredicate::AxisAlignedThrough {
            axis: Axis::Z,
            coord_a: 10.0,
            coord_b: 10.0,
            tol: 1e-6,
        })
        .unwrap();
    assert!(matches!(
        chamfer_edge(&l_solid, concave_h, 1.0, &cfg),
        Err(CadError::FilletError { .. })
    ));
    assert_eq!(l_solid, l_snap);
}

#[test]
fn regression_attach_extrude_boss_on_filleted_planar_face() {
    let cfg = load_cfg();
    let box_s = Solid::box_mm(20.0, 30.0, 40.0, &cfg).unwrap();
    let eh = box_s
        .select_edge(&EdgePredicate::AxisAlignedThrough {
            axis: Axis::Z,
            coord_a: 20.0,
            coord_b: 30.0,
            tol: 1e-6,
        })
        .unwrap();
    let filleted = fillet_edge(&box_s, eh, 2.0, &cfg).unwrap();
    let top_fh = filleted
        .select_face(&FacePredicate::PlanarAtZ { z: 40.0, tol: 1e-6 })
        .unwrap();

    // Boss [2,2]..[10,10] is strictly inside the [0,20]x[0,30] top face away from the (20,30) r=2 fillet.
    let bossed = Solid::attach_extrude_boss(
        &filleted,
        top_fh,
        &[[2.0, 2.0], [10.0, 2.0], [10.0, 10.0], [2.0, 10.0]],
        5.0,
        1,
        &cfg,
    )
    .expect("attach_extrude_boss on a planar face with a fillet arc edge must succeed");

    let exp_vol = 20.0 * 30.0 * 40.0 - (1.0 - PI / 4.0) * 4.0 * 40.0 + 8.0 * 8.0 * 5.0;
    assert!((bossed.mass_properties().unwrap().volume_mm3 - exp_vol).abs() < 1e-8);
}

#[test]
fn regression_unclamped_nurbs_repeated_boundary_knot_evaluation() {
    let cfg = load_cfg();
    let c_start = NurbsCurve::new(
        2,
        vec![-1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
        vec![
            [0.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [2.0, 0.0, 0.0],
            [3.0, 1.0, 0.0],
        ],
        vec![1.0, 1.0, 1.0, 1.0],
        &cfg,
    )
    .unwrap();
    let p_min = c_start
        .evaluate(c_start.domain().0)
        .expect("evaluate at t_min must not produce NaN/zero-span");
    assert!(p_min.iter().all(|v| v.is_finite()));
    let d_min = c_start
        .derivatives(c_start.domain().0)
        .expect("derivatives at t_min must succeed");
    assert!(d_min.d1.iter().all(|v| v.is_finite()));

    let c_end = NurbsCurve::new(
        2,
        vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 2.0],
        vec![
            [0.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [2.0, 0.0, 0.0],
            [3.0, 1.0, 0.0],
        ],
        vec![1.0, 1.0, 1.0, 1.0],
        &cfg,
    )
    .unwrap();
    let p_max = c_end
        .evaluate(c_end.domain().1)
        .expect("evaluate at t_max must not produce NaN/zero-span");
    assert!(p_max.iter().all(|v| v.is_finite()));

    // Unclamped NurbsSurface with repeated boundary knots in both u and v
    let s_unclamped = NurbsSurface::new(
        2,
        2,
        vec![-1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
        vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 2.0],
        vec![vec![[0.0, 0.0, 0.0]; 4]; 4]
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                row.into_iter()
                    .enumerate()
                    .map(|(j, _)| [i as f64 * 2.0, j as f64 * 2.0, ((i + j) as f64) * 0.5])
                    .collect()
            })
            .collect(),
        vec![vec![1.0; 4]; 4],
        &cfg,
    )
    .unwrap();
    let ((umin, umax), (vmin, vmax)) = s_unclamped.domain();
    for &(u, v) in &[(umin, vmin), (umin, vmax), (umax, vmin), (umax, vmax)] {
        let pt = s_unclamped.evaluate(u, v).unwrap();
        assert!(pt.iter().all(|x| x.is_finite()));
        let ds = s_unclamped.derivatives(u, v).unwrap();
        assert!(ds.normal.iter().all(|x| x.is_finite()));
    }
}

#[test]
fn line_perpendicular_direction_and_single_face_same_sense_flip_rejected() {
    let cfg = load_cfg();
    let box_s = Solid::box_mm(20.0, 30.0, 40.0, &cfg).unwrap();
    let base_step = export_step_solid(&box_s, &cfg).unwrap();

    // 1. Replace first LINE's VECTOR direction with an orthogonal vector
    let vec_line = base_step
        .lines()
        .find(|l| l.contains("=VECTOR("))
        .expect("VECTOR entity present");
    let bad_dir_id = vec_line
        .split('#')
        .nth(2)
        .unwrap()
        .split(',')
        .next()
        .unwrap()
        .to_string();
    let mut bad_step = String::new();
    for line in base_step.lines() {
        let mut out = line.to_string();
        if line.starts_with(&format!("#{bad_dir_id}=DIRECTION(")) {
            let inner = line
                .split("DIRECTION('',(")
                .nth(1)
                .unwrap()
                .strip_suffix("));")
                .unwrap();
            let parts: Vec<f64> = inner.split(',').map(|s| s.parse::<f64>().unwrap()).collect();
            let perp = if parts[0].abs() < 0.9 {
                [1.0, 0.0, 0.0]
            } else {
                [0.0, 1.0, 0.0]
            };
            let orth = [
                parts[1] * perp[2] - parts[2] * perp[1],
                parts[2] * perp[0] - parts[0] * perp[2],
                parts[0] * perp[1] - parts[1] * perp[0],
            ];
            out = format!(
                "#{bad_dir_id}=DIRECTION('',({},{},{}));",
                orth[0], orth[1], orth[2]
            );
        }
        bad_step.push_str(&out);
        bad_step.push('\n');
    }
    assert!(
        matches!(
            import_step_solid(&bad_step, &cfg),
            Err(CadError::InvalidInput { .. })
        ),
        "perpendicular LINE direction must be rejected"
    );

    // 2. Single-face same_sense flip on Cylinder face (filleted box)
    let eh = box_s
        .select_edge(&EdgePredicate::AxisAlignedThrough {
            axis: Axis::Z,
            coord_a: 20.0,
            coord_b: 30.0,
            tol: 1e-6,
        })
        .unwrap();
    let filleted = fillet_edge(&box_s, eh, 2.0, &cfg).unwrap();
    let mut cyl_flipped_faces = filleted.faces().to_vec();
    let cyl_f = cyl_flipped_faces
        .iter_mut()
        .find(|f| matches!(f.surface, SurfaceGeom::Cylinder { .. }))
        .unwrap();
    cyl_f.same_sense = !cyl_f.same_sense;
    assert!(
        matches!(
            Solid::from_parts(
                SolidId(701),
                1,
                filleted.vertices().to_vec(),
                filleted.edges().to_vec(),
                cyl_flipped_faces,
                &cfg,
            ),
            Err(CadError::TopologyError { .. })
        ),
        "single-face same_sense flip on Cylinder face must be rejected"
    );

    // 3. Single-face same_sense flip on Nurbs face (nurbs sector solid)
    let sector = Solid::make_nurbs_sector_solid(10.0, 20.0, &cfg).unwrap();
    let mut nurbs_flipped_faces = sector.faces().to_vec();
    let nurbs_f = nurbs_flipped_faces
        .iter_mut()
        .find(|f| matches!(f.surface, SurfaceGeom::Nurbs(_)))
        .unwrap();
    nurbs_f.same_sense = !nurbs_f.same_sense;
    assert!(
        matches!(
            Solid::from_parts(
                SolidId(702),
                1,
                sector.vertices().to_vec(),
                sector.edges().to_vec(),
                nurbs_flipped_faces,
                &cfg,
            ),
            Err(CadError::TopologyError { .. })
        ),
        "single-face same_sense flip on Nurbs face must be rejected"
    );
}

#[test]
fn regression_attach_extrude_boss_on_annular_revolve_face() {
    let cfg = load_cfg();
    // Hollow cylindrical tube: r_inner = 5 mm, r_outer = 30 mm, H = 10 mm
    let r_in = 5.0;
    let r_out = 30.0;
    let h_tube = 10.0;
    let tube = Solid::revolve_profile_rz(
        &[
            [r_in, 0.0],
            [r_out, 0.0],
            [r_out, h_tube],
            [r_in, h_tube],
        ],
        [0.0, 0.0],
        [0.0, 1.0],
        360.0,
        1,
        &cfg,
    )
    .expect("build hollow annular tube");

    let cap_end = tube
        .select_face(&FacePredicate::SemanticTagMatch {
            feature_id: 1,
            role: TopoRole::CapEnd,
            local_id: 0,
        })
        .expect("select annular CapEnd");

    // 1. Valid rectangular boss strictly inside annulus (r in [10, 20.4] subset of (5, 30))
    let boss_h = 5.0;
    let with_boss = Solid::attach_extrude_boss(
        &tube,
        cap_end,
        &[[10.0, -4.0], [20.0, -4.0], [20.0, 4.0], [10.0, 4.0]],
        boss_h,
        2,
        &cfg,
    )
    .expect("valid boss on annular CapEnd outside circular inner hole must succeed");

    let exp_vol = PI * (r_out * r_out - r_in * r_in) * h_tube + 10.0 * 8.0 * boss_h;
    assert!((with_boss.mass_properties().unwrap().volume_mm3 - exp_vol).abs() < 1e-8);

    // 2. Boss overlapping or inside circular inner hole r=5 MUST be rejected
    assert!(
        Solid::attach_extrude_boss(
            &tube,
            cap_end,
            &[[-3.0, -3.0], [3.0, -3.0], [3.0, 3.0], [-3.0, 3.0]],
            boss_h,
            3,
            &cfg,
        )
        .is_err(),
        "boss inside circular inner hole must be rejected"
    );
    assert!(
        Solid::attach_extrude_boss(
            &tube,
            cap_end,
            &[[3.0, -4.0], [12.0, -4.0], [12.0, 4.0], [3.0, 4.0]],
            boss_h,
            4,
            &cfg,
        )
        .is_err(),
        "boss crossing circular inner hole boundary must be rejected"
    );
}
