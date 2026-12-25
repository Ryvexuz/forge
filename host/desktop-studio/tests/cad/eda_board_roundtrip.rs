//! Integration tests for IW2-C `project_docs::eda_board` two-phase persistence.

use desktop_studio::DesktopStudioApp;
use desktop_studio::eda_board_doc::EdaBoardDocument;
use desktop_studio::project_docs::eda_board::{
    self, DOC_KEY, FORMAT_TAG, MAX_PAYLOAD_BYTES,
};
use desktop_studio::studio_shell::EdaStudioState;

fn assert_eda_eq(actual: &EdaStudioState, expected: &EdaStudioState) {
    assert_eq!(actual.width, expected.width);
    assert_eq!(actual.height, expected.height);
    assert_eq!(actual.active_layer, expected.active_layer);
    assert_eq!(actual.top_copper, expected.top_copper);
    assert_eq!(actual.bottom_copper, expected.bottom_copper);
    assert_eq!(actual.drc_violations, expected.drc_violations);
    assert_eq!(actual.drc_summary, expected.drc_summary);
    assert_eq!(actual.drc_engine, expected.drc_engine);
    assert_eq!(actual.last_gerber_bytes, expected.last_gerber_bytes);
    assert_eq!(actual.pads.len(), expected.pads.len());
    for (a, b) in actual.pads.iter().zip(&expected.pads) {
        assert_eq!((a.x, a.y, a.net, &a.label), (b.x, b.y, b.net, &b.label));
    }
}

#[test]
fn doc_key_is_distinct_from_legacy_eda_key() {
    assert_eq!(DOC_KEY, "eda_board");
    assert_ne!(DOC_KEY, "eda");
}

#[test]
fn default_app_captures_none_and_has_none_digest() {
    let app = DesktopStudioApp::new_cpu_preview();
    assert_eq!(eda_board::capture(&app).expect("capture default"), None);
    assert_eq!(
        eda_board::dirty_digest(&app).expect("digest default"),
        None
    );
}

#[test]
fn full_roundtrip_preserves_copper_layer_drc_and_board_doc() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    let eda = &mut app.workspace.interactive.eda;
    // Mirror studio_smoke_matrix::run_eda edits plus bottom copper & DRC metadata.
    eda.toggle_layer();
    let expected_layer = eda.active_layer;
    let trace_idx = 3 * eda.width + 4;
    assert!(eda.toggle_trace(4, 3));
    let expected_trace = eda.top_copper[trace_idx];
    // Also place a bottom-layer trace on layer 1 (currently active) and edge violation.
    assert!(eda.toggle_trace(0, 5));
    let _ = eda.run_drc();
    eda.last_gerber_bytes = 2048;

    let board_doc = EdaBoardDocument::reference_regulator_sensor_board()
        .expect("reference_regulator_sensor_board");
    let expected_bspcb2 = board_doc.encode_bspcb2().expect("encode reference board");
    let expected_eda = app.workspace.interactive.eda.clone();
    app.set_eda_board_doc(Some(board_doc));

    let payload = eda_board::capture(&app)
        .expect("capture full state")
        .expect("edited EDA must capture Some");
    let payload_again = eda_board::capture(&app)
        .expect("second capture")
        .expect("must capture Some");
    assert_eq!(payload, payload_again, "capture must be deterministic");

    let prepared = eda_board::prepare(&payload).expect("prepare valid payload");
    assert_eda_eq(prepared.eda_state(), &expected_eda);
    assert!(prepared.board_doc().is_some());

    let mut reopened = DesktopStudioApp::new_cpu_preview();
    eda_board::install(&mut reopened, prepared);

    let got = &reopened.workspace.interactive.eda;
    // Explicit checks matching studio_smoke_matrix::run_eda
    let copper_survived =
        got.active_layer == expected_layer && got.top_copper[trace_idx] == expected_trace;
    let board_survived = reopened.eda_board_doc().is_some();
    assert!(copper_survived, "copper_survived must be true");
    assert!(board_survived, "board_survived must be true");

    assert_eda_eq(got, &expected_eda);
    let restored_doc = reopened.eda_board_doc().expect("restored board doc");
    assert_eq!(
        restored_doc.encode_bspcb2().expect("re-encode"),
        expected_bspcb2
    );
    assert_eq!(restored_doc.name, "sensor_ldo_rev1");
    assert_eq!(restored_doc.schematic.components.len(), 6);
    assert_eq!(restored_doc.schematic.nets.len(), 7);
    assert_eq!(restored_doc.board.placements.len(), 6);
    assert_eq!(restored_doc.board.mounting_holes.len(), 4);

    assert_eq!(
        eda_board::dirty_digest(&reopened).expect("reopened digest"),
        eda_board::dirty_digest(&app).expect("orig digest")
    );
    assert_eq!(
        eda_board::capture(&reopened).expect("re-capture").as_deref(),
        Some(payload.as_str())
    );
}

