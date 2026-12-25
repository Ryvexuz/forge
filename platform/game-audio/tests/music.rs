//! Integration tests for Step 8: sample-exact interactive music (tempo/time-signature grid,
//! beat/bar/grid/marker transitions, cut/crossfade/stinger/bridge/matching-position rules,
//! vertical parameter layers, playlists, and zero drift over >= 10 minutes at 44.1 and 48 kHz
//! with odd block sizes).

use std::sync::Arc;

use game_audio::{
    AudioEngine, AudioLimits, BridgeSegment, BusId, EngineConfig, LimiterConfig, MixerConfig,
    MusicPlaylist, MusicSegment, MusicSegmentLayer, MusicSystem, ParamCurve, PlaylistMode,
    ReverbParams, SoundData, SpeakerLayout, SyncPoint, TimeSignature, TransitionMode,
    TransitionRule,
};

fn make_const_stereo(val: f32, frames: usize, sr: u32) -> Arc<SoundData> {
    SoundData::from_interleaved_f32(vec![val; frames * 2], sr, 2, &AudioLimits::for_memory())
        .expect("valid const clip")
        .into_shared()
}

fn make_ramp_stereo(frames: usize, sr: u32) -> Arc<SoundData> {
    let mut out = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let v = (i as f32) / (frames as f32);
        out.push(v);
        out.push(v);
    }
    SoundData::from_interleaved_f32(out, sr, 2, &AudioLimits::for_memory())
        .expect("valid ramp clip")
        .into_shared()
}

fn offline_music_engine(sr: u32, initial_frame: u64) -> AudioEngine {
    let mut mixer = MixerConfig {
        sample_rate: sr,
        layout: SpeakerLayout::Stereo,
        reverb: ReverbParams {
            wet_level: 0.0,
            ..ReverbParams::default()
        },
        limiter: LimiterConfig {
            enabled: false,
            ..LimiterConfig::default()
        },
        initial_frame,
        ..MixerConfig::default()
    };
    mixer.ducking.enabled = false;
    AudioEngine::new_offline(EngineConfig {
        mixer,
        ..EngineConfig::default()
    })
}

