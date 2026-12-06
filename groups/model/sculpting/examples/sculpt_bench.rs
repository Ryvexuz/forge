//! Node 3.7 `sculpt_bench` benchmark & interactive presentation gate.

use std::path::PathBuf;
use std::process;
use std::time::Instant;

use sculpt::brush::{SculptDab, apply_dab};
use sculpt::config::SculptConfig;
use sculpt::mesh::SculptMesh;

fn main() {
    let interactive = std::env::args().any(|a| a == "--interactive");
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = SculptConfig::load_from_crate_dir(&crate_dir).expect("load broadsword.toml");

    // Create ~125k face grid (`250 x 250`) to benchmark stroke apply + normal recomputation overhead.
    let mut mesh = SculptMesh::planar_grid(250, 250, 10.0, &cfg).expect("grid");
    let dab = SculptDab {
        x: 0.0,
        y: 0.0,
        z: 0.0,
        radius: 1.5,
        strength: 0.05,
        pressure: 0.8,
        spacing: 0.1,
        stabilizer: 0.5,
        timestamp_us: 1000,
    };
    let t0 = Instant::now();
    let touched = apply_dab(&mut mesh, &dab, &cfg).expect("apply dab");
    let ms = t0.elapsed().as_secs_f64() * 1000.0;

    if interactive {
        eprintln!(
            "sculpt_bench: FAIL --interactive requires live desktop tablet + presented 5M-face window session (measured CPU stroke on {} faces: {ms:.2} ms, touched={touched})",
            mesh.triangles.len()
        );
        process::exit(1);
    }
    println!(
        "sculpt_bench: cpu_ok faces={} touched={touched} elapsed_ms={ms:.2} (5M interactive presentation gate still requires human tablet session)",
        mesh.triangles.len()
    );
}
