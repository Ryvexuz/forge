//! Integration tests for GAP18-07: tempo map, linear BPM ramps, compound time signatures,
//! metronome click track, tempo-mapped MIDI/session mixdown bit-parity, and swing quantization.

use daw::{
    render_click_track, render_midi_with_tempo_map, quantize_with_swing, BarBeatTick, BusSend,
    DawSession, MetronomeConfig, MidiClip, MidiNote, SessionError, Smf, SmfFormat, TempoChange,
    TempoError, TempoMap, TempoSegment, TimeSignature,
};

fn note(pitch: u8, velocity: u8, start_tick: u64, duration_ticks: u64) -> MidiNote {
    MidiNote {
        pitch,
        velocity,
        start_tick,
        duration_ticks,
    }
}

fn assert_stereo_bit_exact(actual: &[[f64; 2]], expected: &[[f64; 2]]) {
    assert_eq!(actual.len(), expected.len(), "stereo buffer length mismatch");
    for (i, (a, e)) in actual.iter().zip(expected.iter()).enumerate() {
        assert_eq!(
            a[0].to_bits(),
            e[0].to_bits(),
            "left channel bit mismatch at frame {i}: actual={} expected={}",
            a[0],
            e[0]
        );
        assert_eq!(
            a[1].to_bits(),
            e[1].to_bits(),
            "right channel bit mismatch at frame {i}: actual={} expected={}",
            a[1],
            e[1]
        );
    }
}

fn first_nonzero_frame(buf: &[[f64; 2]], start: usize, end: usize) -> Option<usize> {
    (start..end.min(buf.len())).find(|&i| buf[i][0].abs() > 0.0 || buf[i][1].abs() > 0.0)
}

fn window_energy(buf: &[[f64; 2]], start: usize, len: usize) -> f64 {
    let end = start.saturating_add(len).min(buf.len());
    buf[start..end].iter().map(|s| s[0] * s[0]).sum()
}

fn window_peak(buf: &[[f64; 2]], start: usize, len: usize) -> f64 {
    let end = start.saturating_add(len).min(buf.len());
    buf[start..end]
        .iter()
        .map(|s| s[0].abs())
        .fold(0.0_f64, f64::max)
}

fn single_freq_dft_mag(buf: &[[f64; 2]], start: usize, len: usize, freq: f64, sr: u32) -> f64 {
    let end = start.saturating_add(len).min(buf.len());
    let mut re = 0.0_f64;
    let mut im = 0.0_f64;
    for (i, frame) in buf[start..end].iter().enumerate() {
        let phase = std::f64::consts::TAU * freq * (i as f64 / f64::from(sr));
        re += frame[0] * phase.cos();
        im += frame[0] * phase.sin();
    }
    (re * re + im * im).sqrt()
}

// ---------------------------------------------------------------------------
// 1. Constant-tempo bit-parity & non-constant tempo rendering
// ---------------------------------------------------------------------------

#[test]
fn constant_tempo_render_midi_bit_parity() {
    for &(ppq, bpm, sr) in &[(480_u16, 120.0_f64, 48_000_u32), (960, 137.5, 44_100), (192, 92.3, 48_000)] {
        let mut clip = MidiClip::new(u32::from(ppq));
        clip.add_note(note(60, 100, 0, u64::from(ppq))).unwrap();
        clip.add_note(note(64, 88, u64::from(ppq) / 2, u64::from(ppq) * 2)).unwrap();
        clip.add_note(note(67, 127, u64::from(ppq) * 3, u64::from(ppq) / 3)).unwrap();
        clip.add_note(note(48, 70, u64::from(ppq) + 17, u64::from(ppq) - 5)).unwrap();

        let total_frames = (sr as usize) * 3;
        let map = TempoMap::constant(ppq, bpm).unwrap();
        let expected = clip.render_stereo(total_frames, sr, bpm);
        let actual = render_midi_with_tempo_map(&clip, &map, total_frames, sr).unwrap();
        assert_stereo_bit_exact(&actual, &expected);
    }
}

