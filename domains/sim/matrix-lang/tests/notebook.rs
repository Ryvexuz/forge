use matrix_lang::{
    Matrix, MatrixError, Notebook, NotebookDocument, TUTORIAL, conv1d_same, fft_magnitude,
};
use std::f64::consts::TAU;

fn close(actual: &[f64], expected: &[f64]) {
    assert_eq!(actual.len(), expected.len());
    for (i, (&a, &e)) in actual.iter().zip(expected).enumerate() {
        assert!((a - e).abs() < 1e-9, "index {i}: {a} vs {e}");
    }
}

#[test]
fn single_sided_endpoints_and_padded_bin_spacing() {
    close(&fft_magnitude(&[3.; 4]), &[3., 0., 0.]);
    close(&fft_magnitude(&[1., -1., 1., -1.]), &[0., 0., 1.]);
    close(
        &fft_magnitude(&[2., -1., 3., 4., -1.]),
        &[
            1.4,
            2.0596977885412775,
            2.1540659228538015,
            2.6377348274377717,
            0.2,
        ],
    );
}

#[test]
fn asymmetric_filters_use_centered_linear_convolution() {
    let x = [1., 2., 3., 4., 5.];
    close(&conv1d_same(&x, &[1., -2., 4.]), &[0., 3., 6., 9., 6.]);
    // Keep indices 2..7 of [1,0,3,9,15,15,32,15].
    close(
        &conv1d_same(&x, &[1., -2., 4., 3.]),
        &[3., 9., 15., 15., 32.],
    );
}

#[test]
fn dense_product_solve_and_shape_controls() {
    let make = |r, c, data| Matrix::from_vec(r, c, data, 100).unwrap();
    let a = make(2, 3, vec![1., 2., 3., -1., 0., 4.]);
    let b = make(3, 2, vec![3., -1., 5., 2., -1., 0.]);
    let product = a.matmul(&b).unwrap();
    close(&product.data, &[10., 3., -7., 1.]);
    let solution = product.solve(&make(2, 1, vec![11., -17.])).unwrap();
    close(&solution.data, &[2., -3.]);
    let huge = Matrix::zeros(500, 1, 500).unwrap();
    assert_eq!(
        huge.matmul(&Matrix::zeros(1, 500, 500).unwrap()),
        Err(MatrixError::ElementLimitExceeded)
    );
    let malformed = Matrix {
        rows: 2,
        cols: 2,
        data: vec![1.],
    };
    assert_eq!(product.matmul(&malformed), Err(MatrixError::ShapeMismatch));
    assert_eq!(malformed.solve(&solution), Err(MatrixError::ShapeMismatch));
}

#[test]
fn cells_are_atomic_and_script_cost_is_bounded() {
    let mut nb = Notebook::new(32);
    nb.run_cell("x=4 # ignore; x=7").unwrap();
    for bad in [
        "x=9; missing",
        "y=eye(2.4)",
        "1x=5",
        "pi=1",
        "y=fir_lowpass(99999999999,1,4)",
        "y=fir_lowpass(4,1,0)",
        "y=fir_lowpass(4,2,4)",
        "y=conv(eye(2),eye(2))",
        "y=fft_mag(eye(2))",
        "y=zeros(6,1)*zeros(1,6)",
        "y=zeros(4,4); z=zeros(4,4)",
        "y=0/0",
        "y=mean(1,2,3,4)",
    ] {
        assert!(nb.run_cell(bad).is_err(), "{bad}");
        assert_eq!(nb.vars.len(), 1);
        assert_eq!(nb.vars["x"].data, [4.]);
    }
    let deep = format!("{}1{}", "(".repeat(25), ")".repeat(25));
    assert!(nb.run_cell(&deep).is_err());
    let mut nb = Notebook::new(131072);
    assert!(
        nb.run_cell("x=zeros(1,10000); y=conv(x,x)")
            .unwrap_err()
            .to_string()
            .contains("work limit")
    );
    assert!(nb.vars.is_empty());
    let huge = "9".repeat(200);
    assert!(nb.run_cell(&format!("{huge} * {huge}")).is_err());
}

