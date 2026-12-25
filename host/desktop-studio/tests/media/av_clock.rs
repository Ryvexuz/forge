//! Measured Media playback. Compare the callback, original PCM and marked
//! pictures separately from the deterministic frame-step renderer.
use crate::media_fixture;

use desktop_studio::{
    DesktopStudioApp as App,
    media_workspace::{MediaPlayback, MediaWorkspaceConfig},
    studio_audio::PlaybackPosition,
};
use media_fixture::{Files, app, frame, split};
use std::time::Duration;

fn format(fps: u32, sample_rate: u32) -> MediaWorkspaceConfig {
    MediaWorkspaceConfig {
        width: 128,
        height: 72,
        fps,
        sample_rate,
        cache_bytes: 1 << 20,
    }
}

fn marked(files: &Files, fps: u32) -> App {
    let mut edit = app();
    let picture = files.picture(67, fps);
    let (wav, _) = files.wave();
    for clip in &mut edit.workspace.interactive.media.clips {
        clip.duration_sec = 1.5;
    }
    edit.open_media_workspace_with(format(fps, 48_000)).unwrap();
    edit.bind_media_clip(1, &picture).unwrap();
    edit.bind_media_clip(3, &wav).unwrap();
    split(&mut edit, 0.5);
    edit.workspace.interactive.media.selected_clip_idx = 2;
    split(&mut edit, 0.5);
    frame(&mut edit, 67, 0, fps);
    edit.workspace.interactive.media.toggle_play();
    edit
}

fn step(edit: &mut App, player: &mut MediaPlayback, us: u64) {
    edit.step_and_render_interactive(player, Duration::from_micros(us))
        .unwrap();
}

#[track_caller]
fn marked_frame(edit: &mut App, n: u64) {
    let f = edit.media_workspace_frame().unwrap();
    assert_eq!(f.index, n);
    let px = f.rgba[((f.height / 2) * f.width + f.width / 2) as usize];
    let expected = [67, 30 + 4 * n as u8, 220 - 4 * n as u8];
    for (&got, want) in px[..3].iter().zip(expected) {
        assert!(
            got.abs_diff(want) <= 3,
            "picture {n}: {px:?} vs {expected:?}"
        );
    }
}

#[test]
fn irregular_frames_seek_pause_and_wrap_follow_the_source_interval() {
    for fps in [24, 30] {
        let files = Files::new();
        let mut edit = marked(&files, fps);
        let mut player = MediaPlayback::silent();
        let mut errors = vec![];
        let start = 13_614_281;
        for us in [
            0u64, 1, 8_541, 33_333, 41_666, 41_667, 91_638, 467_000, 499_999, 500_000, 531_279,
            592_010, 824_062, 1_421_700, 1_499_999, 1_500_000, 3_501_234,
        ] {
            step(&mut edit, &mut player, start + us);
            let report = player.report().unwrap();
            let expected = (us % 1_500_000) * 48 / 1_000;
            assert_eq!(report.sample, expected);
            assert_eq!(report.output.position, PlaybackPosition::Unavailable);
            let n = (us % 1_500_000) * u64::from(fps) / 1_000_000;
            marked_frame(&mut edit, n);
            let actual = f64::from(edit.workspace.interactive.media.playhead_sec);
            errors.push((actual * 48_000.0 - expected as f64).abs());
        }
        errors.sort_by(f64::total_cmp);
        eprintln!(
            "{fps} fps absolute cursor error in samples p50={} p95={} max={}",
            errors[errors.len() / 2],
            errors[errors.len() * 95 / 100],
            errors.last().unwrap()
        );

        edit.workspace.interactive.media.scrub_to(1.25);
        step(&mut edit, &mut player, start + 4_000_000);
        assert_eq!(player.report().unwrap().sample, 60_000);
        edit.workspace.interactive.media.toggle_play();
        step(&mut edit, &mut player, start + 14_000_000);
        assert!(player.report().is_none());
        assert_eq!(edit.workspace.interactive.media.playhead_sec, 1.25);
        edit.workspace.interactive.media.toggle_play();
        step(&mut edit, &mut player, start + 40_000_000);
        assert_eq!(player.report().unwrap().sample, 60_000);
        step(&mut edit, &mut player, start + 40_250_000);
        marked_frame(&mut edit, 0);
        assert_eq!(player.report().unwrap().sample, 0);
        edit.step_and_render().unwrap();
        assert_eq!(edit.workspace.interactive.media.playhead_sec, 1.0 / 60.0);
    }
}

