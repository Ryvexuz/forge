//! Studio's public media commands, its shared timeline and its actual CPU frame.
use desktop_studio::{DesktopStudioApp, studio_shell::StudioId};
use foundation::{rng::Rng, trace};
use timeline::{
    edit::Edit,
    format,
    time::{TICKS_PER_SECOND as SECOND, Time},
    track::{Interp, Keyframe, Timeline},
};

#[test]
fn archived_v1_matches_current_writer_and_rejects_future_or_truncated_files() {
    let old = include_str!("../../../platform/timeline/tests/fixtures/timeline_v1.tl");
    let migrated = format::migrate(1, old).unwrap();
    assert_eq!(migrated.tracks[0].clips[0].source_offset, Time(7));
    assert_eq!(
        migrated.tracks[2].channels[0].keys[3].handles,
        Some([(-1., 0.5), (1., -0.5)])
    );
    assert_eq!(format::write(&migrated), old);
    assert_eq!(
        format::parse(&old.replacen("timeline\t1", "timeline\t2", 1)),
        Err(format::FormatError::UnknownVersion)
    );
    assert_eq!(
        format::parse(old.trim_end()),
        Err(format::FormatError::TruncatedRecord)
    );
}

// Keep each track small, so the test measures deep history rather than a huge document.
fn command(rng: &mut Rng, state: &Timeline) -> (usize, Edit) {
    let keys = &state.tracks[0].channels[0].keys;
    let at = loop {
        let t = Time(1 + (rng.next_u64() % (8 * SECOND as u64)) as i64);
        if !keys.iter().any(|k| k.time == t) {
            break t;
        }
    };
    match rng.gen_range_usize(6) {
        0 if keys.len() < 15 => (
            0,
            Edit::InsertKey {
                track: 0,
                channel: 0,
                key: Keyframe {
                    time: at,
                    value: rng.range_f64(-2., 3.),
                    interp: Interp::Linear,
                    handles: None,
                },
            },
        ),
        1 if keys.len() > 3 => (
            1,
            Edit::DeleteKey {
                track: 0,
                channel: 0,
                key: rng.gen_range_usize(keys.len()),
            },
        ),
        2 => {
            let start = state.tracks[0].clips[0].start.0;
            let next = (start + 1 + (rng.next_u64() % (SECOND as u64 - 1)) as i64) % SECOND;
            (
                2,
                Edit::MoveClip {
                    track: 0,
                    clip: 0,
                    delta: Time(next - start),
                },
            )
        }
        3 => {
            let offset = state.tracks[2].clips[0].source_offset.0;
            let next = (offset + 1 + (rng.next_u64() % (SECOND as u64 - 1)) as i64) % SECOND;
            (
                3,
                Edit::TrimClip {
                    track: 2,
                    clip: 0,
                    start: Time(0),
                    len: Time(5 * SECOND - next),
                    source_offset: Time(next),
                    source_len: Time(5 * SECOND),
                },
            )
        }
        4 if state.tracks[1].clips.len() == 1 => (
            4,
            Edit::SplitClip {
                track: 1,
                clip: 0,
                at,
            },
        ),
        4 => (
            5,
            Edit::JoinClips {
                track: 1,
                left: 0,
                right: 1,
            },
        ),
        _ => (
            6,
            Edit::MoveKey {
                track: 0,
                channel: 0,
                key: rng.gen_range_usize(keys.len()),
                time: at,
            },
        ),
    }
}

#[test]
fn ten_thousand_studio_edits_match_every_undo_and_redo() {
    const N: usize = 10_000;
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Media);
    app.timeline_view.scrub_to(Time(SECOND));
    app.evaluate_live_timeline();
    assert_eq!(app.timeline_sample.video_frame, 30);
    let mut rng = Rng::from_seed(0x51a7_29d3);
    let mut counts = [0; 7];
    let saved = |app: &DesktopStudioApp| {
        (
            format::write(&app.timeline_view.timeline),
            app.timeline_sample,
        )
    };
    let mut states = vec![saved(&app)];
    for n in 1..=N {
        let (kind, edit) = command(&mut rng, &app.timeline_view.timeline);
        app.apply_timeline_edit(edit).unwrap();
        counts[kind] += 1;
        let snapshot = saved(&app);
        assert_ne!(snapshot.0, states[n - 1].0, "no-op edit {n}");
        assert_eq!(snapshot.1.undo_depth, n);
        let offset = app.timeline_view.timeline.tracks[2].clips[0]
            .source_offset
            .0;
        assert_eq!(
            snapshot.1.video_frame,
            ((SECOND + offset) * 30 / SECOND) as u64
        );
        assert_eq!(
            format::parse(&snapshot.0).unwrap(),
            app.timeline_view.timeline
        );
        states.push(snapshot);
    }
    assert!(counts.iter().all(|n| *n > 0));
    for n in (0..N).rev() {
        assert!(app.media_timeline_undo().unwrap());
        assert_eq!(saved(&app), states[n], "undo {n}");
    }
    assert!(!app.media_timeline_undo().unwrap());
    let overlap = Edit::MoveClip {
        track: 2,
        clip: 1,
        delta: Time(1),
    };
    assert!(
        app.apply_timeline_edit(overlap)
            .unwrap_err()
            .contains("Overlap")
    );
    assert_eq!(saved(&app), states[0]);
    for (n, state) in states.iter().enumerate().skip(1) {
        assert!(app.media_timeline_redo().unwrap());
        assert_eq!(&saved(&app), state, "redo {n}");
    }
    assert!(!app.media_timeline_redo().unwrap());
    assert!(app.media_timeline_undo().unwrap());
    app.apply_timeline_edit(Edit::MoveClip {
        track: 0,
        clip: 0,
        delta: Time(SECOND),
    })
    .unwrap();
    assert!(!app.media_timeline_redo().unwrap());
    assert_ne!(saved(&app), states[N]);
    println!(
        "commands={counts:?} initial={} edited={}",
        asset_db::sha256_hex(states[0].0.as_bytes()),
        asset_db::sha256_hex(states[N].0.as_bytes())
    );
    trace::clear();
    trace::set_enabled(true);
    let pixels = trace::scope("Studio frame", || {
        trace::scope("timeline", || app.evaluate_live_timeline());
        trace::scope("CPU preview", || app.step_and_render().unwrap());
        trace::scope("readback", || app.framebuffer().pixels().to_vec())
    });
    trace::set_enabled(false);
    assert!(pixels.iter().any(|px| *px != pixels[0]));
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path =
        std::env::temp_dir().join(format!("studio-frame-{}-{nonce}.json", std::process::id()));
    let mut file = std::fs::File::create_new(&path).unwrap();
    trace::write_chrome_json(&mut file).unwrap();
    drop(file);
    let json = std::fs::read_to_string(&path).unwrap();
    let frame = foundation::json::parse_json(&json).unwrap();
    let events = frame.get("traceEvents").unwrap().as_array().unwrap();
    for name in ["timeline", "CPU preview", "readback", "Studio frame"] {
        assert!(
            events
                .iter()
                .any(|v| v.get("name").and_then(|s| s.as_str()) == Some(name))
        );
    }
    println!("studio trace {}", path.display());
    trace::clear();
}
