//! W12-I: WAV take import and non-blocking song playback in the DAW workspace.

use crate::scratch;

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use daw::decode_pcm16_wav;
use desktop_studio::DesktopStudioApp as App;
use desktop_studio::daw_workspace::{DAW_SAMPLE_RATE, DawWorkspace, SongState, samples_to_time};
use desktop_studio::studio_shell::StudioId;
use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::wav::{encode_pcm16_stereo_wav_bytes, encode_wav};
use timeline::time::Time;

const RATE: usize = DAW_SAMPLE_RATE as usize;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), tag))
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A stereo tone whose channels differ, so swapped channels are caught.
fn tone(frames: usize) -> Vec<[i16; 2]> {
    (0..frames)
        .map(|n| {
            let v = (std::f64::consts::TAU * 220.0 * n as f64 / RATE as f64).sin() * 12_000.0;
            [v.round() as i16, (v * 0.5).round() as i16]
        })
        .collect()
}

fn wav(rate: u32, channels: u16, format: AudioSampleFormat, data: Vec<u8>) -> Vec<u8> {
    encode_wav(&AudioBuffer {
        sample_rate: rate,
        channels,
        format,
        data,
    })
    .unwrap()
}

fn stem(ws: &mut DawWorkspace, name: &str) -> Vec<[i16; 2]> {
    let bounce = ws.bounce().unwrap();
    let (_, bytes) = bounce.stems.iter().find(|(n, _)| n == name).unwrap();
    decode_pcm16_wav(bytes).unwrap().1
}

