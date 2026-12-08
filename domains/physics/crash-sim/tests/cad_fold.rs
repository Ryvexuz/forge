//! Sheet-metal folds of the Stage 8 rail, and the folding load those folds carry.
//!
//! The published force checks are the worked numbers named in `src/cad/fold.rs`. They are
//! not fits, and neither NHTSA car is loaded here.

use crash_sim::cad::{
    half_fold_length, mean_fold_force, Bend, CrashRail, FoldedRail, SheetFold, AJ1984_KAPPA,
    AJ1984_MEAN_COEFF, DP590_YIELD_PA, STEEL_YOUNG_PA, SYMMETRIC_MODE_MIN_SIDE_RATIO,
    THIN_WALL_MIN_SIDE_RATIO,
};
use crash_sim::format::parse;
use crash_sim::world::{Action, Backend, World};
use crash_sim::Config;

fn near(got: f64, expect: f64, tol: f64) -> bool {
    (got - expect).abs() <= tol
}

fn right_angle(
    flange: f64,
    tail: f64,
    angle: f64,
    radius: f64,
    k: f64,
    thickness: f64,
) -> SheetFold {
    SheetFold {
        thickness,
        k_factor: k,
        bends: vec![Bend {
            flange,
            angle,
            inner_radius: radius,
        }],
        tail,
    }
}

#[test]
fn a_right_angle_fold_matches_the_hand_trig() {
    let sharp = right_angle(0.01, 0.02, std::f64::consts::FRAC_PI_2, 0.0, 0.0, 0.001);
    let pts = sharp.section(1).expect("sharp fold");
    assert_eq!(pts.len(), 3);
    assert!(near(pts[1].z, 0.01, 1.0e-15) && near(pts[1].y, 0.0, 1.0e-15));
    assert!(near(pts[2].z, 0.01, 1.0e-15) && near(pts[2].y, 0.02, 1.0e-15));
    assert!(near(sharp.developed_length().unwrap(), 0.03, 1.0e-15));
    assert!(near(
        sharp.bend_allowance(&sharp.bends[0]).unwrap(),
        0.0,
        0.0
    ));

    let left = right_angle(0.01, 0.02, -std::f64::consts::FRAC_PI_2, 0.0, 0.0, 0.001);
    let down = left.section(1).unwrap();
    assert!(near(down[2].z, 0.01, 1.0e-15) && near(down[2].y, -0.02, 1.0e-15));

    // Inner radius 2 mm, thickness 1 mm, k = 0.5. Neutral radius 2.5 mm.
    // Centre (0.010, 0.0025), arc end (0.0125, 0.0025), tail end (0.0125, 0.0225).
    let bent = right_angle(0.01, 0.02, std::f64::consts::FRAC_PI_2, 0.002, 0.5, 0.001);
    let r = 0.0025;
    let allowance = std::f64::consts::FRAC_PI_2 * r;
    assert!(near(
        bent.bend_allowance(&bent.bends[0]).unwrap(),
        allowance,
        1.0e-15
    ));
    assert!(near(
        bent.developed_length().unwrap(),
        0.01 + allowance + 0.02,
        1.0e-15
    ));
    let arc = bent.section(2).unwrap();
    assert_eq!(arc.len(), 5, "start, tangent, mid-arc, far tangent, tail");
    assert!(near(arc[1].z, 0.01, 1.0e-12) && near(arc[1].y, 0.0, 1.0e-12));
    assert!(near(arc[3].z, 0.01 + r, 1.0e-12) && near(arc[3].y, r, 1.0e-12));
    assert!(near(arc[4].z, 0.01 + r, 1.0e-12) && near(arc[4].y, r + 0.02, 1.0e-12));
    let mid = std::f64::consts::FRAC_PI_4.sin();
    assert!(
        near(arc[2].z, 0.01 + r * mid, 1.0e-12) && near(arc[2].y, r - r * mid, 1.0e-12),
        "mid-arc {:?}",
        (arc[2].z, arc[2].y)
    );
    assert!(near(arc[4].s, bent.developed_length().unwrap(), 1.0e-12));

    let flat = SheetFold {
        thickness: 0.001,
        k_factor: 0.5,
        bends: vec![],
        tail: 0.05,
    };
    let line = flat.section(1).unwrap();
    assert!(near(line[1].z, 0.05, 1.0e-15) && near(line[1].y, 0.0, 1.0e-15));
    assert!(
        (pts[2].y - line[1].y).abs() > 0.01,
        "a right-angle fold landed on the flat blank"
    );
}

