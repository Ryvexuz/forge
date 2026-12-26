//! Real-level tests for sound banks, scripts, interactive music, reverb zones, physics raycast
//! occlusion, replay determinism, and multiplayer replication.

use std::f32::consts::TAU;
use std::sync::mpsc::channel;
use std::time::Duration;

use game_audio::{AudioEngine, EngineConfig, LimiterConfig, MixerConfig, ReverbParams};
use game_runtime::world::{
    Conditions, Game, GameOptions, NetSettings, Project, SoundCommand, Speaker,
};
use game_script::GameHost as _;
use window_input::events::GamepadButton;

use crate::net::{FLOOR, RULES, Table, own};
use crate::support::{Folder, start, step, tap};

const SR: u32 = 48_000;

/// Encodes a mono 16-bit PCM WAV sine wave into bytes (zero external files needed).
pub fn wav_sine(freq_hz: f32, frames: usize, amp: f32) -> Vec<u8> {
    wav_sine_at(SR, freq_hz, frames, amp)
}

fn wav_sine_at(rate: u32, freq_hz: f32, frames: usize, amp: f32) -> Vec<u8> {
    let wave = |i: usize| amp * (TAU * freq_hz * (i as f32) / (rate as f32)).sin();
    wav_of(rate, (0..frames).map(wave))
}

fn wav_of(rate: u32, samples: impl ExactSizeIterator<Item = f32>) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for s in samples {
        let q = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        out.extend_from_slice(&q.to_le_bytes());
    }
    out
}

pub fn offline_speaker(reverb_wet: f32) -> Speaker {
    Speaker::new(offline(reverb_wet))
}

fn offline(reverb_wet: f32) -> AudioEngine {
    let mixer = MixerConfig {
        sample_rate: SR,
        reverb: ReverbParams {
            wet_level: reverb_wet,
            ..ReverbParams::default()
        },
        limiter: LimiterConfig {
            enabled: false,
            ..LimiterConfig::default()
        },
        ..MixerConfig::default()
    };
    let mut cfg = EngineConfig {
        mixer,
        ..EngineConfig::default()
    };
    cfg.mixer.ducking.enabled = false;
    AudioEngine::new_offline(cfg)
}

pub fn render_steps(game: &mut Game, speaker: &mut Speaker, count: usize) -> Vec<f32> {
    let mut pcm = Vec::new();
    let per_step = SR as usize / 60;
    for _ in 0..count {
        step(game);
        let view = game.picture().view;
        let problems = speaker.play(game, &view);
        assert!(problems.is_empty(), "speaker problems: {problems:?}");
        pcm.extend(
            speaker
                .engine_mut()
                .unwrap()
                .render_frames(per_step)
                .unwrap(),
        );
    }
    pcm
}

pub fn goertzel_left(stereo: &[f32], freq_hz: f32) -> f64 {
    let mono: Vec<f32> = stereo.iter().step_by(2).copied().collect();
    let n = mono.len();
    if n == 0 {
        return 0.0;
    }
    let w = std::f64::consts::TAU * f64::from(freq_hz) / f64::from(SR);
    let coeff = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0_f64, 0.0_f64);
    for &x in &mono {
        let s0 = f64::from(x) + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let re = s1 - s2 * w.cos();
    let im = s2 * w.sin();
    2.0 * (re * re + im * im).sqrt() / (n as f64)
}

fn rms(stereo: &[f32]) -> f64 {
    if stereo.is_empty() {
        return 0.0;
    }
    let sq: f64 = stereo.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    (sq / stereo.len() as f64).sqrt()
}

#[test]
fn sound_bank_validation_refuses_missing_sounds_and_unknown_events() {
    // 1. Bank naming a sound not listed in the level's asset table -> refused cleanly at load.
    {
        let folder = Folder::new("bank-missing-sound");
        folder.write(
            "audio/main.bsbank",
            br#"{
                "format": "sound-bank",
                "version": 1,
                "events": { "boom": { "sound": "missing_boom" } }
            }"#,
        );
        let level = folder.level("bad1", &[("main", "audio/main.bsbank")], "");
        let project = Project::open(&level).unwrap();
        let err = project.load("bad1").unwrap_err();
        assert!(
            err.contains("missing_boom") && err.contains("not a sound asset"),
            "unexpected error: {err}"
        );
    }

    // 2. Bank naming a non-sound asset (a script) -> refused cleanly at load.
    {
        let folder = Folder::new("bank-wrong-kind");
        folder.write("scripts/a.luau", b"function start() end\n");
        folder.write(
            "audio/main.bsbank",
            br#"{
                "format": "sound-bank",
                "version": 1,
                "events": { "boom": { "sound": "a" } }
            }"#,
        );
        let level = folder.level(
            "bad2",
            &[("a", "scripts/a.luau"), ("main", "audio/main.bsbank")],
            "",
        );
        let project = Project::open(&level).unwrap();
        let err = project.load("bad2").unwrap_err();
        assert!(
            err.contains("is a script"),
            "expected wrong asset kind error, got: {err}"
        );
    }

    // 3. Level `sound` component naming an event absent from the bank -> refused cleanly at load.
    {
        let folder = Folder::new("bank-missing-event");
        folder.write("audio/beep.wav", &wav_sine(440.0, 2_400, 0.3));
        folder.write(
            "audio/main.bsbank",
            br#"{
                "format": "sound-bank",
                "version": 1,
                "events": { "beep_ev": { "sound": "beep" } }
            }"#,
        );
        let level = folder.level(
            "bad3",
            &[("beep", "audio/beep.wav"), ("main", "audio/main.bsbank")],
            "entity 1 \"Speaker\"\n  sound main event \"does_not_exist\" volume 1 pitch 1 range 10\n",
        );
        let project = Project::open(&level).unwrap();
        let err = project.load("bad3").unwrap_err();
        assert!(
            err.contains("does_not_exist"),
            "expected missing event error, got: {err}"
        );
    }
}

