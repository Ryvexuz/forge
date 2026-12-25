//! Live output on SDL's dummy driver, which takes samples as fast as a real device.
#![cfg(any(target_os = "linux", target_os = "windows"))]

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use game_audio::{AudioEngine, AudioEvent, AudioLimits, EngineConfig, PlayParams, SoundData};

/// SDL picks its driver once per process, so this runs in one of its own.
#[test]
fn the_clock_of_the_mixer_goes_with_the_time() {
    const CASE: &str = "the_clock_of_the_mixer_goes_with_the_time";
    if std::env::var("FORGE_GAME_AUDIO_TEST_CASE").as_deref() != Ok(CASE) {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", CASE, "--nocapture"])
            .env("FORGE_GAME_AUDIO_TEST_CASE", CASE)
            .env_remove("SDL_DYNAMIC_API")
            .env_remove("SDL3_DYNAMIC_API")
            .env("SDL_AUDIO_DRIVER", "dummy");
        assert!(child.status().unwrap().success());
        return;
    }
    let config = EngineConfig::default();
    let block = config.live_block_frames as u64;
    let before = Instant::now();
    let mut engine = AudioEngine::new_live(config).unwrap();
    let rate = f64::from(engine.sample_rate());
    let start = engine.frame();
    // It is never further ahead than what waits for the device.
    let ahead = (block * 8).max(4_096) + 2 * block;
    let mut last = start;
    while last < start + u64::from(engine.sample_rate()) / 2 {
        assert!(
            before.elapsed() < Duration::from_secs(20),
            "it stands still at {last}"
        );
        std::thread::sleep(Duration::from_millis(5));
        let now = engine.frame();
        assert!(now >= last);
        let most = before.elapsed().as_secs_f64() * rate + ahead as f64;
        assert!(now as f64 <= most, "{now} of {most}");
        last = now;
    }

    // A sound that is asked for a certain frame starts and ends there.
    let limits = AudioLimits::default();
    let clip = SoundData::from_interleaved_f32(vec![0.5; 1_000], engine.sample_rate(), 1, &limits);
    let clip = Arc::new(clip.unwrap());
    let voice = engine.alloc_voice_id();
    let mut params = PlayParams::new(voice);
    params.start_frame = engine.frame() + u64::from(engine.sample_rate()) / 4;
    let end = params.start_frame + 1_000;
    engine.play_memory_with_params(clip, params).unwrap();
    loop {
        assert!(before.elapsed() < Duration::from_secs(20), "it never ends");
        let ended = engine
            .poll_events()
            .into_iter()
            .find_map(|event| match event {
                AudioEvent::VoiceFinished {
                    voice_id,
                    mixer_frame,
                    ..
                } if voice_id == voice => Some(mixer_frame),
                _ => None,
            });
        if let Some(at) = ended {
            assert!(
                (end..end + 2 * block).contains(&at),
                "{at} instead of {end}"
            );
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
