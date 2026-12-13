use std::fs;
use std::path::PathBuf;

use matrix_lang::{MatrixLangConfig, NotebookDocument, TUTORIAL};

fn main() -> Result<(), String> {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = MatrixLangConfig::load_from_crate_dir(&crate_dir).map_err(|e| e.to_string())?;
    let root = std::env::var_os("FORGE_SCRATCH_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            crate_dir
                .ancestors()
                .nth(5)
                .map(|root| root.join("scratch"))
        })
        .ok_or("set FORGE_SCRATCH_DIR to a writable directory")?;
    let out_dir = root.join(&cfg.artifact_subdir);
    fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
    let path = out_dir.join("tutorial.book");
    NotebookDocument::parse(TUTORIAL)?.save(&path)?;
    let mut nb = NotebookDocument::load(&path)?;
    nb.run()?;

    let mag_in = &nb.value("mag_in").ok_or("no input spectrum")?.data;
    let mag_out = &nb.value("mag_out").ok_or("no output spectrum")?.data;
    if mag_in.len() != 513 || mag_out.len() != 513 {
        return Err("unexpected spectrum size".into());
    }
    let pass_db = 20.0 * (mag_out[50] / mag_in[50]).log10();
    let stop_atten_db = -20.0 * (mag_out[220].max(1e-12) / mag_in[220]).log10();
    if !(pass_db.abs() <= cfg.passband_db_tol && stop_atten_db >= cfg.stopband_min_atten_db) {
        return Err(format!(
            "unexpected response at 50 and 220 Hz: {pass_db}, {stop_atten_db} dB"
        ));
    }
    for (cell, file) in [("source", "input"), ("filter", "spectrum")] {
        let plot = nb.plot(cell).ok_or("no plot")?;
        fs::write(out_dir.join(format!("{file}.svg")), &plot.svg).map_err(|e| e.to_string())?;
        fs::write(out_dir.join(format!("{file}.rgba")), &plot.rgba).map_err(|e| e.to_string())?;
    }
    println!(
        "matrix_notebook_check: ok pass50_db={pass_db:.3} stop220_atten_db={stop_atten_db:.2}"
    );
    Ok(())
}
