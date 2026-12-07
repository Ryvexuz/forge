#[path = "common/mod.rs"]
mod common;

use common::load_ref_file;
use numerics::ad::{
    gradient_forward, gradient_reverse, jacobian_forward, jacobian_reverse, Dual, Var,
};
use numerics::dense::{DMatrix, DVector};
use numerics::fft::{fft, ifft, Complex};
use numerics::ode::{backward_euler, rk4, rk45};
use numerics::optimize::{brent_root, levenberg_marquardt, newton_raphson};
use numerics::sparse::CsrMatrix;
use numerics::tol::{
    backward_factor_ratio, factor_residual_ratio_fro, forward_mat_ratio, forward_scalar_ratio,
    forward_vec_ratio, inverse_residual_ratio, lstsq_normal_ratio, orthogonality_ratio,
    row_orthogonality_ratio, solve_residual_ratio, vec_norm_2, vec_norm_inf, vec_sub,
    within_thresh, EPS, THRESH,
};
use numerics::NumericsError;

fn assert_ok_ratio(label: &str, ratio: f64) {
    assert!(
        within_thresh(ratio),
        "{label}: ratio {ratio:.4} exceeds THRESH={THRESH}"
    );
}

#[test]
fn ref_dense() {
    let rf = load_ref_file("dense").expect("load dense.ref");
    for c in &rf.cases {
        let rows = c.get_usize("rows").unwrap();
        let cols = c.get_usize("cols").unwrap();
        let spd = c.get_usize("spd").unwrap() == 1;
        let cond_inf = c.get_f64("cond_inf").unwrap();
        let det_ref = c.get_f64("det").unwrap();
        let a = c.get_matrix("a", rows, cols).unwrap();
        let b = c.get_vec("b").unwrap();
        let x_ref = c.get_vec("x").unwrap();
        let a_inv_ref = c.get_matrix("a_inv", rows, cols).unwrap();

        let x_lu = a.solve_lu(&b).unwrap();
        assert_ok_ratio(
            &format!("{} lu residual", c.id),
            solve_residual_ratio(&a, &x_lu, &b).unwrap(),
        );
        assert_ok_ratio(
            &format!("{} lu forward", c.id),
            forward_vec_ratio(&x_lu, &x_ref, cond_inf).unwrap(),
        );

        let det_val = a.det().unwrap();
        assert_ok_ratio(
            &format!("{} det", c.id),
            forward_scalar_ratio(det_val, det_ref, cond_inf, rows),
        );

        let a_inv = a.inverse().unwrap();
        assert_ok_ratio(
            &format!("{} inv residual", c.id),
            inverse_residual_ratio(&a, &a_inv).unwrap(),
        );
        assert_ok_ratio(
            &format!("{} inv forward", c.id),
            forward_mat_ratio(&a_inv, &a_inv_ref, cond_inf).unwrap(),
        );

        if spd {
            let x_chol = a.solve_cholesky(&b).unwrap();
            assert_ok_ratio(
                &format!("{} chol residual", c.id),
                solve_residual_ratio(&a, &x_chol, &b).unwrap(),
            );
            assert_ok_ratio(
                &format!("{} chol forward", c.id),
                forward_vec_ratio(&x_chol, &x_ref, cond_inf).unwrap(),
            );
        }
    }
}