#[test]
fn bank_events_parameters_snapshots_fade_stop_and_seeded_replay_determinism() {
    let bank = r#"{
        "format": "sound-bank",
        "version": 1,
        "params": [
            { "name": "heat", "default": 0, "min": 0, "max": 1 }
        ],
        "events": {
            "step_rand": {
                "bus": "effects",
                "container": {
                    "type": "random",
                    "avoid_repeat": true,
                    "children": [
                        { "type": "clip", "sound": "t300" },
                        { "type": "clip", "sound": "t600" },
                        { "type": "clip", "sound": "t1200" }
                    ]
                }
            },
            "beacon": {
                "bus": "effects",
                "loop": true,
                "bindings": [
                    { "param": "heat", "target": "volume_db", "curve": [[0, 0], [1, -12]] }
                ],
                "sound": "t2000"
            }
        },
        "snapshots": {
            "muffled": {
                "fade": 0.01,
                "buses": {
                    "effects": { "volume": 0.25, "low_pass": 500 }
                }
            }
        }
    }"#;

    let script = r#"
local step_n = 0
local handle = 0
function fixed_update()
    step_n += 1
    if step_n == 1 then
        handle = audio.post("beacon", { on = entity })
    elseif step_n == 2 then
        audio.post("step_rand")
    elseif step_n == 10 then
        audio.post("step_rand")
    elseif step_n == 18 then
        audio.set_param("heat", 1.0, handle)
    elseif step_n == 28 then
        audio.snapshot("muffled", 0.01)
    elseif step_n == 38 then
        audio.stop(handle, 0.02)
    end
end
"#;

    let folder = Folder::new("sound-bank-replay");
    folder.write("audio/t300.wav", &wav_sine(300.0, 2_400, 0.35));
    folder.write("audio/t600.wav", &wav_sine(600.0, 2_400, 0.35));
    folder.write("audio/t1200.wav", &wav_sine(1_200.0, 2_400, 0.35));
    folder.write("audio/t2000.wav", &wav_sine(2_000.0, 4_800, 0.4));
    folder.write("audio/main.bsbank", bank.as_bytes());
    folder.write("scripts/play.luau", script.as_bytes());

    let level = folder.level(
        "play",
        &[
            ("t300", "audio/t300.wav"),
            ("t600", "audio/t600.wav"),
            ("t1200", "audio/t1200.wav"),
            ("t2000", "audio/t2000.wav"),
            ("main", "audio/main.bsbank"),
            ("play", "scripts/play.luau"),
        ],
        "entity 1 \"Camera\"\n  camera fov 60 near 0.1 far 100 active\n\
         entity 2 \"Actor\"\n  position 0 0 -2\n  script play\n",
    );

    let run = |seed: u64| -> Vec<f32> {
        let opts = GameOptions {
            seed,
            ..GameOptions::default()
        };
        let mut game = Game::new(Project::open(&level).unwrap(), opts).unwrap();
        let mut speaker = offline_speaker(0.0);
        render_steps(&mut game, &mut speaker, 48)
    };

    let run_a = run(42);
    let run_b = run(42);
    let run_c = run(999);

    // 1. Replay determinism: same seed produces bit-identical mixed audio (same random picks!).
    assert_eq!(
        run_a, run_b,
        "identical seed must produce bit-identical audio including random containers"
    );
    // Different seed picks a different random variation.
    assert_ne!(
        run_a[..20 * (SR as usize / 60) * 2],
        run_c[..20 * (SR as usize / 60) * 2],
        "different seed should choose different random container variations"
    );

    // 2. Check parameter curve (-12 dB), snapshot (0.25x + 500 Hz LPF), and fade stop!
    let step_samples = (SR as usize / 60) * 2;
    let mag_open = goertzel_left(&run_a[4 * step_samples..14 * step_samples], 2_000.0);
    let mag_param = goertzel_left(&run_a[21 * step_samples..27 * step_samples], 2_000.0);
    let mag_snap = goertzel_left(&run_a[31 * step_samples..37 * step_samples], 2_000.0);
    let tail_rms = rms(&run_a[43 * step_samples..48 * step_samples]);

    let drop_db = 20.0 * (mag_param / mag_open).log10();
    assert!(
        (drop_db - (-12.0)).abs() < 1.0,
        "expected ~-12 dB from heat=1 curve, got {drop_db:.2} dB (open={mag_open:.4}, param={mag_param:.4})"
    );
    assert!(
        mag_snap < mag_param * 0.15,
        "muffled snapshot (0.25x + 500 Hz LPF) should heavily attenuate 2 kHz: param={mag_param:.4}, snap={mag_snap:.4}"
    );
    assert!(
        tail_rms < 1e-4,
        "audio.stop(h, 0.02) must fade beacon to silence: tail_rms={tail_rms:.6}"
    );
}

