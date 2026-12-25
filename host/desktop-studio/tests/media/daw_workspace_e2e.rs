//! Real E2E tests for Audio Studio Live DAW v2 Workspace (`GAP2-05`, Node 4.7):
//! - Builds a v2 song (audio take + MIDI clip + compiled Linux test CLAP `.so` from `daw/tests/fixtures/daw_inserts.c`)
//! - Discovers CLAP plugins and attaches per-track insert chains with automation
//! - Runs live `Transport::play` over `DeviceSink` under `SDL_AUDIODRIVER=dummy` asserting `blocks > 0` & `xruns == 0`
//! - Runs live `audio-device` capture overdub under `SDL_AUDIO_DRIVER=disk`
//! - Bounces non-silent stems + master WAV and round-trips `.daw` v2 byte-faithfully
//! - Verifies Audio Studio UI/CLI wiring while leaving legacy `audio_mix.rs` untouched

use crate::scratch;

use daw::{MidiClip, MidiNote, decode_pcm16_wav, project::Format};
use desktop_studio::{
    DesktopStudioApp as App,
    daw_workspace::{
        DAW_SAMPLE_RATE, DEFAULT_BLOCK_FRAMES, DawAction, DawWorkspace, seconds_to_time,
    },
    modes_ui::{
        AUDIO_BPM_DEC_BTN, AUDIO_BPM_INC_BTN, AUDIO_DAW_V2_BTN, AUDIO_FX_BTN, AUDIO_GAIN_DEC_BTN,
        AUDIO_GAIN_INC_BTN, AUDIO_PLAY_BTN, AUDIO_SEL_TRACK_BTN, AUDIO_STEREO_BTN, AUDIO_WAV_BTN,
        MODE_PANEL_RECT, ModeUiAction as UI, UiRect, hit_test_mode_ui,
    },
    studio_shell::StudioId,
    viewport::StudioFramebuffer,
};
use std::fs;
use std::path::PathBuf;

fn unique_dir(tag: &str) -> PathBuf {
    scratch::create_dir(foundation::native::resolve_scratch_dir(None), tag)
}

fn demo_drum_take(seconds: usize) -> Vec<[i16; 2]> {
    let rate = DAW_SAMPLE_RATE as usize;
    (0..seconds * rate)
        .map(|i| {
            let k = (i % (rate / 2)) as f64 / rate as f64;
            let v = (std::f64::consts::TAU * 60.0 * k).sin() * (-k * 18.0).exp() * 0.35;
            let c = (v * 32768.0).round() as i16;
            [c, c]
        })
        .collect()
}

fn demo_bass_take(seconds: usize) -> Vec<[i16; 2]> {
    let rate = DAW_SAMPLE_RATE as usize;
    (0..seconds * rate)
        .map(|i| {
            let period = rate / 55;
            let phase = (i % period) as f64 / period as f64;
            let v = if phase < 0.5 { 0.22 } else { -0.22 };
            let c = (v * 32768.0) as i16;
            [c, c / 2]
        })
        .collect()
}

fn demo_midi_clip() -> MidiClip {
    let mut clip = MidiClip::new(480);
    for (beat, chord) in [[60u8, 64, 67], [57, 60, 64], [53, 57, 60], [55, 59, 62]]
        .iter()
        .enumerate()
    {
        for &pitch in chord {
            clip.add_note(MidiNote {
                pitch,
                velocity: 84,
                start_tick: beat as u64 * 960 + 17, // intentionally off-grid before quantize
                duration_ticks: 840,
            })
            .unwrap();
        }
    }
    clip.quantize(480).unwrap();
    clip
}

fn rms_left(frames: &[[i16; 2]]) -> f64 {
    if frames.is_empty() {
        return 0.0;
    }
    (frames.iter().map(|f| f64::from(f[0]).powi(2)).sum::<f64>() / frames.len() as f64).sqrt()
}