#[test]
fn sample_exact_music_switches_zero_drift_over_ten_minutes_44100_and_48000_odd_blocks() {
    // Test BOTH 44.1 kHz and 48 kHz with non-power-of-two odd block sizes (137 and 193 frames)
    // and non-integer-sample-per-beat tempo (127.0 BPM in 4/4, and 133.5 BPM in 3/4) past
    // 10 minutes (> 600 seconds = > 26.46M samples @ 44.1k, > 28.80M samples @ 48k).
    for &(sr, bpm, time_sig, odd_block) in &[
        (44_100u32, 127.0_f64, TimeSignature::FOUR_FOUR, 137usize),
        (48_000u32, 133.5_f64, TimeSignature::THREE_FOUR, 193usize),
    ] {
        let seg_len = u64::from(sr) * 4;
        let clip_a = make_const_stereo(0.25, seg_len as usize, sr);
        let clip_b = make_const_stereo(-0.75, seg_len as usize, sr);
        let seg_a = MusicSegment::new(
            "explore",
            bpm,
            time_sig,
            seg_len,
            vec![MusicSegmentLayer::new("main", Arc::clone(&clip_a), 1.0)],
        );
        let seg_b = MusicSegment::new(
            "combat",
            bpm,
            time_sig,
            seg_len,
            vec![MusicSegmentLayer::new("main", Arc::clone(&clip_b), 1.0)],
        );

        // 1. Verify exact zero drift across EVERY beat and bar over > 10 minutes (620 seconds)!
        let ten_min_frames = u64::from(sr) * 620;
        let qn_per_beat = 4.0 / f64::from(time_sig.denominator);
        let secs_per_beat = (60.0 / bpm) * qn_per_beat;
        let total_beats = ((620.0 / secs_per_beat).ceil() as u64) + 4;
        for beat in 0..=total_beats {
            let expected = ((beat as f64) * secs_per_beat * f64::from(sr)).round() as u64;
            let got = seg_a.beat_to_frame(0, sr, beat);
            assert_eq!(
                got, expected,
                "sr={sr} bpm={bpm}: beat {beat} drifted (got {got}, expected {expected})"
            );
            // Requesting NextBeat 1 sample before `expected` must land on exact `expected`!
            if expected > 0 {
                assert_eq!(
                    seg_a.next_sync_frame(0, sr, expected - 1, SyncPoint::NextBeat),
                    expected
                );
            }
        }
        // Check a bar strictly past 10 minutes (600 s).
        let bar_after_10m = seg_a.next_sync_frame(0, sr, ten_min_frames, SyncPoint::NextBar);
        let bar_idx = ((620.0 / (secs_per_beat * f64::from(time_sig.numerator))).ceil()) as u64;
        let ideal_bar =
            ((bar_idx as f64) * f64::from(time_sig.numerator) * secs_per_beat * f64::from(sr))
                .round() as u64;
        assert_eq!(
            bar_after_10m, ideal_bar,
            "sr={sr} bpm={bpm}: bar past 10 min drifted (got {bar_after_10m}, ideal {ideal_bar})"
        );

        // 2. Render actual PCM around t = 10+ minutes using odd block sizes (`137` / `193` frames)
        //    and prove the rendered audio sample switches from +0.25 (A) to -0.75 (B) on the
        //    EXACT single sample `bar_after_10m` (0 samples early, 0 samples late)!
        let render_start = bar_after_10m - 500;
        let mut engine = offline_music_engine(sr, render_start);
        let mut music = MusicSystem::new(sr, 7);
        music.add_segment(seg_a);
        music.add_segment(seg_b);
        music.add_transition_rule(TransitionRule {
            from: Some("explore".into()),
            to: Some("combat".into()),
            sync: SyncPoint::NextBar,
            mode: TransitionMode::Cut,
            stinger: None,
            bridge: None,
            match_position: false,
        });

        // Start explore at musical origin = 0 (running for 10+ minutes, rendered from `render_start`).
        music.play_segment("explore", 0, &mut engine).unwrap();
        // Request switch to combat right at `render_start + 13` (mid-bar after 10+ minutes).
        let sync = music
            .request_segment("combat", render_start + 13, &mut engine)
            .unwrap();
        assert_eq!(sync, bar_after_10m);

        // Render in odd-sized blocks (`137` or `193` frames) spanning across `bar_after_10m`.
        let mut pcm = Vec::new();
        while engine.offline_frame().unwrap() < bar_after_10m + 500 {
            let now = engine.offline_frame().unwrap();
            music.update(now, odd_block as u64, &mut engine).unwrap();
            pcm.extend(engine.render_frames(odd_block).unwrap());
        }

        let switch_offset = (bar_after_10m - render_start) as usize;
        // Sample `switch_offset - 1` MUST still be Segment A (+0.25); sample `switch_offset` MUST
        // be Segment B (-0.75)!
        let before_l = pcm[(switch_offset - 1) * 2];
        let at_l = pcm[switch_offset * 2];
        assert!(
            (before_l - 0.25).abs() < 1e-5,
            "sr={sr} block={odd_block}: sample before switch was {before_l}, expected 0.25"
        );
        assert!(
            (at_l - (-0.75)).abs() < 1e-5,
            "sr={sr} block={odd_block}: sample AT exact bar switch was {at_l}, expected -0.75"
        );
    }
}