#[test]
fn a_bad_fold_is_refused() {
    let mut bad = right_angle(0.01, 0.02, 0.0, 0.0, 0.0, 0.001);
    assert!(bad.check().unwrap_err().contains("angle"));
    bad.bends[0].angle = std::f64::consts::PI;
    assert!(bad.check().unwrap_err().contains("angle"));
    bad.bends[0].angle = f64::NAN;
    assert!(bad.check().unwrap_err().contains("angle"));
    bad.bends[0].angle = std::f64::consts::FRAC_PI_2;
    bad.bends[0].inner_radius = -0.001;
    assert!(bad.check().unwrap_err().contains("radius"));
    bad.bends[0].inner_radius = 0.0;
    bad.bends[0].flange = 0.0;
    assert!(bad.check().unwrap_err().contains("flange"));
    bad.bends[0].flange = 0.01;
    bad.k_factor = 1.1;
    assert!(bad.check().unwrap_err().contains("k-factor"));
    bad.k_factor = -0.01;
    assert!(bad.check().unwrap_err().contains("k-factor"));
    bad.k_factor = 0.5;
    bad.thickness = 0.0;
    assert!(bad.check().unwrap_err().contains("thickness"));
    bad.thickness = 0.001;
    bad.tail = -0.01;
    assert!(bad.check().unwrap_err().contains("tail"));

    let flat = SheetFold {
        thickness: 0.001,
        k_factor: 0.5,
        bends: vec![],
        tail: 0.05,
    };
    assert!(flat
        .crash_bsn(0.1, 1.0, 0.01, 0.0)
        .unwrap_err()
        .contains("bend"));

    let thick = CrashRail {
        wall: 0.03,
        ..CrashRail::front_rail()
    };
    assert!(FoldedRail::from_rail(&thick).unwrap_err().contains("hole"));

    let err = mean_fold_force(0.02, 0.02, 0.004, 365.0e6).unwrap_err();
    assert!(
        err.contains("7.5") || err.contains("does not apply"),
        "{err}"
    );
    const { assert!(THIN_WALL_MIN_SIDE_RATIO == 7.5); }
}

#[test]
fn published_square_and_rectangular_fold_loads_match() {
    // Tuljapure, Sarawade and Hupare, IOSR-JMCE 2015: 110 mm × 60 mm × 2.5 mm,
    // σ0 = 304 MPa, and their printed result 80.356 kN. C is the mean side, 85 mm.
    let tuljapure = mean_fold_force(0.110, 0.060, 0.0025, 304.0e6).unwrap();
    assert!(
        near(tuljapure, 80.356e3, 1.0),
        "Tuljapure 80.356 kN, got {tuljapure}"
    );

    // Ronchietto's 50 mm square, 1.6 mm, 328 MPa, quoted as 34.53 kN.
    let square = mean_fold_force(0.050, 0.050, 0.0016, 328.0e6).unwrap();
    assert!(near(square, 34.53e3, 10.0), "34.53 kN, got {square}");

    // 70 mm × 50 mm × 1.6 mm at 292.99 MPa, quoted as 32.78 kN, mean side 60 mm.
    let rect = mean_fold_force(0.070, 0.050, 0.0016, 292.99e6).unwrap();
    assert!(near(rect, 32.78e3, 10.0), "32.78 kN, got {rect}");

    // The same square by the expression, so a coefficient other than 52.22 cannot pass
    // both this and the printed 80.356 kN.
    let c = 0.085_f64;
    let t = 0.0025_f64;
    let m0 = 304.0e6 * t * t / 4.0;
    let by_hand = AJ1984_MEAN_COEFF * m0 * (c / t).cbrt();
    assert!(near(tuljapure, by_hand, 1.0e-6));
    assert!((AJ1984_MEAN_COEFF - 52.22).abs() < 1.0e-15);
}

