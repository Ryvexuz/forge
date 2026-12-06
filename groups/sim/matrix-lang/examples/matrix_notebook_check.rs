use std::fs;
use std::path::PathBuf;

use matrix_lang::{render_svg_line_plot, MatrixLangConfig, Notebook};

fn main() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = MatrixLangConfig::load_from_crate_dir(&crate_dir).expect("load config");
    let mut nb = Notebook::new(cfg.max_elements);
    nb.run_cell("
        t = linspace(0, 1.0 - 1.0/1024, 1024)
        sig = sin(2 * pi * 50 * t) + 0.8 * sin(2 * pi * 220 * t)
        mag_in = fft_mag(sig)
        h = fir_lowpass(65, 110, 1024)
        clean = conv(sig, h)
        mag_out = fft_mag(clean)
    ").expect("run tutorial");

    let mag_in = &nb.vars["mag_in"].data;
    let mag_out = &nb.vars["mag_out"].data;
    let pass_db = 20.0 * (mag_out[50] / mag_in[50]).log10();
    let stop_atten_db = -20.0 * (mag_out[220].max(1e-12) / mag_in[220]).log10();
    let svg = render_svg_line_plot(mag_out, 400, 180);

    let out_dir = crate_dir.join("..").join("..").join("..").join("..").join("scratch").join(&cfg.artifact_subdir);
    fs::create_dir_all(&out_dir).expect("mkdir");
    fs::write(out_dir.join("spectrum.svg"), &svg).expect("write svg");

    println!("matrix_notebook_check: ok pass50_db={pass_db:.3} stop220_atten_db={stop_atten_db:.2}");
}
