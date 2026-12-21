//! Integration tests for IW5-A `project_docs::audio_daw` two-phase persistence.
//!
//! The module is registered in `project_docs/mod.rs` (IW5-wire).

use desktop_studio::project_docs::audio_daw;

use std::collections::BTreeMap;

use audio_daw::{
    DOC_KEY, FORMAT_TAG, FORMAT_VERSION, MAX_BPM, MAX_DAW_INSERTS, MAX_DAW_TRACKS, MAX_NAME_BYTES,
    MAX_PAYLOAD_BYTES, MAX_TRACK_GAIN, MIN_BPM, PreparedAudioDaw,
};
use daw::project::{Note, Strip};
use desktop_studio::daw_workspace::samples_to_time;
use desktop_studio::studio_shell::{AudioMasterFx, AudioPatternState, StudioId, StudioMode};
use desktop_studio::{DesktopStudioApp, StudioSessionData};
use foundation::json::{JsonValue, parse_json, to_json_canonical};

fn tick(frames: i64) -> i64 {
    samples_to_time(frames).expect("sample time").0
}

fn mutate_pattern(app: &mut DesktopStudioApp) {
    let audio = &mut app.workspace.interactive.audio;
    audio.bpm = 97.5;
    audio.stereo_export = false;
    audio.toggle_step(0, 1);
    audio.toggle_step(3, 15);
    audio.toggle_track_mute(2);
    audio.adjust_track_gain(1, -0.25);
    audio.adjust_track_gain(3, 0.5);
    audio.select_next_track();
    audio.cycle_master_fx();
}

fn open_daw_with_content(app: &mut DesktopStudioApp) {
    app.select_studio(StudioId::Audio);
    let ws = app.open_daw_workspace().expect("open DAW v2");
    ws.set_bpm(132.25).expect("bpm");
    let frames: Vec<[i16; 2]> = (0..4_800)
        .map(|i| {
            let v = ((i % 96) as i16 - 48) * 200;
            [v, -v]
        })
        .collect();
    ws.record_audio_take("Take_1", samples_to_time(0).unwrap(), &frames)
        .expect("record take");
    ws.add_midi_notes(
        "Keys_1",
        vec![
            Note {
                tick: tick(0),
                length: tick(2_400),
                pitch: 60,
                velocity: 100,
            },
            Note {
                tick: tick(2_400),
                length: tick(2_400),
                pitch: 67,
                velocity: 90,
            },
        ],
    )
    .expect("midi notes");
    ws.set_strip(
        "Take_1",
        Strip {
            pan: -0.25,
            mute: true,
            ..Strip::default()
        },
    )
    .expect("strip");
    ws.set_strip(
        "Keys_1",
        Strip {
            pan: 0.5,
            ..Strip::default()
        },
    )
    .expect("strip");
}

fn assert_pattern_eq(actual: &AudioPatternState, expected: &AudioPatternState) {
    assert_eq!(actual.bpm.to_bits(), expected.bpm.to_bits());
    assert_eq!(actual.stereo_export, expected.stereo_export);
    assert_eq!(actual.steps, expected.steps);
    assert_eq!(actual.track_muted, expected.track_muted);
    for (a, b) in actual.track_gain.iter().zip(&expected.track_gain) {
        assert_eq!(a.to_bits(), b.to_bits());
    }
    assert_eq!(actual.selected_track, expected.selected_track);
    assert_eq!(actual.master_fx, expected.master_fx);
}

/// Captures, stores in a real session, and prepares the document again.
fn session_roundtrip(app: &DesktopStudioApp) -> (String, PreparedAudioDaw) {
    let payload = audio_daw::capture(app)
        .expect("capture")
        .expect("mutated app must emit a document");
    let mut data: StudioSessionData = app.capture_project().expect("capture project");
    assert_eq!(
        data.studio_doc(DOC_KEY),
        Some(payload.as_str()),
        "capture_project writes the wired audio_daw document"
    );
    data.set_studio_doc(DOC_KEY, payload.clone())
        .expect("store doc in session");
    let stored = data.studio_doc(DOC_KEY).expect("stored doc").to_owned();
    assert_eq!(stored, payload);
    let prepared = audio_daw::prepare(&stored).expect("prepare captured payload");
    (payload, prepared)
}

fn full_payload() -> String {
    let mut app = DesktopStudioApp::new_cpu_preview();
    mutate_pattern(&mut app);
    open_daw_with_content(&mut app);
    audio_daw::capture(&app).unwrap().unwrap()
}

