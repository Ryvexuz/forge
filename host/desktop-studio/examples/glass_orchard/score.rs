//! Glass Orchard — 120 bpm, 4/4. Four-bar call, answer, variation and a ringing D.
use std::f64::consts::TAU;

const RATE: usize = 48_000;
const STEP: usize = RATE / 8;
const BAR: usize = 16 * STEP;
pub const N: usize = 14 * BAR;
pub const LEAD_IN: usize = STEP;
pub const IN: usize = 8 * BAR;
pub const OUT: usize = 12 * BAR;
type Pair = [f64; 2];

// Bass, upper voicing and melody (sixteenth, MIDI pitch, gate in sixteenths).
type Measure = (u8, [u8; 4], &'static [(usize, u8, usize)]);
const CHART: [Measure; 13] = [
    (
        38,
        [54, 57, 61, 64],
        &[(0, 78, 5), (6, 76, 2), (9, 73, 3), (12, 69, 3)],
    ),
    (37, [52, 57, 59, 64], &[(2, 71, 2), (4, 73, 4), (10, 76, 5)]),
    (
        35,
        [54, 57, 62, 66],
        &[(0, 78, 5), (6, 81, 2), (9, 78, 2), (12, 74, 4)],
    ),
    (
        31,
        [54, 57, 59, 62],
        &[(0, 71, 6), (8, 69, 3), (12, 66, 2), (14, 69, 2)],
    ),
    (
        30,
        [50, 57, 61, 64],
        &[(0, 78, 4), (5, 76, 3), (9, 73, 2), (12, 81, 4)],
    ),
    (28, [55, 59, 62, 66], &[(2, 79, 2), (4, 78, 3), (8, 76, 6)]),
    (
        33,
        [55, 59, 62, 64],
        &[(0, 74, 4), (6, 71, 2), (8, 69, 2), (11, 76, 4)],
    ),
    (
        33,
        [55, 57, 61, 64],
        &[(0, 73, 7), (12, 69, 2), (14, 73, 2)],
    ),
    (
        35,
        [54, 57, 61, 62],
        &[(0, 78, 5), (6, 76, 2), (9, 73, 3), (12, 74, 3)],
    ),
    (31, [54, 57, 59, 62], &[(2, 71, 2), (4, 74, 4), (10, 81, 5)]),
    (
        28,
        [55, 59, 62, 66],
        &[(0, 83, 5), (6, 81, 2), (9, 79, 2), (12, 78, 4)],
    ),
    (
        33,
        [55, 59, 61, 66],
        &[(0, 76, 5), (6, 73, 2), (8, 69, 2), (12, 73, 4)],
    ),
    (38, [54, 57, 61, 64], &[(0, 74, 16)]),
];

fn hz(note: u8) -> f64 {
    440. * 2f64.powf((f64::from(note) - 69.) / 12.)
}

fn add(
    buf: &mut [Pair],
    at: usize,
    len: usize,
    level: f64,
    pan: f64,
    mut voice: impl FnMut(f64) -> f64,
) {
    for (i, lr) in buf[at..].iter_mut().take(len).enumerate() {
        let edge = ((len - i) as f64 / 400.).min(1.) * (i as f64 / 36.).min(1.);
        let v = level * edge * voice(i as f64 / RATE as f64);
        lr[0] += v * (1. - pan);
        lr[1] += v * (1. + pan);
    }
}

fn glass(buf: &mut [Pair], at: usize, note: u8, steps: usize, level: f64, pan: f64) {
    let f = hz(note);
    let gate = steps as f64 / 8.;
    add(buf, at, steps * STEP + RATE / 2, level, pan, |t| {
        let w = TAU * f * t;
        let env = (1. - (-300. * t).exp()) * (-1.8 * t - 12. * (t - gate).max(0.)).exp();
        let bright = (-8. * t).exp();
        env * ((w + 0.8 * bright * (2.01 * w).sin()).sin()
            + 0.32 * (1.003 * w).sin()
            + 0.22 * bright * (3.98 * w).sin())
    });
}

fn drums(kick: &mut [Pair], snare: &mut [Pair], bar: usize) {
    let mut seed = 937 + bar as u32;
    let mut noise = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        2. * f64::from(seed) / f64::from(u32::MAX) - 1.
    };
    for step in 0..16 {
        let at = bar * BAR + step * STEP + if step % 2 == 1 { 480 } else { 0 };
        if step == 0
            || (1..12).contains(&bar)
                && (step == 10 || step == 7 && bar.is_multiple_of(2) || step == 14 && bar % 4 == 1)
        {
            add(
                kick,
                at,
                3 * STEP,
                if step == 0 { 0.41 } else { 0.32 },
                0.,
                |t| {
                    let p = TAU * (53. * t + 1.9 * (1. - (-74. * t).exp()));
                    (-10. * t).exp() * (p.sin() + 0.14 * (2. * p).sin())
                        + 0.15 * noise() * (-350. * t).exp()
                },
            );
        }
        if !(1..12).contains(&bar) {
            continue;
        }
        if step == 4 || step == 12 || bar % 4 == 3 && step > 12 {
            add(
                snare,
                at + 180,
                2 * STEP,
                if step % 4 == 0 { 0.23 } else { 0.10 },
                0.10,
                |t| (-18. * t).exp() * noise() + 0.62 * (-29. * t).exp() * (TAU * 188. * t).sin(),
            );
        }
        if step % 2 == 0 || bar >= 8 {
            let mut prev = 0.;
            add(
                snare,
                at,
                STEP,
                if step % 4 == 2 { 0.055 } else { 0.026 },
                -0.29,
                |t| {
                    let n = noise();
                    let high = n - prev;
                    prev = n;
                    high * (-if step == 14 { 31. } else { 82. } * t).exp()
                },
            );
        }
    }
}