#[test]
fn music_grid_marker_crossfade_stinger_bridge_match_position_layers_and_playlist() {
    let sr = 48_000u32;

    // 1. Grid (16th notes @ 120 BPM = 6000 samples/tick) + Crossfade + Stinger!
    {
        let mut engine = offline_music_engine(sr, 0);
        let mut music = MusicSystem::new(sr, 11);
        let clip_a = make_const_stereo(0.4, 24_000, sr);
        let clip_b = make_const_stereo(-0.4, 24_000, sr);
        let stinger = make_const_stereo(0.2, 600, sr);
        music.add_segment(MusicSegment::new(
            "a",
            120.0,
            TimeSignature::FOUR_FOUR,
            24_000,
            vec![MusicSegmentLayer::new("base", clip_a, 1.0)],
        ));
        music.add_segment(MusicSegment::new(
            "b",
            120.0,
            TimeSignature::FOUR_FOUR,
            24_000,
            vec![MusicSegmentLayer::new("base", clip_b, 1.0)],
        ));
        music.add_transition_rule(TransitionRule {
            from: Some("a".into()),
            to: Some("b".into()),
            sync: SyncPoint::NextGrid {
                subdivisions_per_beat: 4,
            },
            mode: TransitionMode::Crossfade { fade_frames: 200 },
            stinger: Some(stinger),
            bridge: None,
            match_position: false,
        });
        music.play_segment("a", 0, &mut engine).unwrap();
        // At 120 BPM / 48 kHz, 16th-note grid = 6,000 samples. Request at frame 1,000 -> lands at 6,000!
        let sync = music.request_segment("b", 1_000, &mut engine).unwrap();
        assert_eq!(sync, 6_000);

        let pcm = engine.render_frames(7_500).unwrap();
        // Before frame 6000: pure A = +0.4.
        assert!((pcm[5_999 * 2] - 0.4).abs() < 1e-5);
        // At frame 6100 (midpoint of 200-sample crossfade: A=0.2, B=-0.2 -> sum 0.0, PLUS stinger +0.2 => +0.2!).
        assert!(
            (pcm[6_100 * 2] - 0.2).abs() < 0.02,
            "midpoint crossfade + stinger expected ~0.2, got {}",
            pcm[6_100 * 2]
        );
        // At frame 7000 (after crossfade and 600-sample stinger ended): pure B = -0.4!
        assert!((pcm[7_000 * 2] - (-0.4)).abs() < 1e-5);
    }

    // 2. Marker sync + Bridging segment!
    {
        let mut engine = offline_music_engine(sr, 0);
        let mut music = MusicSystem::new(sr, 12);
        let mut seg_a = MusicSegment::new(
            "a",
            120.0,
            TimeSignature::FOUR_FOUR,
            4_800,
            vec![MusicSegmentLayer::new(
                "base",
                make_const_stereo(0.2, 4_800, sr),
                1.0,
            )],
        );
        seg_a.add_marker(77, 1_500);
        music.add_segment(seg_a);
        music.add_segment(MusicSegment::new(
            "b",
            120.0,
            TimeSignature::FOUR_FOUR,
            4_800,
            vec![MusicSegmentLayer::new(
                "base",
                make_const_stereo(-0.6, 4_800, sr),
                1.0,
            )],
        ));
        music.add_transition_rule(TransitionRule {
            from: Some("a".into()),
            to: Some("b".into()),
            sync: SyncPoint::NextMarker(77),
            mode: TransitionMode::Cut,
            stinger: None,
            bridge: Some(BridgeSegment {
                clip: make_const_stereo(0.8, 1_000, sr),
                length_frames: 1_000,
                gain: 1.0,
            }),
            match_position: false,
        });
        music.play_segment("a", 0, &mut engine).unwrap();
        // Request at frame 2,000 (past cycle 0 marker at 1,500) -> next marker is cycle 1 at 4800 + 1500 = 6300!
        let sync = music.request_segment("b", 2_000, &mut engine).unwrap();
        assert_eq!(sync, 6_300);

        let pcm = engine.render_frames(8_000).unwrap();
        assert!((pcm[6_299 * 2] - 0.2).abs() < 1e-5, "A before marker");
        assert!(
            (pcm[6_300 * 2] - 0.8).abs() < 1e-5,
            "Bridge starts exact at marker 6300"
        );
        assert!(
            (pcm[7_299 * 2] - 0.8).abs() < 1e-5,
            "Bridge lasts exact 1000 frames"
        );
        assert!(
            (pcm[7_300 * 2] - (-0.6)).abs() < 1e-5,
            "B starts exact at 7300"
        );
    }

    // 3. Matching position + vertical parameter-driven layer!
    {
        let mut engine = offline_music_engine(sr, 0);
        let mut music = MusicSystem::new(sr, 13);
        let ramp_a = make_ramp_stereo(4_000, sr);
        let ramp_b = make_ramp_stereo(4_000, sr);
        let layer_extra = make_const_stereo(0.25, 4_000, sr);

        music.add_segment(MusicSegment::new(
            "a",
            120.0,
            TimeSignature::FOUR_FOUR,
            4_000,
            vec![MusicSegmentLayer::new("base", ramp_a, 0.5)],
        ));
        music.add_segment(MusicSegment::new(
            "b",
            120.0,
            TimeSignature::FOUR_FOUR,
            4_000,
            vec![
                MusicSegmentLayer::new("base", ramp_b, 0.5),
                MusicSegmentLayer::new("perc", layer_extra, 1.0).with_param_curve(
                    "tension",
                    ParamCurve {
                        points: vec![(0.0, 0.0), (1.0, 1.0)],
                    },
                ),
            ],
        ));
        music.add_transition_rule(TransitionRule {
            from: Some("a".into()),
            to: Some("b".into()),
            sync: SyncPoint::Immediate,
            mode: TransitionMode::Cut,
            stinger: None,
            bridge: None,
            match_position: true,
        });

        music.play_segment("a", 0, &mut engine).unwrap();
        music
            .set_param("tension", 1.0, Some(0), &mut engine)
            .unwrap();
        // Switch at exact frame 1,600 with `match_position: true` -> B starts at cursor 1,600!
        let sync = music.request_segment("b", 1_600, &mut engine).unwrap();
        assert_eq!(sync, 1_600);

        let pcm = engine.render_frames(2_000).unwrap();
        // Frame 1600 of ramp_b is 1600/4000 = 0.4; scaled by 0.5 = 0.2, PLUS perc layer (0.25 * 1.0) = 0.45!
        let got = pcm[1_600 * 2];
        assert!(
            (got - 0.45).abs() < 1e-4,
            "match_position + vertical param layer at frame 1600 expected 0.45, got {got:.5}"
        );
    }

    // 4. Playlist (Sequential / Loop) switches segments sample-exact at segment boundaries!
    {
        let mut engine = offline_music_engine(sr, 0);
        let mut music = MusicSystem::new(sr, 14);
        music.add_segment(MusicSegment::new(
            "p1",
            120.0,
            TimeSignature::FOUR_FOUR,
            1_000,
            vec![MusicSegmentLayer::new(
                "m",
                make_const_stereo(0.1, 1_000, sr),
                1.0,
            )],
        ));
        music.add_segment(MusicSegment::new(
            "p2",
            120.0,
            TimeSignature::FOUR_FOUR,
            1_000,
            vec![MusicSegmentLayer::new(
                "m",
                make_const_stereo(0.5, 1_000, sr),
                1.0,
            )],
        ));
        music
            .start_playlist(
                MusicPlaylist::new(vec!["p1".into(), "p2".into()], PlaylistMode::Loop),
                0,
                &mut engine,
            )
            .unwrap();

        let mut pcm = Vec::new();
        for _ in 0..20 {
            let now = engine.offline_frame().unwrap();
            music.update(now, 250, &mut engine).unwrap();
            pcm.extend(engine.render_frames(173).unwrap()); // odd block size!
        }
        // [0..1000) = p1 (0.1), [1000..2000) = p2 (0.5), [2000..3000) = p1 (0.1)!
        assert!((pcm[999 * 2] - 0.1).abs() < 1e-5);
        assert!((pcm[1_000 * 2] - 0.5).abs() < 1e-5);
        assert!((pcm[1_999 * 2] - 0.5).abs() < 1e-5);
        assert!((pcm[2_000 * 2] - 0.1).abs() < 1e-5);
    }
}