fn edit_json(payload: &str, edit: impl FnOnce(&mut BTreeMap<String, JsonValue>)) -> String {
    let mut root = parse_json(payload).expect("parse payload");
    match &mut root {
        JsonValue::Object(map) => edit(map),
        _ => panic!("root must be an object"),
    }
    to_json_canonical(&root).expect("encode edited payload")
}

fn obj(value: &mut JsonValue) -> &mut BTreeMap<String, JsonValue> {
    match value {
        JsonValue::Object(map) => map,
        other => panic!("expected object, got {other:?}"),
    }
}

fn arr(value: &mut JsonValue) -> &mut Vec<JsonValue> {
    match value {
        JsonValue::Array(items) => items,
        other => panic!("expected array, got {other:?}"),
    }
}

fn pattern(root: &mut BTreeMap<String, JsonValue>) -> &mut BTreeMap<String, JsonValue> {
    obj(root.get_mut("pattern").unwrap())
}

fn pattern_track(
    root: &mut BTreeMap<String, JsonValue>,
    idx: usize,
) -> &mut BTreeMap<String, JsonValue> {
    obj(&mut arr(pattern(root).get_mut("tracks").unwrap())[idx])
}

fn daw(root: &mut BTreeMap<String, JsonValue>) -> &mut BTreeMap<String, JsonValue> {
    obj(root.get_mut("daw_v2").unwrap())
}

fn daw_track(
    root: &mut BTreeMap<String, JsonValue>,
    idx: usize,
) -> &mut BTreeMap<String, JsonValue> {
    obj(&mut arr(daw(root).get_mut("tracks").unwrap())[idx])
}

/// Asserts `payload` is rejected and that a populated target app is untouched.
fn assert_rejected(payload: &str, needle: &str) {
    let mut app = DesktopStudioApp::new_cpu_preview();
    mutate_pattern(&mut app);
    let before = audio_daw::capture(&app).unwrap();
    let digest_before = audio_daw::dirty_digest(&app).unwrap();
    let err = audio_daw::prepare(payload).expect_err("payload must be rejected");
    assert!(
        err.contains(needle),
        "error `{err}` should mention `{needle}`"
    );
    assert_eq!(audio_daw::capture(&app).unwrap(), before);
    assert_eq!(audio_daw::dirty_digest(&app).unwrap(), digest_before);
    assert!(app.daw_workspace().is_none());
}

#[test]
fn constants_match_contract() {
    assert_eq!(DOC_KEY, "audio_daw");
    assert_ne!(DOC_KEY, "daw");
    assert_eq!(FORMAT_TAG, "broadsword.audio_daw");
    assert_eq!(FORMAT_VERSION, 1);
    assert_eq!(MAX_PAYLOAD_BYTES, 4 * 1024 * 1024);
    assert_eq!((MIN_BPM, MAX_BPM), (20.0, 300.0));
}

#[test]
fn default_app_captures_none_and_has_none_digest() {
    let app = DesktopStudioApp::new_cpu_preview();
    assert_eq!(audio_daw::capture(&app).expect("capture default"), None);
    assert_eq!(audio_daw::dirty_digest(&app).expect("digest default"), None);
}

#[test]
fn transient_playback_state_does_not_dirty_the_document() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    let audio = &mut app.workspace.interactive.audio;
    audio.toggle_play();
    audio.advance(0.5);
    audio.last_wav_bytes = 1234;
    audio.last_peak = 0.5;
    assert_eq!(audio_daw::capture(&app).unwrap(), None);
    assert_eq!(audio_daw::dirty_digest(&app).unwrap(), None);
}

#[test]
fn each_authored_pattern_field_dirties_the_document() {
    let edits: [fn(&mut AudioPatternState); 7] = [
        |a| a.bpm = 121.0,
        |a| a.toggle_stereo_export(),
        |a| a.toggle_step(1, 0),
        |a| a.toggle_track_mute(0),
        |a| a.adjust_track_gain(2, -0.5),
        |a| a.select_next_track(),
        |a| {
            a.cycle_master_fx();
        },
    ];
    let mut digests = Vec::new();
    for edit in edits {
        let mut app = DesktopStudioApp::new_cpu_preview();
        edit(&mut app.workspace.interactive.audio);
        let digest = audio_daw::dirty_digest(&app)
            .unwrap()
            .expect("edited pattern must have a digest");
        assert_eq!(digest.len(), 64);
        assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(audio_daw::capture(&app).unwrap().is_some());
        digests.push(digest);
    }
    digests.sort();
    digests.dedup();
    assert_eq!(digests.len(), 7, "every field must change the digest");
}

