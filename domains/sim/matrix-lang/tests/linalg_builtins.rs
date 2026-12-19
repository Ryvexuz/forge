//! Linear algebra completeness (`det`, `inv`, `trace`, `diag`, `cond`, `rank`,
//! `pinv`, full SVD / symmetric eigen) and math/reduction builtins.
use matrix_lang::{
    BUILTINS, EvalError, MAX_ELEMENTS, Matrix, MatrixError, Notebook, NotebookDocument,
    eval::{EXTRA_BUILTINS, is_builtin},
};

const TOL: f64 = 1e-10;

fn m(rows: usize, cols: usize, data: &[f64]) -> Matrix {
    Matrix::from_vec(rows, cols, data.to_vec(), MAX_ELEMENTS).unwrap()
}

fn assert_close(a: &Matrix, b: &Matrix, tol: f64) {
    assert_eq!((a.rows, a.cols), (b.rows, b.cols), "shape {a:?} vs {b:?}");
    for (x, y) in a.data.iter().zip(&b.data) {
        assert!((x - y).abs() <= tol, "{a:?} != {b:?}");
    }
}

fn eye(n: usize) -> Matrix {
    Matrix::eye(n, MAX_ELEMENTS).unwrap()
}

fn mul(a: &Matrix, b: &Matrix) -> Matrix {
    a.matmul(b).unwrap()
}

fn run(script: &str) -> Result<Option<Matrix>, EvalError> {
    Notebook::new(MAX_ELEMENTS).run_cell(script)
}

fn scalar(script: &str) -> f64 {
    let v = run(script).unwrap().unwrap();
    assert!(v.is_scalar(), "{script} -> {v:?}");
    v.data[0]
}

fn matrix_err(script: &str) -> MatrixError {
    match run(script).unwrap_err() {
        EvalError::Matrix(e) => e,
        other => panic!("{script}: expected matrix error, got {other:?}"),
    }
}

// --- det / inv / trace ------------------------------------------------------

#[test]
fn det_inv_trace_identities() {
    let a = m(3, 3, &[4., 7., 2., 3., 6., 1., 2., 5., 3.]);
    // 4(18-5) - 7(9-2) + 2(15-12) = 52 - 49 + 6 = 9.
    assert!((a.det().unwrap() - 9.0).abs() < TOL);
    assert!((a.trace().unwrap() - 13.0).abs() < TOL);
    let inv = a.inv().unwrap();
    assert_close(&mul(&a, &inv), &eye(3), 1e-12);
    assert_close(&mul(&inv, &a), &eye(3), 1e-12);
    // det(A^-1) = 1 / det(A); det(A') = det(A).
    assert!((inv.det().unwrap() - 1.0 / 9.0).abs() < TOL);
    assert!((a.transpose().det().unwrap() - 9.0).abs() < TOL);
    // A permutation flips the sign of the determinant.
    assert!((m(2, 2, &[0., 1., 1., 0.]).det().unwrap() + 1.0).abs() < TOL);
    assert!((Matrix::scalar(-2.5).det().unwrap() + 2.5).abs() < TOL);
    assert!((eye(4).trace().unwrap() - 4.0).abs() < TOL);
}

#[test]
fn det_inv_trace_errors() {
    let singular = m(2, 2, &[1., 2., 2., 4.]);
    assert_eq!(singular.det().unwrap(), 0.0);
    assert_eq!(singular.inv(), Err(MatrixError::SingularMatrix));
    assert_eq!(m(2, 2, &[0.; 4]).inv(), Err(MatrixError::SingularMatrix));
    let wide = m(2, 3, &[1., 2., 3., 4., 5., 6.]);
    assert_eq!(wide.det(), Err(MatrixError::ShapeMismatch));
    assert_eq!(wide.inv(), Err(MatrixError::ShapeMismatch));
    assert_eq!(wide.trace(), Err(MatrixError::ShapeMismatch));
    let bad = Matrix {
        rows: 1,
        cols: 1,
        data: vec![f64::NAN],
    };
    assert_eq!(bad.det(), Err(MatrixError::InvalidValue));
    assert_eq!(bad.inv(), Err(MatrixError::InvalidValue));
}