#[test]
fn a_loop_from_a_44100_hz_file_fits_the_bars_of_a_48000_hz_engine() {
    const FROM: u32 = 44_100;
    const TO: u32 = 48_000;
    // Two seconds, one bar of 4/4 at 120 beats a minute, with whole waves in it.
    let wave = |rate: u32, frame: usize| {
        let turns = 330.0 * frame as f64 / f64::from(rate);
        0.5 * (turns * std::f64::consts::TAU).sin() as f32
    };
    let samples = (0..2 * FROM as usize).flat_map(|i| [wave(FROM, i), -wave(FROM, i)]);
    let limits = AudioLimits::for_memory();
    let mut file =
        SoundData::from_interleaved_f32(samples.collect(), FROM, 2, &limits).expect("valid");
    file.add_marker(7, u64::from(FROM), "half way").unwrap();
    let file = Arc::new(file);
    let clip = file.at_rate(TO, true);
    assert_eq!((clip.sample_rate(), clip.frames()), (TO, 2 * TO as usize));
    assert_eq!(clip.markers()[0].frame, u64::from(TO));
    assert!(Arc::ptr_eq(&clip, &clip.at_rate(TO, true)), "nothing to do");

    let length = clip.frames() as u64;
    let layer = MusicSegmentLayer::new("all", clip, 1.0);
    let bar = MusicSegment::new("bar", 120.0, TimeSignature::FOUR_FOUR, length, vec![layer]);
    let mut engine = offline_music_engine(TO, 0);
    let mut music = MusicSystem::new(TO, 1);
    music.add_segment(bar);
    music.play_segment("bar", 0, &mut engine).unwrap();
    // Three times round: neither a click at the seam nor any drift.
    let heard = engine.render_frames(6 * TO as usize).unwrap();
    let apart = |frame: usize| (heard[2 * frame] - wave(TO, frame)).abs();
    // The start may fade in.
    let worst = (4_800..6 * TO as usize).map(apart).fold(0.0, f32::max);
    assert!(worst < 0.002, "off by {worst}");
}