#[test]
fn pattern_roundtrip_is_exact_and_deterministic() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    mutate_pattern(&mut app);
    let (payload, prepared) = session_roundtrip(&app);
    assert_eq!(
        audio_daw::capture(&app).unwrap().as_deref(),
        Some(&*payload)
    );
    assert!(prepared.daw_v2().is_none());
    assert_eq!(prepared.pattern().bpm, 97.5);
    assert_eq!(prepared.pattern().master_fx, AudioMasterFx::WarmDrive);

    let mut fresh = DesktopStudioApp::new_cpu_preview();
    audio_daw::install(&mut fresh, prepared);
    assert_pattern_eq(
        &fresh.workspace.interactive.audio,
        &app.workspace.interactive.audio,
    );
    assert_eq!(audio_daw::capture(&fresh).unwrap(), Some(payload));
    assert_eq!(
        audio_daw::dirty_digest(&fresh).unwrap(),
        audio_daw::dirty_digest(&app).unwrap()
    );
    assert!(fresh.daw_workspace().is_none());
}

#[test]
fn full_daw_v2_roundtrip_restores_exact_state_into_fresh_app() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    mutate_pattern(&mut app);
    open_daw_with_content(&mut app);
    let (payload, prepared) = session_roundtrip(&app);

    let daw_doc = prepared.daw_v2().expect("DAW v2 section");
    assert_eq!(daw_doc.bpm(), 132.25);
    let names: Vec<_> = daw_doc.tracks().iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["Take_1", "Keys_1"]);
    let take = &daw_doc.tracks()[0];
    assert!(!take.midi && take.mute && take.pan == -0.25 && take.notes == 0);
    let keys = &daw_doc.tracks()[1];
    assert!(keys.midi && !keys.mute && keys.pan == 0.5 && keys.notes == 2);
    assert_eq!(keys.gain_points, 0);
    assert!(daw_doc.inserts().is_empty());
    let source_ws = app.daw_workspace().unwrap();
    assert_eq!(
        daw_doc.project_bytes(),
        source_ws.save_daw_bytes().unwrap().as_slice()
    );

    let mut fresh = DesktopStudioApp::new_cpu_preview();
    let studio_before = fresh.active_studio;
    let mode_before = fresh.workspace.active_mode;
    let status_before = fresh.mode_status.clone();
    assert_ne!(studio_before, StudioId::Audio);
    audio_daw::install(&mut fresh, prepared);

    // Installation must not switch the user's studio, mode or status line.
    assert_eq!(fresh.active_studio, studio_before);
    assert_eq!(fresh.workspace.active_mode, mode_before);
    assert_eq!(fresh.mode_status, status_before);

    assert_pattern_eq(
        &fresh.workspace.interactive.audio,
        &app.workspace.interactive.audio,
    );
    let ws = fresh.daw_workspace().expect("DAW v2 restored");
    assert!(!ws.dirty(), "a freshly loaded DAW must not be dirty");
    assert_eq!(ws.bpm(), 132.25);
    assert_eq!(ws.track_names(), source_ws.track_names());
    assert_eq!(ws.midi_track_count(), 1);
    assert_eq!(
        ws.save_daw_bytes().unwrap(),
        source_ws.save_daw_bytes().unwrap()
    );
    let ui = &fresh.workspace.interactive.daw_ui;
    assert!(ui.active);
    assert_eq!((ui.track_count, ui.midi_track_count), (2, 1));

    assert_eq!(audio_daw::capture(&fresh).unwrap(), Some(payload));
    assert_eq!(
        audio_daw::dirty_digest(&fresh).unwrap(),
        audio_daw::dirty_digest(&app).unwrap()
    );
}

#[test]
fn install_replaces_an_already_open_daw_workspace() {
    let mut source = DesktopStudioApp::new_cpu_preview();
    open_daw_with_content(&mut source);
    let (payload, prepared) = session_roundtrip(&source);

    let mut target = DesktopStudioApp::new_cpu_preview();
    target.select_studio(StudioId::Audio);
    target.open_daw_workspace().unwrap().set_bpm(60.0).unwrap();
    audio_daw::install(&mut target, prepared);
    assert_eq!(target.active_studio, StudioId::Audio);
    assert_eq!(target.workspace.active_mode, StudioMode::Audio);
    assert_eq!(target.daw_workspace().unwrap().bpm(), 132.25);
    assert_eq!(audio_daw::capture(&target).unwrap(), Some(payload));
}