#[test]
fn interactive_music_states_layers_and_stingers_work_from_scripts() {
    let bank = r#"{
        "format": "sound-bank",
        "version": 1,
        "music": {
            "segments": {
                "explore": {
                    "bpm": 120,
                    "time_signature": [4, 4],
                    "layers": [
                        { "name": "base", "sound": "m200", "gain": 0.4 },
                        { "name": "drums", "sound": "m800", "gain": 0.4, "param": "tension", "curve": [[0, 0], [1, 1]] }
                    ]
                },
                "combat": {
                    "bpm": 120,
                    "time_signature": [4, 4],
                    "sound": "m500"
                }
            },
            "transitions": [
                { "from": "explore", "to": "combat", "sync": "immediate", "fade": 0.01 }
            ],
            "states": {
                "calm": { "segment": "explore", "params": { "tension": 0.0 } },
                "intense": { "segment": "explore", "params": { "tension": 1.0 } }
            }
        }
    }"#;

    let script = r#"
local t = 0
function fixed_update()
    t += 1
    if t == 1 then
        audio.music("calm")
    elseif t == 15 then
        audio.music("intense", { fade = 0.01 })
    elseif t == 30 then
        audio.music("combat", { sync = "immediate", fade = 0.01, stinger = "sting" })
    elseif t == 45 then
        audio.bus("music", 0.25, 0.01)
    elseif t == 58 then
        audio.stop_music(0.02)
    end
end
"#;

    let folder = Folder::new("music-script");
    folder.write("audio/m200.wav", &wav_sine(200.0, 48_000, 0.5));
    folder.write("audio/m500.wav", &wav_sine(500.0, 48_000, 0.5));
    folder.write("audio/m800.wav", &wav_sine(800.0, 48_000, 0.5));
    folder.write("audio/sting.wav", &wav_sine(1_600.0, 4_800, 0.4));
    folder.write("audio/main.bsbank", bank.as_bytes());
    folder.write("scripts/dj.luau", script.as_bytes());

    let level = folder.level(
        "dj",
        &[
            ("m200", "audio/m200.wav"),
            ("m500", "audio/m500.wav"),
            ("m800", "audio/m800.wav"),
            ("sting", "audio/sting.wav"),
            ("main", "audio/main.bsbank"),
            ("dj", "scripts/dj.luau"),
        ],
        "entity 1 \"Cam\"\n  camera fov 60 near 0.1 far 100 active\n\
         entity 2 \"DJ\"\n  script dj\n",
    );

    let mut game = start(&level);
    let mut speaker = offline_speaker(0.0);
    let pcm = render_steps(&mut game, &mut speaker, 70);
    let ss = (SR as usize / 60) * 2;

    // Phase 1 (calm): 200 Hz present, 800 Hz silent.
    let calm_200 = goertzel_left(&pcm[4 * ss..14 * ss], 200.0);
    let calm_800 = goertzel_left(&pcm[4 * ss..14 * ss], 800.0);
    assert!(
        calm_200 > 0.1 && calm_800 < 1e-3,
        "calm: 200={calm_200:.4}, 800={calm_800:.4}"
    );

    // Phase 2 (intense): both 200 Hz and 800 Hz present!
    let int_800 = goertzel_left(&pcm[20 * ss..29 * ss], 800.0);
    assert!(
        int_800 > 0.1,
        "intense layer should fade in: 800={int_800:.4}"
    );

    // Phase 3 (combat + stinger): 500 Hz active, stinger 1600 Hz fired on transition!
    let cmb_500 = goertzel_left(&pcm[34 * ss..44 * ss], 500.0);
    let sting_1600 = goertzel_left(&pcm[30 * ss..36 * ss], 1_600.0);
    assert!(
        cmb_500 > 0.2 && sting_1600 > 0.1,
        "combat={cmb_500:.4}, stinger={sting_1600:.4}"
    );

    // Phase 4 (music bus volume = 0.25): 500 Hz drops by ~4x!
    let quiet_500 = goertzel_left(&pcm[49 * ss..57 * ss], 500.0);
    assert!(
        (quiet_500 / cmb_500 - 0.25).abs() < 0.05,
        "music bus volume 0.25 expected 0.25x, got {:.3}",
        quiet_500 / cmb_500
    );

    // Phase 5 (stop_music): silence.
    let end_rms = rms(&pcm[64 * ss..70 * ss]);
    assert!(
        end_rms < 1e-4,
        "stop_music did not silence output: {end_rms:.6}"
    );
}