#[test]
fn the_front_rail_keeps_the_symmetric_load_and_records_the_bounds() {
    use crash_sim::cad::{
        average_flow_stress_pa, mode_b_fold_force, pre_kappa_fold_force, MODE_B_UPPER_FRONT_RAIL_N,
    };
    let rail = CrashRail::front_rail();
    let pm = FoldedRail::from_rail(&rail).unwrap().fold_load_n().unwrap();
    // About 48.3 kN. The formula on these sides is 48.266 kN.
    assert!(near(pm, 48_266.38939391521, 1.0e-4), "Pm {pm}");
    assert!(
        (pm / 1.0e3 - 48.3).abs() < 0.05,
        "Pm {pm} is not about 48.3 kN"
    );

    let mode_b = mode_b_fold_force(0.060, 0.050, 0.0018, DP590_YIELD_PA).unwrap();
    assert!(
        (mode_b / 1.0e3 - 37.9).abs() < 0.05,
        "mode B {mode_b} is not about 37.9 kN"
    );
    assert!(
        pm > mode_b && pm < MODE_B_UPPER_FRONT_RAIL_N,
        "Pm {pm} is outside mode B's {mode_b} to {MODE_B_UPPER_FRONT_RAIL_N}"
    );
    assert!((MODE_B_UPPER_FRONT_RAIL_N - 49.2e3).abs() < 1.0);

    let average = mean_fold_force(0.060, 0.050, 0.0018, average_flow_stress_pa()).unwrap();
    assert!(
        (average / 1.0e3 - 65.1).abs() < 0.05,
        "average flow {average} is not about 65.1 kN"
    );
    assert!(near(
        average_flow_stress_pa(),
        0.5 * (365.0e6 + 620.0e6),
        0.0
    ));
    // The average is recorded. It is not the plateau.
    assert!((average - pm).abs() > 1.0e3);

    let pre_kappa = pre_kappa_fold_force(0.060, 0.050, 0.0018, DP590_YIELD_PA).unwrap();
    assert!(
        (pre_kappa / 1.0e3 - 35.2).abs() < 0.05,
        "1983 load {pre_kappa} is not about 35.2 kN"
    );
    assert!(near(pre_kappa, pm * AJ1984_KAPPA, 1.0e-6));
    assert!(pre_kappa < mode_b);
}

#[test]
fn the_front_rail_folds_onto_its_solved_sketch() {
    let rail = CrashRail::front_rail();
    let folded = FoldedRail::from_rail(&rail).expect("fold");
    let profile = folded.profile();
    for i in 0..4 {
        let mid_z = 0.5 * (profile.outer[i].x + profile.inner[i].x);
        let mid_y = 0.5 * (profile.outer[i].y + profile.inner[i].y);
        assert!(near(folded.mid()[i].x, mid_z, 1.0e-12));
        assert!(near(folded.mid()[i].y, mid_y, 1.0e-12));
    }
    let pts = folded.neutral_section().unwrap();
    let close = (pts.last().unwrap().z - pts[0].z).hypot(pts.last().unwrap().y - pts[0].y);
    assert!(close < 1.0e-8, "did not close: {close}");

    let developed = folded.sheet().developed_length().unwrap();
    assert!(
        near(developed, rail.area() / rail.wall, 1.0e-9),
        "{developed} vs {}",
        rail.area() / rail.wall
    );
    // The default rail is the 5 mm fillet. Neutral radius is the fillet minus half the wall.
    assert_eq!(folded.sheet().k_factor, 0.5);
    assert!(folded
        .sheet()
        .bends
        .iter()
        .all(|b| near(b.inner_radius, 0.005 - 0.0018, 1.0e-12)));
    assert_eq!(rail.fillet, 0.005);

    let sharp = CrashRail {
        fillet: 0.0,
        ..rail
    };
    let sharp_fold = FoldedRail::from_rail(&sharp).expect("sharp fold");
    assert_eq!(sharp_fold.sheet().k_factor, 0.0);
    assert!(sharp_fold
        .sheet()
        .bends
        .iter()
        .all(|b| b.inner_radius == 0.0));
    assert!(near(
        sharp_fold.sheet().developed_length().unwrap(),
        2.0 * (0.060 + 0.050 - 2.0 * 0.0018),
        1.0e-9
    ));
    // The fillet does not move C, so the two rails share the folding load.
    assert!(near(
        sharp_fold.fold_load_n().unwrap(),
        folded.fold_load_n().unwrap(),
        1.0e-6
    ));

    let t = 0.0018_f64;
    let c = 0.055_f64;
    let m0 = 365.0e6 * t * t / 4.0;
    let expect = 52.22 * m0 * (c / t).cbrt();
    let pm = folded.fold_load_n().unwrap();
    assert!(near(pm, expect, 1.0e-6), "Pm {pm}, hand {expect}");
    assert!(
        pm < rail.squash_force() * 0.5,
        "Pm {pm}, squash {}",
        rail.squash_force()
    );
    assert!(
        !folded.in_symmetric_band(),
        "C/t is about 30.6, not above 40.8"
    );
    let ct = c / t;
    assert!(ct < SYMMETRIC_MODE_MIN_SIDE_RATIO && ct > THIN_WALL_MIN_SIDE_RATIO);

    let h = folded.half_fold_length().unwrap();
    let h_hand = half_fold_length(0.060, 0.050, 0.0018).unwrap();
    assert!(near(h, h_hand, 1.0e-12));
    assert!(h < 0.025 && h > 0.010, "half-fold {h}");
    assert!(near(
        folded.effective_stroke(),
        AJ1984_KAPPA * rail.length,
        0.0
    ));
    assert!(near(
        folded.rigid_plastic_energy_j().unwrap(),
        pm * AJ1984_KAPPA * rail.length,
        1.0e-6
    ));

    let wide = CrashRail {
        outer_width: 0.090,
        outer_height: 0.090,
        ..rail
    };
    assert!(FoldedRail::from_rail(&wide).unwrap().in_symmetric_band());

    let stocky = CrashRail {
        wall: 0.008,
        fillet: 0.0,
        ..rail
    };
    let stocky = FoldedRail::from_rail(&stocky).unwrap();
    assert!(
        stocky.fold_load_n().is_err(),
        "C/t below 7.5 must not invent a load"
    );
}

