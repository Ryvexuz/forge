//! W16-B: WAV import at other sample rates, recording, WAV export, strip gain
//! and mute, and background bounces in the DAW workspace.

use crate::scratch;

use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use daw::decode_pcm16_wav;
use daw::project::{Point, Strip};
use desktop_studio::DesktopStudioApp as App;
use desktop_studio::background_jobs::BackgroundComputePool;
use desktop_studio::daw_io::{BounceState, RecordState};
use desktop_studio::daw_workspace::{DAW_SAMPLE_RATE, DawAction, DawWorkspace, samples_to_time};
use desktop_studio::modes_ui::ModeUiAction;
use desktop_studio::studio_shell::StudioId;
use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::wav::{encode_pcm16_stereo_wav_bytes, encode_wav};
use timeline::time::Time;

const RATE: usize = DAW_SAMPLE_RATE as usize;
const MASTER_URI: &str = "audio://daw/v2_master.wav";

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), tag))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A stereo sine. The right channel has half the level of the left.
fn tone(rate: usize, hz: f64, frames: usize) -> Vec<[i16; 2]> {
    (0..frames)
        .map(|n| {
            let v = (std::f64::consts::TAU * hz * n as f64 / rate as f64).sin() * 12_000.0;
            [v.round() as i16, (v * 0.5).round() as i16]
        })
        .collect()
}

fn song(seconds: usize) -> DawWorkspace {
    let mut ws = DawWorkspace::new(seconds as f64).unwrap();
    ws.record_audio_take("Low", Time(0), &tone(RATE, 110.0, seconds * RATE))
        .unwrap();
    ws.record_audio_take("High", Time(0), &tone(RATE, 660.0, seconds * RATE))
        .unwrap();
    ws
}