#[test]
fn format_and_plot_errors_publish_no_partial_results() {
    for bad in [
        "schema=matrix-notebook-v3\n%% m\na=1",
        "%% missing\na=2",
        "schema=matrix-notebook-v1\n%% a\nx=1\n%% a\ny=2",
        "schema=matrix-notebook-v1\n%% a plot=1x\nx=1",
        "schema=matrix-notebook-v1\n%% x\n",
        "schema=matrix-notebook-v1\n%% x\nz=4\0",
    ] {
        assert!(NotebookDocument::parse(bad).is_err());
    }
    assert!(NotebookDocument::parse(&format!("{TUTORIAL}{}", " ".repeat(65536))).is_err());
    for bad in ["q=unknown", "q=eye(2)", "q=zeros(1,4097)", "q=4", "other=7"] {
        let mut doc = NotebookDocument::parse(&format!(
            "schema=matrix-notebook-v1\n%% a\nx=8\n%% b plot=q\n{bad}"
        ))
        .unwrap();
        let err = doc.run().unwrap_err();
        assert!(err.contains("b:"), "{err}");
        assert!(doc.value("x").is_none() && doc.plot("b").is_none());
    }
}

#[test]
fn tutorial_references_then_edit_reload_and_fail_closed() {
    let mut doc = NotebookDocument::parse(TUTORIAL).unwrap();
    doc.run().unwrap();
    let original = doc.write();
    let signal = &doc.value("sig").unwrap().data;
    let filtered = &doc.value("clean").unwrap().data;
    assert_eq!(signal.len(), 1024);
    // Direct DFT at every nonnegative frequency, independent of the FFT backend.
    for (samples, output) in [(signal, "mag_in"), (filtered, "mag_out")] {
        let expected: Vec<_> = (0..=512)
            .map(|k| {
                let (mut a, mut b) = (0., 0.);
                for (j, x) in samples.iter().enumerate() {
                    let (s, c) = (TAU * (k * j) as f64 / 1024.).sin_cos();
                    a += x * c;
                    b += x * s;
                }
                a.hypot(b) / if k == 0 || k == 512 { 1024. } else { 512. }
            })
            .collect();
        close(&doc.value(output).unwrap().data, &expected);
    }
    let mag = &doc.value("mag_out").unwrap().data;
    assert!((20.0 * mag[50].log10() + 0.0340408242).abs() < 1e-8);
    assert!((20.0 * (mag[220] / 0.8).log10() + 63.2376467638).abs() < 1e-8);
    let before = doc.plot("filter").unwrap().clone();
    assert_eq!((before.width, before.height), (400, 180));
    let peak = |rgba: &[u8], x: usize| (0..180).find(|y| rgba[(y * 400 + x) * 4 + 1] > 70).unwrap();
    assert!((9..=11).contains(&peak(&before.rgba, 47)));
    assert!((168..=170).contains(&peak(&before.rgba, 173)));
    // 170 - 160 * 0.8 = 42 px for the input tone, before filtering.
    assert!((41..=43).contains(&peak(&doc.plot("source").unwrap().rgba, 173)));
    assert!(doc.edit("filter", "x=1\n%% surprise\nmag_out=5").is_err());
    assert!(doc.edit("missing", "x=1").is_err());
    assert_eq!(doc.write(), original);
    assert_eq!(doc.plot("filter"), Some(&before));
    doc.edit(
        "filter",
        "h=fir_lowpass(65,245,fs); clean=conv(sig,h); mag_out=fft_mag(clean)",
    )
    .unwrap();
    assert!(doc.value("mag_out").is_none() && doc.plot("filter").is_none());
    doc.run().unwrap();
    assert!((42..=45).contains(&peak(&doc.plot("filter").unwrap().rgba, 173)));
    assert!(doc.value("mag_out").unwrap().data[220] > 0.78);
    let mut fresh = NotebookDocument::parse(&doc.write()).unwrap();
    assert!(fresh.value("h").is_none() && fresh.plot("source").is_none());
    fresh.run().unwrap();
    for name in ["fs", "t", "sig", "mag_in", "h", "clean", "mag_out"] {
        assert_eq!(fresh.value(name).unwrap(), doc.value(name).unwrap());
    }
    for cell in ["source", "filter"] {
        assert_eq!(fresh.plot(cell).unwrap(), doc.plot(cell).unwrap());
    }
    doc.edit("source", "mag_in=linspace(0,1,5)").unwrap();
    assert!(doc.value("clean").is_none() && doc.plot("filter").is_none());
    assert!(doc.run().unwrap_err().contains("fs"));
    assert!(doc.value("mag_in").is_none() && doc.plot("source").is_none());
}
