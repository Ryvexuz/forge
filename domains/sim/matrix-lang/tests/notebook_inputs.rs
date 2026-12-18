//! `NotebookDocument::run_with_inputs`: caller-named input matrices.
use matrix_lang::{MAX_ELEMENTS, MAX_INPUT_NAME_BYTES, Matrix, NotebookDocument};

const BOOK: &str = "schema=matrix-notebook-v1
%% stats plot=y
y = gain * x
avg = mean(y)
%% spectrum
mag = fft_mag(y)
back = ifft_real(fft(y))
";

fn row(data: Vec<f64>) -> Matrix {
    let n = data.len();
    Matrix::from_vec(1, n, data, n).unwrap()
}

fn assert_empty(doc: &NotebookDocument) {
    assert!(doc.value("y").is_none());
    assert!(doc.value("x").is_none());
    assert!(doc.plot("stats").is_none());
    assert_eq!(doc.values().count(), 0);
    assert_eq!(doc.plots().count(), 0);
    assert!(doc.outputs_csv().is_none());
}

#[test]
fn inputs_feed_cells_and_never_reach_the_saved_source() {
    let mut doc = NotebookDocument::parse(BOOK).unwrap();
    let x = row((0..64).map(f64::from).collect());
    let gain = Matrix::scalar(3.0);
    doc.run_with_inputs(&[("x", &x), ("gain", &gain)]).unwrap();

    let y = doc.value("y").unwrap();
    assert_eq!((y.rows, y.cols), (1, 64));
    for (k, v) in y.data.iter().enumerate() {
        assert_eq!(*v, 3.0 * k as f64);
    }
    assert!((doc.value("avg").unwrap().data[0] - 94.5).abs() < 1e-12);
    let mag = &doc.value("mag").unwrap().data;
    assert_eq!(mag.len(), 33);
    assert!((mag[0] - 94.5).abs() < 1e-10);
    for (b, e) in doc.value("back").unwrap().data.iter().zip(&y.data) {
        assert!((b - e).abs() < 1e-10);
    }
    // Inputs are visible as outputs of this run.
    assert_eq!(doc.value("x"), Some(&x));
    assert_eq!(doc.value("gain"), Some(&gain));
    let plot = doc.plot("stats").unwrap();
    assert_eq!((plot.width, plot.height), (400, 180));
    assert_eq!(plot.rgba.len(), 400 * 180 * 4);
    let csv = doc.outputs_csv().unwrap();
    assert!(csv.starts_with("variable,row,col,value\navg,1,1,94.5\nback,1,1,"));
    assert!(csv.contains("\ngain,1,1,3\n"));
    assert!(csv.contains("\nx,1,64,63\n"));
    assert!(csv.contains("\ny,1,64,189\n"));

    // Inputs are ephemeral: the saved source is unchanged and a plain run
    // starts empty again.
    assert_eq!(doc.write(), BOOK);
    let err = doc.run().unwrap_err();
    assert!(err.starts_with("stats: "), "{err}");
    assert_empty(&doc);
}

#[test]
fn run_without_inputs_is_unchanged() {
    let source = "schema=matrix-notebook-v1\n%% a plot=v\nv = linspace(0, 1, 5)\n";
    let mut plain = NotebookDocument::parse(source).unwrap();
    let mut empty_inputs = NotebookDocument::parse(source).unwrap();
    plain.run().unwrap();
    empty_inputs.run_with_inputs(&[]).unwrap();
    assert_eq!(plain.outputs_csv(), empty_inputs.outputs_csv());
    assert_eq!(plain.plot("a"), empty_inputs.plot("a"));
}

