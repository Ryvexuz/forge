//! GAP2-07 (b): matrix literals, 1-based indexing, transpose, elementwise
//! operators, numerics bindings and their work/element caps.

use matrix_lang::{EvalError, Matrix, MatrixError, Notebook, NotebookDocument, statements};

const TOL: f64 = 1e-10;

fn eval(nb: &mut Notebook, src: &str) -> Matrix {
    nb.run_cell(src)
        .unwrap_or_else(|e| panic!("{src}: {e}"))
        .expect("value")
}

fn run(src: &str) -> Matrix {
    eval(&mut Notebook::new(131_072), src)
}

fn err(src: &str) -> EvalError {
    let mut nb = Notebook::new(131_072);
    nb.run_cell(src).expect_err(src)
}

fn shape(m: &Matrix, rows: usize, cols: usize, data: &[f64]) {
    assert_eq!((m.rows, m.cols), (rows, cols), "{m:?}");
    assert_eq!(m.data.len(), data.len());
    for (a, b) in m.data.iter().zip(data) {
        assert!((a - b).abs() < TOL, "{:?} vs {data:?}", m.data);
    }
}

#[test]
fn literals_rows_columns_and_concatenation() {
    shape(&run("[1 2; 3 4]"), 2, 2, &[1., 2., 3., 4.]);
    shape(&run("[1, 2, 3]"), 1, 3, &[1., 2., 3.]);
    shape(&run("[1;2;3]"), 3, 1, &[1., 2., 3.]);
    shape(&run("[7]"), 1, 1, &[7.]);
    // MATLAB whitespace rules: a signed term after a space is a new column.
    shape(&run("[1 -2]"), 1, 2, &[1., -2.]);
    shape(&run("[1 - 2]"), 1, 1, &[-1.]);
    shape(&run("[1-2]"), 1, 1, &[-1.]);
    shape(&run("[1 +2]"), 1, 2, &[1., 2.]);
    shape(&run("[ 1 , 2 ]"), 1, 2, &[1., 2.]);
    shape(&run("[.5 1.5]"), 1, 2, &[0.5, 1.5]);
    // Nested scalar expressions and builtin calls inside a literal.
    shape(
        &run("[(1+2) sin(0) 2*pi; cos(0) zeros(1,1) -3]"),
        2,
        3,
        &[3., 0., 2. * std::f64::consts::PI, 1., 0., -3.],
    );
    // Horizontal and vertical concatenation of compatible blocks.
    let mut nb = Notebook::new(131_072);
    eval(&mut nb, "A = [1 2; 3 4]");
    shape(
        &eval(&mut nb, "[A A]"),
        2,
        4,
        &[1., 2., 1., 2., 3., 4., 3., 4.],
    );
    shape(&eval(&mut nb, "[A; 5 6]"), 3, 2, &[1., 2., 3., 4., 5., 6.]);
    shape(
        &eval(&mut nb, "[A [9; 8]]"),
        2,
        3,
        &[1., 2., 9., 3., 4., 8.],
    );
    shape(&eval(&mut nb, "[[1 2] 3]"), 1, 3, &[1., 2., 3.]);
    shape(&eval(&mut nb, "[1 2;]"), 1, 2, &[1., 2.]);
    // Semicolons inside brackets are rows, outside they separate statements.
    let parts: Vec<_> = statements("a = [1 2; 3 4]; b = a' # c; d\ne = 1").collect();
    assert_eq!(parts, ["a = [1 2; 3 4]", "b = a'", "e = 1"]);
    shape(
        &eval(&mut nb, "B = [1 2; 3 4]; C = B'"),
        2,
        2,
        &[1., 3., 2., 4.],
    );
    assert_eq!(nb.vars["B"].data, [1., 2., 3., 4.]);

    for bad in [
        "[A 1]",
        "[A; 1 2 3]",
        "[]",
        "[;]",
        "[1 2",
        "[1,,2]",
        "[1 2]]",
    ] {
        assert!(nb.run_cell(bad).is_err(), "{bad}");
    }
    assert_eq!(
        nb.run_cell("x = [A 1]"),
        Err(EvalError::Matrix(MatrixError::ShapeMismatch))
    );
    assert!(!nb.vars.contains_key("x"));
}