#[test]
fn daw_v2_ui_script_and_offline_roundtrip_preserve_legacy_audio_mix() {
    let dir = unique_dir("daw-v2-ui");
    let daw_path = dir.join("studio_song.daw");

    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Audio);

    // Clicking legacy REOPEN MIX at (268, 320) still routes to legacy audio_mix untouched.
    assert!(app.click_mode_ui(268, 320).unwrap());
    assert!(app.mode_status.contains("--mix"), "{}", app.mode_status);

    // Clicking the additive DAW V2 button opens the Live DAW v2 Workspace overlay.
    let cx = AUDIO_DAW_V2_BTN.x + AUDIO_DAW_V2_BTN.w / 2;
    let cy = AUDIO_DAW_V2_BTN.y + AUDIO_DAW_V2_BTN.h / 2;
    assert!(app.click_mode_ui(cx, cy).unwrap());
    assert!(app.daw_workspace().is_some());
    assert!(app.workspace.interactive.daw_ui.active);

    // Drive DAW v2 via UI actions: add take, add MIDI clip, bounce, play offline, render frame.
    app.execute_mode_ui_action(UI::AudioDaw(DawAction::AddDemoTake))
        .unwrap();
    app.execute_mode_ui_action(UI::AudioDaw(DawAction::AddMidiClip))
        .unwrap();
    app.execute_mode_ui_action(UI::AudioDaw(DawAction::Bounce))
        .unwrap();
    app.execute_mode_ui_action(UI::AudioDaw(DawAction::PlayOffline))
        .unwrap();
    app.step_and_render().unwrap();

    assert_eq!(app.workspace.interactive.daw_ui.track_count, 2);
    assert_eq!(app.workspace.interactive.daw_ui.midi_track_count, 1);
    assert!(app.workspace.interactive.daw_ui.last_blocks > 0);
    assert_eq!(app.workspace.interactive.daw_ui.last_xruns, 0);
    assert!(app.workspace.interactive.daw_ui.last_master_bytes > 44);
    assert!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri("audio://daw/v2_master.wav")
            .is_some()
    );

    // Drive DAW v2 via CLI/script commands (save, query, close, reload).
    let script = format!(
        "daw_save {}\nquery daw\ndaw_close\ndaw_load {}\nquery daw\n",
        daw_path.display(),
        daw_path.display()
    );
    let out = app.run_script_text(&script).unwrap();
    assert_eq!(out.executed_commands, 5);
    assert_eq!(out.queries.len(), 2);
    assert!(out.queries[0].1.contains("tracks=2"));
    assert!(out.queries[1].1.contains("tracks=2"));

    let saved = fs::read(&daw_path).unwrap();
    assert!(saved.starts_with(b"BSDAW2LE"));
    assert_eq!(
        app.daw_workspace().unwrap().save_daw_bytes().unwrap(),
        saved
    );

    // Cross-platform v2 song bounce (audio takes + quantized MIDI clip) + NullSink + byte-faithful round-trip.
    let mut ws = DawWorkspace::new(5.0).unwrap();
    assert_eq!(ws.format(), Format::V2);
    ws.record_audio_take("Drums", seconds_to_time(0.0).unwrap(), &demo_drum_take(2))
        .unwrap();
    ws.record_audio_take("Bass", seconds_to_time(0.0).unwrap(), &demo_bass_take(2))
        .unwrap();
    let notes = ws.add_midi_clip("Keys", &demo_midi_clip(), 120.0).unwrap();
    assert_eq!(notes, 12);
    let bounce_master = ws.bounce().unwrap().master.clone();
    let (sr, pcm) = decode_pcm16_wav(&bounce_master).unwrap();
    assert_eq!(sr, DAW_SAMPLE_RATE);
    assert!(rms_left(&pcm[..2 * DAW_SAMPLE_RATE as usize]) > 300.0);
    let off = ws
        .play_offline(DAW_SAMPLE_RATE as usize, DEFAULT_BLOCK_FRAMES)
        .unwrap();
    assert!(off.blocks > 0);
    assert_eq!(off.xruns, 0);
    let raw_v2 = ws.save_daw_bytes().unwrap();
    assert!(raw_v2.starts_with(b"BSDAW2LE"));
    let mut ws2 = DawWorkspace::new(1.0).unwrap();
    assert_eq!(ws2.load_daw_bytes(&raw_v2).unwrap(), Format::V2);
    assert_eq!(ws2.save_daw_bytes().unwrap(), raw_v2);
}