#[test]
fn a_thicker_wall_raises_the_fold_load() {
    let rail = CrashRail::front_rail();
    let thin = FoldedRail::from_rail(&rail).unwrap().fold_load_n().unwrap();
    let thick = FoldedRail::from_rail(&CrashRail {
        wall: 0.002,
        ..rail
    })
    .unwrap()
    .fold_load_n()
    .unwrap();
    assert!(thick > thin * 1.1, "{thin} -> {thick}");
    let ratio = (0.002_f64 / 0.0018).powf(5.0 / 3.0);
    // C is the outer mean and does not change with thickness, so Pm scales as t^(5/3).
    assert!(
        near(thick / thin, ratio, 1.0e-9),
        "{} vs {ratio}",
        thick / thin
    );
}

#[test]
fn the_folded_rail_uses_the_fold_load_and_the_squash_file_does_not() {
    let rail = CrashRail::front_rail();
    let folded = FoldedRail::from_rail(&rail).unwrap();
    let text = folded.crash_bsn(15.0, 0.005).unwrap();
    assert!(text.starts_with("bsn 1\n"));
    let body = parse(&text).expect("fold bsn");
    assert_eq!(body.nodes.len(), 8);
    assert_eq!(body.beams.len(), 4);
    assert_eq!(body.materials.len(), 1);
    assert!(body.solids.is_empty() && body.welds.is_empty() && body.cuts.is_empty());
    let mat = &body.materials[0];
    assert_eq!(mat.name, "fold");
    assert!(near(mat.stiffness, rail.longeron_stiffness(), 1.0e-6));
    assert!(near(mat.damping, rail.longeron_damping(), 1.0e-6));
    let pm = folded.fold_load_n().unwrap();
    let yield_strain = pm / (STEEL_YOUNG_PA * rail.area());
    let parsed = mat.yield_strain.expect("fold yield");
    assert!(
        near(parsed, yield_strain, yield_strain.abs() * 1.0e-12),
        "parsed {parsed}, set {yield_strain}"
    );
    let plateau = 4.0 * mat.stiffness * parsed * rail.length;
    assert!(near(plateau, pm, 1.0e-2), "plateau {plateau}, Pm {pm}");
    assert!(parsed < rail.yield_strain() * 0.5);

    let squash = parse(&rail.crash_bsn(15.0, 0.005).unwrap()).unwrap();
    assert_eq!(squash.materials[0].name, "rail");
    assert_eq!(squash.materials[0].yield_strain, Some(rail.yield_strain()));
    assert!(near(squash.materials[0].stiffness, mat.stiffness, 0.0));
    for (a, b) in body.nodes.iter().zip(&squash.nodes) {
        assert!(
            near(a.pos.x, b.pos.x, 0.0)
                && near(a.pos.y, b.pos.y, 0.0)
                && near(a.pos.z, b.pos.z, 0.0)
        );
        assert!(near(a.mass, b.mass, 0.0));
    }

    let again = FoldedRail::from_rail(&rail)
        .unwrap()
        .crash_bsn(15.0, 0.005)
        .unwrap();
    assert_eq!(text, again);
}

