//! Multi-profile CAD -> FEM -> Game live link (GAP2-07, Node 5.2).

use asset_db::sha256_hex;
use live_link::{
    LiveDocument, MaterialSpec, PartGeometry, PartProfile, cantilever_beam_fem,
    studio_bridges::PROFILE_FEM_ELEMENTS,
};

fn rel(a: f64, b: f64) -> f64 {
    (a - b).abs() / b.abs()
}

fn bracket() -> PartProfile {
    PartProfile::LBracket {
        length_m: 0.8,
        height_m: 0.1,
        depth_m: 0.06,
        thickness_m: 0.01,
    }
}

fn tube() -> PartProfile {
    PartProfile::HollowTube {
        length_m: 1.2,
        outer_diameter_m: 0.06,
        wall_m: 0.005,
    }
}

#[test]
fn box_profile_matches_v1_box_record_and_body() {
    let dims = [1.0, 0.05, 0.1];
    let mut v1 = LiveDocument::new();
    v1.publish_cad_part("beam", dims, MaterialSpec::structural_steel(), 8, 12)
        .unwrap();
    let mut v2 = LiveDocument::new();
    let sync = v2
        .sync_part_profile(
            "beam",
            None,
            &PartProfile::from_box_dims(dims),
            MaterialSpec::structural_steel(),
            2.0,
        )
        .unwrap();
    assert_eq!(sync.part.geometry, PartGeometry::RectangularBox);
    let a = v1.db.get_by_uri("live://cad/beam").unwrap();
    let b = v2.db.get_by_uri("live://cad/beam").unwrap();
    assert_eq!(a.payload, b.payload, "v1 box CAD payload must be unchanged");
    assert_eq!(a.metadata, b.metadata);
    let body1 = v1.spawn_game_body("beam").unwrap();
    let body2 = v2.spawn_game_body("beam").unwrap();
    assert_eq!(body1.mass_kg, body2.mass_kg);
    assert_eq!(body1.inertia_diag, body2.inertia_diag);
    assert_eq!(body1.half_extents_m, body2.half_extents_m);
    assert_eq!(body1.center_of_mass, body2.center_of_mass);
    // Profile mass properties are bit-identical to the v1 box arithmetic.
    let mp = PartProfile::from_box_dims(dims).mass_properties(&MaterialSpec::structural_steel());
    assert_eq!(mp.mass_kg, body1.mass_kg);
    assert_eq!(mp.inertia_diag, body1.inertia_diag);
}

#[test]
fn section_properties_match_independent_formulas() {
    // Tube: π (D⁴ - d⁴) / 64.
    let s = tube().section();
    let (d_o, d_i) = (0.06_f64, 0.05_f64);
    let i = std::f64::consts::PI * (d_o.powi(4) - d_i.powi(4)) / 64.0;
    assert!(rel(s.i_z_m4, i) < 1e-12 && rel(s.i_y_m4, i) < 1e-12);
    assert_eq!(s.i_yz_m4, 0.0);

    // L section by subtraction: full H×D rectangle minus the (H-t)×(D-t) void.
    let (h, d, t) = (0.1_f64, 0.06_f64, 0.01_f64);
    let s = bracket().section();
    let (a_full, a_void) = (h * d, (h - t) * (d - t));
    let area = a_full - a_void;
    assert!(rel(s.area_m2, area) < 1e-12);
    // Corner-referenced first moments (y from the bottom, z from the web side).
    let yc = (a_full * h / 2. - a_void * (t + (h - t) / 2.)) / area;
    let zc = (a_full * d / 2. - a_void * (t + (d - t) / 2.)) / area;
    let iz_corner = d * h.powi(3) / 3. - (d - t) * (h.powi(3) - t.powi(3)) / 3.;
    let iy_corner = h * d.powi(3) / 3. - (h - t) * (d.powi(3) - t.powi(3)) / 3.;
    let pyz_corner = h * h * d * d / 4. - (h * h - t * t) * (d * d - t * t) / 4.;
    assert!(rel(s.i_z_m4, iz_corner - area * yc * yc) < 1e-10);
    assert!(rel(s.i_y_m4, iy_corner - area * zc * zc) < 1e-10);
    assert!(rel(s.i_yz_m4, pyz_corner - area * yc * zc) < 1e-10);
    // Both legs run away from the heel, so the legs sit in opposite centroidal quadrants.
    assert!(
        s.i_yz_m4 < 0.0,
        "an angle section has a negative product of area"
    );
    assert!(rel(s.centroid_m[0], yc - h / 2.) < 1e-12);
    assert!(rel(s.centroid_m[1], zc - d / 2.) < 1e-12);
}