#[test]
fn music_begins_with_the_usual_values_and_loops_without_a_seam_at_any_rate() {
    let bank = r#"{
        "version": 1,
        "params": [{ "name": "tension", "default": 1 }],
        "music": { "segments": { "explore": { "bpm": 120, "layers": [
            { "name": "drums", "sound": "drums", "param": "tension", "curve": [[0, 0], [1, 1]] }
        ] } } }
    }"#;
    let folder = Folder::new("music-usual");
    // One second, two beats, from a file at another rate than the engine's.
    let wave = wav_sine_at(44_100, 200.0, 44_100, 0.5);
    folder.write("audio/drums.wav", &wave);
    folder.write("audio/main.bsbank", bank.as_bytes());
    let script = "function start() audio.music(\"explore\") end\n";
    folder.write("scripts/dj.luau", script.as_bytes());
    let level = folder.level(
        "dj",
        &[
            ("drums", "audio/drums.wav"),
            ("main", "audio/main.bsbank"),
            ("dj", "scripts/dj.luau"),
        ],
        "entity 1 \"Cam\"\n  camera fov 60 near 0.1 far 100 active\n\
         entity 2 \"DJ\"\n  script dj\n",
    );
    let mut game = start(&level);
    let mut speaker = offline_speaker(0.0);
    let pcm = render_steps(&mut game, &mut speaker, 190);
    let left: Vec<f32> = pcm.iter().step_by(2).skip(4_800).copied().collect();
    let peak = left.iter().copied().fold(0.0, f32::max);
    assert!(peak > 0.1, "a value that nobody set: {peak}");
    let steepest = peak * TAU * 200.0 / SR as f32;
    let step = left.windows(2).map(|two| (two[1] - two[0]).abs());
    let step = step.fold(0.0, f32::max);
    assert!(step < 1.05 * steepest, "a click: {step} over {steepest}");
}

#[test]
fn what_begins_while_the_output_opens_is_heard_from_where_it_is_by_then() {
    let folder = Folder::new("opening");
    let wave = |i: usize| {
        let hz = if i < SR as usize / 4 { 480.0 } else { 960.0 };
        0.5 * (TAU * hz * i as f32 / SR as f32).sin()
    };
    let wave = wav_of(SR, (0..SR as usize * 20).map(wave));
    folder.write("audio/two.wav", &wave);
    folder.write("audio/short.wav", &wav_sine(1_600.0, 24_000, 0.5));
    let script = "function start()\n  audio.play(\"two\")\n  \
                  audio.stop(audio.play(\"short\"))\nend\n";
    folder.write("scripts/dj.luau", script.as_bytes());
    let level = folder.level(
        "dj",
        &[
            ("two", "audio/two.wav"),
            ("short", "audio/short.wav"),
            ("dj", "scripts/dj.luau"),
        ],
        "entity 1 \"Cam\"\n  camera fov 60 near 0.1 far 100 active\n\
         entity 2 \"DJ\"\n  script dj\n",
    );
    let mut game = start(&level);
    let (opens, wait) = channel();
    let mut speaker = Speaker::opening(wait);
    for _ in 0..5 {
        step(&mut game);
        let view = game.picture().view;
        assert_eq!(speaker.play(&mut game, &view), [""; 0]);
        assert!(speaker.engine_mut().is_none());
    }
    // Longer than the first of the two tones.
    std::thread::sleep(Duration::from_millis(300));
    opens.send(Ok(offline(0.0))).unwrap();
    let pcm = render_steps(&mut game, &mut speaker, 12);
    let [first, second, ended] = [480.0, 960.0, 1_600.0].map(|hz| goertzel_left(&pcm, hz));
    assert!(second > 0.1, "{second}");
    assert!(first < 0.01 && ended < 0.01, "{first} {ended}");

    let (opens, wait) = channel();
    let mut speaker = Speaker::opening(wait);
    opens.send(Err("nothing is plugged in".to_owned())).unwrap();
    let view = game.picture().view;
    let told = speaker.play(&mut game, &view);
    assert_eq!(told, ["there is no sound: nothing is plugged in"]);
    step(&mut game);
    assert_eq!(speaker.play(&mut game, &view), [""; 0], "once is enough");
}

#[test]
fn a_directional_sound_follows_the_front_of_its_object() {
    let bank = r#"{ "version": 1, "events": { "horn": { "sound": "tone", "loop": true,
        "attenuation": { "type": "linear", "ref": 5, "max": 50 },
        "cone": { "inner": 60, "outer": 90, "outer_gain": 0.1 } } } }"#;
    let folder = Folder::new("horn");
    folder.write("audio/tone.wav", &wav_sine(480.0, 48_000, 0.5));
    folder.write("audio/main.bsbank", bank.as_bytes());
    // It begins with its back to the ear and turns round.
    let script = "local t = 0\nfunction fixed_update()\n  t += 1\n  \
                  if t == 30 then entity.rotation = vector.create(0, 180, 0) end\nend\n";
    folder.write("scripts/turn.luau", script.as_bytes());
    let level = folder.level(
        "horn",
        &[
            ("tone", "audio/tone.wav"),
            ("main", "audio/main.bsbank"),
            ("turn", "scripts/turn.luau"),
        ],
        "entity 1 \"Cam\"\n  camera fov 60 near 0.1 far 100 active\n\
         entity 2 \"Horn\"\n  position 0 0 -4\n  \
         sound main event \"horn\" volume 1 pitch 1 range 30 loop autoplay\n  script turn\n",
    );
    let mut game = start(&level);
    let mut speaker = offline_speaker(0.0);
    let pcm = render_steps(&mut game, &mut speaker, 60);
    let ss = (SR as usize / 60) * 2;
    let back = goertzel_left(&pcm[10 * ss..25 * ss], 480.0);
    let front = goertzel_left(&pcm[40 * ss..55 * ss], 480.0);
    assert!(front > 0.1, "{front}");
    assert!(
        (back / front - 0.1).abs() < 0.01,
        "back {back}, front {front}"
    );
}

