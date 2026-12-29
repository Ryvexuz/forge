//! Benchmark for `agent-model` hot paths: faceted CSG (`eval` with boxes + holes),
//! and CPU 4-view orthographic software rasterizer (`preview::render`).

use std::hint::black_box;
use std::time::Instant;

use agent_model::preview::{PreviewOptions, Scene, render};
use agent_model::{BrepBackend, EvalOptions, ModelSession, SessionConfig};

fn bench_fn<F: FnMut() -> usize>(name: &str, iters: usize, mut f: F) {
    black_box(f());
    let mut times_us = Vec::with_capacity(iters);
    let mut chk = 0usize;
    for _ in 0..iters {
        let t0 = Instant::now();
        chk = chk.wrapping_add(black_box(f()));
        times_us.push(t0.elapsed().as_secs_f64() * 1e6);
    }
    times_us.sort_by(|a, b| a.total_cmp(b));
    let min = times_us[0];
    let med = times_us[iters / 2];
    let max = times_us[iters - 1];
    println!("[{name:28}] min={min:8.1} us | med={med:8.1} us | max={max:8.1} us | chk={chk}");
}

fn main() {
    let cfg = SessionConfig {
        brep_backend: BrepBackend::Faceted,
        ..SessionConfig::default()
    };
    let script = "\
plate = box(120, 80, 10) | holes(d=8, at=[(15,15),(105,15),(15,65),(105,65),(60,40)])
boss  = cylinder(d=36, h=24) | move(60, 40, 10)
body  = union(plate, boss) | holes(d=14, at=[(60,40)])
";

    bench_fn("csg_faceted_eval_plate_boss", 7, || {
        let mut s = ModelSession::new(cfg);
        s.eval(script, &EvalOptions::default()).unwrap();
        s.parts().len()
    });

    let mut s = ModelSession::new(cfg);
    s.eval(script, &EvalOptions::default()).unwrap();
    let mut scene = Scene::new();
    for (_name, part) in s.parts() {
        scene.add_body(&part.body, 150.0).unwrap();
    }
    // Add a few extra shifted copies to get a realistic multi-part triangle count.
    let tris = s
        .parts()
        .values()
        .next()
        .unwrap()
        .body
        .triangle_soup(0.1)
        .unwrap();
    for k in 1..8usize {
        let off = (k as f64) * 18.0;
        let shifted: Vec<[[f64; 3]; 3]> = tris
            .iter()
            .map(|t| {
                [
                    [t[0][0] + off, t[0][1] + off * 0.5, t[0][2]],
                    [t[1][0] + off, t[1][1] + off * 0.5, t[1][2]],
                    [t[2][0] + off, t[2][1] + off * 0.5, t[2][2]],
                ]
            })
            .collect();
        scene.add_triangles(&shifted).unwrap();
    }
    println!("bench_agent_model scene_tris={}", scene.triangle_count());

    let opts = PreviewOptions {
        width: 1024,
        height: 1024,
        ..PreviewOptions::default()
    };
    bench_fn("preview_render_1024_4view", 9, || {
        let img = render(&scene, &opts).unwrap();
        let mut h = 0usize;
        for &b in img.rgba.iter().step_by(64) {
            h = h.wrapping_mul(31).wrapping_add(b as usize);
        }
        h ^ img.rgba.len()
    });
}