#[test]
fn one_based_indexing_and_out_of_bounds_rejection() {
    let mut nb = Notebook::new(131_072);
    eval(&mut nb, "A = [1 2; 3 4]; v = [10 20 30]; c = [5; 6; 7]");
    shape(&eval(&mut nb, "A(2,1)"), 1, 1, &[3.]);
    shape(&eval(&mut nb, "A(1,2)"), 1, 1, &[2.]);
    // Linear indexing is column-major as in MATLAB.
    shape(&eval(&mut nb, "A(2)"), 1, 1, &[3.]);
    shape(&eval(&mut nb, "A(3)"), 1, 1, &[2.]);
    shape(&eval(&mut nb, "A(:)"), 4, 1, &[1., 3., 2., 4.]);
    shape(&eval(&mut nb, "A(:,2)"), 2, 1, &[2., 4.]);
    shape(&eval(&mut nb, "A(2,:)"), 1, 2, &[3., 4.]);
    shape(&eval(&mut nb, "A(:,:)"), 2, 2, &[1., 2., 3., 4.]);
    shape(&eval(&mut nb, "A([2 1], 2)"), 2, 1, &[4., 2.]);
    shape(&eval(&mut nb, "A([1 4])"), 1, 2, &[1., 4.]);
    shape(&eval(&mut nb, "A([1; 4])"), 2, 1, &[1., 4.]);
    shape(&eval(&mut nb, "v(3)"), 1, 1, &[30.]);
    shape(&eval(&mut nb, "v([3 1])"), 1, 2, &[30., 10.]);
    shape(&eval(&mut nb, "c([3 1])"), 2, 1, &[7., 5.]);
    shape(&eval(&mut nb, "v(1+1) * A(2,2)"), 1, 1, &[80.]);
    shape(&eval(&mut nb, "A()"), 2, 2, &[1., 2., 3., 4.]);

    let oob = |index, extent| EvalError::Matrix(MatrixError::IndexOutOfBounds { index, extent });
    assert_eq!(nb.run_cell("A(3,1)"), Err(oob(3, 2)));
    assert_eq!(nb.run_cell("A(1,3)"), Err(oob(3, 2)));
    assert_eq!(nb.run_cell("A(0,1)"), Err(oob(0, 2)));
    assert_eq!(nb.run_cell("A(5)"), Err(oob(5, 4)));
    assert_eq!(nb.run_cell("A(0)"), Err(oob(0, 4)));
    assert_eq!(nb.run_cell("A(-1)"), Err(oob(-1, 4)));
    assert_eq!(nb.run_cell("v([1 4])"), Err(oob(4, 3)));
    assert_eq!(nb.run_cell("A(:,3)"), Err(oob(3, 2)));
    assert_eq!(
        nb.run_cell("A(1.5)"),
        Err(EvalError::Matrix(MatrixError::InvalidValue))
    );
    assert!(nb.run_cell("A(1,1,1)").is_err());
    // A failed cell commits nothing.
    assert!(nb.run_cell("z = A(1); w = A(9)").is_err());
    assert!(!nb.vars.contains_key("z"));
    // Unknown names keep the original error text; ':' is not a value.
    assert_eq!(
        nb.run_cell("q(1)"),
        Err(EvalError::UnknownIdentifier("q/1".into()))
    );
    assert!(nb.run_cell("sin(:)").is_err());
    assert!(nb.run_cell("x = :").is_err());
    // Builtin names win over variables of the same name.
    eval(&mut nb, "mean = [4 5 6]");
    shape(&eval(&mut nb, "mean([1 2 3])"), 1, 1, &[2.]);
    shape(&eval(&mut nb, "mean"), 1, 3, &[4., 5., 6.]);
}