#[test]
fn reverb_zones_and_physics_raycast_occlusion_affect_mixed_samples() {
    // 1. Reverb zone: inside the room produces a strong reverb tail after a burst stops; outside is dry.
    let run_reverb = |cam_x: f32| -> f64 {
        let folder = Folder::new(&format!("reverb-zone-{}", cam_x as i32));
        folder.write("audio/burst.wav", &wav_sine(1_000.0, 2_400, 0.5));
        let body = format!(
            "entity 1 \"Cam\"\n  position {cam_x} 0 0\n  camera fov 60 near 0.1 far 100 active\n\
             entity 2 \"Room\"\n  position 0 0 0\n  reverb box 10 6 10 decay 2.5 damping 0.2 wet 0.8 send 0.9 fade 1 priority 1\n\
             entity 3 \"Emitter\"\n  position {cam_x} 0 -3\n  sound burst volume 1 pitch 1 range 30 autoplay\n"
        );
        let level = folder.level("rev", &[("burst", "audio/burst.wav")], &body);
        let mut game = start(&level);
        let mut speaker = offline_speaker(0.0);
        let pcm = render_steps(&mut game, &mut speaker, 20);
        let ss = (SR as usize / 60) * 2;
        // Dry burst lasts 2400 samples = 3 steps; check tail across steps 8..18!
        rms(&pcm[8 * ss..18 * ss])
    };
    let tail_inside = run_reverb(0.0);
    let tail_outside = run_reverb(40.0);
    assert!(
        tail_inside > 1e-3 && tail_outside < 1e-5,
        "reverb zone tail inside={tail_inside:.6}, outside={tail_outside:.6}"
    );

    // 2. Physics raycast occlusion: solid wall between listener (0,0,0) and emitter (0,0,-4)
    //    strongly attenuates a 2 kHz tone; a sensor in the same place does NOT occlude.
    let run_occ = |wall_line: &str, tag: &str| -> f64 {
        let folder = Folder::new(&format!("occlusion-{tag}"));
        folder.write("audio/tone.wav", &wav_sine(2_000.0, 4_800, 0.5));
        let body = format!(
            "entity 1 \"Cam\"\n  position 0 0 0\n  camera fov 60 near 0.1 far 100 active\n\
             entity 2 \"Emitter\"\n  position 0 0 -4\n  sound tone volume 1 pitch 1 range 30 loop autoplay\n\
             {wall_line}"
        );
        let level = folder.level("occ", &[("tone", "audio/tone.wav")], &body);
        let mut game = start(&level);
        let mut speaker = offline_speaker(0.0);
        let pcm = render_steps(&mut game, &mut speaker, 15);
        let ss = (SR as usize / 60) * 2;
        goertzel_left(&pcm[6 * ss..14 * ss], 2_000.0)
    };
    let clear = run_occ("", "clear");
    let blocked = run_occ(
        "entity 3 \"Wall\"\n  position 0 0 -2\n  collider box 6 4 0.5 static\n",
        "wall",
    );
    let sensor = run_occ(
        "entity 3 \"Zone\"\n  position 0 0 -2\n  collider box 6 4 0.5 sensor\n",
        "sensor",
    );
    assert!(
        blocked < clear * 0.20,
        "solid wall should strongly occlude 2 kHz: clear={clear:.4}, blocked={blocked:.4}"
    );
    assert!(
        (sensor - clear).abs() < clear * 0.05,
        "sensor should not occlude audio: clear={clear:.4}, sensor={sensor:.4}"
    );
}

#[test]
fn multiplayer_events_steering_dedup_music_scope_and_late_joiner() {
    let bank = r#"{
        "format": "sound-bank",
        "version": 1,
        "events": {
            "ping": {
                "bus": "effects",
                "container": {
                    "type": "random",
                    "children": [
                        { "type": "clip", "sound": "s1" },
                        { "type": "clip", "sound": "s2" }
                    ]
                }
            },
            "hum_loop": {
                "bus": "effects",
                "loop": true,
                "sound": "s1"
            },
            "bell": {
                "bus": "effects",
                "sound": "s2"
            }
        },
        "music": {
            "segments": {
                "local_theme": { "bpm": 120, "sound": "s1" },
                "boss_theme": { "bpm": 120, "sound": "s2" }
            }
        }
    }"#;

    let ctrl_script = r#"
function control()
    if input.pressed("jump") then
        audio.post("ping", { on = entity })
    end
end
"#;

    let server_script = r#"
local t = 0
function start()
    audio.post("hum_loop")
    audio.music("local_theme")
    audio.music("boss_theme", { everyone = true })
end
function fixed_update()
    t += 1
    if t == 120 then
        audio.post("bell", { at = vector.create(1, 0, -2) })
    end