#[test]
fn integer_positions_survive_a_long_cut_a_late_seek_and_a_rate_change() {
    let mut edit = app();
    let media = &mut edit.workspace.interactive.media;
    media.clips.retain(|clip| clip.track == 0);
    media.timeline_len_sec = 86_400.;
    media.clips[0].start_sec = 86_398.;
    media.playing = true;
    edit.open_media_workspace_with(format(24, 48_000)).unwrap();
    let mut player = MediaPlayback::silent();
    step(&mut edit, &mut player, 0);
    let late = 86_398_000_000;
    for us in [
        late,
        late + 41_666,
        late + 41_667,
        late + 500_000,
        late + 1_999_999,
    ] {
        step(&mut edit, &mut player, us);
        assert_eq!(player.report().unwrap().sample, us * 48 / 1_000);
        assert_eq!(
            edit.media_workspace_frame().unwrap().index,
            us * 24 / 1_000_000
        );
    }
    edit.workspace.interactive.media.scrub_to(86_398.5);
    edit.open_media_workspace_with(format(30, 44_100)).unwrap();
    step(&mut edit, &mut player, late + 2_000_000);
    step(&mut edit, &mut player, late + 2_100_000);
    let report = player.report().unwrap();
    assert_eq!(report.sample_rate, 44_100);
    assert_eq!(report.sample, 86_398 * 44_100 + 26_460);
    assert_eq!(
        edit.media_workspace_frame().unwrap().index,
        86_398 * 30 + 18
    );
}

#[cfg(target_os = "linux")]
mod sdl {
    use super::*;
    use std::{fs, process::Command, time::Instant};
    const CHILD: &str = "FORGE_MEDIA_CLOCK_CASE";

