//! Stage 12 pipeline timings. Release, from the crate root. See docs/STAGE12.md.
//!
//! usage: pipeline_bench [--runs <n>] [--steps <n>]
//! Prints one JSON line: model, sim, render and encode medians in milliseconds.
//! The case is `scenarios/validation_wall.bsn`, nose extrude 0.05 m, gravity 0,
//! dt 0.001 s, 10 substeps, a 64×64 view at 10 fps. Encode needs ffmpeg.
use crash_sim::pipeline::run;
use crash_sim::replay::Camera;
use crash_sim::vec3::Vec3;
use crash_sim::Config;
use std::process::exit;

fn fail(msg: &str) -> ! {
    eprintln!("pipeline_bench: {msg}");
    eprintln!("usage: pipeline_bench [--runs <n>] [--steps <n>]");
    exit(2)
}

fn parse_u32(flag: &str, text: Option<&str>) -> u32 {
    let text = text.unwrap_or_else(|| fail(&format!("{flag} needs a value")));
    let v: u32 = text
        .parse()
        .unwrap_or_else(|_| fail(&format!("{flag} needs an integer >= 1")));
    if v == 0 {
        fail(&format!("{flag} needs an integer >= 1"));
    }
    v
}

fn median(mut xs: Vec<f64>) -> f64 {
    xs.sort_by(|a, b| a.total_cmp(b));
    let n = xs.len();
    if n % 2 == 1 {
        xs[n / 2]
    } else {
        (xs[n / 2 - 1] + xs[n / 2]) / 2.0
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut runs = 3u32;
    let mut steps = 20u32;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--runs" => {
                runs = parse_u32("--runs", args.get(i + 1).map(String::as_str));
                i += 2;
            }
            "--steps" => {
                steps = parse_u32("--steps", args.get(i + 1).map(String::as_str));
                i += 2;
            }
            other => fail(&format!("unknown argument '{other}'")),
        }
    }
    let camera = Camera::new(
        Vec3::new(0.0, 1.2, 8.0),
        Vec3::new(0.5, 1.2, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        64,
        64,
        50.0,
    )
    .unwrap_or_else(|e| fail(&e));
    let cfg = Config {
        duration: steps as f64 * 0.001,
        dt: 0.001,
        substeps: 10,
        gravity: 0.0,
        tilt: false,
        drop_height: 0.0,
        ..Config::default()
    };
    let mut model = Vec::new();
    let mut sim = Vec::new();
    let mut render = Vec::new();
    let mut encode = Vec::new();
    for _ in 0..runs {
        let report = run(
            "scenarios/validation_wall.bsn",
            cfg.clone(),
            steps,
            &camera,
            10,
            0.05,
        )
        .unwrap_or_else(|e| fail(&e));
        if report.mp4.len() < 32 || &report.mp4[4..8] != b"ftyp" {
            fail("ffmpeg did not write an mp4");
        }
        model.push(report.model_ms);
        sim.push(report.sim_ms);
        render.push(report.render_ms);
        encode.push(report.encode_ms);
    }
    println!(
        "{{\"runs\":{runs},\"steps\":{steps},\"model_ms\":{:.3},\"sim_ms\":{:.3},\"render_ms\":{:.3},\"encode_ms\":{:.3}}}",
        median(model),
        median(sim),
        median(render),
        median(encode)
    );
}
