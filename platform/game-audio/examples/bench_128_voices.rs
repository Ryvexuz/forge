//! Benchmark: time to mix 128 voices at 48 kHz in 256-frame blocks (offline, never opens speakers).
//!
//! Measures two realistic scenarios:
//! 1. Full 3D spatialized + pitched (Kaiser-sinc resampling) + reverb + ducking + limiter.
//! 2. Unpitched 1:1 passthrough + 3D panning + reverb + ducking + limiter.

use std::f32::consts::TAU;
use std::sync::Arc;
use std::time::Instant;

use game_audio::{
    AudioEngine, AudioLimits, BusId, DistanceModel, DuckingConfig, EngineConfig, LimiterConfig,
    LoopRegion, MixerConfig, PlayParams, ReverbParams, SoundData, Source3D, SpeakerLayout,
    VoicePriority,
};

const SAMPLE_RATE: u32 = 48_000;
const BLOCK_FRAMES: usize = 256;
const VOICE_COUNT: usize = 128;
const WARMUP_BLOCKS: usize = 64;
const MEASURED_BLOCKS: usize = 512;

fn run_case(label: &str, pitched: bool) {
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
            max_block_frames: BLOCK_FRAMES,
            ducking: DuckingConfig::default(),
            reverb: ReverbParams::default(),
            limiter: LimiterConfig::default(),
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
        p.reverb_send = 0.15;
        let angle = TAU * (i as f32) / (VOICE_COUNT as f32);
        p.spatial = Some(Source3D {
            position: [angle.cos() * 6.0, 0.0, angle.sin() * 6.0],
            velocity: if pitched { [4.0, 0.0, 0.0] } else { [0.0; 3] },
            distance_model: DistanceModel::default(),
            ..Source3D::default()
        });
        engine
            .play_memory_with_params(Arc::clone(&clip), p)
            .expect("queue voice");
    }

    let mut out = vec![0.0_f32; BLOCK_FRAMES * 2];
    for _ in 0..WARMUP_BLOCKS {
        engine.render_block(&mut out).expect("warmup block");
    }

    let mut times_us = Vec::with_capacity(MEASURED_BLOCKS);
    let mut checksum = 0.0_f64;
    for _ in 0..MEASURED_BLOCKS {
        let t0 = Instant::now();
        engine.render_block(&mut out).expect("bench block");
        let elapsed_us = t0.elapsed().as_secs_f64() * 1e6;
        times_us.push(elapsed_us);
        checksum += f64::from(out[0]) + f64::from(out[out.len() - 1]);
    }

    times_us.sort_by(|a, b| a.total_cmp(b));
    let avg_us = times_us.iter().sum::<f64>() / (times_us.len() as f64);
    let min_us = times_us[0];
    let p50_us = times_us[times_us.len() / 2];
    let p95_us = times_us[(times_us.len() * 95) / 100];
    let p99_us = times_us[(times_us.len() * 99) / 100];
    let budget_us = (BLOCK_FRAMES as f64 / f64::from(SAMPLE_RATE)) * 1e6;

    println!(
        "[{label}] 128 voices @ 48 kHz / 256 frames (RT budget {budget_us:.1} us):\n  min={min_us:.1} us | avg={avg_us:.1} us ({:.2}% RT) | p50={p50_us:.1} us | p95={p95_us:.1} us | p99={p99_us:.1} us | chk={checksum:.3}",
        (avg_us / budget_us) * 100.0
    );
}

fn main() {
    run_case("3D pitched + sinc + reverb + duck + limiter", true);
    run_case("3D 1:1 passthrough + reverb + duck + limiter", false);
}
