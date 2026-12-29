//! Benchmark for `sequence` hot paths: `Sequence::part`, `Curve::at` (smooth & free Bezier),
//! and `SequenceDef::to_json` / `from_json`.

use std::hint::black_box;
use std::time::Instant;

use sequence::{Curve, Ease, Handle, Key, Moves, RoleDef, Sequence, SequenceDef};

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

fn make_curve(keys: usize, seed: usize) -> Curve {
    let mut ks = Vec::with_capacity(keys);
    for i in 0..keys {
        let at = (i as f32) * 0.25;
        let val = ((i + seed) as f32 * 0.37).sin() * 10.0;
        let ease = if i % 3 == 0 {
            Ease::Free {
                arrive: Handle {
                    slope: 1.5,
                    reach: 0.45,
                },
                leave: Handle {
                    slope: -0.8,
                    reach: 0.2,
                },
            }
        } else {
            Ease::Smooth
        };
        ks.push(Key {
            at,
            value: val,
            ease,
        });
    }
    Curve::new(ks)
}

fn main() {
    let mut def = SequenceDef {
        length: 120.0,
        ..SequenceDef::default()
    };
    for r in 0..32usize {
        let mut role = RoleDef {
            name: format!("actor_{r}"),
            ..RoleDef::default()
        };
        role.moves = Moves {
            position: [
                make_curve(200, r * 3),
                make_curve(200, r * 3 + 1),
                make_curve(200, r * 3 + 2),
            ],
            turn: [
                make_curve(200, r * 3 + 10),
                make_curve(200, r * 3 + 11),
                make_curve(200, r * 3 + 12),
            ],
            size: [
                make_curve(64, r * 3 + 20),
                make_curve(64, r * 3 + 21),
                make_curve(64, r * 3 + 22),
            ],
        };
        def.roles.push(role);
    }

    let seq = Sequence::new(def.clone(), |_| Err("no shots".into())).unwrap();
    let role_names: Vec<String> = seq.roles().to_vec();

    bench_fn("seq_part_32roles_600frames", 15, || {
        let mut acc = 0.0_f64;
        for f in 0..600usize {
            let t = (f as f64) * 0.05;
            for name in &role_names {
                let p = seq.part(name, t);
                acc += f64::from(p.position[0].unwrap_or(0.0));
            }
        }
        acc.to_bits() as usize
    });

    bench_fn("seq_def_to_json", 9, || def.to_json().unwrap().len());
    let json = def.to_json().unwrap();
    bench_fn("seq_def_from_json", 9, || {
        SequenceDef::from_json(&json).unwrap().roles.len()
    });
}