#[test]
fn install_without_daw_section_closes_open_daw_workspace() {
    let mut source = DesktopStudioApp::new_cpu_preview();
    mutate_pattern(&mut source);
    let (payload, prepared) = session_roundtrip(&source);

    let mut target = DesktopStudioApp::new_cpu_preview();
    open_daw_with_content(&mut target);
    audio_daw::install(&mut target, prepared);
    assert!(target.daw_workspace().is_none());
    assert!(!target.workspace.interactive.daw_ui.active);
    assert_eq!(target.active_studio, StudioId::Audio);
    assert_eq!(audio_daw::capture(&target).unwrap(), Some(payload));
}

#[test]
fn open_blank_daw_workspace_is_captured() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    app.open_daw_workspace().unwrap();
    let (_, prepared) = session_roundtrip(&app);
    let daw_doc = prepared.daw_v2().expect("open DAW must be persisted");
    assert!(daw_doc.tracks().is_empty());
}

#[test]
fn reset_restores_defaults_and_capture_returns_none() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    mutate_pattern(&mut app);
    open_daw_with_content(&mut app);
    assert!(audio_daw::capture(&app).unwrap().is_some());

    audio_daw::reset(&mut app);
    assert_pattern_eq(
        &app.workspace.interactive.audio,
        &AudioPatternState::default(),
    );
    assert!(app.daw_workspace().is_none());
    assert!(!app.workspace.interactive.daw_ui.active);
    assert_eq!(app.active_studio, StudioId::Audio);
    assert_eq!(audio_daw::capture(&app).unwrap(), None);
    assert_eq!(audio_daw::dirty_digest(&app).unwrap(), None);

    // Reset on an already-default app is a no-op.
    let mut fresh = DesktopStudioApp::new_cpu_preview();
    let studio = fresh.active_studio;
    audio_daw::reset(&mut fresh);
    assert_eq!(fresh.active_studio, studio);
    assert_eq!(audio_daw::capture(&fresh).unwrap(), None);
}

#[test]
fn capture_rejects_out_of_range_live_state() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.workspace.interactive.audio.bpm = f32::NAN;
    assert!(audio_daw::capture(&app).unwrap_err().contains("bpm"));
    assert!(audio_daw::dirty_digest(&app).is_err());
    app.workspace.interactive.audio.bpm = 120.0;
    app.workspace.interactive.audio.track_gain[0] = MAX_TRACK_GAIN + 0.5;
    assert!(audio_daw::capture(&app).unwrap_err().contains("gain"));
}

#[test]
fn rejects_malformed_truncated_and_oversized_payloads() {
    let payload = full_payload();
    assert_rejected("", "empty");
    assert_rejected(&payload[..payload.len() / 2], "malformed");
    assert_rejected(&payload[..payload.len() - 1], "malformed");
    assert_rejected("[]", "must be a JSON object");
    assert_rejected(&format!("{payload}x"), "malformed");
    let oversized = " ".repeat(MAX_PAYLOAD_BYTES + 1);
    assert_rejected(&oversized, "exceeds limit");
}

#[test]
fn rejects_unknown_and_missing_fields() {
    let payload = full_payload();
    assert_rejected(
        &edit_json(&payload, |r| {
            r.insert("extra".into(), JsonValue::Bool(true));
        }),
        "unknown field `extra`",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            pattern(r).insert("swing".into(), JsonValue::Int(1));
        }),
        "unknown field `swing`",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            pattern_track(r, 1).insert("solo".into(), JsonValue::Bool(true));
        }),
        "unknown field `solo`",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            daw(r).insert("transport".into(), JsonValue::Null);
        }),
        "unknown field `transport`",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            daw_track(r, 0).insert("send".into(), JsonValue::Null);
        }),
        "unknown field `send`",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            r.remove("daw_v2");
        }),
        "missing required field `daw_v2`",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            pattern(r).remove("bpm");
        }),
        "missing required field `bpm`",
    );
}

