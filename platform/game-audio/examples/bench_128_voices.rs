//! Benchmark: time to mix 128 voices (and 1,000 looping 3D sources with 128 audible) at 48 kHz
//! in 256-frame blocks (offline, never opens speakers).
//!
//! Scenarios:
//! 1. 128 pitched 3D voices (AVX2+FMA) + FDN reverb + ducking + limiter.
//! 2. 128 pitched 3D voices (forced portable scalar path) + FDN reverb + ducking + limiter.
//! 3. 1,000 looping 3D sources (128 audible pitched + 872 virtualized) + reverb + duck + limiter.
//! 4. 128 unpitched 1:1 passthrough 3D voices + FDN reverb + ducking + limiter.

use std::f32::consts::TAU;
use std::sync::Arc;
use std::time::Instant;

use game_audio::{
    AudioEngine, AudioLimits, BusId, DistanceModel, DuckingConfig, EngineConfig, LimiterConfig,
    Listener, LoopRegion, MixerConfig, PlayParams, ReverbParams, SoundData, Source3D,
    SpeakerLayout, VirtualizeMode, VoicePriority,
};

const SAMPLE_RATE: u32 = 48_000;
const BLOCK_FRAMES: usize = 256;
const VOICE_COUNT: usize = 128;
const WARMUP_BLOCKS: usize = 64;
const MEASURED_BLOCKS: usize = 512;