    fn isolated(name: &str, driver: &str, files: &Files) -> bool {
        if std::env::var(CHILD).as_deref() == Ok(name) {
            assert_eq!(std::env::var("SDL_AUDIO_DRIVER").unwrap(), driver);
            assert_eq!(std::env::var("SDL_AUDIODRIVER").unwrap(), driver);
            return true;
        }
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &crate::child_test::exact(module_path!(), name),
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, name)
            .env_remove("SDL_DYNAMIC_API")
            .env_remove("SDL3_DYNAMIC_API")
            .env("SDL_AUDIO_DRIVER", driver)
            .env("SDL_AUDIODRIVER", driver)
            .env("SDL_AUDIO_DISK_OUTPUT_FILE", files.0.join("playback.raw"))
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&child.stdout);
        let err = String::from_utf8_lossy(&child.stderr);
        assert!(
            child.status.success() && out.contains("1 passed"),
            "{name}: {out} {err}"
        );
        eprintln!("{err}");
        false
    }

    #[test]
    fn failed_output_uses_elapsed_time_and_discloses_silent_playback() {
        let files = Files::new();
        if !isolated(
            "sdl::failed_output_uses_elapsed_time_and_discloses_silent_playback",
            "forge-no-such-output",
            &files,
        ) {
            return;
        }
        let mut edit = marked(&files, 30);
        let mut player = MediaPlayback::with_output();
        step(&mut edit, &mut player, 0);
        assert!(player.output_error().is_some());
        assert!(
            edit.mode_status.contains("without audio"),
            "{}",
            edit.mode_status
        );
        step(&mut edit, &mut player, 501_777);
        let report = player.report().unwrap();
        assert_eq!(report.output.position, PlaybackPosition::Unavailable);
        assert_eq!(report.output.ring_underflows, None);
        assert_eq!(report.sample, 24_085);
        marked_frame(&mut edit, 15);
    }

    #[test]
    fn a_starved_callback_holds_source_time_and_restarts_on_edit() {
        let files = Files::new();
        if !isolated(
            "sdl::a_starved_callback_holds_source_time_and_restarts_on_edit",
            "dummy",
            &files,
        ) {
            return;
        }
        let mut edit = marked(&files, 24);
        let mut player = MediaPlayback::with_output();
        let origin = Instant::now();
        edit.step_and_render_interactive(&mut player, origin.elapsed())
            .unwrap();
        let start = player.report().unwrap();
        let queued = start.output.submitted_frames;
        assert!(queued > 0, "{:?}", player.output_error());
        // Simulate a single render that takes much longer than the queued audio.
        std::thread::sleep(Duration::from_secs(1));
        edit.step_and_render_interactive(&mut player, origin.elapsed())
            .unwrap();
        let next = player.report().unwrap();
        assert!(next.output.ring_underflows.unwrap() > 0, "{next:?}");
        assert!(next.output.submitted_frames > queued);
        assert_eq!(
            next.output.position,
            PlaybackPosition::Callback(next.sample)
        );
        assert!(
            next.sample >= queued && next.sample < next.elapsed_samples,
            "{next:?}"
        );
        marked_frame(&mut edit, next.sample / 2_000);
        eprintln!(
            "delayed frame window={} callback={} gaps={:?}",
            next.elapsed_samples, next.sample, next.output.ring_underflows
        );

        let at = next.sample;
        edit.workspace.interactive.media.clips[2].gain_db = -6.;
        edit.step_and_render_interactive(&mut player, origin.elapsed())
            .unwrap();
        let changed = player.report().unwrap();
        assert_eq!(changed.sample, at + changed.advanced);
        assert_eq!(changed.elapsed_samples, 0);
        edit.workspace.interactive.media.scrub_to(0.75);
        edit.step_and_render_interactive(&mut player, origin.elapsed())
            .unwrap();
        let sought = player.report().unwrap();
        assert_eq!(sought.sample, 36_000 + sought.advanced);
        assert_eq!(sought.elapsed_samples, 0);

        fs::remove_file(files.0.join("stereo.wav")).unwrap();
        edit.step_and_render_interactive(&mut player, origin.elapsed())
            .unwrap();
        assert!(player.output_error().is_some());
        assert_eq!(
            player.report().unwrap().output.position,
            PlaybackPosition::Unavailable
        );
        files.wave();
        edit.step_and_render_interactive(&mut player, origin.elapsed())
            .unwrap();
        assert!(player.output_error().is_none());
        assert!(matches!(
            player.report().unwrap().output.position,
            PlaybackPosition::Callback(_)
        ));
        edit.workspace.interactive.media.toggle_play();
        edit.step_and_render_interactive(&mut player, origin.elapsed())
            .unwrap();
        assert!(player.report().is_none());
    }

    #[test]
    fn disk_receives_the_trimmed_stereo_mix_at_the_playhead() {
        let files = Files::new();
        if isolated(
            "sdl::disk_receives_the_trimmed_stereo_mix_at_the_playhead",
            "disk",
            &files,
        ) {
            let mut edit = marked(&files, 24);
            edit.workspace.interactive.media.clips[3].gain_db = -6.;
            edit.workspace.interactive.media.scrub_to(0.5125);
            let mut player = MediaPlayback::with_output();
            let origin = Instant::now();
            let mut drift = vec![];
            loop {
                edit.step_and_render_interactive(&mut player, origin.elapsed())
                    .unwrap();
                let report = player.report().unwrap();
                assert!(
                    player.output_error().is_none(),
                    "{:?}",
                    player.output_error()
                );
                assert_eq!(
                    report.output.position,
                    PlaybackPosition::Callback(report.advanced)
                );
                assert_eq!(report.sample, (24_600 + report.advanced) % 72_000);
                let index = report.sample / 2_000;
                marked_frame(&mut edit, index);
                drift.push(report.elapsed_samples as i64 - report.advanced as i64);
                if report.advanced >= 8_192 {
                    break;
                }
                assert!(origin.elapsed() < Duration::from_secs(60), "{report:?}");
            }
            drift.sort_unstable();
            eprintln!(
                "SDL disk window minus callback in samples n={} min={} p50={} p95={} max={}",
                drift.len(),
                drift[0],
                drift[drift.len() / 2],
                drift[drift.len() * 95 / 100],
                drift.last().unwrap()
            );
            player.stop();
            return;
        }

        let bytes = fs::read(files.0.join("playback.raw")).unwrap();
        let (frames, rem) = bytes.as_chunks::<8>();
        assert!(rem.is_empty());
        let first = frames.iter().position(|f| *f != [0; 8]).unwrap();
        let (_, pcm) = files.wave();
        let gain = 10f64.powf(-6.0 / 20.0);
        let source = &pcm[600..];
        assert_ne!(source[0], [0, 0]);
        assert!(source.iter().any(|[l, r]| l != r));
        for (n, raw) in frames[first..first + source.len()].iter().enumerate() {
            for (i, word) in raw.as_chunks::<4>().0.iter().enumerate() {
                let actual = (f32::from_ne_bytes(*word) * 32768.0).round() as i32;
                let expected =
                    (f64::from(source[n][i]) * (32767.0 / 32768.0) * gain).round() as i32;
                assert!(
                    actual.abs_diff(expected) <= 1,
                    "sample {n} channel {i}: {actual} vs {expected}"
                );
            }
        }
    }
}