#[test]
fn rejects_wrong_format_version_and_sample_rate() {
    let payload = full_payload();
    assert_rejected(
        &edit_json(&payload, |r| {
            r.insert(
                "format".into(),
                JsonValue::String("broadsword.eda_board".into()),
            );
        }),
        "unsupported audio_daw format",
    );
    for version in [0, 2] {
        assert_rejected(
            &edit_json(&payload, |r| {
                r.insert("version".into(), JsonValue::Int(version));
            }),
            "unsupported audio_daw version",
        );
    }
    assert_rejected(
        &edit_json(&payload, |r| {
            r.insert("version".into(), JsonValue::String("1".into()));
        }),
        "version",
    );
    for rate in [44_100, 96_000, 0] {
        assert_rejected(
            &edit_json(&payload, |r| {
                r.insert("sample_rate".into(), JsonValue::Int(rate));
            }),
            "sample_rate",
        );
    }
}

#[test]
fn rejects_non_finite_and_out_of_range_bpm() {
    let payload = full_payload();
    // JSON has no NaN/Inf literals; overflowing exponents must not sneak in as Inf.
    for bad in ["NaN", "Infinity", "-Infinity", "1e999", "-1e999"] {
        let text = edit_json(&payload, |r| {
            pattern(r).insert("bpm".into(), JsonValue::Float(4242.25));
        })
        .replace("4242.25", bad);
        let err = audio_daw::prepare(&text).expect_err("non-finite bpm must fail");
        assert!(err.contains("malformed") || err.contains("bpm"), "{err}");
    }
    for bpm in [19.5, 300.5, -120.0, 0.0] {
        assert_rejected(
            &edit_json(&payload, |r| {
                pattern(r).insert("bpm".into(), JsonValue::Float(bpm));
            }),
            "pattern.bpm",
        );
        assert_rejected(
            &edit_json(&payload, |r| {
                daw(r).insert("bpm".into(), JsonValue::Float(bpm));
            }),
            "daw_v2.bpm",
        );
    }
    assert_rejected(
        &edit_json(&payload, |r| {
            pattern(r).insert("bpm".into(), JsonValue::String("120".into()));
        }),
        "finite number",
    );
    // Not exactly representable as the live f32 tempo.
    assert_rejected(
        &edit_json(&payload, |r| {
            pattern(r).insert("bpm".into(), JsonValue::Float(120.1));
        }),
        "not representable as f32",
    );
    // Boundaries are accepted.
    for bpm in [MIN_BPM, MAX_BPM] {
        let text = edit_json(&payload, |r| {
            pattern(r).insert("bpm".into(), JsonValue::Float(bpm));
            daw(r).insert("bpm".into(), JsonValue::Float(bpm));
        });
        audio_daw::prepare(&text).expect("boundary bpm accepted");
    }
}

#[test]
fn rejects_bad_gain_pan_and_pattern_shape() {
    let payload = full_payload();
    for gain in [-0.25, 1.75, 1e300] {
        assert_rejected(
            &edit_json(&payload, |r| {
                pattern_track(r, 2).insert("gain".into(), JsonValue::Float(gain));
            }),
            "gain",
        );
    }
    let text = edit_json(&payload, |r| {
        pattern_track(r, 2).insert("gain".into(), JsonValue::Float(4242.25));
    })
    .replace("4242.25", "1e999");
    assert!(audio_daw::prepare(&text).is_err());
    for pan in [-1.5, 1.25] {
        assert_rejected(
            &edit_json(&payload, |r| {
                daw_track(r, 0).insert("pan".into(), JsonValue::Float(pan));
            }),
            "pan",
        );
    }
    assert_rejected(
        &edit_json(&payload, |r| {
            pattern(r).insert("selected_track".into(), JsonValue::Int(4));
        }),
        "selected_track",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            pattern(r).insert("master_fx".into(), JsonValue::String("Warm".into()));
        }),
        "master_fx",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            pattern_track(r, 0).insert("steps".into(), JsonValue::String("1".repeat(15)));
        }),
        "steps",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            pattern_track(r, 0).insert("steps".into(), JsonValue::String("2".repeat(16)));
        }),
        "invalid character",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            arr(pattern(r).get_mut("tracks").unwrap()).pop();
        }),
        "track count",
    );
}

