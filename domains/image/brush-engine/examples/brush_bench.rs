//! Release benchmark for brush-engine dab stamping, tilted dabs, smudging, and stroke replay.

use std::hint::black_box;
use std::time::Instant;

use brush_engine::dab::RoundDab;
use brush_engine::pressure::TiltEllipse;
use brush_engine::replay::{STROKE_V1_SETTINGS, parse_pen_events, replay};
use brush_engine::smudge::smudge_stroke;
use brush_engine::tiles::stamp_tilted;

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn bench(name: &str, filter: Option<&str>, iters: usize, mut f: impl FnMut() -> u64) {
    if let Some(pat) = filter
        && !name.contains(pat)
    {
        return;
    }
    let chk = black_box(f());
    let t0 = Instant::now();
    for _ in 0..iters {
        black_box(f());
    }
    let ms = t0.elapsed().as_secs_f64() * 1000.0 / (iters as f64);
    println!("{name:<28} {ms:8.3} ms  chk={chk:016x}");
}

fn make_canvas(w: usize, h: usize) -> Vec<u8> {
    let mut buf = vec![0_u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            buf[i] = ((x * 3 + y * 5) & 0xff) as u8;
            buf[i + 1] = ((x * 7 + y * 11) & 0xff) as u8;
            buf[i + 2] = ((x * 13 + y * 17) & 0xff) as u8;
            buf[i + 3] = 220;
        }
    }
    buf
}

fn main() {
    let filter = std::env::args().nth(1);
    let filter = filter.as_deref();

    let dab48 = RoundDab::new(48.0, 0.85, 0.4, 0.7).unwrap();
    let dab24 = RoundDab::new(24.0, 0.8, 0.5, 0.75).unwrap();
    let tilt = TiltEllipse::from_degrees(30.0, 15.0, 40.0).unwrap();

    let centers_1k: Vec<[f64; 2]> = (0..100)
        .map(|i| {
            let t = i as f64 / 99.0;
            [64.0 + t * 896.0, 128.0 + (t * 9.0).sin() * 96.0 + t * 500.0]
        })
        .collect();

    let base_1k = make_canvas(1024, 1024);
    bench("round_dab_100x_1k", filter, 3, || {
        let mut px = base_1k.clone();
        for &c in &centers_1k {
            dab48.stamp(&mut px, 1024, 1024, c, [210, 80, 40]).unwrap();
        }
        fnv1a64(&px)
    });

    bench("tilted_dab_200x_1k", filter, 5, || {
        let mut px = base_1k.clone();
        for &c in &centers_1k {
            stamp_tilted(&dab48, &tilt, &mut px, 1024, 1024, c, [40, 140, 220]).unwrap();
            stamp_tilted(
                &dab48,
                &tilt,
                &mut px,
                1024,
                1024,
                [c[0] + 12.0, c[1] + 8.0],
                [220, 140, 40],
            )
            .unwrap();
        }
        fnv1a64(&px)
    });

    let base_512 = make_canvas(512, 512);
    let smudge_centers: Vec<[usize; 2]> = (0..40)
        .map(|i| [40 + i * 10, 120 + (i * 7) % 240])
        .collect();
    bench("smudge_40x_512", filter, 3, || {
        let mut px = base_512.clone();
        let rem = smudge_stroke(&dab24, &mut px, 512, 512, &smudge_centers).unwrap();
        let mut h = fnv1a64(&px);
        for v in rem {
            h ^= v as u64;
        }
        h
    });

    let events = parse_pen_events(include_str!("../tests/fixtures/stroke_v1.csv")).unwrap();
    bench("stroke_replay_v1", filter, 5, || {
        let res = replay(&events, &STROKE_V1_SETTINGS).unwrap();
        fnv1a64(&res.pixels)
    });
}
