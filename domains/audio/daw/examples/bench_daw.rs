//! Benchmark for `daw` hot paths: multitrack `DawSession::mixdown_stereo`,
//! `MidiClip::render_stereo`, `render_midi_with_tempo_map`, `measure_stereo` (BS.1770-4
//! loudness + 4x true-peak), and `clip_fades::apply_fades`.

use std::hint::black_box;
use std::time::Instant;

use daw::clip_fades::{Fade, FadeCurve, apply_fades};
use daw::{
    BusSend, DawSession, MidiClip, MidiNote, TempoMap, measure_stereo, render_midi_with_tempo_map,
};

const SR: u32 = 48_000;
const FRAMES: usize = 48_000 * 5; // 5 seconds stereo

fn bench_fn<F: FnMut() -> f64>(name: &str, iters: usize, mut f: F) {
    black_box(f()); // warmup
    let mut times_us = Vec::with_capacity(iters);
    let mut chk = 0.0_f64;
    for _ in 0..iters {
        let t0 = Instant::now();
        chk += black_box(f());
        times_us.push(t0.elapsed().as_secs_f64() * 1e6);
    }
    times_us.sort_by(|a, b| a.total_cmp(b));
    let med = times_us[iters / 2];
    let min = times_us[0];
    let max = times_us[iters - 1];
    println!("[{name:28}] min={min:8.1} us | med={med:8.1} us | max={max:8.1} us | chk={chk:.3}");
}

fn main() {
    // 1. Build a 16-track + 2-aux-bus DAW session (5 seconds @ 48 kHz)
    let mut session = DawSession::new(SR, 32, 8, 0.98);
    let bus_echo = session.add_bus("Echo", 0.5, 12_000, 0.35).unwrap();
    let bus_room = session.add_bus("Room", 0.4, 4_800, 0.25).unwrap();

    for t in 0..16usize {
        let tid = session.add_track(&format!("Track{t}")).unwrap();
        let tr = session.tracks.get_mut(&tid).unwrap();
        tr.pan = -0.8 + (t as f64) * 0.1;
        for p in 0..8u64 {
            tr.gain_lane
                .add_point(p * 30_000, 0.4 + 0.3 * ((p + t as u64) % 3) as f64)
                .unwrap();
        }
        if t < 12 {
            let mut clip = Vec::with_capacity(FRAMES);
            for i in 0..FRAMES {
                let x = ((i as f64) * 0.01 * (t as f64 + 1.0)).sin() * 0.08;
                clip.push([x, x * 0.9]);
            }
            tr.audio_clip = clip;
        } else {
            let mut midi = MidiClip::new(480);
            for k in 0..40u64 {
                midi.add_note(MidiNote {
                    pitch: (48 + ((k as usize * 3 + t * 5) % 36)) as u8,
                    velocity: 96,
                    start_tick: k * 120,
                    duration_ticks: 240,
                })
                .unwrap();
            }
            tr.midi_clip = Some(midi);
        }
        session
            .add_send(
                tid,
                BusSend {
                    target_bus: if t % 2 == 0 { bus_echo } else { bus_room },
                    gain: 0.25,
                    pre_fader: t % 3 == 0,
                },
            )
            .unwrap();
    }

    bench_fn("session_mixdown_16tr_5s", 7, || {
        let (out, stats) = session.mixdown_stereo(FRAMES, 120.0).unwrap();
        out[FRAMES / 2][0] + stats.rms
    });

    // 2. MIDI polyphonic render (64 notes over 5s)
    let mut midi = MidiClip::new(480);
    for k in 0..64u64 {
        midi.add_note(MidiNote {
            pitch: (36 + (k % 48)) as u8,
            velocity: 100,
            start_tick: k * 72,
            duration_ticks: 360,
        })
        .unwrap();
    }
    bench_fn("midi_render_64notes_5s", 9, || {
        let out = midi.render_stereo(FRAMES, SR, 120.0);
        out[FRAMES / 2][0] + out[FRAMES - 1][1]
    });

    let mut tempo_map = TempoMap::constant(480, 120.0).unwrap();
    tempo_map.add_tempo_ramp(960, 2400, 120.0, 140.0).unwrap();
    bench_fn("midi_tempo_map_64notes_5s", 9, || {
        let out = render_midi_with_tempo_map(&midi, &tempo_map, FRAMES, SR).unwrap();
        out[FRAMES / 2][0] + out[FRAMES - 1][1]
    });

    // 3. BS.1770-4 loudness + 4x true-peak metering (5s stereo)
    let (mixed, _) = session.mixdown_stereo(FRAMES, 120.0).unwrap();
    bench_fn("measure_stereo_5s", 9, || {
        let r = measure_stereo(&mixed, SR).unwrap();
        r.integrated_lufs + r.true_peak
    });

    // 4. Clip fades (5s stereo interleaved f32, EqualPower + Exponential)
    let base_f32: Vec<f32> = mixed
        .iter()
        .flat_map(|f| [f[0] as f32, f[1] as f32])
        .collect();
    let mut work_f32 = base_f32.clone();
    bench_fn("apply_fades_eqpow_exp_5s", 9, || {
        work_f32.copy_from_slice(&base_f32);
        apply_fades(
            &mut work_f32,
            2,
            Some(Fade {
                curve: FadeCurve::EqualPower,
                length_samples: 48_000,
            }),
            Some(Fade {
                curve: FadeCurve::Exponential { db_range: 60.0 },
                length_samples: 48_000,
            }),
        )
        .unwrap();
        f64::from(work_f32[1000] + work_f32[work_f32.len() - 1000])
    });
}