fn run_case(
    label: &str,
    pitched: bool,
    force_scalar: bool,
    virtual_extra: usize,
    all_audible_moving: bool,
) {
    let clip = SoundData::from_interleaved_f32(
        (0..4_800)
            .map(|i| 0.05 * (TAU * 330.0 * (i as f32) / (SAMPLE_RATE as f32)).sin())
            .collect(),
        SAMPLE_RATE,
        1,
        &AudioLimits::for_memory(),
    )
    .expect("valid bench clip")
    .into_shared();

    let cfg = EngineConfig {
        mixer: MixerConfig {
            sample_rate: SAMPLE_RATE,
            layout: SpeakerLayout::Stereo,
            max_voices: VOICE_COUNT,
            max_virtual_voices: virtual_extra.max(1_024),
            max_block_frames: BLOCK_FRAMES,
            ducking: DuckingConfig::default(),
            reverb: ReverbParams::default(),
            limiter: LimiterConfig::default(),
            force_scalar_resampler: force_scalar,
            ..MixerConfig::default()
        },
        ..EngineConfig::default()
    };
    let mut engine = AudioEngine::new_offline(cfg);

    for i in 0..VOICE_COUNT {
        let vid = engine.alloc_voice_id();
        let mut p = PlayParams::new(vid);
        p.bus = match i % 4 {
            0 => BusId::Effects,
            1 => BusId::Music,
            2 => BusId::Voice,
            _ => BusId::Interface,
        };
        p.priority = VoicePriority(128);
        p.gain = 0.08;
        p.pitch = if pitched {
            0.75 + ((i % 13) as f32) * 0.05
        } else {
            1.0
        };
        p.loop_region = LoopRegion::new(0, 4_800);
        p.virtualize = Some(VirtualizeMode::PlayWhenSilent);
        p.reverb_send = 0.15;
        let angle = TAU * (i as f32) / (VOICE_COUNT as f32);
        p.spatial = Some(Source3D {
            position: [angle.cos() * 6.0, 0.0, angle.sin() * 6.0],
            velocity: if pitched { [4.0, 0.0, 0.0] } else { [0.0; 3] },
            distance_model: if all_audible_moving {
                DistanceModel::Inverse {
                    ref_distance: 1.0,
                    max_distance: 500.0,
                    rolloff: 1.0,
                }
            } else if virtual_extra > 0 {
                DistanceModel::Linear {
                    ref_distance: 1.0,
                    max_distance: 25.0,
                }
            } else {
                DistanceModel::default()
            },
            ..Source3D::default()
        });
        engine
            .play_memory_with_params(Arc::clone(&clip), p)
            .expect("queue audible voice");
    }

    // Queue extra looping 3D sources (either out-of-range virtual or all-audible competing).
    for i in 0..virtual_extra {
        let vid = engine.alloc_voice_id();
        let mut p = PlayParams::new(vid);
        p.bus = BusId::Effects;
        p.priority = if all_audible_moving {
            VoicePriority(128)
        } else {
            VoicePriority(64)
        };
        p.gain = 0.08;
        p.pitch = 0.80 + ((i % 11) as f32) * 0.04;
        p.loop_region = LoopRegion::new(0, 4_800);
        p.virtualize = Some(VirtualizeMode::PlayWhenSilent);
        let angle = TAU * (i as f32) / (virtual_extra as f32);
        let radius = if all_audible_moving {
            10.0 + ((i % 20) as f32) * 2.0
        } else {
            60.0
        };
        p.spatial = Some(Source3D {
            position: [angle.cos() * radius, 0.0, angle.sin() * radius],
            distance_model: if all_audible_moving {
                DistanceModel::Inverse {
                    ref_distance: 1.0,
                    max_distance: 500.0,
                    rolloff: 1.0,
                }
            } else {
                DistanceModel::Linear {
                    ref_distance: 1.0,
                    max_distance: 25.0,
                }
            },
            ..Source3D::default()
        });
        engine
            .play_memory_with_params(Arc::clone(&clip), p)
            .expect("queue virtual voice");
    }

    let mut out = vec![0.0_f32; BLOCK_FRAMES * 2];
    for step in 0..WARMUP_BLOCKS {
        if all_audible_moving {
            let t = step as f32 * 0.05;
            engine
                .set_listener(Listener {
                    position: [t.cos() * 15.0, 0.0, t.sin() * 15.0],
                    ..Listener::default()
                })
                .expect("warmup listener");
        }
        engine.render_block(&mut out).expect("warmup block");
        let _ = engine.poll_events();
    }

    let (real_n, virt_n, simd) = {
        let m = engine.offline_mixer_mut().expect("offline mixer");
        (
            m.active_voice_count(),
            m.virtual_voice_count(),
            m.is_using_avx2(),
        )
    };
    assert_eq!(real_n, VOICE_COUNT, "expected {VOICE_COUNT} real voices");
    assert_eq!(
        virt_n, virtual_extra,
        "expected {virtual_extra} virtual voices"
    );

    let mut times_us = Vec::with_capacity(MEASURED_BLOCKS);
    let mut checksum = 0.0_f64;
    for step in 0..MEASURED_BLOCKS {
        if all_audible_moving {
            let t = (WARMUP_BLOCKS + step) as f32 * 0.05;
            engine
                .set_listener(Listener {
                    position: [t.cos() * 15.0, 0.0, t.sin() * 15.0],
                    ..Listener::default()
                })
                .expect("bench listener");
        }
        let t0 = Instant::now();
        engine.render_block(&mut out).expect("bench block");
        let elapsed_us = t0.elapsed().as_secs_f64() * 1e6;
        times_us.push(elapsed_us);
        checksum += f64::from(out[0]) + f64::from(out[out.len() - 1]);
        if all_audible_moving {
            let _ = engine.poll_events();
        }
    }

    times_us.sort_by(|a, b| a.total_cmp(b));
    let avg_us = times_us.iter().sum::<f64>() / (times_us.len() as f64);
    let min_us = times_us[0];
    let p50_us = times_us[times_us.len() / 2];
    let p95_us = times_us[(times_us.len() * 95) / 100];
    let p99_us = times_us[(times_us.len() * 99) / 100];
    let budget_us = (BLOCK_FRAMES as f64 / f64::from(SAMPLE_RATE)) * 1e6;

    println!(
        "[{label}] real={real_n} virtual={virt_n} avx2={simd} @ 48 kHz / 256 frames (RT budget {budget_us:.1} us):\n  min={min_us:.1} us | avg={avg_us:.1} us ({:.2}% RT) | p50={p50_us:.1} us | p95={p95_us:.1} us | p99={p99_us:.1} us | chk={checksum:.3}",
        (avg_us / budget_us) * 100.0
    );
}

fn main() {
    run_case(
        "3D pitched (AVX2+FMA) + reverb + duck + limiter",
        true,
        false,
        0,
        false,
    );
    run_case(
        "3D pitched (FORCED SCALAR) + reverb + duck + limiter",
        true,
        true,
        0,
        false,
    );
    run_case(
        "1000 looping 3D (128 audible + 872 virtual) + reverb + duck + limiter",
        true,
        false,
        872,
        false,
    );
    run_case(
        "1000 ALL-AUDIBLE looping 3D + moving listener every block",
        true,
        false,
        872,
        true,
    );
    run_case(
        "3D 1:1 passthrough + reverb + duck + limiter",
        false,
        false,
        0,
        false,
    );
}