#[test]
fn ref_decomp() {
    let rf = load_ref_file("decomp").expect("load decomp.ref");
    for c in &rf.cases {
        let kind = c.get_str("kind").unwrap();
        let rows = c.get_usize("rows").unwrap();
        let cols = c.get_usize("cols").unwrap();
        let cond_2 = c.get_f64("cond_2").unwrap();
        let a = c.get_matrix("a", rows, cols).unwrap();

        match kind {
            "chol" => {
                let l_ref = c.get_matrix("l", rows, cols).unwrap();
                let l = a.cholesky().unwrap();
                let recon = l.matmul(&l.transpose()).unwrap();
                assert_ok_ratio(
                    &format!("{} chol backward", c.id),
                    backward_factor_ratio(&a, &recon).unwrap(),
                );
                assert_ok_ratio(
                    &format!("{} chol forward", c.id),
                    forward_mat_ratio(&l, &l_ref, cond_2).unwrap(),
                );
            }
            "eigh" => {
                let evals_ref = c.get_vec("evals").unwrap();
                let (evals, evecs) = a.symmetric_eigen_jacobi(1e-13, 100).unwrap();
                assert_ok_ratio(
                    &format!("{} eigh ortho", c.id),
                    orthogonality_ratio(&evecs).unwrap(),
                );
                let recon = evecs
                    .matmul(&DMatrix::from_diag(&evals))
                    .unwrap()
                    .matmul(&evecs.transpose())
                    .unwrap();
                assert_ok_ratio(
                    &format!("{} eigh backward", c.id),
                    backward_factor_ratio(&a, &recon).unwrap(),
                );
                assert_ok_ratio(
                    &format!("{} eigh evals", c.id),
                    forward_vec_ratio(&evals, &evals_ref, cond_2).unwrap(),
                );
            }
            "svd" => {
                let sigma_ref = c.get_vec("sigma").unwrap();
                let (u, sigma, vt) = a.svd().unwrap();
                assert_eq!(u.rows, rows);
                assert_eq!(vt.cols, cols);
                assert_eq!(sigma.len(), rows.min(cols));
                for i in 0..sigma.len() {
                    assert!(sigma.data[i] >= 0.0, "{} negative sigma", c.id);
                    if i + 1 < sigma.len() {
                        assert!(
                            sigma.data[i] >= sigma.data[i + 1],
                            "{} sigma not descending",
                            c.id
                        );
                    }
                }
                assert_ok_ratio(
                    &format!("{} svd U ortho", c.id),
                    orthogonality_ratio(&u).unwrap(),
                );
                assert_ok_ratio(
                    &format!("{} svd Vt ortho", c.id),
                    row_orthogonality_ratio(&vt).unwrap(),
                );
                let recon = u
                    .matmul(&DMatrix::from_diag(&sigma))
                    .unwrap()
                    .matmul(&vt)
                    .unwrap();
                assert_ok_ratio(
                    &format!("{} svd backward", c.id),
                    factor_residual_ratio_fro(&a, &recon).unwrap(),
                );
                assert_ok_ratio(
                    &format!("{} svd sigma", c.id),
                    forward_vec_ratio(&sigma, &sigma_ref, cond_2).unwrap(),
                );
            }
            "lstsq" => {
                let b = c.get_vec("b").unwrap();
                let x_ref = c.get_vec("x").unwrap();
                let res_norm_ref = c.get_f64("res_norm").unwrap();
                let x_norm_ref = c.get_f64("x_norm").unwrap();
                let rcond = c.get_f64("rcond").unwrap();
                let full_rank = c.get_usize("full_rank").unwrap() == 1;

                let x = a.lstsq(&b, rcond).unwrap();
                let res_vec = vec_sub(&a.mul_vec(&x).unwrap(), &b).unwrap();
                assert_ok_ratio(
                    &format!("{} lstsq normal", c.id),
                    lstsq_normal_ratio(&a, &x, &b).unwrap(),
                );
                assert_ok_ratio(
                    &format!("{} lstsq forward", c.id),
                    forward_vec_ratio(&x, &x_ref, cond_2).unwrap(),
                );
                let res_scale = vec_norm_2(&b).max(res_norm_ref).max(1.0);
                let res_ratio = (res_vec.norm_l2() - res_norm_ref).abs()
                    / (res_scale * cond_2.max(1.0) * (rows.max(cols) as f64) * EPS);
                assert_ok_ratio(&format!("{} lstsq res_norm", c.id), res_ratio);
                assert_ok_ratio(
                    &format!("{} lstsq x_norm", c.id),
                    forward_scalar_ratio(x.norm_l2(), x_norm_ref, cond_2, cols),
                );

                if full_rank {
                    let x_qr = a.solve_qr_least_squares(&b).unwrap();
                    assert_ok_ratio(
                        &format!("{} qr lstsq normal", c.id),
                        lstsq_normal_ratio(&a, &x_qr, &b).unwrap(),
                    );
                    assert_ok_ratio(
                        &format!("{} qr lstsq forward", c.id),
                        forward_vec_ratio(&x_qr, &x_ref, cond_2).unwrap(),
                    );
                }
            }
            other => panic!("unexpected decomp kind `{other}`"),
        }
    }
}