#[test]
fn rejects_bad_names_shapes_and_values() {
    let mut doc = NotebookDocument::parse(BOOK).unwrap();
    let ok = row(vec![1.0, 2.0]);
    let one = Matrix::scalar(1.0);
    for name in ["", "1x", "x y", "pi", "fft", "mean", "a-b"] {
        let err = doc.run_with_inputs(&[(name, &ok)]).unwrap_err();
        assert!(err.contains("invalid input name"), "{name:?}: {err}");
    }
    let err = doc.run_with_inputs(&[("x", &ok), ("x", &ok)]).unwrap_err();
    assert!(err.contains("duplicate input x"), "{err}");

    let malformed = Matrix {
        rows: 2,
        cols: 2,
        data: vec![1.0],
    };
    let empty = Matrix {
        rows: 0,
        cols: 3,
        data: vec![],
    };
    let overflow = Matrix {
        rows: usize::MAX,
        cols: 2,
        data: vec![1.0],
    };
    for (bad, msg) in [
        (&malformed, "dimension"),
        (&empty, "dimension"),
        (&overflow, "max_elements"),
    ] {
        let err = doc
            .run_with_inputs(&[("x", bad), ("gain", &one)])
            .unwrap_err();
        assert!(err.starts_with("input x: ") && err.contains(msg), "{err}");
    }
    for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let bad = Matrix {
            rows: 1,
            cols: 2,
            data: vec![1.0, v],
        };
        let err = doc
            .run_with_inputs(&[("x", &bad), ("gain", &one)])
            .unwrap_err();
        assert!(err.contains("non-finite"), "{err}");
    }
}

#[test]
fn inputs_count_against_the_element_budget() {
    // The notebook budget is 131072 elements in total.
    let book = "schema=matrix-notebook-v1\n%% a\nz = zeros(1, 72)\n";
    let mut doc = NotebookDocument::parse(book).unwrap();
    let half = row(vec![0.5; 65_536]);
    let err = doc
        .run_with_inputs(&[("a", &half), ("b", &half), ("c", &Matrix::scalar(1.0))])
        .unwrap_err();
    assert!(
        err.contains("input c: inputs exceed the element budget"),
        "{err}"
    );
    assert_empty(&doc);

    // Inputs that fit leave the notebook only what remains of the budget.
    let big = row(vec![0.5; 131_000]);
    doc.run_with_inputs(&[("a", &big)]).unwrap();
    assert_eq!(doc.value("z").unwrap().data.len(), 72);
    let err = doc
        .run_with_inputs(&[("a", &big), ("b", &Matrix::scalar(1.0))])
        .unwrap_err();
    assert!(
        err.starts_with("a: ") && err.contains("max_elements"),
        "{err}"
    );
    assert_empty(&doc);
}

#[test]
fn failures_leave_no_stale_outputs() {
    let mut doc = NotebookDocument::parse(BOOK).unwrap();
    let x = row((0..16).map(f64::from).collect());
    let gain = Matrix::scalar(2.0);
    doc.run_with_inputs(&[("x", &x), ("gain", &gain)]).unwrap();
    assert!(doc.plot("stats").is_some());

    // Rejected input.
    let nan = row(vec![1.0, 2.0]);
    let nan = Matrix {
        data: vec![nan.data[0], f64::NAN],
        ..nan
    };
    doc.run_with_inputs(&[("x", &nan), ("gain", &gain)])
        .unwrap_err();
    assert_empty(&doc);

    // Evaluation failure in a later cell after an earlier cell succeeded.
    doc.run_with_inputs(&[("x", &x), ("gain", &gain)]).unwrap();
    let short = Matrix::scalar(5.0);
    let err = doc
        .run_with_inputs(&[("x", &short), ("gain", &gain)])
        .unwrap_err();
    assert!(err.starts_with("stats: "), "{err}"); // a 1-sample plot is rejected
    assert_empty(&doc);

    doc.run_with_inputs(&[("x", &x), ("gain", &gain)]).unwrap();
    let err = doc.run_with_inputs(&[("x", &x)]).unwrap_err();
    assert!(err.contains("gain"), "{err}");
    assert_empty(&doc);

    // Explicit clear.
    doc.run_with_inputs(&[("x", &x), ("gain", &gain)]).unwrap();
    doc.clear_outputs();
    assert_empty(&doc);
}