#[test]
fn copper_only_edit_roundtrips_without_board_doc() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    let eda = &mut app.workspace.interactive.eda;
    assert!(eda.toggle_trace(5, 4));
    eda.toggle_layer();
    assert!(eda.toggle_trace(6, 5));
    eda.apply_real_drc_report(3, "eda_pcb_real");
    let expected_eda = app.workspace.interactive.eda.clone();
    assert!(app.eda_board_doc().is_none());

    let payload = eda_board::capture(&app)
        .expect("capture copper-only")
        .expect("copper edit must capture Some");
    let prepared = eda_board::prepare(&payload).expect("prepare copper-only");
    assert!(prepared.board_doc().is_none());

    let mut reopened = DesktopStudioApp::new_cpu_preview();
    eda_board::install(&mut reopened, prepared);
    assert_eda_eq(&reopened.workspace.interactive.eda, &expected_eda);
    assert!(reopened.eda_board_doc().is_none());
}

#[test]
fn board_doc_only_edit_roundtrips_with_default_interactive_eda() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    let default_eda = app.workspace.interactive.eda.clone();
    let board_doc = EdaBoardDocument::reference_regulator_sensor_board()
        .expect("reference_regulator_sensor_board");
    let expected_bspcb2 = board_doc.encode_bspcb2().expect("encode reference board");
    app.set_eda_board_doc(Some(board_doc));

    let payload = eda_board::capture(&app)
        .expect("capture board-doc-only")
        .expect("board doc must capture Some");
    let prepared = eda_board::prepare(&payload).expect("prepare board-doc-only");
    assert_eda_eq(prepared.eda_state(), &default_eda);

    let mut reopened = DesktopStudioApp::new_cpu_preview();
    eda_board::install(&mut reopened, prepared);
    assert_eda_eq(&reopened.workspace.interactive.eda, &default_eda);
    assert_eq!(
        reopened
            .eda_board_doc()
            .expect("restored doc")
            .encode_bspcb2()
            .expect("re-encode"),
        expected_bspcb2
    );
}

#[test]
fn reset_clears_copper_edits_and_board_doc() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.workspace.interactive.eda.toggle_layer();
    assert!(app.workspace.interactive.eda.toggle_trace(4, 3));
    app.workspace.interactive.eda.last_gerber_bytes = 512;
    let board_doc = EdaBoardDocument::reference_regulator_sensor_board()
        .expect("reference_regulator_sensor_board");
    app.set_eda_board_doc(Some(board_doc));
    assert!(eda_board::capture(&app).expect("capture dirty").is_some());
    assert!(eda_board::dirty_digest(&app).expect("digest dirty").is_some());

    eda_board::reset(&mut app);
    assert_eda_eq(&app.workspace.interactive.eda, &EdaStudioState::default());
    assert!(app.eda_board_doc().is_none());
    assert_eq!(eda_board::capture(&app).expect("capture after reset"), None);
    assert_eq!(
        eda_board::dirty_digest(&app).expect("digest after reset"),
        None
    );
}