#[test]
fn ref_sparse() {
    let rf = load_ref_file("sparse").expect("load sparse.ref");
    for c in &rf.cases {
        let solver = c.get_str("solver").unwrap();
        let n = c.get_usize("n").unwrap();
        let cond_2 = c.get_f64("cond_2").unwrap();
        let cond_inf = c.get_f64("cond_inf").unwrap();
        let triplets = c.get_triplets("triplets").unwrap();
        let x_true = c.get_vec("x_true").unwrap();
        let b = c.get_vec("b").unwrap();
        let x_ref = c.get_vec("x_ref").unwrap();
        let y_spmv_ref = c.get_vec("y_spmv").unwrap();

        let mat = CsrMatrix::from_triplets(n, n, &triplets).unwrap();
        let y_spmv = mat.mul_vec(&x_true).unwrap();
        assert_ok_ratio(
            &format!("{} spmv", c.id),
            forward_vec_ratio(&y_spmv, &y_spmv_ref, 1.0).unwrap(),
        );

        let (x, iters) = match solver {
            "cg" => mat.cg_solve(&b, 1e-14, 500).unwrap(),
            "bicgstab" => mat.bicgstab_solve(&b, 1e-14, 500).unwrap(),
            other => panic!("unexpected sparse solver `{other}`"),
        };
        assert!(iters > 0, "{} solver reported 0 iterations", c.id);
        let ax = mat.mul_vec(&x).unwrap();
        let res = vec_sub(&ax, &b).unwrap();
        let res_ratio = vec_norm_inf(&res)
            / (vec_norm_inf(&b).max(1.0) * cond_inf.max(1.0) * (n as f64) * EPS);
        assert_ok_ratio(&format!("{} sparse residual", c.id), res_ratio);
        assert_ok_ratio(
            &format!("{} sparse forward", c.id),
            forward_vec_ratio(&x, &x_ref, cond_2).unwrap(),
        );
    }
}

#[test]
fn ref_fft() {
    let rf = load_ref_file("fft").expect("load fft.ref");
    for c in &rf.cases {
        let n = c.get_usize("n").unwrap();
        let in_re = c.get_vec("in_re").unwrap();
        let in_im = c.get_vec("in_im").unwrap();
        let fft_re = c.get_vec("fft_re").unwrap();
        let fft_im = c.get_vec("fft_im").unwrap();
        let ifft_re = c.get_vec("ifft_re").unwrap();
        let ifft_im = c.get_vec("ifft_im").unwrap();

        let signal: Vec<Complex> = in_re
            .data
            .iter()
            .zip(&in_im.data)
            .map(|(&re, &im)| Complex::new(re, im))
            .collect();
        let spec = fft(&signal).unwrap();
        let recon = ifft(&spec).unwrap();

        let spec_scale = fft_re
            .data
            .iter()
            .zip(&fft_im.data)
            .map(|(&r, &i)| Complex::new(r, i).norm())
            .fold(0.0_f64, f64::max)
            .max(1.0);
        let max_fft_err = spec
            .iter()
            .zip(fft_re.data.iter().zip(&fft_im.data))
            .map(|(got, (&re, &im))| (got.re - re).abs().max((got.im - im).abs()))
            .fold(0.0_f64, f64::max);
        assert_ok_ratio(
            &format!("{} fft", c.id),
            max_fft_err / (spec_scale * (n as f64) * EPS),
        );

        let sig_scale = signal
            .iter()
            .map(|s| s.norm())
            .fold(0.0_f64, f64::max)
            .max(1.0);
        let max_ifft_err = recon
            .iter()
            .zip(ifft_re.data.iter().zip(&ifft_im.data))
            .map(|(got, (&re, &im))| (got.re - re).abs().max((got.im - im).abs()))
            .fold(0.0_f64, f64::max);
        assert_ok_ratio(
            &format!("{} ifft", c.id),
            max_ifft_err / (sig_scale * (n as f64) * EPS),
        );

        let time_energy: f64 = signal.iter().map(|c| c.norm_sq()).sum();
        let freq_energy: f64 = spec.iter().map(|c| c.norm_sq()).sum::<f64>() / (n as f64);
        assert_ok_ratio(
            &format!("{} parseval", c.id),
            forward_scalar_ratio(freq_energy, time_energy, 1.0, n),
        );
    }
}