#[test]
fn reopened_notebook_reproduces_outputs() {
    let dir = std::env::temp_dir().join(format!("matrix-lang-inputs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("analysis.book");
    let _ = std::fs::remove_file(&path);
    let x = row((0..32).map(|k| f64::from(k) * 0.25).collect());
    let gain = Matrix::scalar(-1.5);

    let mut first = NotebookDocument::parse(BOOK).unwrap();
    first
        .run_with_inputs(&[("x", &x), ("gain", &gain)])
        .unwrap();
    first.save(&path).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), BOOK);

    let mut reopened = NotebookDocument::load(&path).unwrap();
    assert_empty(&reopened);
    reopened
        .run_with_inputs(&[("x", &x), ("gain", &gain)])
        .unwrap();
    assert_eq!(reopened.outputs_csv(), first.outputs_csv());
    assert_eq!(reopened.plot("stats"), first.plot("stats"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn input_names_and_sizes_are_bounded_before_copying() {
    assert_eq!((MAX_ELEMENTS, MAX_INPUT_NAME_BYTES), (131_072, 64));
    let mut doc = NotebookDocument::parse(BOOK).unwrap();
    let x = row((0..16).map(f64::from).collect());
    let gain = Matrix::scalar(2.0);
    let full = row(vec![1.0; MAX_ELEMENTS]);

    // A 65537-byte name on a full-budget matrix would put over 8 GiB of names
    // in the CSV. It is rejected up front, with a short message.
    let huge = "a".repeat(65_537);
    doc.run_with_inputs(&[("x", &x), ("gain", &gain)]).unwrap();
    let err = doc.run_with_inputs(&[(&huge, &full)]).unwrap_err();
    assert_eq!(err, "invalid input name: 65537 bytes exceeds 64");
    assert_empty(&doc);

    // The limit is exact, and a name over it fails even after valid inputs.
    let at = format!("n{}", "_".repeat(MAX_INPUT_NAME_BYTES - 1));
    let over = format!("{at}x");
    doc.run_with_inputs(&[("x", &x), ("gain", &gain)]).unwrap();
    let err = doc
        .run_with_inputs(&[("x", &x), ("gain", &gain), (&over, &x)])
        .unwrap_err();
    assert_eq!(err, "invalid input name: 65 bytes exceeds 64");
    assert_empty(&doc);
    doc.run_with_inputs(&[("x", &x), ("gain", &gain), (&at, &x)])
        .unwrap();
    assert_eq!(doc.value(&at).unwrap(), &x);
    let csv = doc.outputs_csv().unwrap();
    assert_eq!(csv.lines().filter(|l| l.starts_with(&at)).count(), 16);

    // Oversized or inconsistent matrices are rejected by their declared size,
    // before their data is copied.
    let oversized = row(vec![1.0; MAX_ELEMENTS + 1]);
    let lying = Matrix {
        rows: 1,
        cols: 2,
        data: vec![1.0; MAX_ELEMENTS + 1],
    };
    for (bad, msg) in [
        (&oversized, "input x: matrix size exceeds max_elements"),
        (&lying, "input x: matrix dimension mismatch"),
    ] {
        doc.run_with_inputs(&[("x", &x), ("gain", &gain)]).unwrap();
        let err = doc
            .run_with_inputs(&[("gain", &gain), ("x", bad)])
            .unwrap_err();
        assert_eq!(err, msg);
        assert_empty(&doc);
    }

    // A full-budget input fits exactly; one more element anywhere does not.
    let book = "schema=matrix-notebook-v1\n%% a\ns = mean(big)\n";
    let mut sum = NotebookDocument::parse(book).unwrap();
    let err = sum.run_with_inputs(&[("big", &full)]).unwrap_err();
    assert!(err.starts_with("a: "), "{err}"); // `s` has no room left
    let err = sum
        .run_with_inputs(&[("big", &full), ("one", &Matrix::scalar(1.0))])
        .unwrap_err();
    assert_eq!(err, "input one: inputs exceed the element budget");
    assert_eq!(sum.values().count(), 0);
}
