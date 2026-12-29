use std::path::PathBuf;
use std::time::Instant;

use brep_kernel::brep::Solid;
use brep_kernel::config::BrepConfig;
use brep_kernel::nurbs::{NurbsCurve, NurbsSurface};

fn make_bicubic_surface(nu: usize, nv: usize, cfg: &BrepConfig) -> NurbsSurface {
    let degree = 3;
    let make_knots = |n: usize| -> Vec<f64> {
        let mut k = vec![0.0; degree + 1];
        let interior = n - degree - 1;
        for i in 1..=interior {
            k.push(i as f64 / (interior + 1) as f64);
        }
        k.extend(std::iter::repeat_n(1.0, degree + 1));
        k
    };
    let mut poles = Vec::with_capacity(nu);
    let mut weights = Vec::with_capacity(nu);
    for i in 0..nu {
        let u = i as f64 / (nu - 1) as f64;
        let mut row_p = Vec::with_capacity(nv);
        let mut row_w = Vec::with_capacity(nv);
        for j in 0..nv {
            let v = j as f64 / (nv - 1) as f64;
            let z = 10.0 * (u * std::f64::consts::PI).sin() * (v * std::f64::consts::PI).cos();
            row_p.push([u * 100.0, v * 100.0, z]);
            row_w.push(1.0 + 0.25 * ((i + j) % 3) as f64);
        }
        poles.push(row_p);
        weights.push(row_w);
    }
    NurbsSurface::new(degree, degree, make_knots(nu), make_knots(nv), poles, weights, cfg)
        .expect("bicubic surface")
}

fn main() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = BrepConfig::load_from_crate_dir(&crate_dir).expect("load config");
    let surf = make_bicubic_surface(16, 16, &cfg);
    let curve = NurbsCurve::new(
        3,
        surf.knots_u.clone(),
        surf.poles.iter().map(|r| r[0]).collect(),
        surf.weights.iter().map(|r| r[0]).collect(),
        &cfg,
    )
    .expect("cubic curve");

    let grid_n = 200;
    let t0 = Instant::now();
    let mut eval_sum = 0.0_f64;
    for iu in 0..grid_n {
        let u = iu as f64 / (grid_n - 1) as f64;
        for iv in 0..grid_n {
            let v = iv as f64 / (grid_n - 1) as f64;
            let p = surf.evaluate(u, v).unwrap();
            eval_sum += p[0] + p[1] + p[2];
        }
    }
    let eval_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t0 = Instant::now();
    let mut deriv_sum = 0.0_f64;
    for iu in 0..grid_n {
        let u = iu as f64 / (grid_n - 1) as f64;
        for iv in 0..grid_n {
            let v = iv as f64 / (grid_n - 1) as f64;
            let s = surf.derivatives(u, v).unwrap();
            deriv_sum += s.point[2] + s.du[0] + s.dv[1] + s.normal[2];
        }
    }
    let deriv_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t0 = Instant::now();
    let mut curve_sum = 0.0_f64;
    for i in 0..100_000 {
        let t = i as f64 / 99_999.0;
        let s = curve.derivatives(t).unwrap();
        curve_sum += s.point[2] + s.d1[0];
    }
    let curve_ms = t0.elapsed().as_secs_f64() * 1e3;

    let sector = Solid::make_nurbs_sector_solid(25.0, 40.0, &cfg).expect("sector");
    let t0 = Instant::now();
    let mut vol_sum = 0.0_f64;
    for _ in 0..200 {
        vol_sum += sector.mass_properties().unwrap().volume_mm3;
    }
    let mp_ms = t0.elapsed().as_secs_f64() * 1e3;

    println!(
        "nurbs_bench surf_eval_40k_ms={eval_ms:.2} surf_deriv_40k_ms={deriv_ms:.2} curve_deriv_100k_ms={curve_ms:.2} mass_props_200_ms={mp_ms:.2} sums={:.6},{:.6},{:.6},{:.6}",
        eval_sum, deriv_sum, curve_sum, vol_sum
    );
}