fn stem(ws: &mut DawWorkspace, name: &str) -> Vec<[i16; 2]> {
    let bounce = ws.bounce().unwrap();
    let (_, bytes) = bounce.stems.iter().find(|(n, _)| n == name).unwrap();
    decode_pcm16_wav(bytes).unwrap().1
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let begun = Instant::now();
    while !done() {
        assert!(
            begun.elapsed() < Duration::from_secs(60),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Occupies the only worker of a pool until the returned sender is used or dropped.
fn blocked_pool() -> (BackgroundComputePool, mpsc::Sender<()>) {
    let mut pool = BackgroundComputePool::with_max_concurrent(1);
    let release = block(&mut pool);
    (pool, release)
}

fn block(pool: &mut BackgroundComputePool) -> mpsc::Sender<()> {
    let (release, wait) = mpsc::channel();
    pool.spawn_job("blocker", move |_| {
        let _ = wait.recv();
        Ok(String::new())
    })
    .unwrap();
    release
}

/// Largest error against the ideal sine, in PCM16 steps, away from the ends.
fn worst_error(got: &[[i16; 2]], hz: f64) -> f64 {
    (500..got.len() - 500)
        .map(|n| {
            let ideal = (std::f64::consts::TAU * hz * n as f64 / RATE as f64).sin() * 12_000.0;
            let left = (f64::from(got[n][0]) - ideal).abs();
            left.max((f64::from(got[n][1]) - ideal * 0.5).abs())
        })
        .fold(0.0, f64::max)
}

#[test]
fn imported_44100_hz_wav_keeps_its_pitch_and_length() {
    let mut ws = DawWorkspace::new(3.0).unwrap();
    let source = tone(44_100, 440.0, 2 * 44_100);
    let wav = encode_pcm16_stereo_wav_bytes(44_100, source.as_flattened());
    let start = samples_to_time(1_000).unwrap();
    let report = ws.import_wav_take_resampled("Cd", start, &wav).unwrap();
    assert_eq!(report.source_rate, 44_100);
    assert_eq!(report.take.frames, 2 * RATE);
    assert!(!report.take.extended_song);

    let rendered = stem(&mut ws, "Cd");
    assert!(rendered[..1_000].iter().all(|f| *f == [0, 0]));
    assert!(rendered[1_000 + 2 * RATE..].iter().all(|f| *f == [0, 0]));
    // Any pitch or timing error would build up over the two seconds.
    let take = &rendered[1_000..1_000 + 2 * RATE];
    let error = worst_error(take, 440.0);
    assert!(error <= 2.0, "worst error {error} PCM16 steps");
}

#[test]
fn other_rates_and_formats_convert_without_aliasing() {
    for rate in [8_000_usize, 22_050, 88_200, 96_000, 192_000] {
        let mut ws = DawWorkspace::new(1.0).unwrap();
        let wav = encode_pcm16_stereo_wav_bytes(
            rate as u32,
            tone(rate, 1_000.0, rate / 2).as_flattened(),
        );
        let report = ws.import_wav_take_resampled("Tone", Time(0), &wav).unwrap();
        assert_eq!(report.take.frames, RATE / 2, "{rate} Hz");
        let error = worst_error(&stem(&mut ws, "Tone")[..RATE / 2], 1_000.0);
        assert!(error <= 2.0, "{rate} Hz: worst error {error}");
    }

    // 30 kHz cannot exist at 48 kHz. It must vanish, not fold down to 18 kHz.
    let data = (0..48_000)
        .map(|n| (std::f64::consts::TAU * 30_000.0 * f64::from(n) / 96_000.0).sin() as f32 * 0.5)
        .flat_map(f32::to_le_bytes)
        .collect();
    let wav = encode_wav(&AudioBuffer {
        sample_rate: 96_000,
        channels: 1,
        format: AudioSampleFormat::F32,
        data,
    })
    .unwrap();
    let mut ws = DawWorkspace::new(1.0).unwrap();
    ws.import_wav_take_resampled("Ultra", Time(0), &wav)
        .unwrap();
    let peak = stem(&mut ws, "Ultra")[500..RATE / 2 - 500]
        .iter()
        .flatten()
        .map(|v| v.unsigned_abs())
        .max()
        .unwrap();
    assert!(peak <= 2, "aliased peak {peak}");
}

#[test]
fn a_48_khz_import_stays_bit_exact_and_bad_files_change_nothing() {
    let mut ws = DawWorkspace::new(1.0).unwrap();
    let source = tone(RATE, 220.0, RATE);
    let wav = encode_pcm16_stereo_wav_bytes(DAW_SAMPLE_RATE, source.as_flattened());
    ws.import_wav_take_resampled("Exact", Time(0), &wav)
        .unwrap();
    assert_eq!(stem(&mut ws, "Exact"), source);

    let before = ws.save_daw_bytes().unwrap();
    let nan = encode_wav(&AudioBuffer {
        sample_rate: 44_100,
        channels: 1,
        format: AudioSampleFormat::F32,
        data: f32::NAN.to_le_bytes().to_vec(),
    })
    .unwrap();
    let silent = encode_pcm16_stereo_wav_bytes(44_100, &[]);
    for (bytes, needle) in [(nan, "non-finite"), (silent, "no audio")] {
        let error = ws
            .import_wav_take_resampled("Bad", Time(0), &bytes)
            .unwrap_err();
        assert!(error.contains(needle), "{error}");
    }
    assert_eq!(ws.save_daw_bytes().unwrap(), before);
}

#[test]
fn the_app_imports_a_44100_hz_file_from_a_script() {
    let dir = TempDir::new("daw-io-import");
    let path = dir.0.join("Old Mix.wav");
    let source = tone(44_100, 440.0, 44_100);
    fs::write(
        &path,
        encode_pcm16_stereo_wav_bytes(44_100, source.as_flattened()),
    )
    .unwrap();
    let mut app = App::new_cpu_preview();
    let script = format!(
        "daw_open\ndaw_import {}\ndaw_track_gain Old Mix 0.5\ndaw_track_mute Old Mix on\n",
        path.display()
    );
    app.run_script_text(&script).unwrap();
    let ws = app.daw_workspace().unwrap();
    assert_eq!(ws.track_names(), ["Old Mix"]);
    assert_eq!(ws.strip_gain("Old Mix").unwrap(), Some(0.5));
    assert!(ws.strip_mute("Old Mix").unwrap());
}

#[test]
fn export_preserves_every_stem_when_names_collide_with_generated_suffixes() {
    let dir = TempDir::new("daw-stem-names");
    let (_, pcm) = decode_pcm16_wav(include_bytes!(
        "../../../../platform/mediaio/tests/fixtures/wav/golden_s16_stereo_48k.wav"
    ))
    .unwrap();
    let mut ws = DawWorkspace::new(1.0).unwrap();
    // The third track used to get the already occupied fallback of the second.
    // The last two also collide on case-insensitive filesystems.
    let tracks = [
        "Room Mic",
        "Room_Mic-2",
        "Room_Mic",
        "Room_Mic-3",
        "Bus",
        "bus",
    ];
    for (i, name) in tracks.iter().enumerate() {
        ws.record_audio_take(name, Time(0), &pcm[i..]).unwrap();
    }
    let mut pool = BackgroundComputePool::new();
    ws.start_export(&mut pool, &dir.0, true).unwrap();
    wait_until("stems", || ws.poll_bounce() != BounceState::Running);
    assert_eq!(ws.bounce_state(), BounceState::Finished);
    let first = ws.last_export().unwrap().clone();
    assert_eq!(first.stem_paths.len(), tracks.len());
    let mut names = std::collections::HashSet::new();
    let bounce = ws.bounce().unwrap();
    assert_eq!(bounce.stems.len(), tracks.len());
    for ((label, path), (original, wav)) in first.stem_paths.iter().zip(&bounce.stems) {
        assert_eq!(label, original);
        assert!(
            names.insert(
                path.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_ascii_lowercase()
            ),
            "duplicate stem path {path:?}"
        );
        assert!(fs::read(path).unwrap() == *wav, "wrong stem for {label}");
    }
    assert_eq!(first.stem_paths[0].1, dir.0.join("stem-Room_Mic.wav"));
    assert_eq!(first.stem_paths[1].1, dir.0.join("stem-Room_Mic-2.wav"));
    assert_eq!(first.stem_paths[3].1, dir.0.join("stem-Room_Mic-3.wav"));
    let repeated = ws.export_bounce_wavs(&dir.0, true).unwrap();
    assert_eq!(first.stem_paths, repeated.stem_paths);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), tracks.len() + 2);
}

#[test]
fn bounce_targets_protect_the_current_project_before_any_member_is_written() {
    use desktop_studio::path_requests::AuthoringPathKind;

    let dir = TempDir::new("song and session");
    let path = dir.0.join("song.daw");
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    let ws = app.open_daw_workspace().unwrap();
    ws.load_daw_bytes(&song(1).save_daw_bytes().unwrap())
        .unwrap();
    app.save_project_as(&path).unwrap();
    let original = fs::read(&path).unwrap();
    let check = |error: String| {
        assert!(
            error.contains("project") && error.contains("song.daw"),
            "{error}"
        );
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(!dir.0.join("master.wav").exists());
        assert!(!dir.0.join("stem-Low.wav").exists());
    };
    check(app.start_daw_export(&dir.0).unwrap_err());
    check(
        app.run_script_text(&format!("daw_export '{}'", dir.0.display()))
            .unwrap_err(),
    );
    check(
        app.run_script_text(&format!("daw_save '{}'", path.display()))
            .unwrap_err(),
    );
    app.open_path_request(AuthoringPathKind::SaveDawSong, path.display().to_string());
    app.submit_path_request().unwrap();
    check(app.confirm_path_overwrite().unwrap_err());
    app.save_project_as(&dir.0.join("elsewhere.bssession"))
        .unwrap();
    app.run_script_text(&format!("daw_export '{}'", dir.0.display()))
        .unwrap();
    assert_eq!(
        fs::read(&path).unwrap(),
        app.daw_workspace().unwrap().save_daw_bytes().unwrap()
    );
}

#[test]
fn bounce_targets_include_the_bound_master_and_sanitized_stem_only() {
    use desktop_studio::path_requests::AuthoringPathKind;

    let dir = TempDir::new("bound bounce inputs");
    let pcm =
        include_bytes!("../../../../platform/mediaio/tests/fixtures/wav/golden_s16_stereo_48k.wav");
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    let ws = app.open_daw_workspace().unwrap();
    ws.record_audio_take("A B", Time(0), &decode_pcm16_wav(pcm).unwrap().1)
        .unwrap();
    for name in ["stem-A_B.wav", "master.wav"] {
        let path = dir.0.join(name);
        fs::write(&path, pcm).unwrap();
        app.bind_media_clip(3, &path).unwrap();
        let check = |error: String| {
            assert!(error.contains("bound") && error.contains(name), "{error}");
            assert!(fs::read(&path).unwrap() == pcm);
            assert!(!dir.0.join("song.daw").exists());
        };
        check(
            app.run_script_text(&format!("daw_export '{}'", dir.0.display()))
                .unwrap_err(),
        );
        check(app.start_daw_export(&dir.0).unwrap_err());
        app.open_path_request(AuthoringPathKind::ExportDawWav, path.display().to_string());
        app.submit_path_request().unwrap();
        check(app.confirm_path_overwrite().unwrap_err());
    }
    let other = dir.0.join("unrelated.wav");
    fs::write(&other, pcm).unwrap();
    app.bind_media_clip(3, &other).unwrap();
    app.run_script_text(&format!("daw_export '{}'", dir.0.display()))
        .unwrap();
    assert!(fs::read(other).unwrap() == pcm);
    assert!(dir.0.join("song.daw").is_file());
}

#[test]
fn exported_wavs_match_the_bounce() {
    let dir = TempDir::new("daw-io-export");
    let mut ws = song(1);
    ws.set_strip_gain("Low", 0.5).unwrap();
    let mut pool = BackgroundComputePool::new();
    ws.start_export(&mut pool, &dir.0.join("out"), true)
        .unwrap();
    wait_until("export", || ws.poll_bounce() != BounceState::Running);
    assert_eq!(ws.bounce_state(), BounceState::Finished);
    let export = ws.last_export().unwrap().clone();

    let saved = ws.save_daw_bytes().unwrap();
    assert_eq!(fs::read(export.daw_path.unwrap()).unwrap(), saved);
    // Compare with a fresh render, not with the one that was written.
    let bounce = ws.bounce().unwrap();
    assert_eq!(fs::read(&export.master_path).unwrap(), bounce.master);
    let names: Vec<_> = export.stem_paths.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["Low", "High"]);
    for ((_, path), (_, wav)) in export.stem_paths.iter().zip(&bounce.stems) {
        assert_eq!(&fs::read(path).unwrap(), wav);
    }

    // Below the limiter the master is the sum of its stems.
    let master = decode_pcm16_wav(&bounce.master).unwrap().1;
    let stems: Vec<_> = bounce
        .stems
        .iter()
        .map(|(_, wav)| decode_pcm16_wav(wav).unwrap().1)
        .collect();
    assert!(master.iter().any(|f| f[0].unsigned_abs() > 5_000));
    for (n, frame) in master.iter().enumerate() {
        for ch in 0..2 {
            let sum = i32::from(stems[0][n][ch]) + i32::from(stems[1][n][ch]);
            assert!((i32::from(frame[ch]) - sum).abs() <= 2, "frame {n}");
        }
    }
}

