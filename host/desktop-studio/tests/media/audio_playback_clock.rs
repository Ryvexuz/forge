//! Distinguish device callback observations from the edit cursor and from
//! frames merely submitted for playback. All live tests use headless SDL.

use desktop_studio::daw_workspace::{DawWorkspace, samples_to_time};
use desktop_studio::studio_audio::PlaybackPosition;
use timeline::time::Time;

const FIXTURE: &[u8] =
    include_bytes!("../../../../platform/mediaio/tests/fixtures/wav/golden_s16_stereo_48k.wav");

fn song(frames: i64) -> DawWorkspace {
    let mut ws = DawWorkspace::with_duration(samples_to_time(frames).unwrap()).unwrap();
    ws.import_wav_take("stereo", Time(0), FIXTURE).unwrap();
    ws.bounce().unwrap();
    ws
}

#[test]
fn offline_submission_does_not_certify_device_continuity() {
    let mut ws = song(960);
    ws.seek(samples_to_time(17).unwrap()).unwrap();
    let report = ws.play_offline(207, 128).unwrap();
    assert_eq!(report.driver, "null");
    assert_eq!((report.frames, report.blocks), (207, 2));
    assert_eq!(report.xruns, 0);
    assert_eq!(ws.playhead_position(), samples_to_time(224).unwrap());
    assert!(!report.clean_continuity);
    let clock = ws.playback_clock();
    assert_eq!(clock.output.submitted_frames, 256); // two blocks, with padding
    assert_eq!(clock.output.position, PlaybackPosition::Unavailable);
    assert_eq!(clock.output.ring_underflows, None);
    assert_eq!(clock.position, None);
}

#[test]
fn invalid_loop_ranges_preserve_the_cue_and_song() {
    let mut ws = song(960);
    let at = samples_to_time(100).unwrap();
    ws.seek(at).unwrap();
    let saved = ws.save_daw_bytes().unwrap();
    for (start, end) in [
        (at, at),
        (at, Time(0)),
        (Time(-1), at),
        (Time(1), at),
        (at, samples_to_time(961).unwrap()),
    ] {
        assert!(ws.play_song_looped(start, end).is_err());
        assert!(!ws.is_song_playing());
        assert_eq!(ws.playhead_position(), at);
        assert_eq!(ws.save_daw_bytes().unwrap(), saved);
    }
}

#[cfg(target_os = "linux")]
use crate::scratch;

#[cfg(target_os = "linux")]
mod sdl {
    use super::*;
    use desktop_studio::daw_workspace::SongState;
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use std::time::{Duration, Instant};

    const CHILD: &str = "FORGE_PLAYBACK_CLOCK_CASE";

    fn in_child(case: &str, driver: &str, raw: Option<&Path>) -> bool {
        if std::env::var(CHILD).as_deref() == Ok(case) {
            assert_eq!(std::env::var("SDL_AUDIO_DRIVER").unwrap(), driver);
            assert_eq!(std::env::var("SDL_AUDIODRIVER").unwrap(), driver);
            return true;
        }
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                &crate::child_test::exact(module_path!(), case),
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .env(CHILD, case)
            .env_remove("SDL_DYNAMIC_API")
            .env_remove("SDL3_DYNAMIC_API")
            .env("SDL_AUDIO_DRIVER", driver)
            .env("SDL_AUDIODRIVER", driver);
        if let Some(raw) = raw {
            child.env("SDL_AUDIO_DISK_OUTPUT_FILE", raw);
        }
        let result = child.output().unwrap();
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(
            result.status.success() && stdout.contains("1 passed"),
            "{case} failed under {driver}: {stdout}{}",
            String::from_utf8_lossy(&result.stderr)
        );
        false
    }