#[test]
fn det_inv_trace_builtins() {
    assert!((scalar("det([4 7; 2 6])") - 10.0).abs() < TOL);
    assert!((scalar("trace([4 7; 2 6])") - 10.0).abs() < TOL);
    let v = run("A = [4 7; 2 6]; A * inv(A)").unwrap().unwrap();
    assert_close(&v, &eye(2), 1e-12);
    assert_eq!(matrix_err("inv([1 2; 2 4])"), MatrixError::SingularMatrix);
    assert_eq!(scalar("det([1 2; 2 4])"), 0.0);
    assert_eq!(matrix_err("trace([1 2 3])"), MatrixError::ShapeMismatch);
}

// --- diag ---------------------------------------------------------------------

#[test]
fn diag_builds_and_extracts() {
    let d = m(1, 3, &[1., 2., 3.]).diag(MAX_ELEMENTS).unwrap();
    assert_close(&d, &m(3, 3, &[1., 0., 0., 0., 2., 0., 0., 0., 3.]), 0.0);
    let col = m(3, 1, &[1., 2., 3.]).diag(MAX_ELEMENTS).unwrap();
    assert_eq!(col, d);
    let tall = m(3, 2, &[1., 2., 3., 4., 5., 6.]);
    assert_close(&tall.diag(MAX_ELEMENTS).unwrap(), &m(2, 1, &[1., 4.]), 0.0);
    let wide = m(2, 3, &[1., 2., 3., 4., 5., 6.]);
    assert_close(&wide.diag(MAX_ELEMENTS).unwrap(), &m(2, 1, &[1., 5.]), 0.0);
    assert_eq!(Matrix::scalar(7.).diag(1).unwrap(), Matrix::scalar(7.));
    // diag(diag(v)) round-trips a column.
    assert_close(&d.diag(MAX_ELEMENTS).unwrap(), &m(3, 1, &[1., 2., 3.]), 0.0);
    // A vector of n elements needs n^2 for its diagonal matrix.
    assert_eq!(
        m(1, 4, &[1., 2., 3., 4.]).diag(15),
        Err(MatrixError::ElementLimitExceeded)
    );
    assert!(m(1, 4, &[1., 2., 3., 4.]).diag(16).is_ok());
    let v = run("diag([1 2])").unwrap().unwrap();
    assert_close(&v, &m(2, 2, &[1., 0., 0., 2.]), 0.0);
}

// --- full SVD -----------------------------------------------------------------

fn check_svd(a: &Matrix) {
    let (u, s, vt) = a.svd_full(MAX_ELEMENTS).unwrap();
    let k = a.rows.min(a.cols);
    assert_eq!((u.rows, u.cols), (a.rows, k));
    assert_eq!((s.rows, s.cols), (k, 1));
    assert_eq!((vt.rows, vt.cols), (k, a.cols));
    assert!(s.data.windows(2).all(|w| w[0] >= w[1]));
    assert!(s.data.iter().all(|&x| x >= 0.0));
    assert_close(&s, &a.svd_s().unwrap(), 1e-12);
    let rebuilt = mul(&mul(&u, &s.diag(MAX_ELEMENTS).unwrap()), &vt);
    assert_close(&rebuilt, a, 1e-12);
    assert_close(&mul(&u.transpose(), &u), &eye(k), 1e-12);
    assert_close(&mul(&vt, &vt.transpose()), &eye(k), 1e-12);
}

#[test]
fn svd_full_reconstructs_tall_and_wide() {
    let tall = m(3, 2, &[1., 2., 3., 4., 5., 6.]);
    check_svd(&tall);
    check_svd(&tall.transpose());
    check_svd(&m(2, 2, &[3., 0., 4., 5.]));
}