#[test]
fn an_export_keeps_the_song_it_was_started_for() {
    let dir = TempDir::new("daw-io-stale-export");
    let mut ws = song(1);
    let expected = ws.bounce().unwrap().master.clone();
    let (mut pool, release) = blocked_pool();
    ws.start_export(&mut pool, &dir.0, false).unwrap();
    ws.set_strip_mute("Low", true).unwrap();
    drop(release);
    wait_until("export", || ws.poll_bounce() != BounceState::Running);
    assert_eq!(fs::read(dir.0.join("master.wav")).unwrap(), expected);
    assert!(ws.last_export().is_some());
    // The old audio must not pass for a bounce of the edited song.
    assert_eq!(ws.bounce_state(), BounceState::Idle);
    assert!(ws.last_bounce().is_none());
}

#[test]
fn a_failed_export_reports_the_reason() {
    let dir = TempDir::new("daw-io-bad-export");
    let file = dir.0.join("file");
    fs::write(&file, b"x").unwrap();
    let mut ws = song(1);
    let mut pool = BackgroundComputePool::new();
    ws.start_export(&mut pool, &file, false).unwrap();
    wait_until("export", || ws.poll_bounce() != BounceState::Running);
    let BounceState::Failed(error) = ws.bounce_state() else {
        panic!("export over a file succeeded");
    };
    assert!(error.contains("is not a directory"), "{error}");
    assert!(ws.last_export().is_none());
}