#[test]
fn ref_ode() {
    let rf = load_ref_file("ode").expect("load ode.ref");
    for c in &rf.cases {
        let t0 = c.get_f64("t0").unwrap();
        let t1 = c.get_f64("t1").unwrap();
        let steps = c.get_usize("steps").unwrap();
        let y0 = c.get_vec("y0").unwrap();
        let y_ref = c.get_vec("y_ref").unwrap();

        match c.id.as_str() {
            "exp_decay" => {
                let rhs = |_t: f64, y: &[f64]| vec![-2.5 * y[0]];
                let s4 = rk4(rhs, t0, t1, &y0.data, steps).unwrap();
                let s45 = rk45(rhs, t0, t1, &y0.data, 1e-10, 1e-12, 2000).unwrap();
                let sbe = backward_euler(rhs, t0, t1, &y0.data, steps).unwrap();
                assert!((s4.y.last().unwrap()[0] - y_ref.data[0]).abs() < 1e-8);
                assert!((s45.y.last().unwrap()[0] - y_ref.data[0]).abs() < 1e-8);
                assert!((sbe.y.last().unwrap()[0] - y_ref.data[0]).abs() < 2e-2);
            }
            "harmonic_oscillator" => {
                let rhs = |_t: f64, y: &[f64]| vec![y[1], -4.0 * y[0]];
                let s4 = rk4(rhs, t0, t1, &y0.data, steps).unwrap();
                let s45 = rk45(rhs, t0, t1, &y0.data, 1e-10, 1e-12, 4000).unwrap();
                for ((&y4, &y45), &yr) in s4
                    .y
                    .last()
                    .unwrap()
                    .iter()
                    .zip(s45.y.last().unwrap())
                    .zip(&y_ref.data)
                {
                    assert!((y4 - yr).abs() < 1e-5);
                    assert!((y45 - yr).abs() < 1e-7);
                }
            }
            "linear_coupled_2d" => {
                let rhs = |_t: f64, y: &[f64]| {
                    vec![-0.5 * y[0] + 1.2 * y[1], -0.8 * y[0] - 0.3 * y[1]]
                };
                let s4 = rk4(rhs, t0, t1, &y0.data, steps).unwrap();
                let s45 = rk45(rhs, t0, t1, &y0.data, 1e-10, 1e-12, 2000).unwrap();
                for ((&y4, &y45), &yr) in s4
                    .y
                    .last()
                    .unwrap()
                    .iter()
                    .zip(s45.y.last().unwrap())
                    .zip(&y_ref.data)
                {
                    assert!((y4 - yr).abs() < 1e-7);
                    assert!((y45 - yr).abs() < 1e-8);
                }
            }
            "stiff_linear_2d" => {
                let rhs = |_t: f64, y: &[f64]| vec![-1000.0 * y[0] + y[1], -0.5 * y[1]];
                let sbe = backward_euler(rhs, t0, t1, &y0.data, steps).unwrap();
                let s45 = rk45(rhs, t0, t1, &y0.data, 1e-9, 1e-11, 5000).unwrap();
                for ((&ybe, &y45), &yr) in sbe
                    .y
                    .last()
                    .unwrap()
                    .iter()
                    .zip(s45.y.last().unwrap())
                    .zip(&y_ref.data)
                {
                    assert!((ybe - yr).abs() < 1e-3);
                    assert!((y45 - yr).abs() < 1e-7);
                }
            }
            "lotka_volterra" => {
                let rhs = |_t: f64, y: &[f64]| {
                    vec![1.5 * y[0] - y[0] * y[1], -3.0 * y[1] + y[0] * y[1]]
                };
                let s45 = rk45(rhs, t0, t1, &y0.data, 1e-10, 1e-12, 4000).unwrap();
                for (&y45, &yr) in s45.y.last().unwrap().iter().zip(&y_ref.data) {
                    assert!((y45 - yr).abs() < 1e-7);
                }
            }
            other => panic!("unexpected ode case `{other}`"),
        }
    }
}

fn ad_poly_trig_fwd(x: &[Dual]) -> Dual {
    x[0].powf(3.0) * x[0].sin() + (-0.5 * x[0]).exp() / (1.0 + x[0] * x[0])
}
fn ad_poly_trig_rev<'t>(x: &[Var<'t>]) -> Var<'t> {
    x[0].powf(3.0) * x[0].sin() + (-0.5 * x[0]).exp() / (1.0 + x[0] * x[0])
}

fn ad_rosenbrock_fwd(x: &[Dual]) -> Dual {
    let t1 = 1.0 - x[0];
    let t2 = x[1] - x[0] * x[0];
    t1 * t1 + 100.0 * t2 * t2
}
fn ad_rosenbrock_rev<'t>(x: &[Var<'t>]) -> Var<'t> {
    let t1 = 1.0 - x[0];
    let t2 = x[1] - x[0] * x[0];
    t1 * t1 + 100.0 * t2 * t2
}

