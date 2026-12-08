use std::path::PathBuf;

use matrix_lang::{
    render_svg_line_plot, ConfigError, EvalError, Matrix, MatrixError, MatrixLangConfig, Notebook,
};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn matrix_lang_inventory_and_rejections() {
    let cfg = MatrixLangConfig::load_from_crate_dir(&crate_dir()).unwrap();
    assert_eq!(cfg.max_elements, 131072);
    assert_eq!(MatrixLangConfig::parse_toml_str("bad"), Err(ConfigError::MalformedLine(1)));
}

#[test]
fn matrix_linear_algebra_solve_reference() {
    let cfg = MatrixLangConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let a = Matrix::from_vec(3, 3, vec![3.0, 2.0, -1.0, 2.0, -2.0, 4.0, -1.0, 0.5, -1.0], cfg.max_elements).unwrap();
    let b = Matrix::from_vec(3, 1, vec![1.0, -2.0, 0.0], cfg.max_elements).unwrap();
    let x = a.solve(&b).unwrap();
    assert!((x.data[0] - 1.0).abs() <= cfg.solve_tol);
    assert!((x.data[1] - (-2.0)).abs() <= cfg.solve_tol);
    assert!((x.data[2] - (-2.0)).abs() <= cfg.solve_tol);
}

#[test]
fn matrix_notebook_signal_processing_tutorial() {
    let cfg = MatrixLangConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut nb = Notebook::new(cfg.max_elements);
    // MATLAB signal processing tutorial: 1024 Hz sampling for 1.0 s -> bin k == frequency Hz!
    nb.run_cell("
        n = 1024
        t = linspace(0, 1.0 - 1.0/1024, 1024)
        sig = sin(2 * pi * 50 * t) + 0.8 * sin(2 * pi * 220 * t)
        mag_in = fft_mag(sig)
    ").unwrap();
    nb.run_cell("
        h = fir_lowpass(65, 110, 1024)
        clean = conv(sig, h)
        mag_out = fft_mag(clean)
    ").unwrap();

    let mag_in = &nb.vars["mag_in"].data;
    let mag_out = &nb.vars["mag_out"].data;
    assert!(mag_in[50] > 0.90 && mag_in[220] > 0.70);

    let pass_db = 20.0 * (mag_out[50] / mag_in[50]).log10();
    let stop_atten_db = -20.0 * (mag_out[220].max(1e-12) / mag_in[220]).log10();
    assert!(pass_db.abs() <= cfg.passband_db_tol, "passband gain drift {pass_db} dB");
    assert!(stop_atten_db >= cfg.stopband_min_atten_db, "stopband atten {stop_atten_db} dB");

    let svg = render_svg_line_plot(mag_out, 320, 160);
    assert!(svg.contains("<svg") && svg.contains("<polyline"));
}

#[test]
fn matrix_notebook_cell_state_and_errors() {
    let cfg = MatrixLangConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut nb = Notebook::new(cfg.max_elements);
    nb.run_cell("a = 3.0; b = a * 4.0").unwrap();
    let r = nb.run_cell("b + 2.0").unwrap().unwrap();
    assert!((r.data[0] - 14.0).abs() < 1e-12);
    assert!(matches!(nb.run_cell("missing_var + 1"), Err(EvalError::UnknownIdentifier(_))));
}

#[test]
fn matrix_rejects_singular_and_dimension_mismatch() {
    let cfg = MatrixLangConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let s = Matrix::from_vec(2, 2, vec![1.0, 2.0, 2.0, 4.0], cfg.max_elements).unwrap();
    let b = Matrix::from_vec(2, 1, vec![1.0, 1.0], cfg.max_elements).unwrap();
    assert_eq!(s.solve(&b), Err(MatrixError::SingularMatrix));

    let m = Matrix::from_vec(2, 3, vec![1.0; 6], cfg.max_elements).unwrap();
    assert_eq!(m.matmul(&m), Err(MatrixError::ShapeMismatch));
}