#[test]
fn strip_gain_and_mute_change_the_stem_and_the_master() {
    let mut ws = song(1);
    let unity = stem(&mut ws, "Low");
    let high = stem(&mut ws, "High");
    ws.set_strip_gain("Low", 0.5).unwrap();
    assert!(ws.last_bounce().is_none(), "the old bounce is out of date");
    let halved = stem(&mut ws, "Low");
    for (full, half) in unity.iter().flatten().zip(halved.iter().flatten()) {
        assert!((f64::from(*full) * 0.5 - f64::from(*half)).abs() <= 1.0);
    }
    assert_eq!(stem(&mut ws, "High"), high);

    ws.set_strip_mute("Low", true).unwrap();
    assert!(stem(&mut ws, "Low").iter().all(|f| *f == [0, 0]));
    let master = decode_pcm16_wav(&ws.last_bounce().unwrap().master)
        .unwrap()
        .1;
    for (m, h) in master.iter().flatten().zip(high.iter().flatten()) {
        assert!((i32::from(*m) - i32::from(*h)).abs() <= 1);
    }

    ws.set_strip_mute("Low", false).unwrap();
    ws.set_strip_gain("Low", 1.0).unwrap();
    assert_eq!(stem(&mut ws, "Low"), unity);
}

#[test]
fn bad_gains_and_automated_tracks_are_refused() {
    let mut ws = song(1);
    for gain in [-0.1, 4.1, f64::NAN, f64::INFINITY] {
        assert!(ws.set_strip_gain("Low", gain).is_err(), "{gain}");
    }
    assert!(ws.set_strip_gain("Nope", 1.0).unwrap_err().contains("Nope"));
    let lane = |tick, value| Point { tick, value };
    let strip = Strip {
        gain: vec![
            lane(0, 0.2),
            lane(samples_to_time(RATE as i64 / 2).unwrap().0, 0.8),
        ],
        ..Strip::default()
    };
    ws.set_strip("Low", strip).unwrap();
    let before = ws.save_daw_bytes().unwrap();
    assert_eq!(ws.strip_gain("Low").unwrap(), None);
    let error = ws.set_strip_gain("Low", 1.0).unwrap_err();
    assert!(error.contains("automated"), "{error}");
    assert_eq!(ws.save_daw_bytes().unwrap(), before);
}