fn ad_lse_fwd(x: &[Dual]) -> Dual {
    let s = x[0].exp() + x[1].exp() + x[2].exp();
    let r = (x[0] * x[0] + x[1] * x[1] + x[2] * x[2]).sqrt();
    s.ln() + r
}
fn ad_lse_rev<'t>(x: &[Var<'t>]) -> Var<'t> {
    let s = x[0].exp() + x[1].exp() + x[2].exp();
    let r = (x[0] * x[0] + x[1] * x[1] + x[2] * x[2]).sqrt();
    s.ln() + r
}

fn ad_pow_trans_fwd(x: &[Dual]) -> Dual {
    x[0].powf(2.5) * x[1].cos() - (x[0] + x[1]).ln() / x[0].sqrt()
}
fn ad_pow_trans_rev<'t>(x: &[Var<'t>]) -> Var<'t> {
    x[0].powf(2.5) * x[1].cos() - (x[0] + x[1]).ln() / x[0].sqrt()
}

#[test]
fn ref_ad() {
    let rf = load_ref_file("ad").expect("load ad.ref");
    for c in &rf.cases {
        let kind = c.get_str("kind").unwrap();
        let x = c.get_vec("x").unwrap();

        match kind {
            "grad" => {
                let val_ref = c.get_f64("val").unwrap();
                let grad_ref = c.get_vec("grad").unwrap();
                let ((vf, gf), (vr, gr)) = match c.id.as_str() {
                    "poly_trig_1d" => (
                        gradient_forward(ad_poly_trig_fwd, &x.data),
                        gradient_reverse(ad_poly_trig_rev, &x.data),
                    ),
                    "rosenbrock_2d" => (
                        gradient_forward(ad_rosenbrock_fwd, &x.data),
                        gradient_reverse(ad_rosenbrock_rev, &x.data),
                    ),
                    "log_sum_exp_3d" => (
                        gradient_forward(ad_lse_fwd, &x.data),
                        gradient_reverse(ad_lse_rev, &x.data),
                    ),
                    "pow_transcendental_2d" => (
                        gradient_forward(ad_pow_trans_fwd, &x.data),
                        gradient_reverse(ad_pow_trans_rev, &x.data),
                    ),
                    other => panic!("unexpected ad grad case `{other}`"),
                };
                assert_ok_ratio(
                    &format!("{} fwd val", c.id),
                    forward_scalar_ratio(vf, val_ref, 1.0, x.len()),
                );
                assert_ok_ratio(
                    &format!("{} rev val", c.id),
                    forward_scalar_ratio(vr, val_ref, 1.0, x.len()),
                );
                let gf_vec = DVector::from_vec(gf);
                let gr_vec = DVector::from_vec(gr);
                assert_ok_ratio(
                    &format!("{} fwd grad", c.id),
                    forward_vec_ratio(&gf_vec, &grad_ref, 1.0).unwrap(),
                );
                assert_ok_ratio(
                    &format!("{} rev grad", c.id),
                    forward_vec_ratio(&gr_vec, &grad_ref, 1.0).unwrap(),
                );
                assert_ok_ratio(
                    &format!("{} fwd vs rev", c.id),
                    forward_vec_ratio(&gf_vec, &gr_vec, 1.0).unwrap(),
                );
            }
            "jac" => {
                let rows = c.get_usize("rows").unwrap();
                let cols = c.get_usize("cols").unwrap();
                let val_ref = c.get_vec("val").unwrap();
                let jac_ref = c.get_matrix("jac", rows, cols).unwrap();

                let (vf, jf) = jacobian_forward(
                    |v| {
                        vec![
                            v[0] * v[1].exp() + v[2].sin(),
                            v[0] * v[0] - (v[1] * v[2]).cos(),
                        ]
                    },
                    &x.data,
                )
                .unwrap();
                let (vr, jr) = jacobian_reverse(
                    |v| {
                        vec![
                            v[0] * v[1].exp() + v[2].sin(),
                            v[0] * v[0] - (v[1] * v[2]).cos(),
                        ]
                    },
                    &x.data,
                )
                .unwrap();

                assert_ok_ratio(
                    &format!("{} fwd val", c.id),
                    forward_vec_ratio(&DVector::from_vec(vf), &val_ref, 1.0).unwrap(),
                );
                assert_ok_ratio(
                    &format!("{} rev val", c.id),
                    forward_vec_ratio(&DVector::from_vec(vr), &val_ref, 1.0).unwrap(),
                );
                assert_ok_ratio(
                    &format!("{} fwd jac", c.id),
                    forward_mat_ratio(&jf, &jac_ref, 1.0).unwrap(),
                );
                assert_ok_ratio(
                    &format!("{} rev jac", c.id),
                    forward_mat_ratio(&jr, &jac_ref, 1.0).unwrap(),
                );
            }
            other => panic!("unexpected ad kind `{other}`"),
        }
    }
}