#[test]
fn invalid_payloads_fail_closed_without_mutating_existing_app() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.workspace.interactive.eda.toggle_layer();
    assert!(app.workspace.interactive.eda.toggle_trace(4, 3));
    let board_doc = EdaBoardDocument::reference_regulator_sensor_board()
        .expect("reference_regulator_sensor_board");
    app.set_eda_board_doc(Some(board_doc));

    let valid = eda_board::capture(&app)
        .expect("capture valid")
        .expect("valid payload");
    let before_eda = app.workspace.interactive.eda.clone();
    let before_bspcb2 = app
        .eda_board_doc()
        .expect("before doc")
        .encode_bspcb2()
        .expect("encode before");

    assert!(eda_board::prepare(&valid).is_ok());

    // Empty, malformed, truncated, trailing junk, duplicate keys.
    assert!(eda_board::prepare("").is_err());
    assert!(eda_board::prepare("not json").is_err());
    assert!(eda_board::prepare(&valid[..valid.len() / 2]).is_err());
    assert!(eda_board::prepare(&format!("{valid} trailing")).is_err());
    assert!(
        eda_board::prepare(r#"{"format":"broadsword.eda_board","format":"broadsword.eda_board"}"#)
            .is_err()
    );

    // Oversized payload.
    let oversized = " ".repeat(MAX_PAYLOAD_BYTES + 1);
    assert!(eda_board::prepare(&oversized).is_err());

    let must_reject = |label: &str, mutated: String| {
        assert_ne!(
            mutated, valid,
            "mutation `{label}` must differ from valid payload"
        );
        assert!(
            eda_board::prepare(&mutated).is_err(),
            "mutation `{label}` must fail closed"
        );
    };

    // Wrong format, wrong version, unknown field.
    must_reject(
        "wrong_format",
        valid.replace(FORMAT_TAG, "broadsword.wrong"),
    );
    must_reject("version_2", valid.replace("\"version\":1", "\"version\":2"));
    must_reject("version_0", valid.replace("\"version\":1", "\"version\":0"));
    must_reject(
        "extra_root_field",
        valid.replace("\"version\":1", "\"version\":1,\"extra\":true"),
    );

    // Mismatched grid dimensions.
    must_reject("width_mismatch", valid.replace("\"width\":16", "\"width\":15"));
    must_reject(
        "height_mismatch",
        valid.replace("\"height\":10", "\"height\":11"),
    );
    must_reject("zero_width", valid.replace("\"width\":16", "\"width\":0"));

    // Invalid active_layer values.
    must_reject(
        "layer_2",
        valid.replace("\"active_layer\":1", "\"active_layer\":2"),
    );
    must_reject(
        "layer_neg",
        valid.replace("\"active_layer\":1", "\"active_layer\":-1"),
    );
    must_reject(
        "layer_float",
        valid.replace("\"active_layer\":1", "\"active_layer\":1.5"),
    );

    // Invalid copper bit character and wrong bitstring length.
    let top_prefix = "\"top_copper\":\"000";
    assert!(valid.contains(top_prefix));
    must_reject(
        "bad_copper_char",
        valid.replacen(top_prefix, "\"top_copper\":\"002", 1),
    );
    must_reject(
        "short_copper",
        valid.replacen(top_prefix, "\"top_copper\":\"00", 1),
    );

    // Corrupt board doc checksum / malformed board doc string.
    must_reject(
        "corrupt_board_doc",
        valid.replace("BSPCB2 BOARD_MM", "BSPCB9 BAD_MAGIC"),
    );
    must_reject(
        "tampered_board_doc",
        valid.replace("sensor_ldo_rev1", "sensor_ldo_tampered"),
    );
    let board_doc_json_val = app
        .eda_board_doc()
        .expect("doc")
        .encode_bspcb2()
        .expect("encode doc");
    let empty_doc_payload = {
        let key = "\"board_doc_bspcb2\":\"";
        let start = valid.find(key).expect("board_doc_bspcb2 string key") + key.len();
        let end = valid.find("\",\"format\"").expect("board_doc_bspcb2 string end");
        assert!(end > start && !board_doc_json_val.is_empty());
        format!("{}{}", &valid[..start], &valid[end..])
    };
    must_reject("empty_board_doc_str", empty_doc_payload);

    // Copper overlapping a pad cell (pad U1.VCC is at (2, 2), index 34).
    let mut copper_on_pad = EdaStudioState::default();
    let pad_idx = 2 * copper_on_pad.width + 2;
    copper_on_pad.top_copper[pad_idx] = true;
    let mut pad_app = DesktopStudioApp::new_cpu_preview();
    pad_app.workspace.interactive.eda = copper_on_pad;
    assert!(eda_board::capture(&pad_app).is_err());

    // Confirm original app was completely untouched by failed prepares.
    assert_eda_eq(&app.workspace.interactive.eda, &before_eda);
    assert_eq!(
        app.eda_board_doc()
            .expect("after doc")
            .encode_bspcb2()
            .expect("encode after"),
        before_bspcb2
    );
}

