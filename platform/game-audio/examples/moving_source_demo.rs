//! Demo example: renders a moving 3D sound source fly-by (Doppler shift, inverse distance
//! attenuation, constant-power stereo panning, and FDN reverb) offline to a 48 kHz stereo WAV
//! file. Never opens or plays sound on the user's speakers.
//!
//! Usage: `moving_source_demo [output_wav_path]`

use std::f32::consts::TAU;
use std::path::PathBuf;

use game_audio::{
    AudioEngine, AudioLimits, BusId, DistanceModel, DopplerConfig, DuckingConfig, EngineConfig,
    LimiterConfig, Listener, LoopRegion, MixerConfig, PlayParams, ReverbParams, SoundData,
    Source3D, SpeakerLayout,
};
use mediaio::wav::encode_pcm16_stereo_wav_bytes;

const SAMPLE_RATE: u32 = 48_000;
const BLOCK_FRAMES: usize = 256;
const DURATION_SECS: f32 = 3.0;

fn main() {
    let out_path = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("game_audio_moving_source_demo.wav"));

    // Synthesize a harmonic engine hum (220 Hz fundamental + 440 Hz + 660 Hz overtones).
    let loop_frames = 4_800usize; // exact integer periods at 48 kHz
    let samples: Vec<f32> = (0..loop_frames)
        .map(|i| {
            let t = (i as f32) / (SAMPLE_RATE as f32);
            0.55 * (TAU * 220.0 * t).sin()
                + 0.25 * (TAU * 440.0 * t).sin()
                + 0.12 * (TAU * 660.0 * t).sin()
        })
        .collect();
    let clip = SoundData::from_interleaved_f32(samples, SAMPLE_RATE, 1, &AudioLimits::for_memory())
        .expect("valid engine hum clip")
        .into_shared();

    let cfg = EngineConfig {
        mixer: MixerConfig {
            sample_rate: SAMPLE_RATE,
            layout: SpeakerLayout::Stereo,
            doppler: DopplerConfig::default(),
            ducking: DuckingConfig::default(),
            reverb: ReverbParams {
                decay_secs: 1.3,
                damping: 0.4,
                pre_delay_ms: 10.0,
                wet_level: 0.35,
                room_size: 1.0,
            },
            limiter: LimiterConfig::default(),
            ..MixerConfig::default()
        },
        ..EngineConfig::default()
    };
    let mut engine = AudioEngine::new_offline(cfg);
    engine.set_listener(Listener::default()).expect("listener");

    // Source flies past the listener from x = -30 m to x = +30 m at z = -2.5 m (20 m/s).
    let velocity_x = 20.0_f32;
    let start_x = -velocity_x * (DURATION_SECS * 0.5);
    let vid = engine.alloc_voice_id();
    let mut params = PlayParams::new(vid);
    params.bus = BusId::Effects;
    params.gain = 0.85;
    params.reverb_send = 0.22;
    params.loop_region = LoopRegion::new(0, loop_frames as u64);
    params.spatial = Some(Source3D {
        position: [start_x, 0.0, -2.5],
        velocity: [velocity_x, 0.0, 0.0],
        distance_model: DistanceModel::Inverse {
            ref_distance: 2.0,
            max_distance: 60.0,
            rolloff: 1.0,
        },
        ..Source3D::default()
    });
    engine.play_memory_with_params(clip, params).expect("play");

    let total_frames = (DURATION_SECS * (SAMPLE_RATE as f32)) as usize;
    let total_blocks = total_frames.div_ceil(BLOCK_FRAMES);
    let mut pcm16 = Vec::with_capacity(total_blocks * BLOCK_FRAMES * 2);
    let mut block = vec![0.0_f32; BLOCK_FRAMES * 2];

    for b in 0..total_blocks {
        let t = (b * BLOCK_FRAMES) as f32 / (SAMPLE_RATE as f32);
        let x = start_x + velocity_x * t;
        engine
            .set_voice_spatial(
                vid,
                Source3D {
                    position: [x, 0.0, -2.5],
                    velocity: [velocity_x, 0.0, 0.0],
                    distance_model: DistanceModel::Inverse {
                        ref_distance: 2.0,
                        max_distance: 60.0,
                        rolloff: 1.0,
                    },
                    ..Source3D::default()
                },
            )
            .expect("update spatial");

        engine.render_block(&mut block).expect("render block");
        for &s in &block {
            let clamped = s.clamp(-1.0, 1.0);
            pcm16.push((clamped * 32_767.0).round() as i16);
        }
    }

    let wav_bytes = encode_pcm16_stereo_wav_bytes(SAMPLE_RATE, &pcm16);
    std::fs::write(&out_path, &wav_bytes).expect("write demo WAV");
    println!(
        "Rendered {} frames ({:.2} s) of 3D moving source fly-by to {} ({} bytes)",
        pcm16.len() / 2,
        (pcm16.len() / 2) as f64 / f64::from(SAMPLE_RATE),
        out_path.display(),
        wav_bytes.len()
    );
}