#[test]
fn ref_optim() {
    let rf = load_ref_file("optim").expect("load optim.ref");
    for c in &rf.cases {
        let kind = c.get_str("kind").unwrap();
        match (kind, c.id.as_str()) {
            ("brent", "brent_cos_minus_x") => {
                let a = c.get_f64("a").unwrap();
                let b = c.get_f64("b").unwrap();
                let x_ref = c.get_f64("x_ref").unwrap();
                let r = brent_root(|x| x.cos() - x, a, b, 1e-13, 100).unwrap();
                assert!((r - x_ref).abs() < 1e-12);
            }
            ("brent", "brent_poly_exp") => {
                let a = c.get_f64("a").unwrap();
                let b = c.get_f64("b").unwrap();
                let x_ref = c.get_f64("x_ref").unwrap();
                let r = brent_root(|x| x * x * x - 2.0 * x - 5.0, a, b, 1e-13, 100).unwrap();
                assert!((r - x_ref).abs() < 1e-12);
            }
            ("newton", "newton_2d_circle_line") => {
                let x0 = c.get_vec("x0").unwrap();
                let x_ref = c.get_vec("x_ref").unwrap();
                let sol = newton_raphson(
                    |v| vec![v[0] * v[0] + v[1] * v[1] - 5.0, v[0] - v[1] - 1.0],
                    &x0.data,
                    1e-12,
                    50,
                )
                .unwrap();
                for i in 0..x_ref.len() {
                    assert!((sol[i] - x_ref.data[i]).abs() < 1e-10);
                }
            }
            ("newton", "newton_3d_trig") => {
                let x0 = c.get_vec("x0").unwrap();
                let x_ref = c.get_vec("x_ref").unwrap();
                let sol = newton_raphson(
                    |v| {
                        vec![
                            v[0] + v[1] + v[2] - 3.0,
                            v[0] * v[0] + v[1] * v[1] + v[2] * v[2] - 5.0,
                            v[0].exp() + v[1] - v[2] - 1.0,
                        ]
                    },
                    &x0.data,
                    1e-12,
                    50,
                )
                .unwrap();
                for i in 0..x_ref.len() {
                    assert!((sol[i] - x_ref.data[i]).abs() < 1e-10);
                }
            }
            ("lm", "lm_exp_decay_fit") => {
                let ts = c.get_vec("ts").unwrap();
                let ys = c.get_vec("ys").unwrap();
                let x0 = c.get_vec("x0").unwrap();
                let x_ref = c.get_vec("x_ref").unwrap();
                let (fit, _) = levenberg_marquardt(
                    |p| {
                        ts.data
                            .iter()
                            .zip(&ys.data)
                            .map(|(&t, &y)| p[0] * (-p[1] * t).exp() - y)
                            .collect()
                    },
                    &x0.data,
                    1e-11,
                    100,
                )
                .unwrap();
                for i in 0..x_ref.len() {
                    assert!((fit[i] - x_ref.data[i]).abs() < 1e-8);
                }
            }
            ("lm", "lm_nonzero_residual_fit") => {
                let ts = c.get_vec("ts").unwrap();
                let ys = c.get_vec("ys").unwrap();
                let x0 = c.get_vec("x0").unwrap();
                let x_ref = c.get_vec("x_ref").unwrap();
                let cost_ref = c.get_f64("cost_ref").unwrap();
                let (fit, _) = levenberg_marquardt(
                    |p| {
                        ts.data
                            .iter()
                            .zip(&ys.data)
                            .map(|(&t, &y)| p[0] * (-p[1] * t).exp() + p[2] - y)
                            .collect()
                    },
                    &x0.data,
                    1e-11,
                    200,
                )
                .unwrap();
                let cost = 0.5
                    * ts.data
                        .iter()
                        .zip(&ys.data)
                        .map(|(&t, &y)| {
                            let r = fit[0] * (-fit[1] * t).exp() + fit[2] - y;
                            r * r
                        })
                        .sum::<f64>();
                assert!((cost - cost_ref).abs() < 1e-10);
                for i in 0..x_ref.len() {
                    assert!((fit[i] - x_ref.data[i]).abs() < 1e-5);
                }
            }
            _ => panic!("unexpected optim case `{}` (`{kind}`)", c.id),
        }
    }
}