#[test]
fn dirty_digest_tracks_copper_layer_and_board_doc_changes() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    assert_eq!(eda_board::dirty_digest(&app).expect("default"), None);

    // Copper edit -> Some, deterministic.
    assert!(app.workspace.interactive.eda.toggle_trace(5, 4));
    let d_copper = eda_board::dirty_digest(&app)
        .expect("copper digest")
        .expect("must be Some");
    assert_eq!(
        eda_board::dirty_digest(&app)
            .expect("copper digest 2")
            .expect("must be Some"),
        d_copper
    );

    // Layer edit -> changes digest.
    app.workspace.interactive.eda.toggle_layer();
    let d_layer = eda_board::dirty_digest(&app)
        .expect("layer digest")
        .expect("must be Some");
    assert_ne!(d_layer, d_copper);

    // Board doc added -> changes digest.
    let board_doc = EdaBoardDocument::reference_regulator_sensor_board()
        .expect("reference_regulator_sensor_board");
    app.set_eda_board_doc(Some(board_doc));
    let d_both = eda_board::dirty_digest(&app)
        .expect("both digest")
        .expect("must be Some");
    assert_ne!(d_both, d_layer);

    // Board doc mutated -> changes digest.
    if let Some(doc) = app.eda_board_doc_mut() {
        doc.name = "sensor_ldo_rev2".to_string();
    }
    let d_both_mod = eda_board::dirty_digest(&app)
        .expect("both mod digest")
        .expect("must be Some");
    assert_ne!(d_both_mod, d_both);

    // Reset -> None.
    eda_board::reset(&mut app);
    assert_eq!(eda_board::dirty_digest(&app).expect("after reset"), None);
}

fn make_dirty_app() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.workspace.interactive.eda.toggle_layer();
    assert!(app.workspace.interactive.eda.toggle_trace(4, 3));
    let board_doc = EdaBoardDocument::reference_regulator_sensor_board()
        .expect("reference_regulator_sensor_board");
    app.set_eda_board_doc(Some(board_doc));
    app
}

fn assert_app_unmutated(
    app: &DesktopStudioApp,
    before_eda: &EdaStudioState,
    before_bspcb2: &str,
) {
    assert_eda_eq(&app.workspace.interactive.eda, before_eda);
    assert_eq!(
        app.eda_board_doc()
            .expect("board doc must remain present")
            .encode_bspcb2()
            .expect("encode after"),
        before_bspcb2
    );
}

fn interactive_payload(
    width: usize,
    height: usize,
    top_copper: &str,
    bottom_copper: &str,
    pads_json: &str,
) -> String {
    format!(
        r#"{{"board_doc_bspcb2":null,"format":"{FORMAT_TAG}","interactive":{{"active_layer":0,"bottom_copper":"{bottom_copper}","drc_engine":"16x10_grid_clearance","drc_summary":"16x10 GRID DRC: 0 ERR","drc_violations":0,"height":{height},"last_gerber_bytes":0,"pads":{pads_json},"top_copper":"{top_copper}","width":{width}}},"version":1}}"#
    )
}