#[test]
fn svd_full_respects_element_limit() {
    let tall = m(3, 2, &[1., 2., 3., 4., 5., 6.]);
    // U 3x2 + sigma 2 + Vt 2x2 = 6 + 2 + 4 = 12.
    assert_eq!(tall.svd_full(11), Err(MatrixError::ElementLimitExceeded));
    assert!(tall.svd_full(12).is_ok());
}

// --- full symmetric eigen ---------------------------------------------------

#[test]
fn eig_sym_full_residual_and_orthonormality() {
    let a = m(3, 3, &[4., 1., 2., 1., 3., 0., 2., 0., 5.]);
    let (vals, vecs) = a.eig_sym_full(MAX_ELEMENTS).unwrap();
    assert_eq!((vals.rows, vals.cols), (3, 1));
    assert_eq!((vecs.rows, vecs.cols), (3, 3));
    assert!(vals.data.windows(2).all(|w| w[0] <= w[1]));
    assert_close(&vals, &a.eig_sym().unwrap(), 1e-12);
    let av = mul(&a, &vecs);
    let vd = mul(&vecs, &vals.diag(MAX_ELEMENTS).unwrap());
    assert_close(&av, &vd, 1e-10);
    assert_close(&mul(&vecs.transpose(), &vecs), &eye(3), 1e-12);
    // n + n^2 = 12 elements.
    assert_eq!(a.eig_sym_full(11), Err(MatrixError::ElementLimitExceeded));
    assert!(a.eig_sym_full(12).is_ok());
}

#[test]
fn eig_sym_full_rejects_non_symmetric() {
    let ns = m(2, 2, &[1., 2., 3., 4.]);
    assert_eq!(
        ns.eig_sym_full(MAX_ELEMENTS),
        Err(MatrixError::NotSymmetric)
    );
    let rect = m(2, 3, &[1., 2., 3., 4., 5., 6.]);
    assert_eq!(
        rect.eig_sym_full(MAX_ELEMENTS),
        Err(MatrixError::NotSymmetric)
    );
    // The original values-only path keeps its behaviour.
    assert_eq!(ns.eig_sym(), Err(MatrixError::NotSymmetric));
}

// --- pinv / rank / cond -----------------------------------------------------

fn check_penrose(a: &Matrix, p: &Matrix) {
    assert_eq!((p.rows, p.cols), (a.cols, a.rows));
    let tol = 1e-10;
    // A P A = A, P A P = P, (A P)' = A P, (P A)' = P A.
    assert_close(&mul(&mul(a, p), a), a, tol);
    assert_close(&mul(&mul(p, a), p), p, tol);
    let ap = mul(a, p);
    assert_close(&ap.transpose(), &ap, tol);
    let pa = mul(p, a);
    assert_close(&pa.transpose(), &pa, tol);
}

#[test]
fn pinv_satisfies_moore_penrose() {
    let tall = m(3, 2, &[1., 2., 3., 4., 5., 6.]);
    let wide = tall.transpose();
    let deficient = m(3, 3, &[1., 2., 3., 2., 4., 6., 1., 1., 1.]);
    for a in [&tall, &wide, &deficient] {
        check_penrose(a, &a.pinv(None, MAX_ELEMENTS).unwrap());
    }
    // Square nonsingular: pinv is the inverse.
    let sq = m(2, 2, &[4., 7., 2., 6.]);
    assert_close(
        &sq.pinv(None, MAX_ELEMENTS).unwrap(),
        &sq.inv().unwrap(),
        1e-12,
    );
    // Full column rank: pinv(A) * A = I.
    let p = tall.pinv(None, MAX_ELEMENTS).unwrap();
    assert_close(&mul(&p, &tall), &eye(2), 1e-12);
    // The zero matrix pseudo-inverts to the zero matrix of transposed shape.
    let z = m(2, 3, &[0.; 6]).pinv(None, MAX_ELEMENTS).unwrap();
    assert_close(&z, &m(3, 2, &[0.; 6]), 0.0);
    assert_eq!(tall.pinv(None, 5), Err(MatrixError::ElementLimitExceeded));
}

