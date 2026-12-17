//! GAP3-08: Standard MIDI File (`.mid`) I/O and aux-bus send routing with
//! per-bus stem export on `daw::Project` v2, plus backward compatibility
//! with the committed v1 and v2 `.daw` fixtures.

use daw::project::{Bus, Format, Note, Point, Project, Strip, TrackSend};
use daw::smf::{MAX_SMF_BYTES, MAX_SMF_EVENTS};
use daw::{MidiClip, MidiNote, Smf, SmfError, SmfFormat, SmfTrack, TempoChange, decode_pcm16_wav};
use std::fs;
use std::path::Path;
use timeline::time::Time;

const RATE: i64 = 48_000;

fn t(frames: i64) -> Time {
    Time::from_samples(frames, RATE).unwrap()
}

fn note(pitch: u8, velocity: u8, start_tick: u64, duration_ticks: u64) -> MidiNote {
    MidiNote {
        pitch,
        velocity,
        start_tick,
        duration_ticks,
    }
}

fn clip(tpq: u32, notes: Vec<MidiNote>) -> MidiClip {
    MidiClip {
        ticks_per_beat: tpq,
        notes,
    }
}

fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend((body.len() as u32).to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn header(format: u16, ntrks: u16, division: u16) -> Vec<u8> {
    let mut body = format.to_be_bytes().to_vec();
    body.extend(ntrks.to_be_bytes());
    body.extend(division.to_be_bytes());
    chunk(b"MThd", &body)
}

/// Splits a Type 1 file into its `MTrk` bodies.
fn track_bodies(bytes: &[u8]) -> Vec<&[u8]> {
    let mut out = vec![];
    let mut at = 14;
    while at < bytes.len() {
        let len = u32::from_be_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        assert_eq!(&bytes[at..at + 4], b"MTrk");
        out.push(&bytes[at + 8..at + 8 + len]);
        at += 8 + len;
    }
    out
}

/// A three-track song: tempo changes, a chord, overlapping notes of
/// different pitches, a FIFO same-pitch overlap and back-to-back repeats.
fn song() -> Smf {
    let tpq = 480;
    Smf {
        format: SmfFormat::MultiTrack,
        ticks_per_quarter: tpq as u16,
        tempo: vec![
            TempoChange {
                tick: 0,
                micros_per_quarter: 500_000,
            },
            TempoChange {
                tick: 1920,
                micros_per_quarter: 400_000,
            },
            TempoChange {
                tick: 3840,
                micros_per_quarter: 750_000,
            },
        ],
        tracks: vec![
            SmfTrack {
                name: Some("Piano".into()),
                channel: 0,
                clip: clip(
                    tpq,
                    vec![
                        // C major chord.
                        note(60, 100, 0, 480),
                        note(64, 90, 0, 480),
                        note(67, 80, 0, 480),
                        // Overlapping different pitches.
                        note(72, 110, 480, 960),
                        note(74, 70, 720, 240),
                        // Same pitch, the later note ends later (FIFO).
                        note(60, 64, 960, 480),
                        note(60, 65, 1200, 480),
                        // Back-to-back repeats: the off and the next on share a tick.
                        note(62, 50, 1920, 240),
                        note(62, 51, 2160, 240),
                        note(62, 52, 2400, 240),
                        // Spans both later tempo changes.
                        note(48, 127, 3000, 2000),
                    ],
                ),
            },
            SmfTrack {
                name: Some("Bass".into()),
                channel: 1,
                clip: clip(
                    tpq,
                    (0..16)
                        .map(|i| note(36 + (i % 5) as u8, 96, i * 240, 200))
                        .collect(),
                ),
            },
            SmfTrack {
                name: None,
                channel: 9,
                clip: clip(tpq, vec![note(36, 127, 0, 1), note(42, 1, 1, 0x0FFF_FFFE)]),
            },
        ],
    }
}

#[test]
fn type1_round_trips_tempo_chords_overlaps_and_running_status_losslessly() {
    let smf = song();
    let bytes = smf.write().unwrap();
    assert_eq!(&bytes[..14], &header(1, 4, 480)[..]);
    let (back, report) = Smf::read_with_report(&bytes).unwrap();
    assert_eq!(back, smf, "SMF -> .mid -> SMF must be lossless");
    assert_eq!(report, Default::default(), "nothing skipped");
    assert_eq!(
        back.write().unwrap(),
        bytes,
        "re-encoding is byte-identical"
    );

    // The conductor track holds exactly the three tempo events.
    let bodies = track_bodies(&bytes);
    assert_eq!(bodies.len(), 4);
    assert_eq!(
        bodies[0]
            .windows(3)
            .filter(|w| w == &[0xFF, 0x51, 0x03])
            .count(),
        3
    );
    // The bass track uses running status: one status byte for 32 note events.
    assert_eq!(bodies[2].iter().filter(|&&b| b == 0x91).count(), 1);

    // The tempo map converts ticks to time exactly.
    assert_eq!(back.tempo_at(0), 500_000);
    assert_eq!(back.tempo_at(1920), 400_000);
    assert_eq!(back.tempo_at(10_000), 750_000);
    // 1920 ticks at 0.5 s/quarter = 2 s; 1920 at 0.4 s = 1.6 s; 160 at 0.75 s = 0.25 s.
    assert_eq!(back.tick_to_sample(1920, 48_000), 96_000);
    assert_eq!(back.tick_to_sample(3840, 48_000), 172_800);
    assert_eq!(back.tick_to_sample(4000, 48_000), 184_800);
    assert!((back.tick_to_seconds(4000) - 3.85).abs() < 1e-12);
}

#[test]
fn nested_same_pitch_notes_pair_first_in_first_out() {
    // The inner note ends first; SMF cannot say which off belongs to which
    // on, so pairing is FIFO and the on/off times survive.
    let smf = Smf {
        format: SmfFormat::MultiTrack,
        ticks_per_quarter: 96,
        tempo: vec![],
        tracks: vec![SmfTrack {
            name: None,
            channel: 3,
            clip: clip(96, vec![note(60, 100, 0, 300), note(60, 90, 100, 100)]),
        }],
    };
    let back = Smf::read(&smf.write().unwrap()).unwrap();
    assert_eq!(
        back.tracks[0].clip.notes,
        [note(60, 100, 0, 200), note(60, 90, 100, 200)]
    );
}

#[test]
fn type0_merges_channels_and_splits_them_back() {
    let mut smf = song();
    smf.format = SmfFormat::Single;
    for t in &mut smf.tracks {
        t.name = Some("Band".into());
    }
    let bytes = smf.write().unwrap();
    assert_eq!(&bytes[..14], &header(0, 1, 480)[..]);
    assert_eq!(track_bodies(&bytes).len(), 1);
    let back = Smf::read(&bytes).unwrap();
    assert_eq!(back, smf);
    assert_eq!(back.write().unwrap(), bytes);
}

#[test]
fn hand_assembled_file_with_running_status_and_foreign_events() {
    let conductor = [
        0x00, 0xFF, 0x03, 0x04, b'S', b'o', b'n', b'g', // track name
        0x00, 0xFF, 0x58, 0x04, 0x04, 0x02, 0x18, 0x08, // time signature
        0x00, 0xFF, 0x51, 0x03, 0x07, 0xA1, 0x20, // 500000 us
        0x83, 0x60, 0xFF, 0x51, 0x03, 0x0F, 0x42, 0x40, // tick 480: 1 s / quarter
        0x00, 0xFF, 0x2F, 0x00,
    ];
    let notes = [
        0x00, 0xFF, 0x03, 0x04, b'L', b'e', b'a', b'd', //
        0x00, 0xC2, 0x05, // program change, one data byte
        0x00, 0x92, 0x3C, 0x64, // ch 2 note on C4
        0x00, 0x40, 0x50, // running status: note on E4
        0x81, 0x70, 0x3C, 0x00, // tick 240: velocity-0 note off C4
        0x00, 0xB2, 0x07, 0x64, // controller
        0x00, 0x07, 0x50, // running status controller
        0x00, 0xE2, 0x00, 0x40, // pitch bend
        0x00, 0xF0, 0x03, 0x7E, 0x7F, 0xF7, // SysEx
        0x81, 0x70, 0x82, 0x40, 0x40, // tick 480: 0x80 note off E4
        0x00, 0x83, 0x41, 0x40, // stray note off on ch 3
        0x00, 0x92, 0x43, 0x50, // tick 480: G4
        0x00, 0x45, 0x30, // running status: A4 on
        0x00, 0x45, 0x00, // ... and off at once (zero length)
        0x00, 0x45, 0x30, // A4 again
        0x83, 0x60, 0x43, 0x00, // tick 960: G4 off; A4 stays open
        0x00, 0xFF, 0x2F, 0x00,
    ];
    let mut bytes = header(1, 2, 480);
    bytes.extend(chunk(b"MTrk", &conductor));
    bytes.extend(chunk(b"XFIH", &[1, 2, 3])); // unknown chunk, skipped
    bytes.extend(chunk(b"MTrk", &notes));
    let (smf, report) = Smf::read_with_report(&bytes).unwrap();
    assert_eq!(smf.format, SmfFormat::MultiTrack);
    assert_eq!(
        smf.tempo,
        [
            TempoChange {
                tick: 0,
                micros_per_quarter: 500_000
            },
            TempoChange {
                tick: 480,
                micros_per_quarter: 1_000_000
            }
        ]
    );
    assert_eq!(smf.tracks.len(), 1);
    let lead = &smf.tracks[0];
    assert_eq!((lead.name.as_deref(), lead.channel), (Some("Lead"), 2));
    assert_eq!(lead.clip.ticks_per_beat, 480);
    // The first A4 was zero-length; the second closes at end of track (960).
    assert_eq!(
        lead.clip.notes,
        [
            note(60, 100, 0, 240),
            note(64, 80, 0, 480),
            note(67, 80, 480, 480),
            note(69, 48, 480, 480),
        ]
    );
    assert_eq!(
        report.ignored_events, 6,
        "time signature, program, 2 CC, bend, SysEx"
    );
    assert_eq!(report.stray_note_offs, 1);
    assert_eq!(report.zero_length_notes, 1);
    assert_eq!(report.unterminated_notes, 1);
    assert_eq!(report.unknown_chunks, 1);
    // 480 ticks at 120 BPM = 0.5 s, then 480 at 60 BPM = 1 s.
    assert_eq!(smf.tick_to_sample(960, 48_000), 72_000);
}

fn rejects(bytes: &[u8]) -> SmfError {
    match Smf::read(bytes) {
        Ok(smf) => panic!("accepted malformed input: {smf:?}"),
        Err(e) => {
            assert!(!e.to_string().is_empty());
            e
        }
    }
}

fn one_track(body: &[u8]) -> Vec<u8> {
    let mut b = header(0, 1, 96);
    b.extend(chunk(b"MTrk", body));
    b
}

#[test]
fn malformed_truncated_and_oversized_files_are_rejected_without_panics() {
    use SmfError::*;
    let eot = [0x00, 0xFF, 0x2F, 0x00];
    assert!(matches!(rejects(b""), Truncated(_)));
    assert!(matches!(rejects(b"MThd"), Truncated(_)));
    assert!(matches!(
        rejects(b"RIFF\0\0\0\x06\0\0\0\x01\0\x60"),
        BadHeader(_)
    ));
    let mut short = b"MThd\0\0\0\x05\0\0\0\x01\0".to_vec();
    short.extend(chunk(b"MTrk", &eot));
    assert!(matches!(rejects(&short), BadHeader(_)));
    let mut long_len = b"MThd\0\0\0\x40\0\0\0\x01\0\x60".to_vec();
    long_len.extend(eot);
    assert!(matches!(rejects(&long_len), Truncated(_)));
    let with = |h: Vec<u8>| {
        let mut b = h;
        b.extend(chunk(b"MTrk", &eot));
        b
    };
    assert!(matches!(rejects(&with(header(2, 1, 96))), Unsupported(_)));
    assert!(matches!(rejects(&with(header(3, 1, 96))), BadHeader(_)));
    assert!(matches!(
        rejects(&with(header(1, 1, 0xE728))),
        Unsupported(_)
    ));
    assert!(matches!(rejects(&with(header(1, 1, 0))), BadHeader(_)));
    assert!(matches!(rejects(&with(header(1, 0, 96))), BadHeader(_)));
    assert!(matches!(rejects(&with(header(0, 2, 96))), BadHeader(_)));
    assert!(matches!(rejects(&with(header(1, 2, 96))), Truncated(_)));
    assert!(matches!(rejects(&with(header(1, 300, 96))), TooLarge(_)));
    let mut extra = with(header(0, 1, 96));
    extra.extend(chunk(b"MTrk", &eot));
    assert!(matches!(rejects(&extra), BadHeader(_)));
    // Chunk length beyond the file.
    let mut cut = header(0, 1, 96);
    cut.extend(b"MTrk\0\0\x10\0");
    cut.extend(eot);
    assert!(matches!(rejects(&cut), Truncated(_)));
    // Track bodies.
    assert!(matches!(rejects(&one_track(&[])), Truncated(_)));
    assert!(matches!(
        rejects(&one_track(&[0x00, 0x90, 0x3C, 0x40])),
        Truncated(_)
    ));
    assert!(matches!(
        rejects(&one_track(&[0x00, 0x90, 0x3C])),
        Truncated(_)
    ));
    assert!(matches!(
        rejects(&one_track(&[0x00, 0x3C, 0x40, 0x00, 0xFF, 0x2F, 0x00])),
        Malformed(_)
    ));
    assert!(matches!(
        rejects(&one_track(&[
            0x00, 0x90, 0x3C, 0x90, 0x00, 0xFF, 0x2F, 0x00
        ])),
        Malformed(_)
    ));
    assert!(matches!(
        rejects(&one_track(&[
            0xFF, 0xFF, 0xFF, 0xFF, 0x7F, 0xFF, 0x2F, 0x00
        ])),
        Malformed(_)
    ));
    assert!(matches!(
        rejects(&one_track(&[
            0x00, 0xFF, 0x51, 0x02, 0x07, 0xA1, 0x00, 0xFF, 0x2F, 0x00
        ])),
        Malformed(_)
    ));
    assert!(matches!(
        rejects(&one_track(&[
            0x00, 0xFF, 0x51, 0x03, 0, 0, 0, 0x00, 0xFF, 0x2F, 0x00
        ])),
        Malformed(_)
    ));
    assert!(matches!(
        rejects(&one_track(&[0x00, 0xFF, 0x2F, 0x01, 0x00])),
        Malformed(_)
    ));
    assert!(matches!(
        rejects(&one_track(&[0x00, 0xFF, 0x2F, 0x00, 0x00, 0xC0, 0x01])),
        Malformed(_)
    ));
    assert!(matches!(
        rejects(&one_track(&[
            0x00, 0xF2, 0x00, 0x00, 0x00, 0xFF, 0x2F, 0x00
        ])),
        Malformed(_)
    ));
    // Running status does not survive meta-events.
    assert!(matches!(
        rejects(&one_track(&[
            0x00, 0x90, 0x3C, 0x40, 0x00, 0xFF, 0x01, 0x00, 0x00, 0x3C, 0x00, 0x00, 0xFF, 0x2F,
            0x00
        ])),
        Malformed(_)
    ));
    // Meta length beyond the track.
    assert!(matches!(
        rejects(&one_track(&[0x00, 0xFF, 0x01, 0x7F, 0x00])),
        Truncated(_)
    ));
    // Size limits.
    let mut huge = header(0, 1, 96);
    let body = vec![0_u8; MAX_SMF_BYTES];
    huge.extend(chunk(b"MTrk", &body));
    assert!(matches!(rejects(&huge), TooLarge(_)));
    let mut many = vec![0x00, 0xB0, 0x07, 0x64];
    for _ in 0..MAX_SMF_EVENTS {
        many.extend([0x00, 0x07, 0x64]);
    }
    many.extend(eot);
    assert!(matches!(rejects(&one_track(&many)), TooLarge(_)));
    // The largest 4-byte delta is accepted.
    let ok = one_track(&[0xFF, 0xFF, 0xFF, 0x7F, 0xFF, 0x2F, 0x00]);
    assert!(Smf::read(&ok).is_ok());

    // Every truncation and every single-byte corruption of a real file
    // either fails cleanly or decodes; none panics.
    let good = song().write().unwrap();
    for len in 0..good.len() {
        assert!(Smf::read(&good[..len]).is_err(), "prefix {len} accepted");
    }
    for i in 0..good.len() {
        for x in [0x00, 0x7F, 0x80, 0xFF] {
            let mut bad = good.clone();
            bad[i] ^= x;
            let _ = Smf::read(&bad);
        }
    }
}

#[test]
fn writer_rejects_values_it_cannot_encode() {
    let base = song();
    let mut bad = base.clone();
    bad.tracks[0].channel = 16;
    assert!(matches!(bad.write(), Err(SmfError::Invalid(_))));
    let mut bad = base.clone();
    bad.tracks[0].clip.ticks_per_beat = 96;
    assert!(matches!(bad.write(), Err(SmfError::Invalid(_))));
    let mut bad = base.clone();
    bad.tracks[0].clip.notes[0].duration_ticks = 0;
    assert!(matches!(bad.write(), Err(SmfError::Invalid(_))));
    let mut bad = base.clone();
    bad.tracks[0].clip.notes[0].velocity = 0;
    assert!(matches!(bad.write(), Err(SmfError::Invalid(_))));
    let mut bad = base.clone();
    bad.ticks_per_quarter = 0x8000;
    assert!(matches!(bad.write(), Err(SmfError::Invalid(_))));
    let mut bad = base.clone();
    bad.tempo[1].micros_per_quarter = 0x0100_0000;
    assert!(matches!(bad.write(), Err(SmfError::Invalid(_))));
    let mut bad = base;
    bad.tracks[1].clip.notes.push(note(40, 1, 0x2000_0000, 1));
    assert!(matches!(bad.write(), Err(SmfError::TooLarge(_))));
}

// ---------------------------------------------------------------------------
// Project v2: imported `.mid`, aux delay bus sends and bus stem export.

const N: i64 = 48_000;

fn pcm_wav(frames: &[[i16; 2]]) -> Vec<u8> {
    let flat: Vec<i16> = frames.iter().flatten().copied().collect();
    mediaio::encode_pcm16_stereo_wav_bytes(48_000, &flat)
}

/// Short decaying bursts every 0.25 s.
fn drums() -> Vec<[i16; 2]> {
    (0..36_000)
        .map(|i| {
            let k = i % 12_000;
            let env = (-(k as f64) / 900.).exp();
            let v = ((k as f64 * 0.21).sin() * env * 5000.) as i16;
            [v, -v / 3]
        })
        .collect()
}

/// A short `.mid` with a tempo change: chords at 120 BPM, then 150 BPM.
fn keys_mid() -> Vec<u8> {
    Smf {
        format: SmfFormat::MultiTrack,
        ticks_per_quarter: 96,
        tempo: vec![
            TempoChange {
                tick: 0,
                micros_per_quarter: 500_000,
            },
            TempoChange {
                tick: 96,
                micros_per_quarter: 400_000,
            },
        ],
        tracks: vec![SmfTrack {
            name: Some("Rhodes".into()),
            channel: 0,
            clip: clip(
                96,
                vec![
                    note(60, 44, 0, 48),
                    note(64, 44, 0, 48),
                    note(67, 40, 24, 72),
                    note(69, 36, 96, 48),
                    note(72, 36, 120, 48),
                ],
            ),
        }],
    }
    .write()
    .unwrap()
}

fn build() -> Project {
    let mut p = Project::new_v2(t(N)).unwrap();
    p.import("Drums", t(2400), &pcm_wav(&drums())).unwrap();
    let names = p.import_mid("Keys", &keys_mid()).unwrap();
    assert_eq!(names, ["Keys 1 Rhodes"]);
    p.set_strip(
        "Drums",
        Strip {
            pan: 0.2,
            gain: vec![
                Point {
                    tick: t(2400).0,
                    value: 0.6,
                },
                Point {
                    tick: t(30_000).0,
                    value: 0.9,
                },
            ],
            ..Strip::default()
        },
    )
    .unwrap();
    p.set_master(0.9, false).unwrap();
    p.add_aux_bus(Bus {
        name: "Echo".into(),
        gain: 0.5,
        mute: false,
        delay_samples: 4800,
        feedback: 0.45,
    })
    .unwrap();
    p.add_aux_bus(Bus::new("Room")).unwrap();
    // Post-fader constant send from the drums.
    p.add_track_send(TrackSend::new("Drums", "Echo", 0.5))
        .unwrap();
    // Pre-fader automated send from the keys (ramp 0 -> 1 -> 0.25).
    p.add_track_send(TrackSend {
        track: "Keys 1 Rhodes".into(),
        bus: "Echo".into(),
        level: 0.,
        automation: vec![
            Point { tick: 0, value: 0. },
            Point {
                tick: t(12_000).0,
                value: 1.,
            },
            Point {
                tick: t(40_000).0,
                value: 0.25,
            },
        ],
        pre_fader: true,
    })
    .unwrap();
    p.add_track_send(TrackSend::new("Keys 1 Rhodes", "Room", 0.3))
        .unwrap();
    p
}

fn rms(x: &[[f64; 2]]) -> f64 {
    (x.iter().flatten().map(|v| v * v).sum::<f64>() / (2 * x.len()) as f64).sqrt()
}

fn lerp(points: &[(usize, f64)], i: usize) -> f64 {
    if i <= points[0].0 {
        return points[0].1;
    }
    for w in points.windows(2) {
        if i < w[1].0 {
            let u = (i - w[0].0) as f64 / (w[1].0 - w[0].0) as f64;
            return w[0].1 + (w[1].1 - w[0].1) * u;
        }
    }
    points[points.len() - 1].1
}

#[test]
fn v2_project_with_audio_imported_mid_and_aux_delay_bus_renders_conserving_stems() {
    let p = build();
    assert_eq!(p.format(), Format::V2);
    let r = p.render_bus_stems(vec![]).unwrap();
    let n = N as usize;
    let names: Vec<&str> = r.tracks.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(names, ["Drums", "Keys 1 Rhodes"]);
    let bus_names: Vec<&str> = r.buses.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(bus_names, ["Echo", "Room"]);
    let drums = &r.tracks[0].1;
    let keys = &r.tracks[1].1;
    let echo = &r.buses[0].1;
    let room = &r.buses[1].1;

    // Non-zero wet returns.
    assert!(rms(echo) > 1e-3, "echo return rms {}", rms(echo));
    assert!(rms(room) > 1e-3, "room return rms {}", rms(room));

    // Independent model of the echo bus: the drum stem is the post-fader
    // drum signal (no strip delay); the keys strip is flat, so its stem
    // equals its pre-fader signal (unity constant-power centre pan).
    let ramp = [(0, 0.), (12_000, 1.), (40_000, 0.25)];
    let input: Vec<[f64; 2]> = (0..n)
        .map(|i| {
            let k = lerp(&ramp, i);
            [0, 1].map(|c| 0.5 * drums[i][c] + k * keys[i][c])
        })
        .collect();
    let mut wet = vec![[0.0_f64; 2]; n];
    for i in 4800..n {
        for c in 0..2 {
            wet[i][c] = input[i - 4800][c] + 0.45 * wet[i - 4800][c];
        }
    }
    let mut worst = 0.0_f64;
    for i in 0..n {
        for c in 0..2 {
            worst = worst.max((echo[i][c] - 0.5 * wet[i][c]).abs());
        }
    }
    assert!(worst < 1e-9, "echo return deviates by {worst}");
    assert!(
        echo[..4800].iter().flatten().all(|&v| v == 0.),
        "nothing before the delay"
    );
    // The room bus has no delay: its return is the send itself.
    for i in 0..n {
        for c in 0..2 {
            assert!((room[i][c] - 0.3 * keys[i][c]).abs() < 1e-12);
        }
    }

    // Dry + wet null-sum: master == master gain x sum of all stems.
    let mut peak = 0.0_f64;
    let mut residual = 0.0_f64;
    for i in 0..n {
        for c in 0..2 {
            let sum: f64 = r.tracks.iter().chain(&r.buses).map(|(_, s)| s[i][c]).sum();
            peak = peak.max(r.master[i][c].abs());
            residual = residual.max((r.master[i][c] - 0.9 * sum).abs());
        }
    }
    assert!(
        peak > 0.05 && peak < 0.98,
        "master peak {peak} must stay below the limiter"
    );
    assert!(residual < 1e-6, "null-sum residual {residual}");

    // The PCM16 bounce carries the same stems plus the bus returns.
    let out = p.bounce_chain(vec![]).unwrap();
    let wav_names: Vec<&str> = out.stems.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(wav_names, ["Drums", "Keys 1 Rhodes", "Echo", "Room"]);
    let pcm = |x: &[[f64; 2]]| -> Vec<[i16; 2]> {
        x.iter()
            .map(|f| f.map(|v| (v * 32768.).round() as i16))
            .collect()
    };
    assert_eq!(decode_pcm16_wav(&out.master).unwrap().1, pcm(&r.master));
    assert_eq!(decode_pcm16_wav(&out.stems[2].1).unwrap().1, pcm(echo));

    // Muting a bus removes exactly its return from the master.
    let mut muted = build();
    muted
        .set_aux_bus(
            "Echo",
            Bus {
                mute: true,
                ..p.aux_buses()[0].clone()
            },
        )
        .unwrap();
    let m = muted.render_bus_stems(vec![]).unwrap();
    assert!(m.buses[0].1.iter().flatten().all(|&v| v == 0.));
    for i in 0..n {
        for c in 0..2 {
            let expected = r.master[i][c] - 0.9 * echo[i][c];
            assert!((m.master[i][c] - expected).abs() < 1e-6);
        }
    }

    // Muting a track silences its sends; removing a send removes its share.
    let mut quiet = build();
    quiet
        .set_strip(
            "Keys 1 Rhodes",
            Strip {
                mute: true,
                ..Strip::default()
            },
        )
        .unwrap();
    let q = quiet.render_bus_stems(vec![]).unwrap();
    assert!(q.buses[1].1.iter().flatten().all(|&v| v == 0.));
    let mut fewer = build();
    fewer.remove_track_send("Keys 1 Rhodes", "Room").unwrap();
    assert_eq!(fewer.track_sends().len(), 2);
    assert!(
        fewer.render_bus_stems(vec![]).unwrap().buses[1]
            .1
            .iter()
            .flatten()
            .all(|&v| v == 0.)
    );
}

fn load_err(bytes: &[u8]) -> String {
    match Project::load(bytes) {
        Ok(_) => panic!("accepted a corrupt document"),
        Err(e) => e,
    }
}

#[test]
fn aux_routing_saves_in_a_trailing_section_and_reloads_identically() {
    let p = build();
    let doc = p.save().unwrap();
    assert!(doc.starts_with(b"BSDAW2LE"));
    assert!(doc.windows(8).any(|w| w == b"BSDAWAUX"));
    let q = Project::load(&doc).unwrap();
    assert_eq!(q.save().unwrap(), doc);
    assert_eq!(q.aux_buses(), p.aux_buses());
    assert_eq!(q.track_sends(), p.track_sends());
    assert_eq!(
        q.render_bus_stems(vec![]).unwrap(),
        p.render_bus_stems(vec![]).unwrap()
    );

    // Corrupting the aux section is caught (checksum, then structure).
    let at = doc.windows(8).position(|w| w == b"BSDAWAUX").unwrap();
    let mut bad = doc.clone();
    bad[at + 20] ^= 1;
    assert!(Project::load(&bad).is_err());
    let reseal = |mut body: Vec<u8>| {
        body.extend(foundation::sha256::sha256(&body));
        body
    };
    let payload = &doc[..doc.len() - 32];
    // Declared size larger than the section.
    let mut wrong = payload.to_vec();
    wrong[at + 8] = wrong[at + 8].wrapping_add(1);
    assert!(load_err(&reseal(wrong)).contains("aux section size"));
    // Truncated section.
    assert!(Project::load(&reseal(payload[..at + 10].to_vec())).is_err());
    // Some other trailing bytes.
    let mut junk = payload[..at].to_vec();
    junk.extend(b"BSDAWXXX\0\0\0\0");
    assert!(load_err(&reseal(junk)).contains("unexpected audio payload"));
    // A section that names an unknown track fails validation.
    let text = String::from_utf8(payload[at + 12..].to_vec()).unwrap();
    let renamed = text.replacen("Drums", "Ghost", 1);
    let mut ghost = payload[..at].to_vec();
    ghost.extend(b"BSDAWAUX");
    ghost.extend((renamed.len() as u32).to_le_bytes());
    ghost.extend(renamed.as_bytes());
    assert!(Project::load(&reseal(ghost)).is_err());
}

#[test]
fn invalid_aux_routing_is_rejected_and_transactional() {
    let mut p = build();
    let before = p.save().unwrap();
    for bus in [
        Bus::new("Drums"), // collides with a take
        Bus::new("Echo"),  // duplicate bus
        Bus::new(" "),     // blank
        Bus {
            gain: 4.5,
            ..Bus::new("Hot")
        },
        Bus {
            gain: f64::NAN,
            ..Bus::new("Nan")
        },
        Bus {
            feedback: 0.3,
            ..Bus::new("NoDelay")
        },
        Bus {
            delay_samples: 48_000,
            ..Bus::new("TooLong")
        },
        Bus {
            delay_samples: 10,
            feedback: 0.9,
            ..Bus::new("Runaway")
        },
    ] {
        assert!(p.add_aux_bus(bus).is_err());
    }
    for send in [
        TrackSend::new("Ghost", "Echo", 0.5),
        TrackSend::new("Drums", "Nowhere", 0.5),
        TrackSend::new("Drums", "Echo", 0.5), // duplicate
        TrackSend::new("Drums", "Room", 5.),
        TrackSend {
            automation: vec![Point {
                tick: t(48_000).0,
                value: 1.,
            }],
            ..TrackSend::new("Drums", "Room", 0.5)
        },
    ] {
        assert!(p.add_track_send(send).is_err());
    }
    assert!(p.set_aux_bus("Nope", Bus::new("Nope")).is_err());
    assert!(p.remove_track_send("Drums", "Room").is_err());
    // Song edits that would break the routing are refused as a whole.
    // 40000 samples still fit every take and note, but not the send
    // automation point at 40000.
    assert!(
        p.set_duration(t(40_000))
            .unwrap_err()
            .contains("automation")
    );
    assert!(p.add_midi("Echo", vec![]).is_err());
    assert!(p.import("Room", t(0), &pcm_wav(&[[1, 1]])).is_err());
    assert_eq!(
        p.save().unwrap(),
        before,
        "failed edits leave the project unchanged"
    );
    // Renaming a bus retargets its sends.
    p.set_aux_bus("Room", Bus::new("Hall")).unwrap();
    assert!(p.track_sends().iter().any(|s| s.bus == "Hall"));
    assert!(p.track_sends().iter().all(|s| s.bus != "Room"));
    // Aux buses need v2.
    let mut v1 = Project::new(t(N)).unwrap();
    assert!(v1.add_aux_bus(Bus::new("Echo")).unwrap_err().contains("v2"));
    v1.upgrade();
    v1.add_aux_bus(Bus::new("Echo")).unwrap();
    assert!(Project::load(&v1.save().unwrap()).is_ok());
}

#[test]
fn mid_export_and_import_restore_project_notes_exactly() {
    let mut p = Project::new_v2(t(N)).unwrap();
    let lead = vec![
        Note {
            tick: t(1).0,
            length: t(4_799).0,
            pitch: 60,
            velocity: 100,
        },
        Note {
            tick: t(1).0,
            length: t(9_000).0,
            pitch: 64,
            velocity: 90,
        },
        Note {
            tick: t(4_000).0,
            length: t(12_345).0,
            pitch: 60,
            velocity: 1,
        },
        Note {
            tick: t(47_000).0,
            length: t(1_000).0,
            pitch: 127,
            velocity: 127,
        },
    ];
    let bass = vec![Note {
        tick: 0,
        length: t(48_000).0,
        pitch: 0,
        velocity: 64,
    }];
    p.add_midi("Lead", lead.clone()).unwrap();
    p.add_midi("Bass", bass.clone()).unwrap();
    let mid = p.export_mid().unwrap();
    let smf = Smf::read(&mid).unwrap();
    assert_eq!(smf.format, SmfFormat::MultiTrack);
    assert_eq!(smf.ticks_per_quarter, 24_000);
    assert_eq!(
        smf.tracks
            .iter()
            .map(|t| (t.name.as_deref(), t.channel))
            .collect::<Vec<_>>(),
        [(Some("Lead"), 0), (Some("Bass"), 1)]
    );

    let mut q = Project::new_v2(t(N)).unwrap();
    assert_eq!(
        q.import_mid("In", &mid).unwrap(),
        ["In 1 Lead", "In 2 Bass"]
    );
    let imported: Vec<(&str, Vec<Note>)> = q
        .midi_tracks()
        .map(|(n, notes)| (n, notes.to_vec()))
        .collect();
    assert_eq!(imported, [("In 1 Lead", lead), ("In 2 Bass", bass)]);

    // Imports are all-or-nothing and need a v2 project.
    let before = q.save().unwrap();
    assert!(q.import_mid("In", &mid).is_err(), "names collide");
    assert!(q.import_mid("X", b"MThd").is_err());
    assert_eq!(q.save().unwrap(), before);
    let mut short = Project::new_v2(t(24_000)).unwrap();
    assert!(
        short.import_mid("In", &mid).is_err(),
        "notes past the song end"
    );
    assert!(Project::new(t(N)).unwrap().import_mid("In", &mid).is_err());
}

// ---------------------------------------------------------------------------
// Backward compatibility with documents written before aux routing existed.

fn fixture(name: &str) -> Vec<u8> {
    fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap()
}

#[test]
fn existing_v1_and_v2_documents_load_resave_and_bounce_unchanged() {
    for (doc, master, format) in [
        ("v1_project.daw", "v1_project.master.wav", Format::V1),
        ("v2_project.daw", "v2_project.master.wav", Format::V2),
    ] {
        let bytes = fixture(doc);
        let p = Project::load(&bytes).unwrap();
        assert_eq!(p.format(), format);
        assert!(p.aux_buses().is_empty() && p.track_sends().is_empty());
        assert_eq!(p.save().unwrap(), bytes, "{doc} re-saves byte-identically");
        let out = p.bounce(None).unwrap();
        assert_eq!(out.master, fixture(master), "{doc} bounces the same master");
        let r = p.render_bus_stems(vec![]).unwrap();
        assert!(r.buses.is_empty());
        assert_eq!(r.tracks.len(), out.stems.len());
    }
    // The v2 fixture's MIDI track exports and re-imports exactly.
    let mut p = Project::load(&fixture("v2_project.daw")).unwrap();
    let keys: Vec<Note> = p.midi_tracks().next().unwrap().1.to_vec();
    let mid = p.export_mid().unwrap();
    let names = p.import_mid("Copy", &mid).unwrap();
    assert_eq!(names, ["Copy 1 Keys"]);
    assert_eq!(p.midi_tracks().nth(1).unwrap().1, keys.as_slice());

    // A v1 document never carries an aux section.
    let v1 = fixture("v1_project.daw");
    let mut body = v1[..v1.len() - 32].to_vec();
    body.extend(b"BSDAWAUX\0\0\0\0");
    body.extend(foundation::sha256::sha256(&body));
    assert!(Project::load(&body).is_err());
}