const STANDARD_PADS_JSON: &str = r#"[{"label":"U1.VCC","net":1,"x":2,"y":2},{"label":"J1.VCC","net":1,"x":13,"y":2},{"label":"U1.GND","net":2,"x":2,"y":7},{"label":"J1.GND","net":2,"x":13,"y":7}]"#;

#[test]
fn prepare_rejects_1x1_grid_without_mutating_app() {
    let app = make_dirty_app();
    let before_eda = app.workspace.interactive.eda.clone();
    let before_bspcb2 = app
        .eda_board_doc()
        .expect("before doc")
        .encode_bspcb2()
        .expect("encode before");

    let payload = interactive_payload(1, 1, "0", "0", "[]");
    assert!(
        eda_board::prepare(&payload).is_err(),
        "prepare must reject 1x1 grid"
    );
    assert_app_unmutated(&app, &before_eda, &before_bspcb2);
}

#[test]
fn prepare_rejects_20x20_grid_without_mutating_app() {
    let app = make_dirty_app();
    let before_eda = app.workspace.interactive.eda.clone();
    let before_bspcb2 = app
        .eda_board_doc()
        .expect("before doc")
        .encode_bspcb2()
        .expect("encode before");

    let zeros = "0".repeat(20 * 20);
    let payload = interactive_payload(20, 20, &zeros, &zeros, STANDARD_PADS_JSON);
    assert!(
        eda_board::prepare(&payload).is_err(),
        "prepare must reject 20x20 grid"
    );
    assert_app_unmutated(&app, &before_eda, &before_bspcb2);
}

#[test]
fn prepare_rejects_moved_pads_without_mutating_app() {
    let app = make_dirty_app();
    let before_eda = app.workspace.interactive.eda.clone();
    let before_bspcb2 = app
        .eda_board_doc()
        .expect("before doc")
        .encode_bspcb2()
        .expect("encode before");

    let zeros = "0".repeat(16 * 10);
    let moved_pads = STANDARD_PADS_JSON.replace(r#""x":2,"y":2"#, r#""x":3,"y":3"#);
    assert_ne!(moved_pads, STANDARD_PADS_JSON);
    let payload = interactive_payload(16, 10, &zeros, &zeros, &moved_pads);
    assert!(
        eda_board::prepare(&payload).is_err(),
        "prepare must reject moved pads"
    );
    assert_app_unmutated(&app, &before_eda, &before_bspcb2);
}

#[test]
fn prepare_rejects_copper_on_pad_cell_without_mutating_app() {
    let app = make_dirty_app();
    let before_eda = app.workspace.interactive.eda.clone();
    let before_bspcb2 = app
        .eda_board_doc()
        .expect("before doc")
        .encode_bspcb2()
        .expect("encode before");

    let zeros = "0".repeat(16 * 10);
    // U1.VCC is at (2, 2) -> cell index 34.
    let mut top_on_pad = zeros.clone().into_bytes();
    top_on_pad[2 * 16 + 2] = b'1';
    let top_payload = interactive_payload(
        16,
        10,
        std::str::from_utf8(&top_on_pad).expect("utf8"),
        &zeros,
        STANDARD_PADS_JSON,
    );
    assert!(
        eda_board::prepare(&top_payload).is_err(),
        "prepare must reject top copper on pad cell"
    );
    assert_app_unmutated(&app, &before_eda, &before_bspcb2);

    // J1.GND is at (13, 7) -> cell index 125.
    let mut bottom_on_pad = zeros.clone().into_bytes();
    bottom_on_pad[7 * 16 + 13] = b'1';
    let bottom_payload = interactive_payload(
        16,
        10,
        &zeros,
        std::str::from_utf8(&bottom_on_pad).expect("utf8"),
        STANDARD_PADS_JSON,
    );
    assert!(
        eda_board::prepare(&bottom_payload).is_err(),
        "prepare must reject bottom copper on pad cell"
    );
    assert_app_unmutated(&app, &before_eda, &before_bspcb2);
}