#[test]
fn rank_and_cond_on_tall_wide_deficient_and_zero() {
    let tall = m(3, 2, &[1., 2., 3., 4., 5., 6.]);
    let deficient = m(3, 3, &[1., 2., 3., 2., 4., 6., 1., 1., 1.]);
    let zero = m(2, 3, &[0.; 6]);
    assert_eq!(tall.rank(None).unwrap(), 2);
    assert_eq!(tall.transpose().rank(None).unwrap(), 2);
    assert_eq!(deficient.rank(None).unwrap(), 2);
    assert_eq!(zero.rank(None).unwrap(), 0);
    assert_eq!(eye(4).rank(None).unwrap(), 4);

    let s = tall.svd_s().unwrap();
    let expect = s.data[0] / s.data[1];
    assert!((tall.cond().unwrap() - expect).abs() < 1e-10 * expect);
    assert!((tall.transpose().cond().unwrap() - expect).abs() < 1e-10 * expect);
    assert!((eye(3).cond().unwrap() - 1.0).abs() < TOL);
    // diag(1, 1e-3): cond = 1000.
    let d = m(2, 2, &[1., 0., 0., 1e-3]);
    assert!((d.cond().unwrap() - 1e3).abs() < 1e-8);
    assert_eq!(zero.cond(), Err(MatrixError::SingularMatrix));
    assert_eq!(
        m(2, 2, &[1., 0., 0., 0.]).cond(),
        Err(MatrixError::SingularMatrix)
    );
}

#[test]
fn explicit_tolerance_controls_rank_and_pinv() {
    // Singular values 1 and 1e-3.
    let d = m(2, 2, &[1., 0., 0., 1e-3]);
    assert_eq!(d.rank(None).unwrap(), 2);
    assert_eq!(d.rank(Some(1e-2)).unwrap(), 1);
    assert_eq!(d.rank(Some(2.0)).unwrap(), 0);
    assert_eq!(d.rank(Some(0.0)).unwrap(), 2);
    let p = d.pinv(Some(1e-2), MAX_ELEMENTS).unwrap();
    assert_close(&p, &m(2, 2, &[1., 0., 0., 0.]), 1e-12);
    let full = d.pinv(None, MAX_ELEMENTS).unwrap();
    assert_close(&full, &m(2, 2, &[1., 0., 0., 1e3]), 1e-9);
    for bad in [-1.0, f64::NAN, f64::INFINITY] {
        assert_eq!(d.rank(Some(bad)), Err(MatrixError::InvalidValue));
        assert_eq!(
            d.pinv(Some(bad), MAX_ELEMENTS),
            Err(MatrixError::InvalidValue)
        );
    }
}

#[test]
fn rank_cond_pinv_builtins() {
    assert_eq!(scalar("rank([1 2; 2 4])"), 1.0);
    assert_eq!(scalar("rank([1 0; 0 0.001], 0.01)"), 1.0);
    assert!((scalar("cond([2 0; 0 0.5])") - 4.0).abs() < TOL);
    let p = run("pinv([1 2; 3 4; 5 6])").unwrap().unwrap();
    assert_eq!((p.rows, p.cols), (2, 3));
    let p = run("pinv([1 0; 0 0.001], 0.01)").unwrap().unwrap();
    assert_close(&p, &m(2, 2, &[1., 0., 0., 0.]), 1e-12);
    assert_eq!(matrix_err("rank([1 2], -1)"), MatrixError::InvalidValue);
    assert_eq!(matrix_err("rank([1 2], [1 2])"), MatrixError::ShapeMismatch);
    assert_eq!(matrix_err("cond([1 2; 2 4])"), MatrixError::SingularMatrix);
    assert!(matches!(
        run("rank([1 2], 1, 2)"),
        Err(EvalError::UnknownIdentifier(_))
    ));
}

// --- reductions and elementwise math --------------------------------------

