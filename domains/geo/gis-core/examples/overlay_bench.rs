//! Overlay benchmark against optional GEOS-backed GDAL on identical inputs.

use std::env;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use gis_core::overlay::{MultiPolygon, Polygon, intersection, union};

fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> MultiPolygon {
    MultiPolygon::from_polygon(
        Polygon::from_exterior(&[[x0, y0], [x1, y0], [x1, y1], [x0, y1]]).unwrap(),
    )
}

fn geos_lib() -> Option<PathBuf> {
    let home = env::var("HOME").unwrap_or_default();
    let root = env::var_os("FORGE_PROJ_GDAL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(home)
                .join(".local/share/broadsword-sdk/proj-gdal-9.9.0-3.13.3-linux-x86_64")
        });
    let lib = root.join("lib/libgdal.so.39");
    lib.is_file().then_some(lib)
}

fn main() {
    let a = rect(0.0, 0.0, 2.0, 2.0);
    let b = rect(1.0, 1.0, 3.0, 3.0);
    let n = 2_000;
    let start = Instant::now();
    let mut acc = 0.0;
    for _ in 0..n {
        acc += union(&a, &b).unwrap().area();
        acc += intersection(&a, &b).unwrap().area();
    }
    let owned_ms = start.elapsed().as_secs_f64() * 1e3;
    println!("owned overlay: {n} union+intersection pairs in {owned_ms:.3} ms (checksum {acc:.6})");

    if let Some(lib) = geos_lib() {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/gdal_geos_oracle.py");
        let libdir = lib.parent().unwrap();
        let start = Instant::now();
        let mut geos_acc = 0.0;
        for _ in 0..n {
            for op in ["union", "intersection"] {
                let out = Command::new("python3")
                    .args([
                        "-I",
                        script.to_str().unwrap(),
                        "--lib",
                        lib.to_str().unwrap(),
                        "--libdir",
                        libdir.to_str().unwrap(),
                        "--op",
                        op,
                        "--a",
                        "POLYGON ((0 0, 2 0, 2 2, 0 2, 0 0))",
                        "--b",
                        "POLYGON ((1 1, 3 1, 3 3, 1 3, 1 1))",
                    ])
                    .env("LD_LIBRARY_PATH", libdir)
                    .output()
                    .expect("oracle");
                geos_acc += String::from_utf8_lossy(&out.stdout)
                    .trim()
                    .parse::<f64>()
                    .unwrap_or(0.0);
            }
        }
        let geos_ms = start.elapsed().as_secs_f64() * 1e3;
        println!(
            "GEOS-backed GDAL via Python oracle: {n} pairs in {geos_ms:.3} ms (checksum {geos_acc:.6})"
        );
        println!(
            "note: oracle timings include process spawn; use in-process numbers for the owned path"
        );
    } else {
        println!("GEOS-backed GDAL SDK not found; owned timings only");
    }
}