#[test]
fn transpose_and_elementwise_operators() {
    shape(&run("[1 2 3; 4 5 6]'"), 3, 2, &[1., 4., 2., 5., 3., 6.]);
    shape(&run("[1 2 3].'"), 3, 1, &[1., 2., 3.]);
    shape(&run("[1 2 3]''"), 1, 3, &[1., 2., 3.]);
    let mut nb = Notebook::new(131_072);
    eval(&mut nb, "A = [1 2; 3 4]");
    shape(&eval(&mut nb, "A'*A"), 2, 2, &[10., 14., 14., 20.]);
    shape(&eval(&mut nb, "A*A'"), 2, 2, &[5., 11., 11., 25.]);
    shape(&eval(&mut nb, "(A+1)'"), 2, 2, &[2., 4., 3., 5.]);
    shape(&eval(&mut nb, "A(:,1)'"), 1, 2, &[1., 3.]);

    shape(&run("[1 2 3] .* [4 5 6]"), 1, 3, &[4., 10., 18.]);
    shape(&run("[1 2 3] ./ [4 5 6]"), 1, 3, &[0.25, 0.4, 0.5]);
    shape(&run("[1 2 3] .^ 2"), 1, 3, &[1., 4., 9.]);
    shape(&run("2 .^ [1 2 3]"), 1, 3, &[2., 4., 8.]);
    shape(&run("[1 2].^[3 2]"), 1, 2, &[1., 4.]);
    shape(&run("[2 4]./2"), 1, 2, &[1., 2.]);
    shape(&run("3.*[1 2]"), 1, 2, &[3., 6.]);
    // `*` remains the matrix product, `.*` is elementwise.
    shape(&eval(&mut nb, "A .* A"), 2, 2, &[1., 4., 9., 16.]);
    shape(&eval(&mut nb, "A * A"), 2, 2, &[7., 10., 15., 22.]);
    // MATLAB precedence: power binds tighter than unary minus, left-assoc.
    shape(&run("-2.^2"), 1, 1, &[-4.]);
    shape(&run("2.^-1"), 1, 1, &[0.5]);
    shape(&run("2.^3.^2"), 1, 1, &[64.]);
    shape(&run("1 + 2 .* 3"), 1, 1, &[7.]);
    shape(&run("[1 2]'.^2"), 2, 1, &[1., 4.]);
    // Number lexing is unchanged.
    shape(&run("1.5 + .25"), 1, 1, &[1.75]);
    shape(&run("+3"), 1, 1, &[3.]);

    for bad in [
        "[1 2] .* [1 2 3]",
        "[1 2] ./ [1 0]",
        "[1 2] ./ 0",
        "(-8) .^ 0.5",
        "10 .^ 400",
        "[1 2 3]'*[1 2]'",
    ] {
        assert!(Notebook::new(64).run_cell(bad).is_err(), "{bad}");
    }
}

#[test]
fn decompositions_match_known_answers() {
    // svd([3 0; 4 5]): A'A = [25 20; 20 25] -> sigma = sqrt(45), sqrt(5).
    shape(
        &run("svd_s([3 0; 4 5])"),
        2,
        1,
        &[45f64.sqrt(), 5f64.sqrt()],
    );
    shape(&run("svd_s([1 0 0; 0 2 0])"), 2, 1, &[2., 1.]);
    shape(&run("svd_s([0 -3; 2 0; 0 0])"), 2, 1, &[3., 2.]);

    shape(&run("eig_sym([2 1; 1 2])"), 2, 1, &[1., 3.]);
    let r2 = 2f64.sqrt();
    shape(
        &run("eig_sym([4 1 0; 1 4 1; 0 1 4])"),
        3,
        1,
        &[4. - r2, 4., 4. + r2],
    );
    shape(&run("A = [1 2; 3 4]; eig_sym(A'*A)"), 2, 1, &{
        // Eigenvalues of [10 14; 14 20]: 15 -+ sqrt(221).
        let d = 221f64.sqrt();
        [15. - d, 15. + d]
    });
    assert_eq!(
        err("eig_sym([1 2; 3 4])"),
        EvalError::Matrix(MatrixError::NotSymmetric)
    );
    assert_eq!(
        err("eig_sym([1 2 3])"),
        EvalError::Matrix(MatrixError::NotSymmetric)
    );

    // Exact line fit y = 1 + 2x and an inconsistent system (mean).
    shape(
        &run("lstsq([1 0; 1 1; 1 2; 1 3], [1; 3; 5; 7])"),
        2,
        1,
        &[1., 2.],
    );
    shape(&run("lstsq([1; 1; 1], [1; 2; 6])"), 1, 1, &[3.]);
    // Underdetermined: minimum-norm solution of x1 + x2 = 2.
    shape(&run("lstsq([1 1], [2])"), 2, 1, &[1., 1.]);
    assert_eq!(
        err("lstsq([1 0; 0 1], [1 2])"),
        EvalError::Matrix(MatrixError::ShapeMismatch)
    );

    shape(
        &run("cholesky([4 2; 2 3])"),
        2,
        2,
        &[2., 0., 1., 2f64.sqrt()],
    );
    shape(
        &run("L = cholesky([4 12 -16; 12 37 -43; -16 -43 98]); L*L'"),
        3,
        3,
        &[4., 12., -16., 12., 37., -43., -16., -43., 98.],
    );
    assert_eq!(
        err("cholesky([1 2; 2 1])"),
        EvalError::Matrix(MatrixError::NotPositiveDefinite)
    );
    assert_eq!(
        err("cholesky([1 2 3])"),
        EvalError::Matrix(MatrixError::ShapeMismatch)
    );

    shape(&run("log10([1 10 1000 0.01])"), 1, 4, &[0., 1., 3., -2.]);
    assert_eq!(
        err("log10([1 0])"),
        EvalError::Matrix(MatrixError::InvalidValue)
    );
    assert!(Notebook::new(8).run_cell("log10(-1)").is_err());
    shape(&run("abs([-1 2; -3.5 0])"), 2, 2, &[1., 2., 3.5, 0.]);
}