#[test]
fn the_level_meter_shows_the_loudest_sample_since_last_time() {
    let mut engine = offline_music_engine(48_000, 0);
    assert_eq!(engine.take_peak(), 0.0);
    let clip = make_const_stereo(-0.6, 9_600, 48_000);
    engine.play_memory(clip, BusId::Interface, 0.5).unwrap();
    engine.render_frames(9_600).unwrap();
    let peak = engine.take_peak();
    assert!((peak - 0.3).abs() < 0.01, "{peak}");
    assert_eq!(engine.take_peak(), 0.0);
}

#[test]
fn an_edited_piece_goes_on_with_its_new_volumes_and_says_when_its_sounds_are_others() {
    const SR: u32 = 48_000;
    let (low, high) = (
        make_const_stereo(0.2, 9_600, SR),
        make_const_stereo(0.4, 9_600, SR),
    );
    let piece = |gains: [f32; 2], clips: [&Arc<SoundData>; 2], length| {
        let layers = ["low", "high"].into_iter().zip(clips).zip(gains);
        let layers = layers.map(|((name, clip), gain)| {
            let curve = ParamCurve {
                points: vec![(0.0, 0.0), (1.0, 1.0)],
            };
            let layer = MusicSegmentLayer::new(name, clip.clone(), gain);
            layer.with_param_curve("heat", curve)
        });
        MusicSegment::new(
            "calm",
            120.0,
            TimeSignature::FOUR_FOUR,
            length,
            layers.collect(),
        )
    };
    let mut engine = offline_music_engine(SR, 0);
    let mut music = MusicSystem::new(SR, 1);
    music.add_segment(piece([1.0, 0.0], [&low, &high], 9_600));
    music.set_param("heat", 0.5, Some(0), &mut engine).unwrap();
    music.play_segment("calm", 0, &mut engine).unwrap();
    let level = |engine: &mut AudioEngine| {
        engine.render_frames(480).unwrap();
        *engine.render_frames(480).unwrap().last().unwrap()
    };
    assert!((level(&mut engine) - 0.1).abs() < 1e-3);

    let new = piece([0.5, 1.0], [&low, &high], 9_600);
    assert!(music.follow_segment(new, Some(0), &mut engine).unwrap());
    let now = level(&mut engine);
    assert!((now - 0.25).abs() < 1e-3, "{now}");
    assert_eq!(music.position(engine.frame()), Some(("calm", 1_920)));
    // The curve belongs to the new piece, too.
    music.set_param("heat", 1.0, Some(0), &mut engine).unwrap();
    let now = level(&mut engine);
    assert!((now - 0.5).abs() < 1e-3, "{now}");

    // Neither can be heard without a new start, and what plays is left alone.
    for new in [
        piece([1.0, 1.0], [&high, &high], 9_600),
        piece([1.0, 1.0], [&low, &high], 4_800),
    ] {
        assert!(!music.follow_segment(new, Some(0), &mut engine).unwrap());
    }
    let now = level(&mut engine);
    assert!((now - 0.5).abs() < 1e-3, "{now}");
}

#[test]
fn a_playlist_that_plays_once_is_over_at_the_end_of_its_last_piece() {
    const SR: u32 = 48_000;
    let mut engine = offline_music_engine(SR, 0);
    let mut music = MusicSystem::new(SR, 1);
    for (name, level) in [("one", 0.2), ("two", 0.4)] {
        let layer = MusicSegmentLayer::new("all", make_const_stereo(level, 4_800, SR), 1.0);
        let piece = MusicSegment::new(name, 120.0, TimeSignature::FOUR_FOUR, 4_800, vec![layer]);
        music.add_segment(piece);
    }
    let list = MusicPlaylist::new(vec!["one".into(), "two".into()], PlaylistMode::Sequential);
    music.start_playlist(list, 0, &mut engine).unwrap();
    let mut heard = Vec::new();
    let mut names = Vec::new();
    for _ in 0..24 {
        music.update(engine.frame(), 960, &mut engine).unwrap();
        names.push(music.current_segment_id().map(str::to_owned));
        heard.extend(engine.render_frames(480).unwrap());
    }
    let name = |at: usize| names[at].as_deref();
    assert_eq!([name(0), name(9)], [Some("one"); 2]);
    assert_eq!([name(10), name(19)], [Some("two"); 2]);
    assert_eq!([name(20), name(23)], [None; 2], "nothing plays any more");
    assert_eq!(music.position(engine.frame()), None);
    assert!((heard[2 * 9_590] - 0.4).abs() < 1e-3);
    assert_eq!(heard[2 * 9_610], 0.0);
}
