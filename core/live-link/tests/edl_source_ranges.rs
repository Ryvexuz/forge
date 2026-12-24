//! Read the four timecodes back without the writer's formatting or rounding helpers.
use live_link::studio_bridges::{EdlClipSpec, EdlFrameClip, export_edl_frames, export_edl_text};

fn clip() -> EdlClipSpec<'static> {
    EdlClipSpec {
        name: "Trimmed",
        track: "V",
        start_sec: 1.0,
        duration_sec: 1.5,
        gain_db: -2.5,
    }
}

fn range() -> EdlFrameClip<'static> {
    EdlFrameClip {
        name: "Take",
        track: "audio",
        fps: 24,
        source_in: 120,
        record_in: 12,
        frames: 13,
        gain_db: 0.0,
    }
}

fn read(text: &str, fps: u32) -> Vec<[u64; 4]> {
    let mut lines = text.lines();
    assert!(lines.next().unwrap().starts_with("TITLE: "));
    assert_eq!(lines.next(), Some("FCM: NON-DROP FRAME"));
    assert_eq!(lines.next().unwrap(), format!("* FRAME RATE: {fps}"));
    lines
        .filter(|s| !s.starts_with('*') && !s.is_empty())
        .enumerate()
        .map(|(index, line)| {
            let words: Vec<_> = line.split_whitespace().collect();
            assert_eq!(words.len(), 8);
            assert_eq!(words[0].parse::<usize>().unwrap(), index + 1);
            assert_eq!(words[1], format!("REEL{:03}", index + 1));
            assert!(matches!(words[2], "A" | "V"));
            assert_eq!(words[3], "C");
            std::array::from_fn(|i| {
                let code = words[i + 4];
                assert_eq!(code.len(), 11);
                let fields: Vec<u64> = code
                    .split(':')
                    .map(|s| {
                        assert_eq!(s.len(), 2);
                        s.parse().unwrap()
                    })
                    .collect();
                let [h, m, s, f]: [u64; 4] = fields.try_into().unwrap();
                assert!(h < 24 && m < 60 && s < 60 && f < u64::from(fps));
                (((h * 60) + m) * 60 + s) * u64::from(fps) + f
            })
        })
        .collect()
}

#[test]
fn original_literal_and_fixed_demo_bytes_are_unchanged() {
    let demo = export_edl_text(" Demo! ", &[clip()]).unwrap();
    assert_eq!(
        demo,
        concat!(
            "TITLE: Demo\nFCM: NON-DROP FRAME\n\n",
            "001  REEL001  V     C        00:00:00:00 00:00:01:15 00:00:01:00 00:00:02:15\n",
            "* FROM CLIP NAME: Trimmed\n* GAIN DB: -2.50\n\n",
        )
    );
}

#[test]
fn both_intervals_remain_adjacent_at_second_minute_and_hour_boundaries() {
    for fps in [24, 25, 30, 50, 60] {
        let f = u64::from(fps);
        let first = EdlFrameClip {
            fps,
            source_in: 3600 * f - 1,
            record_in: 60 * f - 2,
            frames: 3,
            ..range()
        };
        let second = EdlFrameClip {
            track: "video",
            source_in: 3600 * f + 2,
            record_in: 60 * f + 1,
            frames: f,
            ..first
        };
        let text = export_edl_frames("Film", &[first, second]).unwrap();
        let ranges = read(&text, fps);
        assert_eq!(
            ranges,
            [
                [3600 * f - 1, 3600 * f + 2, 60 * f - 2, 60 * f + 1],
                [3600 * f + 2, 3601 * f + 2, 60 * f + 1, 61 * f + 1],
            ]
        );
        assert!(text.contains("REEL001  A     C"));
        assert!(text.contains("REEL002  V     C"));
    }
}

#[test]
fn source_record_and_duration_round_independently_like_preview() {
    // 1/16 s is exactly one and a half frames at 24 fps. Rounding
    // start + duration instead of adding the two spans loses one frame.
    let edit = EdlClipSpec {
        start_sec: 0.0625,
        duration_sec: 0.0625,
        ..clip()
    };
    let a = edit.at_rate(24, 10.0625).unwrap();
    let b = EdlClipSpec {
        start_sec: 0.0,
        duration_sec: 0.00001,
        ..clip()
    }
    .at_rate(24, 0.)
    .unwrap();
    let text = export_edl_frames("Frame grid", &[a, b]).unwrap();
    assert_eq!(read(&text, 24), [[242, 244, 2, 4], [0, 1, 0, 1]]);
    let last = EdlFrameClip {
        record_in: 24 * 86_400 - 2,
        frames: 1,
        ..range()
    };
    assert!(
        export_edl_frames("Last", &[last])
            .unwrap()
            .contains("23:59:59:23")
    );
}

#[test]
fn invalid_clocks_mixed_rates_or_overflow_cannot_silently_change_the_edit() {
    for fps in [0, 1, 15, 23, 29, 48, 120, u32::MAX] {
        assert!(clip().at_rate(fps, 1.0).is_err());
        assert!(export_edl_frames("Film", &[EdlFrameClip { fps, ..range() }]).is_err());
    }
    for sec in [-1.0, f64::INFINITY, f64::NAN, 86_400., f64::MAX] {
        assert!(clip().at_rate(30, sec).is_err());
    }
    for duration_sec in [0., -1.0, f32::NAN, f32::INFINITY, 86_400.] {
        assert!(
            EdlClipSpec {
                duration_sec,
                ..clip()
            }
            .at_rate(24, 0.0)
            .is_err()
        );
    }
    assert!(export_edl_frames("Film", &[range(), EdlFrameClip { fps: 30, ..range() }]).is_err());
    for bad in [
        EdlFrameClip {
            frames: 0,
            ..range()
        },
        EdlFrameClip {
            frames: u64::MAX,
            ..range()
        },
        EdlFrameClip {
            record_in: u64::MAX,
            ..range()
        },
        EdlFrameClip {
            source_in: u64::MAX,
            ..range()
        },
        EdlFrameClip {
            source_in: 24 * 86_400 - 13,
            ..range()
        },
        EdlFrameClip {
            record_in: 24 * 86_400 - 13,
            ..range()
        },
        EdlFrameClip {
            gain_db: f32::NAN,
            ..range()
        },
        EdlFrameClip {
            name: "clip\n002 REEL003",
            ..range()
        },
        EdlFrameClip {
            track: "?",
            ..range()
        },
    ] {
        assert!(
            export_edl_frames("Film", &[range(), bad]).is_err(),
            "{bad:?}"
        );
    }
}

#[test]
fn text_stays_inside_the_existing_nle_reader_envelope() {
    assert!(export_edl_frames("", &[range()]).is_err());
    assert!(export_edl_frames(&"x".repeat(71), &[range()]).is_err());
    assert!(export_edl_frames("film", &[]).is_err());
    let mut events = vec![range(); 999];
    let edl = export_edl_frames(&"x".repeat(70), &events).unwrap();
    assert_eq!(read(&edl, 24).len(), 999);
    events.push(range());
    assert!(export_edl_frames("Film", &events).is_err());
    let huge_name = "x".repeat(4 * 1024 * 1024);
    assert!(
        export_edl_frames(
            "Film",
            &[EdlFrameClip {
                name: &huge_name,
                ..range()
            }]
        )
        .is_err()
    );
}
