//! How long the particles of a large effect take: `cargo run --release --example vfx_bench`.

use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use vfx::{Air, Effect, EffectDef, EmitterDef, Place, Running, Span, Tuning, Turbulence};

fn main() {
    for (name, drag, turbulence) in [
        ("plain", 0.5, None),
        (
            "turbulent",
            1.0,
            Some(Turbulence {
                speed: 1.0,
                size: 1.0,
                drift: 0.5,
            }),
        ),
    ] {
        let def = EffectDef {
            warm_up: 0.0,
            emitters: vec![EmitterDef {
                rate: 50_000.0,
                most: 100_000,
                life: Span(1.5, 2.5),
                gravity: 0.1,
                drag,
                turbulence,
                ..EmitterDef::new("many")
            }],
        };
        let effect = Arc::new(Effect::new(def).expect("a good effect"));
        let (place, air) = (Place::default(), Air::default());
        let mut running = Running::new(effect, 1, place, Tuning::default(), &air);
        for _ in 0..180 {
            running.step(1.0 / 60.0, place, &air, None);
        }
        let mut steps = Vec::new();
        let mut draws = Vec::new();
        let mut out: Vec<[f32; 12]> = Vec::new();
        for _ in 0..120 {
            let start = Instant::now();
            running.step(1.0 / 60.0, place, &air, None);
            steps.push(start.elapsed().as_secs_f64() * 1e3);
            let start = Instant::now();
            out.clear();
            for batch in running.batches() {
                batch.draw(0.5, &mut out, |p| {
                    let ([x, y, z], [u, v, w]) = (p.position.to_array(), p.velocity.to_array());
                    let [r, g, b, a] = p.color;
                    [x, y, z, p.size, u, v, w, p.angle, r, g, b * a, p.frame]
                });
            }
            black_box(&out);
            draws.push(start.elapsed().as_secs_f64() * 1e3);
        }
        // The same for every build that gives the same particles.
        let bits = out.iter().flatten().map(|v| u64::from(v.to_bits()));
        let sum = bits.fold(0, |sum: u64, v| {
            sum.rotate_left(5) ^ v.wrapping_mul(0x9e37_79b9)
        });
        steps.sort_by(f64::total_cmp);
        draws.sort_by(f64::total_cmp);
        println!(
            "{name}: {} particles, step {:.2} ms, list for the renderer {:.2} ms (medians), sum {sum:016x}",
            running.count(),
            steps[60],
            draws[60]
        );
    }
}