#[test]
fn the_strip_buttons_edit_the_selected_track() {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    *app.open_daw_workspace().unwrap() = song(1);
    // Second row of strip buttons: mute, -3 dB, +3 dB.
    for (x, y) in [(99, 539), (205, 539), (205, 539), (276, 539)] {
        assert!(app.click_mode_ui(x, y).unwrap());
    }
    app.execute_mode_ui_action(ModeUiAction::AudioDaw(DawAction::SelectNextTrack))
        .unwrap();
    app.execute_mode_ui_action(ModeUiAction::AudioDaw(DawAction::TrackGainUp))
        .unwrap();
    app.step_and_render().unwrap();
    let ws = app.daw_workspace().unwrap();
    assert!(ws.strip_mute("Low").unwrap());
    assert!(!ws.strip_mute("High").unwrap());
    let db = |name| 20.0 * ws.strip_gain(name).unwrap().unwrap().log10();
    assert!((db("Low") + 3.0).abs() < 1e-6);
    assert!((db("High") - 3.0).abs() < 1e-6);
}

#[test]
fn a_bounce_runs_in_the_background_and_matches_a_direct_one() {
    let mut ws = song(2);
    let (mut pool, release) = blocked_pool();
    // The only worker is busy, so returning at all proves nothing rendered here.
    ws.start_bounce(&mut pool).unwrap();
    assert_eq!(ws.poll_bounce(), BounceState::Running);
    assert!(ws.last_bounce().is_none());
    let error = ws.start_bounce(&mut pool).unwrap_err();
    assert!(error.contains("already running"), "{error}");
    drop(release);
    wait_until("bounce", || ws.poll_bounce() != BounceState::Running);
    assert_eq!(ws.bounce_state(), BounceState::Finished);
    let background = ws.last_bounce().unwrap();
    let (master, stems) = (background.master.clone(), background.stems.clone());
    let direct = song(2)
        .bounce()
        .map(|b| (b.master.clone(), b.stems.clone()));
    assert!(direct.unwrap() == (master, stems));
}