    fn wait(ws: &DawWorkspace, done: impl Fn(&SongState) -> bool) -> SongState {
        let start = Instant::now();
        loop {
            let state = ws.song_state();
            if done(&state) {
                return state;
            }
            assert!(state.is_active(), "playback ended early: {state:?}");
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "stalled: {state:?}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn failed_open_has_no_stale_success_report() {
        if !in_child(
            "sdl::failed_open_has_no_stale_success_report",
            "no-such-driver",
            None,
        ) {
            return;
        }
        let mut ws = song(960);
        ws.play_offline(128, 64).unwrap();
        ws.play_song().unwrap();
        let state = wait(&ws, |s| !s.is_active());
        assert!(matches!(state, SongState::Failed(ref e) if e.contains("no audio output")));
        assert!(!ws.stop_song());
        assert_eq!(ws.playhead_position(), samples_to_time(128).unwrap());
        assert!(ws.last_live_report().is_none());
        let clock = ws.playback_clock();
        assert_eq!(clock.output.position, PlaybackPosition::Unavailable);
        assert_eq!(clock.output.ring_underflows, None);
        assert_eq!(clock.position, None);
    }

    #[test]
    fn stop_can_interrupt_the_last_device_queue() {
        if !in_child(
            "sdl::stop_can_interrupt_the_last_device_queue",
            "dummy",
            None,
        ) {
            return;
        }
        // This entire tail fits in the device ring before the first callback.
        let mut ws = song(8192);
        ws.play_song().unwrap();
        wait(&ws, |state| *state == SongState::Playing);
        assert!(ws.stop_song());
        assert_eq!(ws.song_state(), SongState::Stopped);
        assert_eq!(ws.playhead_position(), Time(0));
        assert!(ws.last_live_report().unwrap().frames < 8192);
        let report = ws.last_live_report().unwrap();
        let clock = ws.playback_clock();
        assert_eq!(clock.output.submitted_frames, 8192);
        assert_eq!(
            clock.output.position,
            PlaybackPosition::Callback(report.frames)
        );
        assert_eq!(
            clock.position,
            Some(samples_to_time(report.frames as i64).unwrap())
        );
        assert!(!report.clean_continuity);
    }

    #[test]
    fn stop_preserves_the_cue_and_reports_only_delivered_frames() {
        if !in_child(
            "sdl::stop_preserves_the_cue_and_reports_only_delivered_frames",
            "dummy",
            None,
        ) {
            return;
        }
        let mut ws = song(96_000);
        let cue = samples_to_time(101).unwrap();
        ws.seek(cue).unwrap();
        ws.play_song().unwrap();
        wait(&ws, |_| ws.playhead_position().0 > cue.0);
        assert!(ws.stop_song());
        assert_eq!(ws.playhead_position(), cue);
        let report = ws.last_live_report().unwrap();
        assert!(report.frames > 0 && report.frames < 96_000 - 101);
        let clock = ws.playback_clock();
        assert_eq!(
            clock.output.position,
            PlaybackPosition::Callback(report.frames)
        );
        assert_eq!(clock.output.ring_underflows, Some(report.ring_underflows));
        assert_eq!(
            clock.position,
            Some(samples_to_time(101 + report.frames as i64).unwrap())
        );
        assert!(clock.output.submitted_frames >= report.frames);
        assert!(!ws.stop_song());
        assert_eq!(ws.playback_clock(), clock);
    }

    #[test]
    fn live_device_padding_is_excluded_from_the_song_position() {
        if !in_child(
            "sdl::live_device_padding_is_excluded_from_the_song_position",
            "dummy",
            None,
        ) {
            return;
        }
        let mut ws = song(960);
        ws.seek(samples_to_time(17).unwrap()).unwrap();
        let report = ws.play_live_device(207, 128).unwrap();
        let clock = ws.playback_clock();
        assert_eq!(report.frames, 207);
        assert_eq!(clock.output.submitted_frames, 256);
        assert_eq!(clock.output.position, PlaybackPosition::Callback(256));
        assert_eq!(clock.position, Some(samples_to_time(224).unwrap()));
        assert_eq!(clock.position, Some(ws.playhead_position()));
        assert_eq!(clock.output.ring_underflows, Some(report.ring_underflows));
        assert_eq!(report.clean_continuity, report.ring_underflows == 0);
    }

    #[test]
    fn input_starvation_increments_real_callback_underflows_without_moving_the_song() {
        if !in_child(
            "sdl::input_starvation_increments_real_callback_underflows_without_moving_the_song",
            "dummy",
            None,
        ) {
            return;
        }
        let (_, source) = daw::decode_pcm16_wav(FIXTURE).unwrap();
        let mut output = desktop_studio::studio_audio::StudioAudioOut::try_open(48_000, 2).unwrap();
        assert!(output.write_pcm16(source.as_flattened()));
        // Intentionally leave the real callback running after the only
        // submission. SDL inserts silence, which never advances the count.
        let start = Instant::now();
        let observed = loop {
            let counters = output.playback_counters();
            if counters.ring_underflows.is_some_and(|count| count > 0) {
                break counters;
            }
            assert!(start.elapsed() < Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(observed.submitted_frames, source.len() as u64);
        assert_eq!(
            observed.position,
            PlaybackPosition::Callback(source.len() as u64)
        );
        let evidence = output.finish(Duration::from_secs(2)).unwrap();
        assert!(!evidence.transport_continuity().is_clean());
        assert_eq!(evidence.frames_written, source.len() as u64);
        assert!(evidence.ring_underflows >= observed.ring_underflows.unwrap());
    }

    #[test]
    fn loop_seek_keeps_the_half_open_range_and_counts_callback_wraps() {
        if !in_child(
            "sdl::loop_seek_keeps_the_half_open_range_and_counts_callback_wraps",
            "dummy",
            None,
        ) {
            return;
        }
        let mut ws = song(96_000);
        let start = samples_to_time(91).unwrap();
        let end = samples_to_time(913).unwrap();
        ws.play_song_looped(start, end).unwrap();
        wait(&ws, |_| ws.playback_clock().completed_loops >= 3);
        assert!(ws.play_song_looped(end, end).is_err());
        assert!(ws.is_song_playing());
        let cue = samples_to_time(232).unwrap();
        ws.seek(cue).unwrap();
        wait(&ws, |_| ws.playback_clock().completed_loops >= 3);
        let clock = ws.playback_clock();
        let PlaybackPosition::Callback(frames) = clock.output.position else {
            panic!("expected callback position: {clock:?}");
        };
        assert_eq!(clock.loop_range, Some(start..end));
        assert_eq!(clock.completed_loops, (frames + 141) / 822);
        assert_eq!(
            clock.position,
            Some(samples_to_time(91 + ((frames + 141) % 822) as i64).unwrap())
        );
        // Leaving the loop plays to the song end from the new cue.
        ws.seek(end).unwrap();
        wait(&ws, |_| ws.playhead_position().0 > end.0);
        assert!(ws.stop_song());
        assert_eq!(ws.playhead_position(), end);
        assert_eq!(ws.playback_clock().loop_range, None);
        assert_eq!(ws.playback_clock().completed_loops, 0);
    }

    #[test]
    fn disk_loop_wraps_inside_blocks_without_reordering_channels() {
        let root = scratch::create_dir(std::env::temp_dir(), "playback-loop");
        let raw = root.join("loop.raw");
        let child = in_child(
            "sdl::disk_loop_wraps_inside_blocks_without_reordering_channels",
            "disk",
            Some(&raw),
        );
        let start = 37;
        let end = 863;
        if child {
            fs::remove_dir(&root).unwrap();
            let mut ws = song(960);
            ws.play_song_looped(
                samples_to_time(start).unwrap(),
                samples_to_time(end).unwrap(),
            )
            .unwrap();
            wait(&ws, |_| ws.playback_clock().completed_loops >= 12);
            assert!(ws.stop_song());
            assert_eq!(ws.song_state(), SongState::Stopped);
            let report = ws.last_live_report().unwrap();
            let clock = ws.playback_clock();
            assert_eq!(report.driver, "disk");
            assert_eq!(
                clock.output.position,
                PlaybackPosition::Callback(report.frames)
            );
            let length = (end - start) as u64;
            assert_eq!(clock.completed_loops, report.frames / length);
            assert_eq!(
                clock.position,
                Some(samples_to_time(start + (report.frames % length) as i64).unwrap())
            );
            return;
        }
        // Stop can discard SDL's queued tail. Compare full stereo frames
        // across multiple wraps of the initial, fully prefilled output.
        let bytes = fs::read(raw).unwrap();
        fs::remove_dir_all(root).unwrap();
        let (frames, remainder) = bytes.as_chunks::<8>();
        assert!(remainder.is_empty());
        let first = frames.iter().position(|frame| *frame != [0; 8]).unwrap();
        let (_, expected) = daw::decode_pcm16_wav(FIXTURE).unwrap();
        let period = &expected[start as usize..end as usize];
        for (n, frame) in frames[first..first + 3 * period.len()].iter().enumerate() {
            let actual = frame
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| (f32::from_ne_bytes(*b) * 32_768.0).round() as i16)
                .collect::<Vec<_>>();
            assert_eq!(actual, period[n % period.len()], "frame {n}");
        }
    }

    #[test]
    fn disk_receives_every_stereo_frame_from_the_cue() {
        let root = scratch::create_dir(std::env::temp_dir(), "playback-clock");
        let raw = root.join("played.raw");
        let child = in_child(
            "sdl::disk_receives_every_stereo_frame_from_the_cue",
            "disk",
            Some(&raw),
        );
        let cue = 37;
        if child {
            fs::remove_dir(&root).unwrap();
            let mut ws = song(960);
            ws.seek(samples_to_time(cue).unwrap()).unwrap();
            ws.play_song().unwrap();
            assert_eq!(wait(&ws, |s| !s.is_active()), SongState::Finished);
            assert!(!ws.stop_song());
            let report = ws.last_live_report().unwrap();
            assert_eq!(report.driver, "disk");
            assert_eq!(report.frames, (960 - cue) as u64);
            let clock = ws.playback_clock();
            assert_eq!(
                clock.output.position,
                PlaybackPosition::Callback(report.frames)
            );
            assert_eq!(clock.output.submitted_frames, report.frames);
            assert_eq!(clock.output.ring_underflows, Some(report.ring_underflows));
            assert_eq!(clock.position, Some(ws.duration()));
            assert_eq!(clock.loop_range, None);
            assert_eq!(clock.completed_loops, 0);
            assert_eq!(report.clean_continuity, report.ring_underflows == 0);
            return;
        }
        let raw = fs::read(raw).unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(raw.len().is_multiple_of(8));
        let pcm = raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| (f32::from_ne_bytes(*b) * 32_768.0).round() as i16)
            .collect::<Vec<_>>();
        let frames = pcm.as_chunks::<2>().0;
        let start = frames.iter().position(|frame| *frame != [0, 0]).unwrap();
        let (_, expected) = daw::decode_pcm16_wav(FIXTURE).unwrap();
        let tail = &expected[cue as usize..];
        assert_eq!(&frames[start..start + tail.len()], tail);
        assert!(
            frames[start + tail.len()..]
                .iter()
                .all(|frame| *frame == [0, 0])
        );
    }
}