#[test]
fn rejects_bad_track_and_clip_names() {
    let payload = full_payload();
    for name in ["", "   ", "BAD\u{7}", "LED"] {
        assert_rejected(
            &edit_json(&payload, |r| {
                pattern_track(r, 0).insert("name".into(), JsonValue::String(name.into()));
            }),
            "pattern.tracks[0].name",
        );
    }
    let long = "x".repeat(MAX_NAME_BYTES + 1);
    for name in ["", "\t", long.as_str()] {
        assert_rejected(
            &edit_json(&payload, |r| {
                daw_track(r, 1).insert("name".into(), JsonValue::String(name.into()));
            }),
            "daw_v2.tracks[1].name",
        );
    }
    assert_rejected(
        &edit_json(&payload, |r| {
            daw_track(r, 1).insert("name".into(), JsonValue::String("Take_1".into()));
        }),
        "duplicate",
    );
}

#[test]
fn rejects_daw_metadata_that_disagrees_with_project_bytes() {
    let payload = full_payload();
    assert_rejected(
        &edit_json(&payload, |r| {
            daw_track(r, 0).insert("mute".into(), JsonValue::Bool(false));
        }),
        "track metadata does not match",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            daw_track(r, 1).insert("notes".into(), JsonValue::Int(3));
        }),
        "track metadata does not match",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            daw_track(r, 0).insert("notes".into(), JsonValue::Int(1));
        }),
        "audio track cannot have notes",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            daw_track(r, 1).insert("kind".into(), JsonValue::String("bus".into()));
        }),
        "kind",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            arr(daw(r).get_mut("tracks").unwrap()).pop();
        }),
        "track metadata does not match",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            let mut insert = BTreeMap::new();
            insert.insert("track".into(), JsonValue::String("Take_1".into()));
            insert.insert(
                "plugin_id".into(),
                JsonValue::String("com.example.eq".into()),
            );
            arr(daw(r).get_mut("inserts").unwrap()).push(JsonValue::Object(insert));
        }),
        "insert metadata does not match",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            let tracks = arr(daw(r).get_mut("tracks").unwrap());
            let first = tracks[0].clone();
            tracks.resize(MAX_DAW_TRACKS + 1, first);
        }),
        "exceeds limit",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            let mut insert = BTreeMap::new();
            insert.insert("track".into(), JsonValue::String("Take_1".into()));
            insert.insert("plugin_id".into(), JsonValue::String("id".into()));
            let inserts = arr(daw(r).get_mut("inserts").unwrap());
            inserts.resize(MAX_DAW_INSERTS + 1, JsonValue::Object(insert));
        }),
        "exceeds limit",
    );
}

#[test]
fn rejects_corrupt_or_non_canonical_project_bytes() {
    let payload = full_payload();
    let hex = |r: &mut BTreeMap<String, JsonValue>| -> String {
        daw(r)
            .get("project_hex")
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_rejected(
        &edit_json(&payload, |r| {
            let h = hex(r);
            daw(r).insert(
                "project_hex".into(),
                JsonValue::String(h[..h.len() - 1].into()),
            );
        }),
        "even-length hex",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            let h = hex(r).to_uppercase();
            daw(r).insert("project_hex".into(), JsonValue::String(h));
        }),
        "lowercase hex",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            let h = hex(r);
            daw(r).insert(
                "project_hex".into(),
                JsonValue::String(h[..h.len() / 2].into()),
            );
        }),
        "invalid audio_daw DAW v2 project",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            daw(r).insert("project_hex".into(), JsonValue::String("00".repeat(32)));
        }),
        "invalid audio_daw DAW v2 project",
    );
    assert_rejected(
        &edit_json(&payload, |r| {
            daw(r).insert("project_hex".into(), JsonValue::String(String::new()));
        }),
        "even-length hex",
    );
}

#[test]
fn failed_prepare_leaves_installed_state_untouched() {
    // A populated app with an open DAW keeps its exact digest when a bad
    // document is prepared (the caller never reaches `install`).
    let mut app = DesktopStudioApp::new_cpu_preview();
    mutate_pattern(&mut app);
    open_daw_with_content(&mut app);
    let digest = audio_daw::dirty_digest(&app).unwrap();
    let payload = audio_daw::capture(&app).unwrap().unwrap();
    let tampered = edit_json(&payload, |r| {
        daw(r).insert("bpm".into(), JsonValue::Float(301.0));
    });
    assert!(audio_daw::prepare(&tampered).is_err());
    assert_eq!(audio_daw::dirty_digest(&app).unwrap(), digest);
    assert_eq!(app.daw_workspace().unwrap().bpm(), 132.25);
}