#[test]
fn fft_packs_real_and_imaginary_rows_and_inverts() {
    // DFT of [1 2 3 4] = [10, -2+2i, -2, -2-2i].
    shape(
        &run("fft([1 2 3 4])"),
        2,
        4,
        &[10., -2., -2., -2., 0., 2., 0., -2.],
    );
    // Column vectors give the same 2 x N layout.
    shape(
        &run("fft([1; 2; 3; 4])"),
        2,
        4,
        &[10., -2., -2., -2., 0., 2., 0., -2.],
    );
    // A unit cosine at bin 1 of 8 samples has X[1] = X[7] = N/2.
    let cos8 = run("n = linspace(0, 7, 8); fft(cos(2 * pi * n / 8))");
    let mut expect = [0.0; 16];
    expect[1] = 4.;
    expect[7] = 4.;
    shape(&cos8, 2, 8, &expect);
    // Non-power-of-two length, no padding.
    let x5 = run("fft([1 0 0 0 0])");
    shape(&x5, 2, 5, &[1., 1., 1., 1., 1., 0., 0., 0., 0., 0.]);
    // Round trip for odd and even lengths.
    for src in [
        "x = [0.5 -1 3 7 2]; y = ifft_real(fft(x)); y - x",
        "x = sin(linspace(0, 6, 64)) .* linspace(1, 2, 64); ifft_real(fft(x)) - x",
        "x = [3]; ifft_real(fft(x)) - x",
    ] {
        let d = run(src);
        assert!(d.data.iter().all(|v| v.abs() < TOL), "{src}: {:?}", d.data);
    }
    shape(
        &run("ifft_real([4 0 0 0; 0 0 0 0])"),
        1,
        4,
        &[1., 1., 1., 1.],
    );
    assert_eq!(
        err("ifft_real([1 2 3])"),
        EvalError::Matrix(MatrixError::ShapeMismatch)
    );
    assert_eq!(
        err("fft([1 2; 3 4])"),
        EvalError::Matrix(MatrixError::ShapeMismatch)
    );
}