#[test]
fn constant_tempo_mixdown_stereo_bit_parity() {
    let sr = 48_000_u32;
    let total_frames = 36_000_usize;
    let ppq = 960_u16;
    let bpm = 128.0_f64;

    let mut sess = DawSession::new(sr, 8, 8, 0.95);
    let bus_fx = sess.add_bus("DelayFX", 0.65, 320, 0.4).unwrap();
    let bus_sub = sess.add_bus("Submix", 0.85, 0, 0.0).unwrap();
    sess.set_bus_output(bus_fx, bus_sub).unwrap();

    // Track 1: MIDI routed to master + post-fader send to DelayFX + gain automation
    let t1 = sess.add_track("Lead").unwrap();
    let mut m1 = MidiClip::new(u32::from(ppq));
    m1.add_note(note(60, 120, 0, 480)).unwrap();
    m1.add_note(note(67, 115, 240, 720)).unwrap();
    let tr1 = sess.tracks.get_mut(&t1).unwrap();
    tr1.pan = -0.35;
    tr1.midi_clip = Some(m1);
    tr1.gain_lane.add_point(0, 0.4).unwrap();
    tr1.gain_lane.add_point(18_000, 1.3).unwrap();
    tr1.gain_lane.add_point(35_999, 0.7).unwrap();
    sess.add_send(
        t1,
        BusSend {
            target_bus: bus_fx,
            gain: 0.5,
            pre_fader: false,
        },
    )
    .unwrap();

    // Track 2: audio + MIDI routed directly to Submix + pre-fader send to DelayFX
    let t2 = sess.add_track("Bass").unwrap();
    let mut m2 = MidiClip::new(u32::from(ppq));
    m2.add_note(note(36, 127, 0, 960)).unwrap();
    let tr2 = sess.tracks.get_mut(&t2).unwrap();
    tr2.pan = 0.4;
    tr2.output_bus = bus_sub;
    tr2.midi_clip = Some(m2);
    tr2.audio_clip = (0..12_000)
        .map(|i| {
            let v = 0.3 * (std::f64::consts::TAU * 110.0 * (i as f64 / f64::from(sr))).sin();
            [v, -v * 0.5]
        })
        .collect();
    sess.add_send(
        t2,
        BusSend {
            target_bus: bus_fx,
            gain: 0.25,
            pre_fader: true,
        },
    )
    .unwrap();

    // Track 3: muted track (should stay silent)
    let t3 = sess.add_track("Muted").unwrap();
    sess.tracks.get_mut(&t3).unwrap().mute = true;
    sess.tracks.get_mut(&t3).unwrap().audio_clip = vec![[1.0, 1.0]; 1000];

    let map = TempoMap::constant(ppq, bpm).unwrap();
    let (expected_buf, expected_stats) = sess.mixdown_stereo(total_frames, bpm).unwrap();
    let (actual_buf, actual_stats) = sess
        .mixdown_stereo_with_tempo_map(&map, total_frames, sr)
        .unwrap();

    assert_stereo_bit_exact(&actual_buf, &expected_buf);
    assert_eq!(actual_stats.frames, expected_stats.frames);
    assert_eq!(actual_stats.peak.to_bits(), expected_stats.peak.to_bits());
    assert_eq!(actual_stats.rms.to_bits(), expected_stats.rms.to_bits());
}

#[test]
fn non_constant_tempo_shifts_midi_and_mixdown_onsets() {
    let sr = 48_000_u32;
    let ppq = 480_u16;
    let total_frames = 144_000_usize;

    // Step 120 -> 240 BPM at tick 480, then linear ramp 240 -> 60 BPM over [960, 1920)
    let mut map = TempoMap::constant(ppq, 120.0).unwrap();
    map.add_tempo_change(480, 240.0).unwrap();
    map.add_tempo_ramp(960, 1920, 240.0, 60.0).unwrap();

    let mut clip = MidiClip::new(u32::from(ppq));
    // Note starts at tick 1920 (after step and ramp)
    clip.add_note(note(69, 100, 1920, 240)).unwrap();

    let expected_s0 = map.tick_to_sample(1920, sr).unwrap() as usize;
    let const_s0 = TempoMap::constant(ppq, 120.0)
        .unwrap()
        .tick_to_sample(1920, sr)
        .unwrap() as usize;
    assert_ne!(expected_s0, const_s0);

    // Note: idx=0 of MidiClip synthesis has attack env = 0.0, so first nonzero frame is s0 + 1.
    let rendered = render_midi_with_tempo_map(&clip, &map, total_frames, sr).unwrap();
    assert_eq!(first_nonzero_frame(&rendered, 0, total_frames), Some(expected_s0 + 1));

    let mut sess = DawSession::new(sr, 4, 4, 1.0);
    let tr = sess.add_track("Lead").unwrap();
    sess.tracks.get_mut(&tr).unwrap().midi_clip = Some(clip);

    let (mix, stats) = sess
        .mixdown_stereo_with_tempo_map(&map, total_frames, sr)
        .unwrap();
    assert_eq!(first_nonzero_frame(&mix, 0, total_frames), Some(expected_s0 + 1));
    assert!(stats.peak > 0.0);
}

// ---------------------------------------------------------------------------
// 2. Multi-tempo SMF import
// ---------------------------------------------------------------------------