end
"#;

    let mut table = Table::build(
        "net-sound",
        Conditions::default(),
        NetSettings::default(),
        None,
        |folder| {
            folder.write("audio/s1.wav", &wav_sine(400.0, 2_400, 0.3));
            folder.write("audio/s2.wav", &wav_sine(800.0, 2_400, 0.3));
            folder.write("audio/main.bsbank", bank.as_bytes());
            folder.write("scripts/hero.luau", ctrl_script.as_bytes());
            folder.write("scripts/srv.luau", server_script.as_bytes());
            folder.write("scripts/rules.luau", RULES.as_bytes());
            folder.level(
                "net",
                &[
                    ("s1", "audio/s1.wav"),
                    ("s2", "audio/s2.wav"),
                    ("main", "audio/main.bsbank"),
                    ("hero", "scripts/hero.luau"),
                    ("srv", "scripts/srv.luau"),
                    ("rules", "scripts/rules.luau"),
                ],
                &format!(
                    "prefab hero\n  node 1 \"Hero\"\n    collider capsule 0.4 1.8 character 70\n    script hero\n    tags hero\n\
                     {FLOOR}\
                     entity 2 \"ServerAudio\"\n  script srv\n\
                     entity 99 \"Rules\"\n  script rules\n"
                ),
            )
        },
    );

    // Guest 1 joins early and gets its own Hero via `rules.luau`.
    table.join(1);
    table.all_playing();
    table.wait(10);

    // Clear initial commands on server and guest 1.
    let _ = table.server.take_sounds();
    let g1_init = table.guests[0].take_sounds();
    // Guest 1 MUST have received the server's looping bank event `hum_loop` AND `boss_theme`
    // (everyone=true), and MUST NOT have received `local_theme` (everyone=false)!
    assert!(
        g1_init
            .iter()
            .any(|c| matches!(c, SoundCommand::Start(_, v) if v.sound == "hum_loop")),
        "guest 1 missing hum_loop: {g1_init:?}"
    );
    assert!(
        g1_init
            .iter()
            .any(|c| matches!(c, SoundCommand::Music(m) if m.name == "boss_theme")),
        "guest 1 missing shared boss_theme: {g1_init:?}"
    );
    assert!(
        !g1_init
            .iter()
            .any(|c| matches!(c, SoundCommand::Music(m) if m.name == "local_theme")),
        "guest 1 must NOT receive local_theme: {g1_init:?}"
    );

    // Guest 2 joins AFTER start (late joiner) -> must receive ongoing loop AND server-wide music!
    table.join(2);
    table.all_playing();
    table.wait(10);
    let g2_init = table.guests[1].take_sounds();
    assert!(
        g2_init
            .iter()
            .any(|c| matches!(c, SoundCommand::Start(_, v) if v.sound == "hum_loop")),
        "late joiner guest 2 missing ongoing hum_loop: {g2_init:?}"
    );
    assert!(
        g2_init
            .iter()
            .any(|c| matches!(c, SoundCommand::Music(m) if m.name == "boss_theme")),
        "late joiner guest 2 missing ongoing boss_theme: {g2_init:?}"
    );

    // Verify guest 1 owns its hero before steering.
    let g1_player = table.guests[0].world().local_player().unwrap();
    assert!(own(&table.guests[0], g1_player).is_some());

    // Steering player (guest 1) presses jump -> hears `ping` IMMEDIATELY and
    // EXACTLY ONCE (not duplicated when server runs their command), while guest 2 hears it once too!
    let _ = table.guests[0].take_sounds();
    let _ = table.guests[1].take_sounds();
    tap(&mut table.guests[0], GamepadButton::South);
    table.frame();
    let immediate_g1 = table.guests[0].take_sounds();
    let immediate_pings = immediate_g1
        .iter()
        .filter(|c| matches!(c, SoundCommand::Start(_, v) if v.sound == "ping"))
        .count();
    assert_eq!(
        immediate_pings, 1,
        "steering player must hear ping immediately without delay: {immediate_g1:?}"
    );

    // Advance enough frames for server round-trip; steering player must NOT hear a second copy,
    // while guest 2 MUST hear it once!
    table.wait(40);
    let later_g1 = table.guests[0].take_sounds();
    let later_g1_pings = later_g1
        .iter()
        .filter(|c| matches!(c, SoundCommand::Start(_, v) if v.sound == "ping"))
        .count();
    assert_eq!(
        later_g1_pings, 0,
        "steering player must NOT hear their own sound twice: {later_g1:?}"
    );

    let g2_cmds = table.guests[1].take_sounds();
    let g2_pings = g2_cmds
        .iter()
        .filter(|c| matches!(c, SoundCommand::Start(_, v) if v.sound == "ping"))
        .count();
    assert_eq!(
        g2_pings, 1,
        "other player (guest 2) must hear the steered event once: {g2_cmds:?}"
    );

    // Advance past t == 120 so the server broadcasts `bell` to everyone.
    table.wait(120);
    let g1_bells = table.guests[0]
        .take_sounds()
        .iter()
        .filter(|c| matches!(c, SoundCommand::Start(_, v) if v.sound == "bell"))
        .count();
    let g2_bells = table.guests[1]
        .take_sounds()
        .iter()
        .filter(|c| matches!(c, SoundCommand::Start(_, v) if v.sound == "bell"))
        .count();
    assert!(
        g1_bells == 1 && g2_bells == 1,
        "server-started event must reach every guest once: g1={g1_bells}, g2={g2_bells}"
    );
}

