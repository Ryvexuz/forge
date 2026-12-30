//! Writes the scenes of the engine comparison and judges what came out. See bench/README.md.
//!
//!   parity_bench dump <dir>
//!   parity_bench judge <scene> <poses-file>

#[path = "../bench/scene.rs"]
#[allow(dead_code)]
mod scene;

use std::io::Read;

use scene::{Analyzer, Scene};

fn judge(scene: &Scene, path: &str) -> scene::Quality {
    let mut file = std::io::BufReader::new(std::fs::File::open(path).expect("open poses"));
    let mut frame = vec![0u8; scene.bodies.len() * 28];
    let mut analyzer = Analyzer::new(scene);
    let mut last = Vec::new();
    while file.read_exact(&mut frame).is_ok() {
        let f = |i: usize| f32::from_le_bytes(frame[4 * i..4 * i + 4].try_into().unwrap());
        last = (0..scene.bodies.len())
            .map(|b| {
                let i = 7 * b;
                (
                    [f(i), f(i + 1), f(i + 2)],
                    [f(i + 3), f(i + 4), f(i + 5), f(i + 6)],
                )
            })
            .collect();
        analyzer.sample(&last);
    }
    analyzer.finish(&last)
}

fn report(quality: &scene::Quality) -> String {
    format!(
        "pen_max_m={:.4} pen_end_m={:.4} joint_err_m={:.4} drift_m={:.4} escaped={}",
        quality.penetration,
        quality.final_penetration,
        quality.joint_error,
        quality.drift,
        quality.escaped
    )
}

/// A scene by name, or from a file that ends in `.scene`.
fn load(name: &str) -> Scene {
    if name.ends_with(".scene") {
        let text = std::fs::read_to_string(name).expect("read scene");
        Scene::read(&text).expect("a scene of boxes and hulls")
    } else {
        Scene::build(name).expect("unknown scene")
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["dump", dir] => {
            for name in scene::SCENES {
                let text = Scene::build(name).expect("scene").write();
                std::fs::write(format!("{dir}/{name}.scene"), text).expect("write scene");
            }
        }
        ["judge", name, poses] => {
            let scene = load(name);
            println!("{}", report(&judge(&scene, poses)));
        }
        _ => {
            eprintln!("usage: parity_bench dump <dir> | judge <scene> <poses>");
            std::process::exit(2);
        }
    }
}