#[test]
fn bracket_mass_properties_match_numerical_integration() {
    let steel = MaterialSpec::structural_steel();
    let p = bracket();
    let mp = p.mass_properties(&steel);
    let (len, h, d, t) = (0.8_f64, 0.1_f64, 0.06_f64, 0.01_f64);
    // Midpoint quadrature over the section; the length direction is analytic.
    // 600 cells put the thickness on a cell boundary in both directions.
    let n = 600;
    let (mut m, mut sy, mut sz, mut syy, mut szz, mut syz) = (0., 0., 0., 0., 0., 0.);
    let (dy, dz) = (h / n as f64, d / n as f64);
    for i in 0..n {
        for j in 0..n {
            let (y, z) = ((i as f64 + 0.5) * dy, (j as f64 + 0.5) * dz);
            if y < t || z < t {
                let dm = steel.density_kg_m3 * len * dy * dz;
                m += dm;
                sy += dm * y;
                sz += dm * z;
                syy += dm * y * y;
                szz += dm * z * z;
                syz += dm * y * z;
            }
        }
    }
    let (yc, zc) = (sy / m, sz / m);
    let (iyy_s, izz_s, iyz_s) = (syy - m * yc * yc, szz - m * zc * zc, syz - m * yc * zc);
    let axial = m * len * len / 12.;
    assert!(rel(mp.mass_kg, m) < 1e-9);
    assert!((mp.center_of_mass[1] - (yc - h / 2.)).abs() < 1e-9);
    assert!((mp.center_of_mass[2] - (zc - d / 2.)).abs() < 1e-9);
    assert!(rel(mp.inertia_diag[0], iyy_s + izz_s) < 1e-5);
    assert!(rel(mp.inertia_diag[1], axial + izz_s) < 1e-5);
    assert!(rel(mp.inertia_diag[2], axial + iyy_s) < 1e-5);
    assert!(rel(-mp.inertia_off_diag[2], iyz_s) < 1e-5);
}

#[test]
fn beam_fem_matches_euler_bernoulli_closed_forms() {
    let al = MaterialSpec::aluminum_6061();
    let load_kn = 1.5;
    let f = load_kn * 1e3;
    for p in [
        PartProfile::from_box_dims([1.0, 0.05, 0.1]),
        tube(),
        bracket(),
    ] {
        let s = p.section();
        let len = p.length_m();
        let e = al.youngs_modulus_pa;
        let study = cantilever_beam_fem(&p, &al, load_kn).unwrap();
        assert_eq!(study.elements, PROFILE_FEM_ELEMENTS);
        // Hermite elements are nodally exact for a tip load: δ = F L³ / (3 E I).
        let delta = f * len.powi(3) / (3. * e * s.i_vertical_m4());
        assert!(rel(study.tip_vertical_m, delta) < 1e-9, "{p:?}");
        assert!(rel(study.root_moment_nm, f * len) < 1e-9, "{p:?}");
        let lateral = delta * s.i_yz_m4.abs() / s.i_y_m4;
        assert!((study.tip_lateral_m - lateral).abs() <= 1e-12 + 1e-9 * lateral);
        assert!(rel(study.payload.max_displacement_m, delta.hypot(lateral)) < 1e-9);
        // First cantilever mode: (β L)² / (2π L²) sqrt(E I / ρ A), β L = 1.875104.
        let beta = 1.875_104_068_711_961_f64;
        let hz = beta * beta / (std::f64::consts::TAU * len * len)
            * (e * s.i_min_m4() / (al.density_kg_m3 * s.area_m2)).sqrt();
        let got = study.payload.natural_freq_hz.unwrap();
        assert!(rel(got, hz) < 1e-5, "{p:?}: {got} vs {hz}");
        let sf = al.yield_strength_pa / study.payload.max_von_mises_pa;
        assert_eq!(study.payload.safety_factor, Some(sf));
    }
    // Symmetric sections: σ = M c / I.
    let b = PartProfile::from_box_dims([1.0, 0.05, 0.1]);
    let s = b.section();
    let sigma = f * 1.0 * 0.025 / s.i_z_m4;
    let got = cantilever_beam_fem(&b, &al, load_kn).unwrap().payload;
    assert!(rel(got.max_von_mises_pa, sigma) < 1e-9);
    let t = tube();
    let sigma = f * 1.2 * 0.03 / t.section().i_z_m4;
    let got = cantilever_beam_fem(&t, &al, load_kn).unwrap().payload;
    assert!(rel(got.max_von_mises_pa, sigma) < 1e-9);
}