#[test]
fn from_smf_defaults_and_multi_tempo_round_trip() {
    // Empty tempo list defaults to 120 BPM throughout
    let empty_smf = Smf {
        format: SmfFormat::Single,
        ticks_per_quarter: 480,
        tempo: vec![],
        tracks: vec![],
    };
    let default_map = TempoMap::from_smf(&empty_smf).unwrap();
    assert_eq!(default_map.ppq(), 480);
    assert_eq!(default_map.bpm_at_tick(0), 120.0);
    assert_eq!(default_map.bpm_at_tick(960), 120.0);
    assert!((default_map.tick_to_seconds(960) - 1.0).abs() < 1e-12);

    // Multi-tempo SMF serialized & parsed back via Smf::write / Smf::read
    let smf = Smf {
        format: SmfFormat::MultiTrack,
        ticks_per_quarter: 480,
        tempo: vec![
            TempoChange {
                tick: 0,
                micros_per_quarter: 500_000, // 120 BPM
            },
            TempoChange {
                tick: 960,
                micros_per_quarter: 400_000, // 150 BPM
            },
            TempoChange {
                tick: 1920,
                micros_per_quarter: 750_000, // 80 BPM
            },
        ],
        tracks: vec![],
    };
    let bytes = smf.write().unwrap();
    let decoded = Smf::read(&bytes).unwrap();
    let map = TempoMap::from_smf(&decoded).unwrap();

    assert_eq!(map.ppq(), 480);
    assert!((map.bpm_at_tick(0) - 120.0).abs() < 1e-12);
    assert!((map.bpm_at_tick(959) - 120.0).abs() < 1e-12);
    assert!((map.bpm_at_tick(960) - 150.0).abs() < 1e-12);
    assert!((map.bpm_at_tick(1919) - 150.0).abs() < 1e-12);
    assert!((map.bpm_at_tick(1920) - 80.0).abs() < 1e-12);
    assert!((map.bpm_at_tick(4000) - 80.0).abs() < 1e-12);

    for tick in [0_u64, 240, 480, 960, 1200, 1920, 2400, 3840] {
        let s_map = map.tick_to_seconds(tick);
        let s_smf = decoded.tick_to_seconds(tick);
        assert!(
            (s_map - s_smf).abs() < 1e-12,
            "tick {tick}: map={s_map} smf={s_smf}"
        );
        assert_eq!(map.seconds_to_tick(s_map).unwrap(), tick);
        assert_eq!(
            map.tick_to_sample(tick, 48_000).unwrap(),
            decoded.tick_to_sample(tick, 48_000)
        );
    }

    // Duplicate tick keeps last tempo (matching Smf::tempo_at)
    let dup_smf = Smf {
        format: SmfFormat::Single,
        ticks_per_quarter: 480,
        tempo: vec![
            TempoChange {
                tick: 480,
                micros_per_quarter: 500_000, // 120 BPM
            },
            TempoChange {
                tick: 480,
                micros_per_quarter: 250_000, // 240 BPM wins
            },
        ],
        tracks: vec![],
    };
    let dup_map = TempoMap::from_smf(&dup_smf).unwrap();
    assert!((dup_map.bpm_at_tick(480) - 240.0).abs() < 1e-12);
    assert!((dup_map.tick_to_seconds(960) - 0.75).abs() < 1e-12);
}

// ---------------------------------------------------------------------------
// 3. Analytic LinearRamp, near-constant limit, and round-trips
// ---------------------------------------------------------------------------

#[test]
fn linear_ramp_exact_integral_and_bpm_interpolation() {
    let ppq = 960_u16;
    let b0 = 60.0_f64;
    let b1 = 180.0_f64;
    let ramp_start = 0_u64;
    let ramp_end = u64::from(ppq) * 4; // 4 beats

    let mut map = TempoMap::constant(ppq, b0).unwrap();
    map.add_tempo_ramp(ramp_start, ramp_end, b0, b1).unwrap();

    // Verify full and partial analytic integral dt = (d_beats * 60 / (b_at - b0)) * ln(b_at / b0)
    for frac in [0.0_f64, 0.25, 0.5, 0.75, 1.0] {
        let tick = ((ramp_end - ramp_start) as f64 * frac).round() as u64;
        let d_beats = tick as f64 / f64::from(ppq);
        let b_at = b0 + (b1 - b0) * frac;
        assert!(
            (map.bpm_at_tick(tick) - b_at).abs() < 1e-12,
            "bpm mismatch at frac {frac}"
        );
        let expected_dt = if tick == 0 {
            0.0
        } else {
            (d_beats * 60.0 / (b_at - b0)) * (b_at / b0).ln()
        };
        let actual_dt = map.tick_to_seconds(tick);
        assert!(
            (actual_dt - expected_dt).abs() < 1e-12,
            "frac {frac}: actual={actual_dt} expected={expected_dt}"
        );
    }

    // Post-ramp continuity: constant Step at b1
    let end_sec = map.tick_to_seconds(ramp_end);
    assert_eq!(map.bpm_at_tick(ramp_end), b1);
    assert_eq!(map.bpm_at_tick(ramp_end + u64::from(ppq) * 2), b1);
    assert!(matches!(
        map.segments().last().unwrap().segment,
        TempoSegment::Step { bpm } if (bpm - b1).abs() < 1e-12
    ));
    let two_more_beats_sec = 2.0 * 60.0 / b1;
    assert!((map.tick_to_seconds(ramp_end + u64::from(ppq) * 2) - (end_sec + two_more_beats_sec)).abs() < 1e-12);
}