#[test]
fn banks_and_music_of_a_world_in_parts_are_read_when_they_are_needed() {
    let bank = r#"{
        "format": "sound-bank",
        "version": 1,
        "events": {
            "hum": { "loop": true, "sound": "m800" },
            "never": { "sound": "bad" }
        },
        "music": {
            "segments": {
                "explore": { "bpm": 120, "layers": [
                    { "name": "base", "sound": "m200", "gain": 0.4 },
                    { "name": "drums", "sound": "m300", "gain": 0.4,
                      "param": "tension", "curve": [[0, 0], [1, 1]] }
                ] },
                "combat": { "bpm": 120, "sound": "m500" }
            },
            "transitions": [
                { "from": "explore", "to": "combat", "sync": "immediate", "fade": 0.01,
                  "stinger": "sting" }
            ],
            "states": {
                "calm": { "segment": "explore", "params": { "tension": 0.0 } },
                "tense": { "segment": "explore", "params": { "tension": 1.0 } }
            }
        }
    }"#;
    let script = r#"
        function on_event(name)
            if name == "hum" then audio.post("hum") else audio.music(name, { fade = 0.01 }) end
        end
    "#;
    let folder = Folder::new("sound-parts");
    let mut assets = vec![
        ("main".to_owned(), "main.bsbank".to_owned()),
        ("dj".to_owned(), "dj.luau".to_owned()),
    ];
    let tones = [("m200", 200.0), ("m300", 300.0), ("m500", 500.0)];
    for (name, tone) in [tones.as_slice(), &[("m800", 800.0), ("sting", 1_600.0)]].concat() {
        folder.write(&format!("{name}.wav"), &wav_sine(tone, 48_000, 0.4));
        assets.push((name.to_owned(), format!("{name}.wav")));
    }
    let tone = wav_sine(100.0, 4_800, 0.4);
    folder.write("bad.wav", &tone);
    assets.push(("bad".to_owned(), "bad.wav".to_owned()));
    folder.write("main.bsbank", bank.as_bytes());
    folder.write("dj.luau", script.as_bytes());
    let assets: Vec<_> = assets
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let level = folder.level(
        "parts",
        &assets,
        "world\n  size 1000 100 1000\n  parts 16 reach 48\n\
         entity 1 \"Camera\"\n  always\n  camera fov 60 near 0.1 far 100\n\
         entity 2 \"DJ\"\n  always\n  script dj\n\
         entity 3 \"Radio\"\n  position 0 0 -4\n  sound main event \"hum\" range 20 autoplay\n\
         entity 4 \"Far\"\n  position 400 0 0\n  sound bad volume 1 range 20 autoplay\n",
    );
    // Nobody plays it, so nobody notices.
    folder.write("bad.wav", &vec![0; tone.len()]);

    let mut game = start(&level);
    let mut speaker = offline_speaker(0.0);
    speaker.set_idle(std::time::Duration::from_millis(60));
    // Files are read beside the game, so it takes as long as it takes.
    let until = |game: &mut Game, speaker: &mut Speaker, on: &[f32], off: &[f32]| {
        let mut heard = Vec::new();
        for _ in 0..400 {
            let pcm = render_steps(game, speaker, 6);
            let tones = |tones: &[f32]| -> Vec<f64> {
                tones
                    .iter()
                    .map(|tone| goertzel_left(&pcm, *tone))
                    .collect()
            };
            heard = tones(on);
            if heard.iter().all(|v| *v > 0.05) && tones(off).iter().all(|v| *v < 0.01) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("{on:?} without {off:?}: {heard:?}");
    };
    let ask = |game: &mut Game, name: &str| {
        let event = game_script::Event {
            name: name.to_owned(),
            data: None,
            sender: None,
            everywhere: false,
        };
        game.send_event(Some(2), event);
    };
    until(&mut game, &mut speaker, &[800.0], &[200.0]);
    ask(&mut game, "calm");
    until(&mut game, &mut speaker, &[200.0, 800.0], &[300.0]);
    // What plays stays in memory: another state of the same piece needs no file.
    std::thread::sleep(std::time::Duration::from_millis(100));
    let drums = wav_sine(300.0, 48_000, 0.4);
    folder.write("m300.wav", &vec![0; drums.len()]);
    ask(&mut game, "tense");
    until(&mut game, &mut speaker, &[200.0, 300.0], &[]);
    folder.write("m300.wav", &drums);
    ask(&mut game, "combat");
    until(&mut game, &mut speaker, &[500.0, 1_600.0], &[200.0, 300.0]);
    // By now the first piece has been forgotten, and is read again.
    std::thread::sleep(std::time::Duration::from_millis(100));
    render_steps(&mut game, &mut speaker, 2);
    ask(&mut game, "calm");
    until(&mut game, &mut speaker, &[200.0], &[300.0, 500.0]);

    // So is the event, whose file is broken now. That is said once.
    std::thread::sleep(std::time::Duration::from_millis(100));
    render_steps(&mut game, &mut speaker, 2);
    folder.write("m800.wav", &vec![0; drums.len()]);
    ask(&mut game, "hum");
    let mut problems = Vec::new();
    for _ in 0..100 {
        step(&mut game);
        let view = game.picture().view;
        problems.extend(speaker.play(&mut game, &view));
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(
        problems[0].contains("sound `m800` cannot be played"),
        "{problems:?}"
    );
}

/// Half a second each, so that what is heard says where in the file it is.
const TONES: [f32; 4] = [300.0, 600.0, 1_200.0, 2_400.0];

/// A game with a cutscene that has a plain sound at 0.5 s and an event of a bank, which loops, at
/// 2 s. Both begin in the middle of the same file.
fn scene_with_sounds(name: &str, more: &str, script: &str) -> (Folder, Game) {
    let folder = Folder::new(name);
    let half = SR as usize / 2;
    let wave = |i: usize| 0.4 * (TAU * TONES[i / half] * i as f32 / SR as f32).sin();
    folder.write("audio/tones.wav", &wav_of(SR, (0..4 * half).map(wave)));
    let bank = r#"{ "version": 1, "events": { "hum": { "sound": "tones", "loop": true } } }"#;
    folder.write("audio/main.bsbank", bank.as_bytes());
    let scene = format!(
        r#"{{ "format": "sequence", "version": 1, "length": 4, "sounds": [
            {{ "at": 0.5, "sound": "../audio/tones.wav", "start": 1 }},
            {{ "at": 2, "sound": "../audio/main.bsbank", "event": "hum", "start": 1.5, "length": 1 }}
        ]{more} }}"#
    );
    folder.write("scenes/scene.bsseq", scene.as_bytes());
    folder.write("scripts/play.luau", script.as_bytes());
    let assets = [
        ("tones", "audio/tones.wav"),
        ("main", "audio/main.bsbank"),
        ("scene", "scenes/scene.bsseq"),
        ("play", "scripts/play.luau"),
    ];
    let body = "entity 1 \"Scene\"\n  script play\n  sequence scene\n\
                entity 2 \"Camera\"\n  camera fov 60 near 0.1 far 100 active\n";
    let level = folder.level("scene", &assets, body);
    let game = Game::new(Project::open(&level).unwrap(), GameOptions::default()).unwrap();
    (folder, game)
}