#[test]
fn multi_profile_revisions_sync_with_versions_and_sha_parity() {
    let mut doc = LiveDocument::new();
    let steel = MaterialSpec::structural_steel();
    let mut version = None;
    let mut last_fem_version = 0;
    for (i, p) in [
        PartProfile::from_box_dims([0.9, 0.08, 0.08]),
        bracket(),
        tube(),
    ]
    .iter()
    .enumerate()
    {
        let sync = doc
            .sync_part_profile("arm", version, p, steel.clone(), 1.0 + i as f64)
            .unwrap();
        assert_eq!(sync.source_version, i as u64 + 1);
        assert!(sync.fem_version > last_fem_version);
        last_fem_version = sync.fem_version;
        version = Some(sync.source_version);

        let cad = doc.db.get_by_uri("live://cad/arm").unwrap();
        let fem = doc.db.get_by_uri("live://fem/arm").unwrap();
        assert_eq!(sync.source_sha256, sha256_hex(&cad.payload));
        assert_eq!(fem.metadata["source_sha256"], sync.source_sha256);
        assert_eq!(fem.metadata["load_case"], "cantilever_tip_load_neg_y");
        assert_eq!(doc.db.dependencies(fem.id), vec![cad.id]);

        let body = doc.spawn_bound_game_body("arm").unwrap();
        doc.validate_game_body(&body).unwrap();
        assert_eq!(body.part.source.payload_sha256, sync.source_sha256);
        assert_eq!(body.desc.mass_kg, p.mass_properties(&steel).mass_kg);
        assert_eq!(body.desc.half_extents_m, p.bounds_m().map(|v| v * 0.5));
        assert_eq!(
            body.desc.fem_safety_factor,
            sync.study.payload.safety_factor
        );
        let expected = if matches!(p, PartProfile::Box { .. }) {
            PartGeometry::RectangularBox
        } else {
            assert_eq!(cad.metadata["profile"], p.kind_name());
            PartGeometry::ExtrudedProfile
        };
        assert_eq!(body.part.geometry, expected);
    }
    assert_eq!(doc.part_count(), 1);
}

#[test]
fn rejected_revisions_roll_back_atomically() {
    let mut doc = LiveDocument::new();
    let steel = MaterialSpec::structural_steel();
    let ok = doc
        .sync_part_profile("arm", None, &bracket(), steel.clone(), 2.0)
        .unwrap();
    let snapshot = |doc: &LiveDocument| {
        (
            doc.get_part("arm").cloned(),
            doc.db.get_by_uri("live://cad/arm").cloned(),
            doc.db.get_by_uri("live://fem/arm").cloned(),
            doc.part_count(),
        )
    };
    let before = snapshot(&doc);
    let v = Some(ok.source_version);
    for load in [f64::NAN, f64::INFINITY, -1.0, 0.0, 2e6] {
        assert!(
            doc.sync_part_profile("arm", v, &tube(), steel.clone(), load)
                .is_err()
        );
        assert_eq!(snapshot(&doc), before, "load {load}");
    }
    let bad = [
        PartProfile::LBracket {
            length_m: 1.0,
            height_m: 0.05,
            depth_m: 0.05,
            thickness_m: 0.05,
        },
        PartProfile::HollowTube {
            length_m: f64::NAN,
            outer_diameter_m: 0.05,
            wall_m: 0.01,
        },
        PartProfile::HollowTube {
            length_m: 1.0,
            outer_diameter_m: 0.05,
            wall_m: 0.025,
        },
    ];
    for p in &bad {
        assert!(
            doc.sync_part_profile("arm", v, p, steel.clone(), 1.0)
                .is_err()
        );
        assert_eq!(snapshot(&doc), before, "{p:?}");
    }
    let mut nan_material = steel.clone();
    nan_material.youngs_modulus_pa = f64::NAN;
    assert!(
        doc.sync_part_profile("arm", v, &tube(), nan_material, 1.0)
            .is_err()
    );
    // Stale or missing versions never overwrite a newer revision.
    for stale in [None, Some(0), Some(ok.source_version + 1)] {
        assert!(
            doc.sync_part_profile("arm", stale, &tube(), steel.clone(), 1.0)
                .is_err()
        );
    }
    assert_eq!(snapshot(&doc), before);
    // The previous revision still drives a valid game body, and the next valid edit lands.
    doc.validate_game_body(&doc.spawn_bound_game_body("arm").unwrap())
        .unwrap();
    let next = doc
        .sync_part_profile("arm", v, &tube(), steel, 1.0)
        .unwrap();
    assert_eq!(next.source_version, ok.source_version + 1);
}

#[test]
fn profile_parts_are_rejected_by_box_only_paths() {
    let mut doc = LiveDocument::new();
    let steel = MaterialSpec::structural_steel();
    let sync = doc
        .sync_part_profile("arm", None, &tube(), steel.clone(), 1.0)
        .unwrap();
    // The box TET10 study input path stays box-only.
    let fem = sync.study.payload.clone();
    assert!(doc.attach_fem_study_at(&sync.part, fem, "x", "y").is_err());
    assert!(
        doc.publish_brep(
            "other",
            [1., 1., 1.],
            steel,
            (8, 12),
            PartGeometry::ExtrudedProfile,
            b"x"
        )
        .is_err()
    );
}