#[test]
fn an_edit_abandons_a_pending_bounce() {
    let mut ws = song(1);
    let (mut pool, release) = blocked_pool();
    let id = ws.start_bounce(&mut pool).unwrap();
    ws.set_strip_mute("Low", true).unwrap();
    assert_eq!(ws.bounce_state(), BounceState::Idle);
    drop(release);
    wait_until("the abandoned job", || {
        pool.job_info(id).is_some_and(|job| job.completed)
    });
    assert!(!pool.job_info(id).unwrap().succeeded);
    assert_eq!(ws.poll_bounce(), BounceState::Idle);
    assert!(ws.last_bounce().is_none());
}

#[test]
fn a_cancelled_bounce_is_reported() {
    let mut ws = song(1);
    let (mut pool, _release) = blocked_pool();
    let id = ws.start_bounce(&mut pool).unwrap();
    assert!(pool.request_cancel(id));
    let BounceState::Failed(error) = ws.poll_bounce() else {
        panic!("cancelled bounce did not fail");
    };
    assert!(error.contains("cancelled"), "{error}");
    let mut empty = DawWorkspace::new(1.0).unwrap();
    let error = empty.start_bounce(&mut pool).unwrap_err();
    assert!(error.contains("nothing to bounce"), "{error}");
}

#[test]
fn the_bounce_button_keeps_frames_running_and_publishes_the_master() {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    *app.open_daw_workspace().unwrap() = song(1);
    app.bg_pool.set_max_concurrent(1);
    let release = block(&mut app.bg_pool);
    app.execute_mode_ui_action(ModeUiAction::AudioDaw(DawAction::Bounce))
        .unwrap();
    for _ in 0..3 {
        app.step_and_render().unwrap();
    }
    let reply = app.run_script_text("query daw").unwrap().queries[0]
        .1
        .clone();
    assert!(reply.contains("bounce=running"), "{reply}");
    let published = |app: &App| {
        let db = &app.workspace.context.doc.db;
        db.get_by_uri(MASTER_URI).is_some()
    };
    assert!(!published(&app));
    drop(release);
    wait_until("bounce", || {
        app.daw_workspace().unwrap().bounce_state() != BounceState::Running
    });
    app.run_script_text("query daw").unwrap();
    assert!(published(&app));
    assert_eq!(
        app.workspace.context.selected_uri.as_deref(),
        Some(MASTER_URI)
    );
}