fn x_extent(text: &str) -> (f64, bool) {
    let body = parse(text).unwrap();
    let cfg = Config {
        duration: 0.004,
        dt: 0.0001,
        substeps: 10,
        gravity: 0.0,
        tilt: false,
        drop_height: 0.0,
        ..Config::default()
    };
    let mut world = World::load(cfg, &body, Backend::Legacy, 1).expect("load");
    for _ in 0..40 {
        world.step(Action::coast()).expect("finite");
    }
    let mut min_x = f64::MAX;
    let mut max_x = f64::MIN;
    for p in &world.sim.pos {
        assert!(p.x.is_finite() && p.y.is_finite() && p.z.is_finite());
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
    }
    let yielded = world
        .sim
        .beams
        .iter()
        .zip(&world.sim.rest0)
        .any(|(b, rest0)| b.rest < rest0 - 1.0e-6);
    (max_x - min_x, yielded)
}

#[test]
fn the_folded_rail_crushes_farther_than_the_squash_rail() {
    let rail = CrashRail::front_rail();
    let folded = FoldedRail::from_rail(&rail).unwrap();
    let fold_text = folded.crash_bsn(25.0, 0.005).unwrap();
    let squash_text = rail.crash_bsn(25.0, 0.005).unwrap();
    let (fold_len, fold_yielded) = x_extent(&fold_text);
    let (squash_len, squash_yielded) = x_extent(&squash_text);
    assert!(
        fold_yielded && squash_yielded,
        "25 m/s did not yield both rails"
    );
    let shorter_by = squash_len - fold_len;
    assert!(
        shorter_by > 1.0e-3,
        "fold {fold_len} m should be shorter than squash {squash_len} m by more than 1 mm"
    );
    assert!(
        fold_len > rail.length * 0.9 && squash_len < rail.length,
        "extents {fold_len}, {squash_len}"
    );

    let (again, _) = x_extent(&fold_text);
    assert_eq!(fold_len, again, "the fold crash moved between two runs");
}

#[test]
fn an_open_fold_becomes_a_crash_body_at_the_steel_yield() {
    let sheet = right_angle(0.01, 0.02, std::f64::consts::FRAC_PI_2, 0.002, 0.5, 0.001);
    let text = sheet.crash_bsn(0.10, 5.0, 0.01, 0.05).unwrap();
    let body = parse(&text).expect("open fold");
    // start, near tangent, mid-arc, far tangent, tail, at each end of the extrusion.
    assert_eq!(body.nodes.len(), 10);
    assert_eq!(body.beams.len(), 5);
    let section = sheet.section(2).unwrap();
    assert_eq!(section.len(), 5);
    for (i, p) in section.iter().enumerate() {
        let n = &body.nodes[i];
        assert!(near(n.pos.x, 0.0, 1.0e-12), "{}", n.pos.x);
        assert!(
            near(n.pos.y, p.y + 0.05, 1.0e-9),
            "y {} vs {}",
            n.pos.y,
            p.y
        );
        assert!(near(n.pos.z, p.z, 1.0e-9), "z {} vs {}", n.pos.z, p.z);
    }
    let end = &body.nodes[4];
    assert!(
        end.pos.y > 0.05 + 0.015,
        "the tail of the fold is still in the flat blank: y {}",
        end.pos.y
    );
    let mat = &body.materials[0];
    assert_eq!(mat.yield_strain, Some(DP590_YIELD_PA / STEEL_YOUNG_PA));
    let developed = sheet.developed_length().unwrap();
    let area = 0.001 * developed;
    let plateau = 5.0 * mat.stiffness * mat.yield_strain.unwrap() * 0.10;
    assert!(
        near(plateau, DP590_YIELD_PA * area, 1.0e-3),
        "plateau {plateau}"
    );
    // Not the closed-tube load. That formula does not apply to this open angle.
    let tube = mean_fold_force(0.060, 0.050, 0.0018, DP590_YIELD_PA).unwrap();
    assert!((plateau - tube).abs() > 1.0e3);

    let cfg = Config {
        duration: 0.001,
        dt: 0.0001,
        substeps: 10,
        gravity: 0.0,
        tilt: false,
        drop_height: 0.0,
        ..Config::default()
    };
    let mut world = World::load(cfg, &body, Backend::Legacy, 1).expect("open fold loads");
    for _ in 0..10 {
        world.step(Action::coast()).expect("open fold stays finite");
    }
}