#[test]
fn linear_ramp_near_constant_limit_is_smooth_and_finite() {
    let ppq = 480_u16;
    let b0 = 120.0_f64;
    let len = u64::from(ppq) * 8; // 8 beats
    let expected_const_sec = 8.0 * 60.0 / b0;

    for b1 in [b0, b0 + 5e-13, b0 - 5e-13, b0 + 1e-15] {
        let mut map = TempoMap::constant(ppq, b0).unwrap();
        map.add_tempo_ramp(0, len, b0, b1).unwrap();
        for t in (0..=len).step_by(240) {
            let s = map.tick_to_seconds(t);
            assert!(s.is_finite() && s >= 0.0, "non-finite/negative s for b1={b1}");
            let expected = (t as f64 / f64::from(ppq)) * 60.0 / b0;
            assert!((s - expected).abs() < 1e-11, "b1={b1} t={t}: s={s} expected={expected}");
            let rt = map.seconds_to_tick(s).unwrap();
            assert!(rt.abs_diff(t) <= 1, "b1={b1} t={t}: round-trip={rt}");
        }
        assert!((map.tick_to_seconds(len) - expected_const_sec).abs() < 1e-11);
    }
}

#[test]
fn step_ramp_step_round_trips_seconds_and_samples() {
    let ppq = 480_u16;
    let mut map = TempoMap::constant(ppq, 100.0).unwrap();
    map.add_tempo_ramp(960, 2880, 100.0, 160.0).unwrap();
    map.add_tempo_change(3840, 85.0).unwrap();
    map.add_tempo_ramp(3840, 5760, 85.0, 140.0).unwrap(); // replace tick 3840 step with ramp

    assert!((map.bpm_at_tick(0) - 100.0).abs() < 1e-12);
    assert!((map.bpm_at_tick(1920) - 130.0).abs() < 1e-12);
    assert!((map.bpm_at_tick(3000) - 160.0).abs() < 1e-12);
    assert!((map.bpm_at_tick(3840) - 85.0).abs() < 1e-12);
    assert!((map.bpm_at_tick(4800) - 112.5).abs() < 1e-12);
    assert!((map.bpm_at_tick(6000) - 140.0).abs() < 1e-12);

    // Dense seconds round-trip across every segment and boundary
    for t in (0_u64..=7200).step_by(37) {
        let s = map.tick_to_seconds(t);
        let rt = map.seconds_to_tick(s).unwrap();
        assert!(rt.abs_diff(t) <= 1, "seconds round-trip t={t} s={s} rt={rt}");
    }
    for &t in &[0_u64, 959, 960, 961, 2879, 2880, 2881, 3839, 3840, 3841, 5759, 5760, 5761] {
        let s = map.tick_to_seconds(t);
        assert!(map.seconds_to_tick(s).unwrap().abs_diff(t) <= 1);
    }

    // Sample round-trip at multiple sample rates
    for sr in [44_100_u32, 48_000, 96_000] {
        for t in (0_u64..=7200).step_by(120) {
            let sample = map.tick_to_sample(t, sr).unwrap();
            let rt = map.sample_to_tick(sample, sr).unwrap();
            assert!(
                rt.abs_diff(t) <= 1,
                "sample round-trip sr={sr} t={t} sample={sample} rt={rt}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 4. Compound time signatures (4/4 -> 7/8 -> 3/4)
// ---------------------------------------------------------------------------

#[test]
fn compound_time_signatures_bar_beat_tick_round_trips() {
    let ppq = 480_u16;
    let mut map = TempoMap::constant(ppq, 120.0).unwrap();
    // Bar 1-2: 4/4 (1920 ticks/bar, 480 ticks/beat) -> ends at tick 3840
    // Bar 3-4: 7/8 (1680 ticks/bar, 240 ticks/beat) -> ends at tick 3840 + 3360 = 7200
    // Bar 5+:  3/4 (1440 ticks/bar, 480 ticks/beat)
    map.add_time_signature(3840, TimeSignature::new(7, 8).unwrap())
        .unwrap();
    map.add_time_signature(7200, TimeSignature::new(3, 4).unwrap())
        .unwrap();

    // Check explicit musical landmarks
    let cases = [
        (0_u64, BarBeatTick { bar: 1, beat: 1, tick: 0 }),
        (479, BarBeatTick { bar: 1, beat: 1, tick: 479 }),
        (480, BarBeatTick { bar: 1, beat: 2, tick: 0 }),
        (1920, BarBeatTick { bar: 2, beat: 1, tick: 0 }),
        (3839, BarBeatTick { bar: 2, beat: 4, tick: 479 }),
        (3840, BarBeatTick { bar: 3, beat: 1, tick: 0 }),
        (4080, BarBeatTick { bar: 3, beat: 2, tick: 0 }),
        (3840 + 6 * 240 + 123, BarBeatTick { bar: 3, beat: 7, tick: 123 }),
        (5520, BarBeatTick { bar: 4, beat: 1, tick: 0 }),
        (7199, BarBeatTick { bar: 4, beat: 7, tick: 239 }),
        (7200, BarBeatTick { bar: 5, beat: 1, tick: 0 }),
        (7680, BarBeatTick { bar: 5, beat: 2, tick: 0 }),
        (8640, BarBeatTick { bar: 6, beat: 1, tick: 0 }),
        (8640 + 2 * 480 + 333, BarBeatTick { bar: 6, beat: 3, tick: 333 }),
    ];

    for (tick, expected) in cases {
        let got = map.tick_to_bar_beat(tick);
        assert_eq!(got, expected, "tick {tick}");
        assert_eq!(map.bar_beat_to_tick(got).unwrap(), tick, "bbt {got:?}");
    }

    // Exhaustive round-trip across every tick from 0 to bar 7
    for tick in 0_u64..10_080 {
        let bbt = map.tick_to_bar_beat(tick);
        assert!(bbt.bar >= 1 && bbt.beat >= 1);
        assert_eq!(map.bar_beat_to_tick(bbt).unwrap(), tick, "tick {tick} -> {bbt:?}");
    }
}

#[test]
fn mid_bar_time_signature_change_advances_bar() {
    let ppq = 480_u16;
    let mut map = TempoMap::constant(ppq, 120.0).unwrap();
    // Change to 3/4 halfway through bar 1 (after 2 beats = 960 ticks)
    map.add_time_signature(960, TimeSignature::new(3, 4).unwrap())
        .unwrap();

    assert_eq!(
        map.tick_to_bar_beat(959),
        BarBeatTick { bar: 1, beat: 2, tick: 479 }
    );
    assert_eq!(
        map.tick_to_bar_beat(960),
        BarBeatTick { bar: 2, beat: 1, tick: 0 }
    );
    assert_eq!(
        map.bar_beat_to_tick(BarBeatTick { bar: 2, beat: 1, tick: 0 }).unwrap(),
        960
    );
    // Bar 1 beat 3 would fall at tick 960 >= next change tick 960 -> error
    assert!(matches!(
        map.bar_beat_to_tick(BarBeatTick { bar: 1, beat: 3, tick: 0 }),
        Err(TempoError::InvalidBarBeatTick(_))
    ));

    // Replacing tick 0 time signature updates default 4/4
    let mut m0 = TempoMap::constant(ppq, 120.0).unwrap();
    m0.add_time_signature(0, TimeSignature::new(6, 8).unwrap())
        .unwrap();
    assert_eq!(m0.time_signatures().len(), 1);
    assert_eq!(m0.time_signatures()[0].sig, TimeSignature::new(6, 8).unwrap());
    assert_eq!(
        m0.tick_to_bar_beat(1440),
        BarBeatTick { bar: 2, beat: 1, tick: 0 }
    );
}

#[test]
fn non_divisible_ppq_round_trips_denominator_32() {
    let ppq = 100_u16;
    let mut map = TempoMap::constant(ppq, 120.0).unwrap();
    map.add_time_signature(0, TimeSignature::new(5, 32).unwrap())
        .unwrap();
    for tick in 0_u64..600 {
        let bbt = map.tick_to_bar_beat(tick);
        assert_eq!(map.bar_beat_to_tick(bbt).unwrap(), tick, "tick {tick} -> {bbt:?}");
    }
}

// ---------------------------------------------------------------------------
// 5. Metronome click track
// ---------------------------------------------------------------------------

#[test]
fn click_track_placement_frequency_decay_and_silence_across_meters_and_ramps() {
    let sr = 48_000_u32;
    let ppq = 480_u16;
    let cfg = MetronomeConfig {
        accent_hz: 1500.0,
        beat_hz: 750.0,
        click_ms: 20.0,
        gain: 0.8,
    };
    let click_frames = ((cfg.click_ms / 1000.0) * f64::from(sr)).round() as usize; // 960

    let mut map = TempoMap::constant(ppq, 120.0).unwrap();
    // Bar 1: 4/4 (ticks 0, 480, 960, 1440)
    // Bar 2: 7/8 starting at 1920 (ticks 1920 + k*240 for k=0..7)
    // Tempo ramp across [960, 2880) from 120 -> 180 BPM
    map.add_time_signature(1920, TimeSignature::new(7, 8).unwrap())
        .unwrap();
    map.add_tempo_ramp(960, 2880, 120.0, 180.0).unwrap();

    let total_frames = map.tick_to_sample(3840, sr).unwrap() as usize;
    let buf = render_click_track(&map, total_frames, sr, cfg).unwrap();
    assert_eq!(buf.len(), total_frames);

    let expected_clicks: Vec<(u64, bool)> = vec![
        // Bar 1 (4/4)
        (0, true),
        (480, false),
        (960, false),
        (1440, false),
        // Bar 2 (7/8)
        (1920, true),
        (2160, false),
        (2400, false),
        (2640, false),
        (2880, false),
        (3120, false),
        (3360, false),
        // Bar 3 (7/8)
        (3600, true),
    ];

    let mut prev_end = 0_usize;
    let mut accent_energy = 0.0_f64;
    let mut beat_energy = 0.0_f64;
    for (idx, &(tick, is_accent)) in expected_clicks.iter().enumerate() {
        let onset = map.tick_to_sample(tick, sr).unwrap() as usize;
        // Exact silence between consecutive clicks
        if onset > prev_end {
            assert!(
                buf[prev_end..onset].iter().all(|s| s[0] == 0.0 && s[1] == 0.0),
                "expected exact silence in [{prev_end}, {onset}) before click {idx} (tick {tick})"
            );
        }
        // Sample 0 of click is sin(0) == 0.0; sample 1 is non-zero
        assert_eq!(buf[onset][0], 0.0);
        assert!(buf[onset + 1][0].abs() > 0.0);

        // Energy and dominant frequency check
        let e = window_energy(&buf, onset, click_frames);
        let mag_accent = single_freq_dft_mag(&buf, onset, click_frames, cfg.accent_hz, sr);
        let mag_beat = single_freq_dft_mag(&buf, onset, click_frames, cfg.beat_hz, sr);
        if is_accent {
            accent_energy = e;
            assert!(mag_accent > mag_beat * 4.0, "accent click at tick {tick} wrong freq");
        } else {
            beat_energy = e;
            assert!(mag_beat > mag_accent * 4.0, "beat click at tick {tick} wrong freq");
        }

        // Decay: first quarter peak must greatly exceed last quarter peak
        let head_peak = window_peak(&buf, onset, click_frames / 4);
        let tail_peak = window_peak(&buf, onset + (click_frames * 3) / 4, click_frames / 4);
        assert!(
            head_peak > tail_peak * 10.0,
            "click at tick {tick} did not decay: head={head_peak} tail={tail_peak}"
        );

        prev_end = onset + click_frames;
    }
    assert!(
        accent_energy > beat_energy * 1.5,
        "accent energy ({accent_energy}) should exceed beat energy ({beat_energy})"
    );
}

#[test]
fn click_track_bounds_and_zero_gain() {
    let sr = 48_000_u32;
    let map = TempoMap::constant(480, 120.0).unwrap();
    let cfg = MetronomeConfig::default();

    // total_frames == 0 returns empty buffer
    assert!(render_click_track(&map, 0, sr, cfg).unwrap().is_empty());

    // Clip cleanly when total_frames cuts mid-click
    let short = render_click_track(&map, 100, sr, cfg).unwrap();
    assert_eq!(short.len(), 100);
    assert!(short[1][0].abs() > 0.0);

    // gain == 0.0 produces exact silence
    let silent_cfg = MetronomeConfig { gain: 0.0, ..cfg };
    let silent = render_click_track(&map, 24_000, sr, silent_cfg).unwrap();
    assert!(silent.iter().all(|s| s[0] == 0.0 && s[1] == 0.0));
}

// ---------------------------------------------------------------------------
// 6. Swing quantization
// ---------------------------------------------------------------------------

#[test]
fn quantize_with_swing_behavior_and_invariants() {
    let grid = 240_u64;
    let base_notes = vec![
        note(60, 100, 10, 180),   // nearest idx 0 (even) -> 0
        note(62, 90, 230, 120),   // nearest idx 1 (odd)  -> 240 + swing_offset
        note(64, 80, 495, 300),   // nearest idx 2 (even) -> 480
        note(67, 110, 735, 90),   // nearest idx 3 (odd)  -> 720 + swing_offset
    ];

    // strength == 0.0 is an exact no-op
    let mut noop = MidiClip {
        ticks_per_beat: 480,
        notes: base_notes.clone(),
    };
    quantize_with_swing(&mut noop, grid, 0.7, 0.0).unwrap();
    assert_eq!(noop.notes, base_notes);

    // swing == 0.5 matches straight MidiClip::quantize
    let mut swung_straight = MidiClip {
        ticks_per_beat: 480,
        notes: base_notes.clone(),
    };
    let mut straight_ref = swung_straight.clone();
    quantize_with_swing(&mut swung_straight, grid, 0.5, 1.0).unwrap();
    straight_ref.quantize(grid).unwrap();
    assert_eq!(swung_straight, straight_ref);

    // Full strength, swing = 2/3 (triplet swing: offset = 80 ticks)
    let mut triplet = MidiClip {
        ticks_per_beat: 480,
        notes: base_notes.clone(),
    };
    let swing = 2.0 / 3.0;
    quantize_with_swing(&mut triplet, grid, swing, 1.0).unwrap();
    assert_eq!(triplet.notes[0].start_tick, 0);
    assert_eq!(triplet.notes[1].start_tick, 320); // 240 + 80
    assert_eq!(triplet.notes[2].start_tick, 480);
    assert_eq!(triplet.notes[3].start_tick, 800); // 720 + 80
    for (n, orig) in triplet.notes.iter().zip(base_notes.iter()) {
        assert_eq!(n.duration_ticks, orig.duration_ticks);
        assert_eq!(n.pitch, orig.pitch);
        assert_eq!(n.velocity, orig.velocity);
    }

    // Partial strength (0.5) blends linearly toward swung grid
    let mut half = MidiClip {
        ticks_per_beat: 480,
        notes: base_notes.clone(),
    };
    quantize_with_swing(&mut half, grid, swing, 0.5).unwrap();
    assert_eq!(half.notes[0].start_tick, 5);   // (10 + 0) / 2
    assert_eq!(half.notes[1].start_tick, 275); // (230 + 320) / 2
    assert_eq!(half.notes[2].start_tick, 488); // round((495 + 480) / 2) = 488
    assert_eq!(half.notes[3].start_tick, 768); // round((735 + 800) / 2) = 768

    // Max swing (0.75): odd subdivisions shift by 0.5 * grid_ticks = 120
    let mut dotted = MidiClip {
        ticks_per_beat: 480,
        notes: vec![note(60, 100, 240, 100)],
    };
    quantize_with_swing(&mut dotted, grid, 0.75, 1.0).unwrap();
    assert_eq!(dotted.notes[0].start_tick, 360);
    assert_eq!(dotted.notes[0].duration_ticks, 100);
}

// ---------------------------------------------------------------------------
// 7. Fail-closed error cases
// ---------------------------------------------------------------------------

#[test]
fn fail_closed_ppq_bpm_and_smf_errors() {
    assert_eq!(TempoMap::constant(0, 120.0), Err(TempoError::InvalidPpq(0)));

    for bad_bpm in [0.0, -1.0, -120.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            TempoMap::constant(480, bad_bpm),
            Err(TempoError::InvalidBpm(_))
        ));
        let mut map = TempoMap::constant(480, 120.0).unwrap();
        assert!(matches!(
            map.add_tempo_change(480, bad_bpm),
            Err(TempoError::InvalidBpm(_))
        ));
        assert!(matches!(
            map.add_tempo_ramp(480, 960, bad_bpm, 120.0),
            Err(TempoError::InvalidBpm(_))
        ));
        assert!(matches!(
            map.add_tempo_ramp(480, 960, 120.0, bad_bpm),
            Err(TempoError::InvalidBpm(_))
        ));
    }

    // from_smf rejections
    let zero_ppq = Smf {
        format: SmfFormat::Single,
        ticks_per_quarter: 0,
        tempo: vec![],
        tracks: vec![],
    };
    assert_eq!(TempoMap::from_smf(&zero_ppq), Err(TempoError::InvalidPpq(0)));

    let zero_us = Smf {
        format: SmfFormat::Single,
        ticks_per_quarter: 480,
        tempo: vec![TempoChange {
            tick: 0,
            micros_per_quarter: 0,
        }],
        tracks: vec![],
    };
    assert!(matches!(
        TempoMap::from_smf(&zero_us),
        Err(TempoError::InvalidBpm(_))
    ));

    let unsorted = Smf {
        format: SmfFormat::Single,
        ticks_per_quarter: 480,
        tempo: vec![
            TempoChange {
                tick: 960,
                micros_per_quarter: 500_000,
            },
            TempoChange {
                tick: 480,
                micros_per_quarter: 400_000,
            },
        ],
        tracks: vec![],
    };
    assert_eq!(
        TempoMap::from_smf(&unsorted),
        Err(TempoError::NonMonotonicTick {
            previous: 960,
            tick: 480
        })
    );

    // Clip PPQ mismatch and zero clip PPQ
    let map = TempoMap::constant(480, 120.0).unwrap();
    let bad_zero_clip = MidiClip::new(0);
    assert_eq!(
        render_midi_with_tempo_map(&bad_zero_clip, &map, 100, 48_000),
        Err(TempoError::InvalidPpq(0))
    );
    let mismatched_clip = MidiClip::new(960);
    assert_eq!(
        render_midi_with_tempo_map(&mismatched_clip, &map, 100, 48_000),
        Err(TempoError::TickResolutionMismatch {
            clip_ppq: 960,
            map_ppq: 480
        })
    );
}

#[test]
fn fail_closed_time_signature_and_monotonicity_errors() {
    for bad_den in [0_u8, 3, 5, 6, 7, 12, 64, 128] {
        assert_eq!(
            TimeSignature::new(4, bad_den),
            Err(TempoError::InvalidTimeSignature {
                numerator: 4,
                denominator: bad_den
            })
        );
    }
    assert_eq!(
        TimeSignature::new(0, 4),
        Err(TempoError::InvalidTimeSignature {
            numerator: 0,
            denominator: 4
        })
    );
    for valid_den in [1_u8, 2, 4, 8, 16, 32] {
        assert!(TimeSignature::new(3, valid_den).is_ok());
    }

    let mut map = TempoMap::constant(480, 120.0).unwrap();
    map.add_tempo_change(960, 140.0).unwrap();
    assert_eq!(
        map.add_tempo_change(480, 100.0),
        Err(TempoError::NonMonotonicTick {
            previous: 960,
            tick: 480
        })
    );
    assert_eq!(
        map.add_tempo_ramp(480, 1200, 120.0, 150.0),
        Err(TempoError::NonMonotonicTick {
            previous: 960,
            tick: 480
        })
    );
    assert_eq!(
        map.add_tempo_ramp(1200, 1200, 120.0, 150.0),
        Err(TempoError::InvalidRampRange {
            start_tick: 1200,
            end_tick: 1200
        })
    );
    assert_eq!(
        map.add_tempo_ramp(1400, 1200, 120.0, 150.0),
        Err(TempoError::InvalidRampRange {
            start_tick: 1400,
            end_tick: 1200
        })
    );

    map.add_time_signature(1920, TimeSignature::new(3, 4).unwrap())
        .unwrap();
    assert_eq!(
        map.add_time_signature(960, TimeSignature::new(4, 4).unwrap()),
        Err(TempoError::NonMonotonicTick {
            previous: 1920,
            tick: 960
        })
    );
    assert!(matches!(
        map.add_time_signature(2400, TimeSignature { numerator: 0, denominator: 4 }),
        Err(TempoError::InvalidTimeSignature { .. })
    ));
}

#[test]
fn fail_closed_time_sample_bbt_quantize_metronome_and_session_errors() {
    let map = TempoMap::constant(480, 120.0).unwrap();
    let clip = MidiClip::new(480);

    // Invalid sample rate
    assert_eq!(map.tick_to_sample(0, 0), Err(TempoError::InvalidSampleRate));
    assert_eq!(map.sample_to_tick(0, 0), Err(TempoError::InvalidSampleRate));
    assert_eq!(
        render_midi_with_tempo_map(&clip, &map, 100, 0),
        Err(TempoError::InvalidSampleRate)
    );
    assert_eq!(
        render_click_track(&map, 100, 0, MetronomeConfig::default()),
        Err(TempoError::InvalidSampleRate)
    );

    // Invalid seconds
    for bad_s in [-0.001, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            map.seconds_to_tick(bad_s),
            Err(TempoError::InvalidTime(_))
        ));
    }

    // Invalid BarBeatTick
    for bad_bbt in [
        BarBeatTick { bar: 0, beat: 1, tick: 0 },
        BarBeatTick { bar: 1, beat: 0, tick: 0 },
        BarBeatTick { bar: 1, beat: 5, tick: 0 },
        BarBeatTick { bar: 1, beat: 1, tick: 480 },
    ] {
        assert!(matches!(
            map.bar_beat_to_tick(bad_bbt),
            Err(TempoError::InvalidBarBeatTick(_))
        ));
    }

    // Invalid quantize params leave clip unmutated
    let mut qclip = MidiClip {
        ticks_per_beat: 480,
        notes: vec![note(60, 100, 123, 200)],
    };
    let orig = qclip.clone();
    assert!(matches!(
        quantize_with_swing(&mut qclip, 0, 0.5, 1.0),
        Err(TempoError::InvalidQuantize(_))
    ));
    for bad_swing in [0.499, 0.751, 0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            quantize_with_swing(&mut qclip, 240, bad_swing, 1.0),
            Err(TempoError::InvalidQuantize(_))
        ));
    }
    for bad_strength in [-0.001, 1.001, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            quantize_with_swing(&mut qclip, 240, 0.6, bad_strength),
            Err(TempoError::InvalidQuantize(_))
        ));
    }
    assert_eq!(qclip, orig);

    // Invalid MetronomeConfig
    let def = MetronomeConfig::default();
    for bad in [0.0, -10.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            render_click_track(&map, 100, 48_000, MetronomeConfig { accent_hz: bad, ..def }),
            Err(TempoError::InvalidMetronomeConfig(_))
        ));
        assert!(matches!(
            render_click_track(&map, 100, 48_000, MetronomeConfig { beat_hz: bad, ..def }),
            Err(TempoError::InvalidMetronomeConfig(_))
        ));
        assert!(matches!(
            render_click_track(&map, 100, 48_000, MetronomeConfig { click_ms: bad, ..def }),
            Err(TempoError::InvalidMetronomeConfig(_))
        ));
    }
    for bad_gain in [-0.01, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            render_click_track(&map, 100, 48_000, MetronomeConfig { gain: bad_gain, ..def }),
            Err(TempoError::InvalidMetronomeConfig(_))
        ));
    }

    // Session mixdown_stereo_with_tempo_map error propagation
    let mut sess = DawSession::new(48_000, 4, 4, 1.0);
    assert_eq!(
        sess.mixdown_stereo_with_tempo_map(&map, 0, 48_000),
        Err(SessionError::InvalidRange)
    );
    assert_eq!(
        sess.mixdown_stereo_with_tempo_map(&map, 100, 0),
        Err(SessionError::InvalidRange)
    );
    let tr = sess.add_track("BadPpq").unwrap();
    sess.tracks.get_mut(&tr).unwrap().midi_clip = Some(MidiClip::new(960));
    assert_eq!(
        sess.mixdown_stereo_with_tempo_map(&map, 100, 48_000),
        Err(SessionError::InvalidRange)
    );

    // Ensure TempoError implements Display + std::error::Error cleanly
    let err: Box<dyn std::error::Error> = Box::new(TempoError::InvalidPpq(0));
    assert!(!err.to_string().is_empty());
}