#[test]
fn finishing_without_a_recording_is_an_error() {
    let mut ws = DawWorkspace::new(1.0).unwrap();
    assert_eq!(ws.recording_state(), RecordState::Idle);
    let error = ws.finish_recording("Take").unwrap_err();
    assert!(error.contains("no recording"), "{error}");
}

/// SDL picks its driver from the environment once per process, so each case
/// runs in a child process with its own driver.
#[cfg(target_os = "linux")]
mod sdl {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    const CASE: &str = "FORGE_DAW_IO_CASE";

    /// Runs `case` in a child under `driver`. Returns true inside that child.
    fn in_child(case: &str, driver: &str, envs: &[(&str, &Path)]) -> bool {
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

    fn captured(ws: &DawWorkspace) -> usize {
        match ws.recording_state() {
            RecordState::Recording { frames } => frames,
            RecordState::Failed(error) => panic!("recording failed: {error}"),
            _ => 0,
        }
    }

    /// The device plays back a file, so the take must hold exactly its samples.
    #[test]
    fn a_recording_holds_what_the_input_device_delivered() {
        let source = tone(RATE, 330.0, 20 * RATE);
        let dir = TempDir::new("daw-io-record");
        let input = dir.0.join("in.raw");
        let raw: Vec<u8> = source
            .iter()
            .flatten()
            .flat_map(|&v| (f32::from(v) / 32_768.0).to_le_bytes())
            .collect();
        fs::write(&input, raw).unwrap();
        if !in_child(
            "sdl::a_recording_holds_what_the_input_device_delivered",
            "disk",
            &[
                ("SDL_AUDIO_DISK_INPUT_FILE", &input),
                ("SDL_AUDIO_DISK_OUTPUT_FILE", &dir.0.join("out.raw")),
            ],
        ) {
            return;
        }
        let mut ws = DawWorkspace::new(0.25).unwrap();
        ws.record_audio_take("Taken", Time(0), &tone(RATE, 110.0, 64))
            .unwrap();
        ws.start_recording(samples_to_time(480).unwrap()).unwrap();
        assert!(ws.start_recording(Time(0)).is_err());
        wait_until("captured audio", || captured(&ws) >= RATE / 2);

        // A refused name keeps the audio for another try.
        let error = ws.finish_recording("Taken").unwrap_err();
        assert!(error.contains("already exists"), "{error}");
        assert!(matches!(ws.recording_state(), RecordState::Stopped { .. }));
        let report = ws.finish_recording("Mic").unwrap();
        assert_eq!(report.track, "Mic");
        assert_eq!(report.dropped_frames, 0);
        assert_eq!(report.device_error, None);
        assert!(report.frames >= RATE / 2 && report.extended_song);
        assert_eq!(ws.recording_state(), RecordState::Idle);

        let take = stem(&mut ws, "Mic");
        assert_eq!(take.len(), 480 + report.frames);
        assert!(take[..480].iter().all(|f| *f == [0, 0]));
        assert_eq!(take[480..], source[..report.frames]);
    }

    #[test]
    fn a_missing_input_device_is_a_clear_error() {
        if !in_child(
            "sdl::a_missing_input_device_is_a_clear_error",
            "no-such-driver",
            &[],
        ) {
            return;
        }
        let mut app = App::new_cpu_preview();
        app.select_studio(StudioId::Audio);
        *app.open_daw_workspace().unwrap() = song(1);
        let record = ModeUiAction::AudioDaw(DawAction::ToggleRecord);
        app.execute_mode_ui_action(record).unwrap();
        wait_until("failure", || {
            matches!(
                app.daw_workspace().unwrap().recording_state(),
                RecordState::Failed(_)
            )
        });
        app.step_and_render().unwrap();
        let reply = app.run_script_text("query daw").unwrap().queries[0]
            .1
            .clone();
        assert!(reply.contains("record=failed"), "{reply}");
        assert!(
            reply.contains("no audio input device is available"),
            "{reply}"
        );

        let ws = app.daw_workspace_mut().unwrap();
        let error = ws.finish_recording("Mic").unwrap_err();
        assert!(
            error.contains("no audio input device is available"),
            "{error}"
        );
        let error = ws
            .record_capture_overdub("Mic", Time(0), 480, 512, Duration::from_secs(1))
            .unwrap_err();
        assert!(
            error.contains("no audio input device is available"),
            "{error}"
        );
        // The song is untouched and the button can try again.
        assert_eq!(ws.track_names(), ["Low", "High"]);
        app.execute_mode_ui_action(record).unwrap();
    }
}

fn queued_export_conflict(name: &str) {
    let dir = TempDir::new("queued export");
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    *app.open_daw_workspace().unwrap() = song(1);
    app.bg_pool.set_max_concurrent(1);
    let release = block(&mut app.bg_pool);
    let pcm =
        include_bytes!("../../../../platform/mediaio/tests/fixtures/wav/golden_s16_stereo_48k.wav");
    for leaf in ["master.wav", "stem-Low.wav", "stem-High.wav"] {
        fs::write(dir.0.join(leaf), pcm).unwrap();
    }
    app.start_daw_export(&dir.0).unwrap();
    let path = dir.0.join(name);
    if name == "song.daw" {
        app.save_project_as(&path).unwrap();
    } else {
        app.bind_media_clip(3, &path).unwrap();
    }
    let snapshot = || {
        fs::read_dir(&dir.0)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name(), fs::read(entry.path()).unwrap())
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let before = snapshot();
    drop(release);
    wait_until("queued export", || {
        app.daw_workspace().unwrap().bounce_state() != BounceState::Running
    });
    assert!(
        before == snapshot(),
        "export overwrote files after adopting {name}"
    );
    let BounceState::Failed(error) = app.daw_workspace().unwrap().bounce_state() else {
        panic!("expected a conflict for {name}");
    };
    assert!(error.contains(name), "{error}");
}

#[test]
fn queued_export_protects_new_master_binding() {
    queued_export_conflict("master.wav");
}

#[test]
fn queued_export_protects_new_stem_binding() {
    queued_export_conflict("stem-Low.wav");
}

#[test]
fn queued_export_protects_new_project_destination() {
    queued_export_conflict("song.daw");
}

#[test]
fn queued_export_keeps_its_song_after_unrelated_binding_and_edit() {
    let dir = TempDir::new("queued export control");
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    let ws = app.open_daw_workspace().unwrap();
    *ws = song(1);
    let original = ws.save_daw_bytes().unwrap();
    app.bg_pool.set_max_concurrent(1);
    let release = block(&mut app.bg_pool);
    app.start_daw_export(&dir.0).unwrap();
    let other = dir.0.join("unrelated.wav");
    let pcm =
        include_bytes!("../../../../platform/mediaio/tests/fixtures/wav/golden_s16_stereo_48k.wav");
    fs::write(&other, pcm).unwrap();
    app.bind_media_clip(3, &other).unwrap();
    app.daw_workspace_mut()
        .unwrap()
        .set_strip_gain("Low", 0.4)
        .unwrap();
    drop(release);
    wait_until("queued export control", || app.bg_pool.active_count() == 0);
    assert!(fs::read(&other).unwrap() == pcm);
    assert!(fs::read(dir.0.join("song.daw")).unwrap() == original);
    assert!(app.daw_workspace().unwrap().save_daw_bytes().unwrap() != original);
    for leaf in ["master.wav", "stem-Low.wav", "stem-High.wav"] {
        let bytes = fs::read(dir.0.join(leaf)).unwrap();
        assert_eq!(decode_pcm16_wav(&bytes).unwrap().1.len(), RATE);
    }
}