fn rects_overlap(a: UiRect, b: UiRect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

#[test]
fn audio_daw_v2_button_layout_is_disjoint_from_panel_readout_and_header_text() {
    let mut fb = StudioFramebuffer::new(1280, 720);

    // Header strip box in render_left_inspector: px=12, py=64, pw=318 -> (22, 72, 298, 44).
    let header_strip = UiRect::new(22, 72, 298, 44);
    assert!(
        AUDIO_DAW_V2_BTN.x >= header_strip.x
            && AUDIO_DAW_V2_BTN.y >= header_strip.y
            && AUDIO_DAW_V2_BTN.x + AUDIO_DAW_V2_BTN.w <= header_strip.x + header_strip.w
            && AUDIO_DAW_V2_BTN.y + AUDIO_DAW_V2_BTN.h <= header_strip.y + header_strip.h,
        "AUDIO_DAW_V2_BTN {AUDIO_DAW_V2_BTN:?} must lie inside Audio header strip {header_strip:?}"
    );

    // Measured header text ("Audio Studio" at x=34 scale=2, "Node 4.7 | Mode Audio" at x=34 scale=1)
    // must end strictly left of AUDIO_DAW_V2_BTN.
    let title_w = fb.measure_text_w("Audio Studio", 2);
    let sub_w = fb.measure_text_w("Node 4.7 | Mode Audio", 1);
    assert!(
        34 + title_w + 8 <= AUDIO_DAW_V2_BTN.x,
        "header title end {} overlaps AUDIO_DAW_V2_BTN.x {}",
        34 + title_w,
        AUDIO_DAW_V2_BTN.x
    );
    assert!(
        34 + sub_w + 8 <= AUDIO_DAW_V2_BTN.x,
        "header subtitle end {} overlaps AUDIO_DAW_V2_BTN.x {}",
        34 + sub_w,
        AUDIO_DAW_V2_BTN.x
    );

    // Button label must fit cleanly inside AUDIO_DAW_V2_BTN.
    let btn_label_w = fb.measure_text_w("DAW V2", 1);
    assert!(
        btn_label_w + 8 <= AUDIO_DAW_V2_BTN.w,
        "DAW V2 label ({btn_label_w}px) does not fit inside width {}",
        AUDIO_DAW_V2_BTN.w
    );

    // Completely outside MODE_PANEL_RECT and disjoint from every Audio panel button & readout line.
    assert!(
        !rects_overlap(AUDIO_DAW_V2_BTN, MODE_PANEL_RECT),
        "AUDIO_DAW_V2_BTN must not overlap MODE_PANEL_RECT"
    );
    let readout_rect = UiRect::new(32, 312, 185, 20);
    let reopen_mix_rect = UiRect::new(217, 312, 93, 20);
    for (name, rect) in [
        ("readout", readout_rect),
        ("AUDIO_OPEN_MIX", reopen_mix_rect),
        ("AUDIO_PLAY_BTN", AUDIO_PLAY_BTN),
        ("AUDIO_BPM_DEC_BTN", AUDIO_BPM_DEC_BTN),
        ("AUDIO_BPM_INC_BTN", AUDIO_BPM_INC_BTN),
        ("AUDIO_WAV_BTN", AUDIO_WAV_BTN),
        ("AUDIO_SEL_TRACK_BTN", AUDIO_SEL_TRACK_BTN),
        ("AUDIO_GAIN_DEC_BTN", AUDIO_GAIN_DEC_BTN),
        ("AUDIO_GAIN_INC_BTN", AUDIO_GAIN_INC_BTN),
        ("AUDIO_FX_BTN", AUDIO_FX_BTN),
        ("AUDIO_STEREO_BTN", AUDIO_STEREO_BTN),
    ] {
        assert!(
            !rects_overlap(AUDIO_DAW_V2_BTN, rect),
            "AUDIO_DAW_V2_BTN must not overlap {name} ({rect:?})"
        );
    }

    // Confirm realistic readout text fits before REOPEN MIX and has no hit-test interception.
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    app.workspace.interactive.audio.last_wav_bytes = 1_920_044;
    app.workspace.interactive.audio.last_peak = 0.98;
    app.workspace.interactive.audio.playhead_step = 15;
    app.step_and_render().unwrap();

    assert_eq!(
        hit_test_mode_ui(
            StudioId::Audio,
            AUDIO_DAW_V2_BTN.x + AUDIO_DAW_V2_BTN.w / 2,
            AUDIO_DAW_V2_BTN.y + AUDIO_DAW_V2_BTN.h / 2,
            false
        ),
        Some(UI::AudioDaw(DawAction::Open))
    );
    assert_eq!(
        hit_test_mode_ui(StudioId::Audio, 260, 322, false),
        Some(UI::AudioOpenMix)
    );
    for x in (32..217).step_by(8) {
        assert_eq!(
            hit_test_mode_ui(StudioId::Audio, x, 320, false),
            None,
            "unexpected button hit at readout x={x}, y=320"
        );
    }
}

#[cfg(target_os = "linux")]
mod linux_e2e {
    use super::*;
    use audio_dsp::plugin::resolve_clap_include_dir;
    use daw::project::{Event, Point, Strip};
    use std::path::Path;
    use std::process::Command;
    use std::time::Duration;

    const GAIN_PARAM: u32 = 1;
    const POLE_PARAM: u32 = 2;

    fn daw_inserts_source() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../domains/audio/daw/tests/fixtures/daw_inserts.c")
    }

    fn compile_clap_fixture(out_dir: &Path, define: Option<&str>, filename: &str) -> PathBuf {
        let include =
            resolve_clap_include_dir().expect("staged CLAP SDK headers (stage_linux_native.py)");
        let out = out_dir.join(filename);
        let cc = std::env::var("CC")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "cc".into());
        let mut cmd = Command::new(cc);
        cmd.args([
            "-fPIC", "-shared", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror", "-I",
        ])
        .arg(&include)
        .arg("-o")
        .arg(&out)
        .arg(daw_inserts_source());
        if let Some(d) = define {
            cmd.arg(format!("-D{d}"));
        }
        let res = cmd
            .output()
            .expect("invoke C compiler for CLAP test fixture");
        assert!(
            res.status.success(),
            "cc failed: {}",
            String::from_utf8_lossy(&res.stderr)
        );
        let head = fs::read(&out).unwrap();
        assert_eq!(&head[..4], b"\x7fELF", "expected Linux ELF shared object");
        out
    }

    fn build_full_v2_song(plugin_dir: &Path) -> DawWorkspace {
        let _gain_so = compile_clap_fixture(plugin_dir, None, "daw_gain.so");
        let pole_so = compile_clap_fixture(plugin_dir, Some("DAW_ONE_POLE"), "daw_one_pole.so");
        // Also verify `.clap` bundle discovery via `discover_clap_plugins_in`.
        let pole_clap = plugin_dir.join("daw_one_pole.clap");
        fs::copy(&pole_so, &pole_clap).unwrap();

        let mut ws = DawWorkspace::new(5.0).unwrap();
        assert_eq!(ws.format(), Format::V2);

        let discovered = ws.discover_plugins_in_dirs(&[plugin_dir.to_path_buf()]);
        assert_eq!(
            discovered.len(),
            2,
            "expected 2 distinct CLAP plugins (duplicate id skipped, not overwritten), got {discovered:?}"
        );
        assert_eq!(ws.catalog().len(), 2);
        assert_eq!(
            ws.duplicate_plugin_ids().len(),
            1,
            "duplicate daw_one_pole binary (.so vs .clap) must be recorded instead of silently overwriting"
        );
        assert!(ws.catalog().contains_key("broadsword.test.daw-gain"));
        assert!(ws.catalog().contains_key("broadsword.test.daw-one-pole"));
        // Explicit duplicate-id registration with a distinct binary path fails closed.
        let dup_err = ws
            .register_plugin_path(&pole_so)
            .expect_err("registering duplicate plugin id from another path must fail");
        assert!(dup_err.contains("duplicate CLAP plugin id"), "{dup_err}");
        // Re-registering the already-cataloged canonical path is idempotent.
        assert!(ws.register_plugin_path(&pole_clap).is_ok());

        // Audio takes + strip automation.
        ws.record_audio_take("Drums", seconds_to_time(0.0).unwrap(), &demo_drum_take(4))
            .unwrap();
        ws.record_audio_take("Bass", seconds_to_time(0.0).unwrap(), &demo_bass_take(4))
            .unwrap();
        ws.set_strip(
            "Drums",
            Strip {
                gain: vec![
                    Point {
                        tick: 0,
                        value: 0.25,
                    },
                    Point {
                        tick: seconds_to_time(1.0).unwrap().0,
                        value: 0.9,
                    },
                ],
                ..Strip::default()
            },
        )
        .unwrap();

        // MIDI clip authoring.
        let note_count = ws.add_midi_clip("Keys", &demo_midi_clip(), 120.0).unwrap();
        assert_eq!(note_count, 12);

        // Per-track CLAP insert chains with sample-exact parameter automation.
        let bass_events = vec![
            Event {
                tick: seconds_to_time(1.0).unwrap().0,
                param: u64::from(GAIN_PARAM),
                value: 0.5,
            },
            Event {
                tick: seconds_to_time(2.5).unwrap().0,
                param: u64::from(GAIN_PARAM),
                value: 1.0,
            },
        ];
        ws.push_insert(
            "Bass",
            "broadsword.test.daw-gain",
            &[(GAIN_PARAM, 1.0)],
            bass_events,
        )
        .unwrap();
        ws.push_insert(
            "Keys",
            "broadsword.test.daw-one-pole",
            &[(POLE_PARAM, 0.25)],
            vec![],
        )
        .unwrap();
        ws.push_insert(
            "Keys",
            "broadsword.test.daw-gain",
            &[(GAIN_PARAM, 1.0)],
            vec![Event {
                tick: seconds_to_time(2.0).unwrap().0,
                param: u64::from(GAIN_PARAM),
                value: 1.4,
            }],
        )
        .unwrap();

        ws.set_master(0.9, false).unwrap();
        ws
    }

    #[test]
    fn v2_song_clap_chain_bounces_non_silent_stems_master_and_roundtrips_byte_faithfully() {
        let dir = unique_dir("daw-v2-bounce");
        let plugin_dir = dir.join("plugins");
        fs::create_dir_all(&plugin_dir).unwrap();

        let mut ws = build_full_v2_song(&plugin_dir);
        assert_eq!(
            ws.insert_list(),
            vec![
                ("Bass".into(), "broadsword.test.daw-gain".into()),
                ("Keys".into(), "broadsword.test.daw-one-pole".into()),
                ("Keys".into(), "broadsword.test.daw-gain".into()),
            ]
        );

        let bounce_dir = dir.join("bounce");
        let exported = ws.export_bounce_wavs(&bounce_dir, true).unwrap();
        assert_eq!(exported.stem_paths.len(), 3);
        assert!(exported.master_path.is_file());
        let daw_path = exported.daw_path.expect("song.daw exported");
        assert!(daw_path.is_file());

        // Decode master + every stem WAV and assert non-silent 48 kHz stereo audio.
        let (m_rate, master_pcm) =
            decode_pcm16_wav(&fs::read(&exported.master_path).unwrap()).unwrap();
        assert_eq!(m_rate, DAW_SAMPLE_RATE);
        assert_eq!(master_pcm.len(), 5 * DAW_SAMPLE_RATE as usize);
        assert!(
            rms_left(&master_pcm[..4 * DAW_SAMPLE_RATE as usize]) > 400.0,
            "master WAV is silent"
        );

        for (track_name, stem_path) in &exported.stem_paths {
            let (sr, pcm) = decode_pcm16_wav(&fs::read(stem_path).unwrap()).unwrap();
            assert_eq!(sr, DAW_SAMPLE_RATE);
            assert_eq!(pcm.len(), 5 * DAW_SAMPLE_RATE as usize);
            let level = rms_left(&pcm[..4 * DAW_SAMPLE_RATE as usize]);
            assert!(
                level > 150.0,
                "stem '{track_name}' is unexpectedly silent ({level})"
            );
            if track_name == "Bass" {
                let before = rms_left(&pcm[(0.2 * 48_000.0) as usize..(0.8 * 48_000.0) as usize]);
                let ducked = rms_left(&pcm[(1.2 * 48_000.0) as usize..(2.2 * 48_000.0) as usize]);
                let ratio = ducked / before;
                assert!(
                    (ratio - 0.5).abs() < 0.03,
                    "CLAP gain automation did not halve Bass stem: ratio={ratio}"
                );
            }
        }

        // Byte-faithful .daw v2 round-trip + identical re-bounce!
        let saved_bytes = fs::read(&daw_path).unwrap();
        assert!(saved_bytes.starts_with(b"BSDAW2LE"));
        let orig_master = ws.last_bounce().unwrap().master.clone();
        let orig_stems = ws.last_bounce().unwrap().stems.clone();

        let mut reopened = DawWorkspace::new(1.0).unwrap();
        reopened.discover_plugins_in_dirs(&[plugin_dir]);
        assert_eq!(reopened.load_daw_file(&daw_path).unwrap(), Format::V2);
        assert_eq!(reopened.save_daw_bytes().unwrap(), saved_bytes);

        let rebounced = reopened.bounce().unwrap();
        assert_eq!(rebounced.master, orig_master);
        assert_eq!(rebounced.stems, orig_stems);

        // Corrupt .daw byte fails closed.
        let mut corrupt = saved_bytes.clone();
        corrupt[saved_bytes.len() / 2] ^= 0x01;
        assert!(reopened.load_daw_bytes(&corrupt).is_err());
    }

    fn spawn_audio_child(case: &str, driver: &str) -> Command {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            &crate::child_test::exact(module_path!(), case),
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .env("FORGE_DAW_WS_LIVE_CASE", case)
        .env_remove("SDL_DYNAMIC_API")
        .env_remove("SDL3_DYNAMIC_API")
        .env("SDL_AUDIODRIVER", driver)
        .env("SDL_AUDIO_DRIVER", driver);
        cmd
    }

    fn in_audio_child(case: &str) -> bool {
        std::env::var("FORGE_DAW_WS_LIVE_CASE").as_deref() == Ok(case)
    }

    #[test]
    fn clap_inserts_match_across_direct_background_and_disk_playback_renders() {
        use desktop_studio::background_jobs::BackgroundComputePool;
        use desktop_studio::daw_io::BounceState;
        use desktop_studio::daw_workspace::SongState;
        use std::time::Instant;

        let case =
            "linux_e2e::clap_inserts_match_across_direct_background_and_disk_playback_renders";
        if !in_audio_child(case) {
            let dir = unique_dir("daw-v2-render-routes");
            let raw = dir.join("played.raw");
            let status = spawn_audio_child(case, "disk")
                .env("SDL_AUDIO_DISK_OUTPUT_FILE", &raw)
                .status()
                .unwrap();
            assert!(status.success(), "disk playback child failed");

            // Read the device file after SDL closes it. Padding or a late
            // refill can add whole silent frames, never extra signal.
            let bytes = fs::read(&raw).unwrap();
            let (samples, partial) = bytes.as_chunks::<4>();
            assert!(partial.is_empty());
            let (frames, partial) = samples.as_chunks::<2>();
            assert!(partial.is_empty());
            let mut played = frames.iter().map(|frame| {
                frame.map(|sample| {
                    let value = f32::from_le_bytes(sample);
                    assert!(value.is_finite());
                    (value * 32_768.0).round() as i16
                })
            });
            let (rate, expected) =
                decode_pcm16_wav(&fs::read(raw.with_extension("wav")).unwrap()).unwrap();
            assert_eq!(rate, DAW_SAMPLE_RATE);
            assert_eq!(expected.len(), 5 * DAW_SAMPLE_RATE as usize);
            assert!(expected.iter().any(|frame| *frame != [0, 0]));
            for (i, frame) in expected.into_iter().enumerate() {
                loop {
                    let actual = played.next().unwrap_or_else(|| panic!("missing frame {i}"));
                    if actual == frame {
                        break;
                    }
                    assert_eq!(actual, [0, 0], "unexpected audio before frame {i}");
                }
            }
            assert!(played.all(|frame| frame == [0, 0]));
            fs::remove_dir_all(dir).unwrap();
            return;
        }

        let raw = PathBuf::from(std::env::var_os("SDL_AUDIO_DISK_OUTPUT_FILE").unwrap());
        let plugins = raw.parent().unwrap().join("plugins");
        fs::create_dir(&plugins).unwrap();
        let mut reference = build_full_v2_song(&plugins);
        let song = reference.save_daw_bytes().unwrap();
        let direct = reference.bounce().unwrap();
        let check_render = |ws: &DawWorkspace| {
            let actual = ws.last_bounce().expect("fresh render was not collected");
            assert!(actual.master == direct.master, "master differs");
            assert!(actual.stems == direct.stems, "stem order or bytes differ");
        };

        let mut ws = DawWorkspace::new(1.0).unwrap();
        ws.load_daw_bytes(&song).unwrap();
        let mut pool = BackgroundComputePool::with_max_concurrent(1);
        for error in [
            ws.start_bounce(&mut pool).unwrap_err(),
            ws.play_song().unwrap_err(),
        ] {
            assert!(error.contains("missing discovered CLAP plugin"), "{error}");
        }
        assert_eq!(ws.bounce_state(), BounceState::Idle);
        assert_eq!(ws.song_state(), SongState::Idle);
        assert_eq!(ws.discover_plugins_in_dirs(&[plugins]).len(), 2);
        ws.start_bounce(&mut pool).unwrap();
        let start = Instant::now();
        while ws.poll_bounce() == BounceState::Running {
            assert!(start.elapsed() < Duration::from_secs(60), "bounce stalled");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(ws.bounce_state(), BounceState::Finished);
        check_render(&ws);

        // Reopen to force the playback thread down its rendering path.
        ws.load_daw_bytes(&song).unwrap();
        assert!(ws.last_bounce().is_none());
        ws.play_song().unwrap();
        let start = Instant::now();
        while ws.is_song_playing() {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "playback stalled"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(ws.song_state(), SongState::Finished);
        assert!(!ws.stop_song());
        let report = ws.last_live_report().unwrap();
        assert_eq!(report.driver, "disk");
        assert_eq!(report.frames, 5 * u64::from(DAW_SAMPLE_RATE));
        check_render(&ws);
        assert!(ws.save_daw_bytes().unwrap() == song);
        fs::write(raw.with_extension("wav"), &direct.master).unwrap();
    }

    #[test]
    fn live_transport_play_over_device_sink_dummy_driver_zero_xruns() {
        let case = "linux_e2e::live_transport_play_over_device_sink_dummy_driver_zero_xruns";
        if !in_audio_child(case) {
            let status = spawn_audio_child(case, "dummy").status().unwrap();
            assert!(status.success(), "dummy live transport child failed");
            return;
        }

        // Verify device enumeration works cleanly under SDL dummy driver.
        let inv = DawWorkspace::enumerate_audio_devices().unwrap();
        assert_eq!(inv.driver, "dummy");
        assert!(inv.is_headless_driver());

        let dir = unique_dir("daw-v2-live-dummy");
        let plugin_dir = dir.join("plugins");
        fs::create_dir_all(&plugin_dir).unwrap();

        let mut app = App::new_cpu_preview();
        app.select_studio(StudioId::Audio);
        let ws = app.open_daw_workspace().unwrap();
        *ws = build_full_v2_song(&plugin_dir);
        let _ = ws.bounce().unwrap();

        ws.seek(seconds_to_time(0.5).unwrap()).unwrap();
        let report = ws
            .play_live_device(2 * DAW_SAMPLE_RATE as usize, DEFAULT_BLOCK_FRAMES)
            .unwrap();
        println!("live dummy report: {report:?}");
        assert!(report.blocks > 0, "expected blocks > 0");
        assert_eq!(report.frames, 2 * u64::from(DAW_SAMPLE_RATE));
        assert_eq!(report.xruns, 0, "expected 0 xruns");
        assert_eq!(report.ring_underflows, 0);
        assert_eq!(report.driver, "dummy");
        assert!(
            report.clean_continuity,
            "expected clean transport continuity"
        );
        assert_eq!(ws.playhead_position(), seconds_to_time(2.5).unwrap());
    }

    #[test]
    fn invalid_overdub_is_rejected_before_opening_an_input_or_moving_the_playhead() {
        let case =
            "linux_e2e::invalid_overdub_is_rejected_before_opening_an_input_or_moving_the_playhead";
        if !in_audio_child(case) {
            assert!(
                spawn_audio_child(case, "no-such-test-driver")
                    .status()
                    .unwrap()
                    .success()
            );
            return;
        }
        let mut ws = DawWorkspace::new(1.0).unwrap();
        let zero = seconds_to_time(0.0).unwrap();
        let at = seconds_to_time(0.5).unwrap();
        ws.record_audio_take("Existing", zero, &[[0, 0]; 32])
            .unwrap();
        let before = ws.save_daw_bytes().unwrap();
        let playhead = ws.playhead_position();
        for (name, frames, reason) in [
            ("Existing", 32, "invalid or duplicate take"),
            ("Empty", 0, "invalid or duplicate take"),
            ("Late", 24_001, "invalid or duplicate take"),
            ("Large", usize::MAX, "take too long"),
        ] {
            let error = ws
                .record_capture_overdub(
                    name,
                    at,
                    frames,
                    DEFAULT_BLOCK_FRAMES,
                    Duration::from_secs(1),
                )
                .unwrap_err();
            assert!(error.contains(reason), "{name}: {error}");
            assert_eq!(ws.playhead_position(), playhead);
            assert_eq!(ws.save_daw_bytes().unwrap(), before);
            assert!(ws.last_live_report().is_none());
        }
        let error = ws
            .record_capture_overdub(
                "Fits",
                at,
                24_000,
                DEFAULT_BLOCK_FRAMES,
                Duration::from_secs(1),
            )
            .unwrap_err();
        assert!(error.contains("no audio input device"), "{error}");
        assert_eq!(ws.save_daw_bytes().unwrap(), before);
    }

    #[test]
    fn live_capture_overdub_records_audio_device_input_into_v2_project() {
        let case = "linux_e2e::live_capture_overdub_records_audio_device_input_into_v2_project";
        if !in_audio_child(case) {
            let dir = unique_dir("daw-v2-capture-disk");
            let input = dir.join("capture-in.raw");
            let output = dir.join("capture-out.raw");
            let source: Vec<u8> = (0..3 * DAW_SAMPLE_RATE as i64)
                .flat_map(|i| {
                    let c = ((i % 16_000) - 8_000) as f32 / 32768.0;
                    [c.to_le_bytes(), (-c).to_le_bytes()].concat()
                })
                .collect();
            fs::write(&input, source).unwrap();
            let status = spawn_audio_child(case, "disk")
                .env("SDL_AUDIO_DISK_INPUT_FILE", &input)
                .env("SDL_AUDIO_DISK_OUTPUT_FILE", &output)
                .status()
                .unwrap();
            assert!(status.success(), "disk capture overdub child failed");
            return;
        }

        let mut ws = DawWorkspace::new(3.0).unwrap();
        ws.record_audio_take("Guide", seconds_to_time(0.0).unwrap(), &demo_drum_take(2))
            .unwrap();
        let report = ws
            .record_capture_overdub(
                "Overdub",
                seconds_to_time(0.0).unwrap(),
                DAW_SAMPLE_RATE as usize,
                DEFAULT_BLOCK_FRAMES,
                Duration::from_secs(30),
            )
            .unwrap();
        println!("live capture overdub report: {report:?}");
        assert!(report.blocks > 0);
        assert_eq!(report.xruns, 0);
        assert!(report.clean_continuity);
        assert!(ws.track_names().contains(&"Overdub".to_string()));

        let bounce = ws.bounce().unwrap();
        let overdub_wav = bounce
            .stems
            .iter()
            .find(|(n, _)| n == "Overdub")
            .map(|(_, wav)| wav)
            .expect("Overdub stem missing");
        let (sr, pcm) = decode_pcm16_wav(overdub_wav).unwrap();
        assert_eq!(sr, DAW_SAMPLE_RATE);
        assert!(
            rms_left(&pcm[..DAW_SAMPLE_RATE as usize]) > 500.0,
            "captured overdub stem must be non-silent"
        );
    }
}