fn wait_for(ws: &DawWorkspace, what: &str, done: impl Fn(&SongState) -> bool) -> SongState {
    let begun = Instant::now();
    loop {
        let state = ws.song_state();
        if done(&state) {
            return state;
        }
        assert!(
            begun.elapsed() < Duration::from_secs(60),
            "timed out waiting for {what}: {state:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn imported_wav_file_becomes_an_exact_placed_take() {
    let dir = TempDir::new("daw-import");
    let source = tone(RATE / 2);
    let path = dir.write(
        "take.wav",
        &encode_pcm16_stereo_wav_bytes(DAW_SAMPLE_RATE, source.as_flattened()),
    );
    let mut ws = DawWorkspace::new(2.0).unwrap();
    let start = samples_to_time(12_345).unwrap();
    let report = ws.import_wav_file("Guitar", start, &path).unwrap();
    assert_eq!(report.track, "Guitar");
    assert_eq!(report.frames, source.len());
    assert_eq!(report.source_channels, 2);
    assert_eq!(report.source_format, AudioSampleFormat::I16);
    assert!(!report.extended_song);
    assert_eq!(ws.track_names(), ["Guitar"]);
    assert!(ws.dirty());

    let rendered = stem(&mut ws, "Guitar");
    assert_eq!(rendered.len(), 2 * RATE);
    assert!(rendered[..12_345].iter().all(|f| *f == [0, 0]));
    assert_eq!(rendered[12_345..12_345 + source.len()], source);
    assert!(
        rendered[12_345 + source.len()..]
            .iter()
            .all(|f| *f == [0, 0])
    );
}

#[test]
fn every_supported_sample_format_converts_to_pcm16() {
    use AudioSampleFormat::{F32, I24, I32, U8};
    let i24 = |v: i32| v.to_le_bytes()[..3].to_vec();
    let cases: Vec<(AudioSampleFormat, Vec<u8>, Vec<i16>)> = vec![
        (U8, vec![128, 0, 255], vec![0, -32_768, 32_512]),
        (
            I24,
            [i24(-8_388_608), i24(256 * 1000 + 128), i24(8_388_607)].concat(),
            vec![-32_768, 1001, 32_767],
        ),
        (
            I32,
            [i32::MIN, 65_536 * -7, i32::MAX]
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect(),
            vec![-32_768, -7, 32_767],
        ),
        (
            F32,
            [-0.5_f32, 0.25, 1.5]
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect(),
            vec![-16_384, 8_192, 32_767],
        ),
    ];
    for (format, data, expected) in cases {
        let mut ws = DawWorkspace::new(1.0).unwrap();
        ws.import_wav_take("Mono", Time(0), &wav(DAW_SAMPLE_RATE, 1, format, data))
            .unwrap();
        let want: Vec<[i16; 2]> = expected.iter().map(|&v| [v, v]).collect();
        assert_eq!(stem(&mut ws, "Mono")[..3], want, "{format:?}");
    }
}

#[test]
fn a_take_past_the_song_end_extends_the_song() {
    let mut ws = DawWorkspace::new(1.0).unwrap();
    let bytes = encode_pcm16_stereo_wav_bytes(DAW_SAMPLE_RATE, tone(RATE).as_flattened());
    let half = samples_to_time(RATE as i64 / 2).unwrap();
    assert!(
        ws.import_wav_take("Long", half, &bytes)
            .unwrap()
            .extended_song
    );
    assert_eq!(ws.duration(), samples_to_time(RATE as i64 * 3 / 2).unwrap());
}

#[test]
fn bad_wav_files_are_refused_with_the_reason_and_change_nothing() {
    let dir = TempDir::new("daw-bad-import");
    let good = encode_pcm16_stereo_wav_bytes(DAW_SAMPLE_RATE, tone(64).as_flattened());
    let mut ws = DawWorkspace::new(1.0).unwrap();
    ws.import_wav_take("Keep", Time(0), &good).unwrap();
    let before = ws.save_daw_bytes().unwrap();

    let mut ulaw = good.clone();
    ulaw[20] = 7;
    let nan = f32::NAN.to_le_bytes().repeat(2);
    let i16s = |rate, channels, bytes| wav(rate, channels, AudioSampleFormat::I16, vec![0; bytes]);
    for (file, bytes, needle) in [
        ("text.wav", b"this is not a wav file".to_vec(), "RIFF/WAVE"),
        ("empty.wav", vec![], "truncated"),
        ("cut.wav", good[..100].to_vec(), "size mismatch"),
        ("ulaw.wav", ulaw, "unsupported format tag=7"),
        ("cd.wav", i16s(44_100, 2, 64), "44100 Hz"),
        ("surround.wav", i16s(48_000, 6, 96), "channel count 6"),
        ("silent.wav", i16s(48_000, 2, 0), "no audio"),
        (
            "nan.wav",
            wav(48_000, 2, AudioSampleFormat::F32, nan),
            "non-finite",
        ),
    ] {
        let path = dir.write(file, &bytes);
        let error = ws.import_wav_file("New", Time(0), &path).unwrap_err();
        assert!(error.contains(needle), "{file}: {error}");
        assert!(error.contains(file), "{file}: {error}");
    }
    let missing = dir.0.join("missing.wav");
    let error = ws.import_wav_file("New", Time(0), &missing).unwrap_err();
    assert!(error.contains("cannot read WAV"), "{error}");
    assert!(error.contains("missing.wav"), "{error}");
    let error = ws.import_wav_file("New", Time(0), &dir.0).unwrap_err();
    assert!(error.contains("is not a file"), "{error}");
    let error = ws.import_wav_take("Keep", Time(0), &good).unwrap_err();
    assert!(error.contains("already exists"), "{error}");
    // The song is lengthened first, so a refused name must restore its length.
    let late = samples_to_time(RATE as i64).unwrap();
    assert!(ws.import_wav_take("", late, &good).is_err());

    assert_eq!(ws.save_daw_bytes().unwrap(), before);
}

#[test]
fn the_app_imports_files_onto_uniquely_named_tracks() {
    let dir = TempDir::new("daw-app-import");
    let path = dir.write(
        "Lead Vocal.wav",
        &encode_pcm16_stereo_wav_bytes(DAW_SAMPLE_RATE, tone(RATE).as_flattened()),
    );
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    assert!(app.import_daw_wav(&path).unwrap_err().contains("Open DAW"));
    app.open_daw_workspace().unwrap();
    app.import_daw_wav(&path).unwrap();
    app.import_daw_wav(&path).unwrap();
    assert_eq!(
        app.daw_workspace().unwrap().track_names(),
        ["Lead Vocal", "Lead Vocal_2"]
    );
    assert_eq!(app.workspace.interactive.daw_ui.track_count, 2);
}

#[test]
fn an_empty_song_has_nothing_to_play() {
    let mut ws = DawWorkspace::new(1.0).unwrap();
    assert!(ws.play_song().unwrap_err().contains("nothing to play"));
    assert_eq!(ws.song_state(), SongState::Idle);
    assert!(!ws.stop_song());
}

/// Hosts without SDL use `StudioAudioOut`. A CI machine may have no device, so
/// playback either runs or fails with the reason.
#[cfg(not(target_os = "linux"))]
#[test]
fn studio_audio_out_plays_or_reports_the_missing_device() {
    let mut ws = DawWorkspace::new(10.0).unwrap();
    ws.record_audio_take("Tone", Time(0), &tone(RATE)).unwrap();
    ws.play_song().unwrap();
    match wait_for(&ws, "start", |s| *s != SongState::Starting) {
        SongState::Playing => {
            assert!(ws.stop_song());
            assert_eq!(ws.song_state(), SongState::Stopped);
        }
        SongState::Failed(error) => {
            assert!(error.contains("no audio output device"), "{error}");
            assert!(!ws.is_song_playing());
        }
        other => panic!("unexpected state {other:?}"),
    }
}

/// SDL picks its driver from the environment once per process, so each case
/// runs in a child process with its own driver.
#[cfg(target_os = "linux")]
mod sdl {
    use super::*;
    use desktop_studio::daw_workspace::DawAction;
    use desktop_studio::modes_ui::ModeUiAction;
    use std::process::Command;

    const CASE: &str = "FORGE_DAW_TRANSPORT_CASE";

    /// Runs `case` in a child under `driver`. Returns true inside that child.
    fn in_child(case: &str, driver: &str, envs: &[(&str, &std::path::Path)]) -> bool {
        if std::env::var(CASE).as_deref() == Ok(case) {
            return true;
        }
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &crate::child_test::exact(module_path!(), case),
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .env(CASE, case)
            .env_remove("SDL_DYNAMIC_API")
            .env_remove("SDL3_DYNAMIC_API")
            .env("SDL_AUDIODRIVER", driver)
            .env("SDL_AUDIO_DRIVER", driver)
            .envs(envs.iter().copied())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{case} failed under {driver}:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        false
    }

    fn song(seconds: usize) -> DawWorkspace {
        let mut ws = DawWorkspace::new(seconds as f64).unwrap();
        ws.record_audio_take("Tone", Time(0), &tone(seconds * RATE))
            .unwrap();
        ws
    }

    #[test]
    fn play_returns_at_once_and_stop_halts_the_song() {
        if !in_child(
            "sdl::play_returns_at_once_and_stop_halts_the_song",
            "dummy",
            &[],
        ) {
            return;
        }
        let mut ws = song(60);
        let begun = Instant::now();
        ws.play_song().unwrap();
        let call = begun.elapsed();
        assert!(
            call < Duration::from_millis(500),
            "play blocked for {call:?}"
        );
        assert!(ws.is_song_playing());

        wait_for(&ws, "playing", |s| *s == SongState::Playing);
        while ws.playhead_position().0 == 0 {
            assert!(ws.is_song_playing(), "{:?}", ws.song_state());
            std::thread::sleep(Duration::from_millis(2));
        }

        let begun = Instant::now();
        assert!(ws.stop_song());
        let call = begun.elapsed();
        assert!(call < Duration::from_secs(1), "stop blocked for {call:?}");
        assert_eq!(ws.song_state(), SongState::Stopped);
        assert!(!ws.stop_song(), "a stopped song cannot stop again");
        assert_eq!(ws.playhead_position(), Time(0));
        let report = ws.last_live_report().unwrap();
        assert!(report.frames > 0 && report.frames < 60 * RATE as u64);
        assert!(ws.last_bounce().is_some(), "the render is kept");

        // Seeking a playing song continues from the new position.
        ws.play_song().unwrap();
        let at = samples_to_time(30 * RATE as i64).unwrap();
        ws.seek(at).unwrap();
        wait_for(&ws, "playing after seek", |s| *s == SongState::Playing);
        assert!(ws.playhead_position().0 >= at.0);

        // An edit makes the playing audio stale, so it stops.
        ws.set_master(1.0, true).unwrap();
        assert!(!ws.is_song_playing());

        // Stopping during the render never waits for it or opens a device.
        ws.play_song().unwrap();
        assert!(ws.stop_song());
        assert_eq!(ws.song_state(), SongState::Stopped);
        ws.set_master(1.0, false).unwrap();
        assert_eq!(ws.track_names(), ["Tone"]);
    }

    #[test]
    fn the_play_button_toggles_playback() {
        if !in_child("sdl::the_play_button_toggles_playback", "dummy", &[]) {
            return;
        }
        let mut app = App::new_cpu_preview();
        app.select_studio(StudioId::Audio);
        *app.open_daw_workspace().unwrap() = song(30);
        let press = ModeUiAction::AudioDaw(DawAction::PlayLive);
        app.execute_mode_ui_action(press).unwrap();
        assert!(app.mode_status.contains("Playing song"));
        app.step_and_render().unwrap();
        let out = app.run_script_text("query daw").unwrap();
        let reply = &out.queries[0].1;
        assert!(
            reply.contains("playback=starting") || reply.contains("playback=playing"),
            "{reply}"
        );
        app.execute_mode_ui_action(press).unwrap();
        assert_eq!(app.mode_status, "Song stopped");
        assert!(!app.daw_workspace().unwrap().is_song_playing());
    }

    /// SDL's disk driver writes exactly what the device would play.
    #[test]
    fn the_device_receives_the_whole_song() {
        let case = "sdl::the_device_receives_the_whole_song";
        let dir = TempDir::new("daw-disk");
        let raw = dir.0.join("played.raw");
        if in_child(case, "disk", &[("SDL_AUDIO_DISK_OUTPUT_FILE", &raw)]) {
            let mut ws = song(2);
            ws.play_song().unwrap();
            let end = wait_for(&ws, "song end", |s| !s.is_active());
            assert_eq!(end, SongState::Finished);
            assert!(!ws.stop_song());
            let report = ws.last_live_report().unwrap();
            assert_eq!(report.frames, 2 * RATE as u64);
            assert_eq!(report.driver, "disk");
            return;
        }
        let played: Vec<i16> = fs::read(&raw)
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| (f32::from_le_bytes(*b) * 32_768.0).round() as i16)
            .collect();
        let mut ws = song(2);
        let (_, master) = decode_pcm16_wav(&ws.bounce().unwrap().master).unwrap();
        let first = master.as_flattened().iter().position(|&v| v != 0).unwrap();
        let lead = played.iter().position(|&v| v != 0).expect("silent output");
        // Late refills under load insert silence, so compare the audible samples.
        let audible = |pcm: &[i16]| pcm.iter().copied().filter(|&v| v != 0).collect::<Vec<_>>();
        assert_eq!(
            audible(&played[lead..]),
            audible(&master.as_flattened()[first..])
        );
    }

    #[test]
    fn a_missing_audio_device_is_reported_without_a_panic() {
        if !in_child(
            "sdl::a_missing_audio_device_is_reported_without_a_panic",
            "no-such-driver",
            &[],
        ) {
            return;
        }
        let mut app = App::new_cpu_preview();
        app.select_studio(StudioId::Audio);
        *app.open_daw_workspace().unwrap() = song(1);
        app.daw_workspace_mut().unwrap().play_song().unwrap();
        let ws = app.daw_workspace().unwrap();
        let SongState::Failed(error) = wait_for(ws, "failure", |s| !s.is_active()) else {
            panic!("playback succeeded without a device");
        };
        assert!(error.contains("no audio output device"), "{error}");
        app.step_and_render().unwrap();
        let out = app.run_script_text("query daw").unwrap();
        assert!(out.queries[0].1.contains("playback=failed playback_error="));

        // The workspace stays usable and a retry reports the same reason.
        let ws = app.daw_workspace_mut().unwrap();
        ws.play_song().unwrap();
        let state = wait_for(ws, "second failure", |s| !s.is_active());
        assert_eq!(state, SongState::Failed(error));
        ws.play_offline(RATE, 512).unwrap();
    }
}