#[test]
fn negative_controls_return_expected_errors() {
    // 1. SingularMatrix
    let singular = DMatrix::from_row_major(2, 2, vec![1.0, 2.0, 2.0, 4.0]).unwrap();
    let b2 = DVector::from_vec(vec![1.0, 2.0]);
    assert_eq!(singular.lu().unwrap_err(), NumericsError::SingularMatrix);
    assert_eq!(singular.inverse().unwrap_err(), NumericsError::SingularMatrix);
    assert_eq!(
        singular.solve_lu(&b2).unwrap_err(),
        NumericsError::SingularMatrix
    );
    assert_eq!(singular.det().unwrap(), 0.0);

    let zero2 = DMatrix::zeros(2, 2);
    assert_eq!(zero2.inverse().unwrap_err(), NumericsError::SingularMatrix);
    assert_eq!(zero2.det().unwrap(), 0.0);

    // 2. NotPositiveDefinite
    let indefinite = DMatrix::from_row_major(2, 2, vec![1.0, 2.0, 2.0, 1.0]).unwrap();
    assert_eq!(
        indefinite.cholesky().unwrap_err(),
        NumericsError::NotPositiveDefinite
    );
    let neg_def = DMatrix::from_row_major(2, 2, vec![-2.0, 0.0, 0.0, -3.0]).unwrap();
    assert_eq!(
        neg_def.cholesky().unwrap_err(),
        NumericsError::NotPositiveDefinite
    );
    let sp_indef =
        CsrMatrix::from_triplets(2, 2, &[(0, 0, -1.0), (1, 1, -1.0)]).unwrap();
    assert_eq!(
        sp_indef.cg_solve(&b2, 1e-12, 20).unwrap_err(),
        NumericsError::NotPositiveDefinite
    );

    // 3. DidNotConverge
    let sym = DMatrix::from_row_major(2, 2, vec![2.0, 1.0, 1.0, 2.0]).unwrap();
    assert_eq!(
        sym.symmetric_eigen_jacobi(1e-15, 0).unwrap_err(),
        NumericsError::DidNotConverge { iterations: 0 }
    );
    let sp_spd = CsrMatrix::from_triplets(
        3,
        3,
        &[
            (0, 0, 2.0),
            (0, 1, -1.0),
            (1, 0, -1.0),
            (1, 1, 2.0),
            (1, 2, -1.0),
            (2, 1, -1.0),
            (2, 2, 2.0),
        ],
    )
    .unwrap();
    let b3 = DVector::from_vec(vec![1.0, 2.0, 3.0]);
    assert_eq!(
        sp_spd.cg_solve(&b3, 1e-15, 1).unwrap_err(),
        NumericsError::DidNotConverge { iterations: 1 }
    );
    assert_eq!(
        brent_root(|x| x * x - 2.0, 0.0, 2.0, 1e-15, 2).unwrap_err(),
        NumericsError::DidNotConverge { iterations: 2 }
    );
    assert_eq!(
        newton_raphson(|v| vec![v[0] * v[0] - 2.0], &[10.0], 1e-15, 1).unwrap_err(),
        NumericsError::DidNotConverge { iterations: 1 }
    );

    // 4. NotSquare / DimensionMismatch / InvalidInput
    let rect = DMatrix::zeros(2, 3);
    assert_eq!(rect.det().unwrap_err(), NumericsError::NotSquare);
    assert_eq!(rect.inverse().unwrap_err(), NumericsError::NotSquare);
    assert_eq!(
        rect.lstsq(&b3, -1.0).unwrap_err(),
        NumericsError::DimensionMismatch {
            expected: "2".to_string(),
            got: "3".to_string(),
        }
    );
    assert!(matches!(
        rect.lstsq(&b2, f64::NAN),
        Err(NumericsError::InvalidInput(_))
    ));
}