#[test]
fn new_operations_respect_work_and_element_limits() {
    let work = |e: EvalError| e.to_string().contains("work limit");
    // A single large decomposition exceeds WORK_LIMIT before it runs.
    for src in [
        "A = eye(300); s = svd_s(A)",
        "A = eye(300); s = eig_sym(A)",
        "A = zeros(300, 300); b = zeros(300, 1); x = lstsq(A, b)",
    ] {
        let mut nb = Notebook::new(131_072);
        assert!(work(nb.run_cell(src).unwrap_err()), "{src}");
        assert!(nb.vars.is_empty(), "{src} committed partial state");
    }
    // Work is cumulative across calls in one cell, and resets per cell.
    let mut nb = Notebook::new(131_072);
    eval(&mut nb, "A = eye(150); s = svd_s(A)");
    assert!(work(
        nb.run_cell("a = svd_s(A); b = svd_s(A); c = svd_s(A); d = svd_s(A); e = svd_s(A)")
            .unwrap_err()
    ));
    assert!(!nb.vars.contains_key("a"));
    let mut nb = Notebook::new(131_072);
    eval(&mut nb, "B = eye(362); cholesky(B)");
    assert!(work(nb.run_cell("cholesky(B); cholesky(B)").unwrap_err()));
    // Many large FFTs exhaust the budget as well.
    let mut nb = Notebook::new(131_072);
    let ffts = vec!["fft(x)"; 40].join("; ");
    assert!(work(
        nb.run_cell(&format!("x = zeros(1, 65536); {ffts}"))
            .unwrap_err()
    ));
    assert!(nb.vars.is_empty());

    // Element caps apply to literals, concatenation, indexing and fft output.
    let limit = EvalError::Matrix(MatrixError::ElementLimitExceeded);
    let mut small = Notebook::new(4);
    assert_eq!(small.run_cell("x = [1 2 3 4 5]"), Err(limit.clone()));
    assert_eq!(small.run_cell("x = [1 2; 3 4; 5 6]"), Err(limit.clone()));
    shape(
        &eval(&mut small, "y = fft([1 2])"),
        2,
        2,
        &[3., -1., 0., 0.],
    );
    assert_eq!(small.run_cell("z = fft([1 2 3])"), Err(limit.clone()));
    // Literal results count toward the live-variable budget like any value.
    assert_eq!(small.run_cell("A = [1 2]"), Err(limit.clone()));
    let mut nb = Notebook::new(8);
    eval(&mut nb, "A = [1 2; 3 4]");
    assert_eq!(nb.run_cell("A([1 2 1 2], [1 2 1 2])"), Err(limit.clone()));
    let mut nb = Notebook::new(131_072);
    assert_eq!(
        nb.run_cell("a = zeros(1, 100000); b = [a a]"),
        Err(limit.clone())
    );
    assert_eq!(nb.run_cell("a = zeros(1, 70000); b = [a; a]"), Err(limit));
    // A long literal is bounded by MAX_BYTES and still charged per element.
    let long = format!("[{}]", vec!["1"; 30_000].join(" "));
    assert_eq!(run(&long).data.len(), 30_000);
    assert!(
        nb.run_cell(&format!("[{}]", vec!["1"; 40_000].join(" ")))
            .is_err()
    );
    // Bracket nesting counts toward the existing depth cap.
    let deep = format!("{}1{}", "[".repeat(25), "]".repeat(25));
    assert!(nb.run_cell(&deep).is_err());
    let ok = format!("{}1{}", "[".repeat(24), "]".repeat(24));
    shape(&run(&ok), 1, 1, &[1.]);
}

#[test]
fn existing_builtins_keep_their_semantics() {
    shape(&run("zeros(2, 3)"), 2, 3, &[0.; 6]);
    shape(&run("eye(2)"), 2, 2, &[1., 0., 0., 1.]);
    shape(&run("linspace(0, 1, 5)"), 1, 5, &[0., 0.25, 0.5, 0.75, 1.]);
    shape(&run("sin(pi / 2)"), 1, 1, &[1.]);
    shape(&run("cos(0)"), 1, 1, &[1.]);
    shape(&run("norm([3 4])"), 1, 1, &[5.]);
    shape(&run("mean([1 2 3 6])"), 1, 1, &[3.]);
    // fft_mag stays single-sided, padded and length-normalised.
    shape(&run("fft_mag([1 1 1 1])"), 1, 3, &[1., 0., 0.]);
    let h = run("fir_lowpass(5, 10, 100)");
    assert_eq!((h.rows, h.cols), (1, 5));
    assert!((h.data.iter().sum::<f64>() - 1.).abs() < TOL);
    shape(&run("conv([1 2 3], [0 1 0])"), 1, 3, &[1., 2., 3.]);
    shape(&run("solve([2 0; 0 4], [2; 8])"), 2, 1, &[1., 2.]);
    // Builtins called through the new syntax still use their old checks.
    assert_eq!(
        err("solve([1 2; 2 4], [1; 1])"),
        EvalError::Matrix(MatrixError::SingularMatrix)
    );
    assert_eq!(err("foo(1)"), EvalError::UnknownIdentifier("foo/1".into()));
}

#[test]
fn documents_accept_literals_and_export_csv() {
    let mut doc = NotebookDocument::parse(
        "schema=matrix-notebook-v1\n%% data plot=y\nA = [1 2; 3 4]; x = A(:, 2)'\ny = [x 5 6]\n",
    )
    .unwrap();
    assert!(doc.outputs_csv().is_none());
    doc.run().unwrap();
    assert_eq!(doc.value("y").unwrap().data, [2., 4., 5., 6.]);
    assert!(doc.plot("data").unwrap().svg.contains("<polyline"));
    assert_eq!(
        doc.outputs_csv().unwrap(),
        "variable,row,col,value\nA,1,1,1\nA,1,2,2\nA,2,1,3\nA,2,2,4\n\
         x,1,1,2\nx,1,2,4\ny,1,1,2\ny,1,2,4\ny,1,3,5\ny,1,4,6\n"
    );
    assert_eq!(doc.values().count(), 3);
    assert_eq!(doc.plots().map(|(k, _)| k).collect::<Vec<_>>(), ["data"]);
}