/// What is heard with the time of the cutscene at the end of each step.
fn listen(game: &mut Game, steps: usize) -> Vec<(f64, Vec<f32>)> {
    let mut speaker = offline_speaker(0.0);
    let heard = (0..steps).map(|_| {
        let pcm = render_steps(game, &mut speaker, 1);
        let now = game_script::SequenceHost::sequence(game.world(), 1);
        (now.map_or(-1.0, |now| now.time), pcm)
    });
    heard.collect()
}

/// Which of the tones is heard between two times of the cutscene, if any.
#[track_caller]
fn tone(heard: &[(f64, Vec<f32>)], from: f64, to: f64) -> Option<f32> {
    let inside = heard.iter().filter(|(time, _)| *time > from && *time < to);
    let pcm: Vec<f32> = inside.flat_map(|(_, pcm)| pcm).copied().collect();
    assert!(pcm.len() > 4_000, "nothing from {from} to {to}");
    if rms(&pcm) < 1e-3 {
        return None;
    }
    let loud = TONES.map(|tone| goertzel_left(&pcm, tone));
    let most = loud.into_iter().fold(0.0, f64::max);
    let clear = loud.iter().filter(|mag| **mag > 0.2 * most).count();
    assert_eq!(clear, 1, "one of them from {from} to {to}: {loud:?}");
    TONES
        .into_iter()
        .zip(loud)
        .find(|(_, mag)| *mag == most)
        .map(|(tone, _)| tone)
}

#[test]
fn sounds_of_a_cutscene_begin_where_it_says() {
    let script = "function start() entity:play_sequence() end";
    let (_folder, mut game) = scene_with_sounds("scene-sounds", "", script);
    let heard = listen(&mut game, 235);
    for (from, to, wanted) in [
        (0.05, 0.45, None),
        (0.55, 0.95, Some(1_200.0)),
        (1.05, 1.45, Some(2_400.0)),
        // The file is over.
        (1.55, 1.95, None),
        (2.05, 2.45, Some(2_400.0)),
        // It loops from the beginning of the file, not from where it began.
        (2.55, 2.95, Some(300.0)),
        (3.1, 3.8, None),
    ] {
        assert_eq!(tone(&heard, from, to), wanted, "from {from} to {to}");
    }
}

#[test]
fn whoever_comes_into_a_cutscene_later_hears_the_rest_of_its_sounds() {
    // It begins in the middle of the first sound, and jumps into the middle of the other one.
    let script = "local jumped = false\n\
        function start() entity:play_sequence({ from = 0.75 }) end\n\
        function fixed_update()\n  local now = entity.sequence_time\n  \
        if not jumped and now and now > 1.3 then\n    jumped = true\n    \
        entity.sequence_time = 2.3\n  end\nend";
    let (_folder, mut game) = scene_with_sounds("scene-later", "", script);
    let heard = listen(&mut game, 120);
    for (from, to, wanted) in [
        (0.76, 0.96, Some(1_200.0)),
        (1.05, 1.28, Some(2_400.0)),
        (2.34, 2.46, Some(2_400.0)),
        (2.55, 2.95, Some(300.0)),
        (3.1, 3.4, None),
    ] {
        assert_eq!(tone(&heard, from, to), wanted, "from {from} to {to}");
    }

    // While it stands still nothing is heard of a sound that it jumped into. It comes when it goes on.
    let script = "local t = 0\n\
        function start() entity:play_sequence({ from = 0.7, speed = 0 }) end\n\
        function fixed_update()\n  t += 1\n  if t == 30 then entity.sequence_speed = 1 end\nend";
    let (_folder, mut game) = scene_with_sounds("scene-waits", "", script);
    let heard = listen(&mut game, 60);
    assert_eq!(tone(&heard, 0.69, 0.701), None);
    assert_eq!(tone(&heard, 0.73, 0.96), Some(1_200.0));
}

#[test]
fn sounds_that_are_switched_off_in_a_cutscene_are_silent() {
    let script = "function start() entity:play_sequence() end";
    let off = r#", "off": ["sounds"]"#;
    let (_folder, mut game) = scene_with_sounds("scene-off", off, script);
    let heard = listen(&mut game, 230);
    assert_eq!(tone(&heard, 0.0, 3.8), None);
}