fn pcm(mut track: Vec<Pair>) -> Vec<[i16; 2]> {
    // A short count-in precedes each take. Leave a full step of release space.
    track.rotate_right(LEAD_IN);
    track[..LEAD_IN].fill([0.; 2]);
    add(&mut track, 0, 800, 0.16, 0., |t| (TAU * 880. * t).sin());
    track
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            p.map(|v| {
                let fade = ((N - i) as f64 / 12000.).min(1.);
                assert!(v.abs() < 1.0, "source overload");
                (v * fade * 32768.).round() as i16
            })
        })
        .collect()
}

pub fn takes() -> [Vec<[i16; 2]>; 4] {
    let [mut kick, mut snare, mut bass, mut keys] = std::array::from_fn(|_| vec![[0.; 2]; N]);
    for (bar, &(root, chord, melody)) in CHART.iter().enumerate() {
        drums(&mut kick, &mut snare, bar);
        let start = bar * BAR;
        for (step, octave, gate) in [(0, 0, 6), (7, 12, 2), (10, 0, 4), (14, 12, 2)] {
            if step != 0 && (bar == 0 || bar == 7 || bar == 12) {
                continue;
            }
            let len = if bar == 12 { 14 } else { gate };
            let f = hz(root + octave);
            add(
                &mut bass,
                start + step * STEP,
                len * STEP,
                if octave == 0 { 0.22 } else { 0.12 },
                0.,
                |t| {
                    let w = TAU * f * t;
                    (1. - (-42. * t).exp())
                        * (-2.4 * t).exp()
                        * (w.sin() + 0.32 * (2. * w).sin() + 0.1 * (3. * w).sin())
                },
            );
        }
        for (i, note) in chord.into_iter().enumerate() {
            let pan = [-0.41, 0.33, -0.24, 0.47][i];
            glass(
                &mut keys,
                start + i * 410,
                note,
                if bar == 12 { 19 } else { 8 },
                0.059,
                pan,
            );
            if bar < 12 {
                glass(
                    &mut keys,
                    start + (8 + 2 * i) * STEP,
                    note + 12,
                    2,
                    0.042,
                    -pan,
                );
            }
        }
        for &(step, note, gate) in melody {
            glass(&mut keys, start + step * STEP, note, gate, 0.185, -0.06);
        }
    }
    [kick, snare, bass, keys].map(pcm)
}

/// Add a second, answering performance to the punch, retaining the original line.
pub fn answer(keys: &[[i16; 2]]) -> Vec<[i16; 2]> {
    let mut part = vec![[0.; 2]; OUT - IN];
    for (step, note) in [
        (3, 62),
        (7, 66),
        (13, 69),
        (16, 67),
        (22, 66),
        (28, 62),
        (35, 64),
        (39, 67),
        (45, 71),
        (50, 69),
        (54, 67),
        (57, 64),
    ] {
        glass(&mut part, step * STEP, note, 2, 0.097, 0.48);
    }
    part.into_iter()
        .zip(&keys[LEAD_IN + IN..LEAD_IN + OUT])
        .map(|(extra, base)| {
            std::array::from_fn(|i| {
                base[i]
                    .checked_add((extra[i] * 32768.).round() as i16)
                    .expect("overdub overload")
            })
        })
        .collect()
}