#[test]
fn reductions_cover_every_element() {
    assert_eq!(scalar("sum([1 2; 3 4])"), 10.0);
    assert_eq!(scalar("min([3 -2; 5 4])"), -2.0);
    assert_eq!(scalar("max([3 -2; 5 4])"), 5.0);
    assert_eq!(scalar("sum(7)"), 7.0);
    assert_eq!(matrix_err("sum([10.^308 10.^308])"), MatrixError::InvalidValue);
}

#[test]
fn elementwise_math_and_domain_errors() {
    let v = run("sqrt([0 4 9])").unwrap().unwrap();
    assert_close(&v, &m(1, 3, &[0., 2., 3.]), 0.0);
    let v = run("exp([0 1])").unwrap().unwrap();
    assert_close(&v, &m(1, 2, &[1., std::f64::consts::E]), 1e-15);
    let v = run("ln(exp([0.5 2]))").unwrap().unwrap();
    assert_close(&v, &m(1, 2, &[0.5, 2.]), 1e-14);
    assert_eq!(matrix_err("sqrt([1 -1])"), MatrixError::InvalidValue);
    assert_eq!(matrix_err("ln([1 0])"), MatrixError::InvalidValue);
    assert_eq!(matrix_err("ln(-2)"), MatrixError::InvalidValue);
    assert_eq!(matrix_err("exp(710)"), MatrixError::InvalidValue);
    // exp of large negatives underflows to 0, which is finite.
    assert_eq!(scalar("exp(-1000)"), 0.0);
}

#[test]
fn diag_builtin_respects_notebook_element_limit() {
    let mut nb = Notebook::new(8);
    let err = nb.run_cell("diag([1 2 3])").unwrap_err();
    assert_eq!(err, EvalError::Matrix(MatrixError::ElementLimitExceeded));
    assert!(nb.run_cell("diag([1 2])").is_ok());
}

// --- builtin registry and notebook integration ----------------------------

#[test]
fn builtin_registry_is_additive() {
    assert_eq!(BUILTINS.len(), 19);
    for name in BUILTINS.iter().chain(EXTRA_BUILTINS.iter()) {
        assert!(is_builtin(name), "{name}");
    }
    for name in EXTRA_BUILTINS {
        assert!(!BUILTINS.contains(&name), "{name} duplicated");
    }
    assert!(!is_builtin("A"));
    assert!(!is_builtin("determinant"));
}

#[test]
fn builtin_names_win_over_variables() {
    // A variable named like a builtin is still readable bare, but a call
    // always means the builtin.
    let v = run("sum = [5 6 7]; sum(sum)").unwrap().unwrap();
    assert_eq!(v, Matrix::scalar(18.0));
    let v = run("x = [5 6 7]; x(2)").unwrap().unwrap();
    assert_eq!(v, Matrix::scalar(6.0));
}

#[test]
fn notebook_inputs_cannot_shadow_new_builtins() {
    let book = "schema=matrix-notebook-v1\n%% c\ny = sum(x)\n";
    let x = m(1, 2, &[1., 2.]);
    for name in EXTRA_BUILTINS {
        let mut doc = NotebookDocument::parse(book).unwrap();
        let err = doc.run_with_inputs(&[(name, &x)]).unwrap_err();
        assert!(err.contains("invalid input name"), "{name}: {err}");
    }
    let mut doc = NotebookDocument::parse(book).unwrap();
    doc.run_with_inputs(&[("x", &x)]).unwrap();
    assert_eq!(doc.value("y"), Some(&Matrix::scalar(3.0)));
}

#[test]
fn dense_builtins_trip_the_work_limit() {
    // A 300 x 300 operand fits the element budget, but repeated cubic or SVD
    // work exhausts the 64M-unit script budget.
    let setup = "A = eye(300)\n";
    for call in ["det(A)", "inv(A)", "cond(A)", "rank(A)", "pinv(A)"] {
        let script = format!("{setup}{}", format!("{call}\n").repeat(4));
        let err = run(&script).unwrap_err();
        assert_eq!(
            err,
            EvalError::Syntax("script work limit exceeded".into()),
            "{call}"
        );
    }
}
