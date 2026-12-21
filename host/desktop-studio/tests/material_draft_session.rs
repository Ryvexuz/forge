//! Tests for `src/material_graph_session.rs` (`capture_with_draft` / `restore_draft`)
//! included via `#[path]` before `IW4-wire` declares the module in `lib.rs`.

#[path = "../src/material_graph_session.rs"]
mod material_graph_session_under_test;
mod scratch;

use asset_db::sha256_hex;
use desktop_studio::{
    DesktopStudioApp as App, ProceduralTextureGraph, StudioSessionData,
};
use material_graph_session_under_test::{
    DRAFT_HEADER, MAX_DRAFT_BYTES, capture_with_draft, capture_with_draft_text, restore_draft,
    restore_optional_draft, validate_draft_text,
};
use nodegraph::graph::NodeId;
use std::{fs, path::PathBuf};

fn scratch_dir(label: &str) -> PathBuf {
    scratch::create_dir(foundation::native::resolve_scratch_dir(None), label)
}

#[test]
fn draft_capture_and_restore_round_trips_byte_identically() {
    let dir = scratch_dir("iw4h-draft-roundtrip");
    let mut app = App::new_cpu_preview();
    app.set_material_library_dir(&dir);

    let draft_text = concat!(
        "schema=1\nkind=graph\nnodes\n",
        "0,image.gradient,0,0,width=64;height=64\n",
        "1,image.solid,212,0,width=64;height=64;value=0.4\n",
        "2,image.blend,424,0,factor=0.6\n",
        "edges\n",
        "0.out,2.a\n",
    );
    let draft_doc = ProceduralTextureGraph::open_graph_in_dir(draft_text, &dir).unwrap();
    let canonical_draft = draft_doc.write().unwrap();

    let base = app.capture_session();
    let envelope = capture_with_draft(&base, &draft_doc, &dir).unwrap();
    assert!(envelope.starts_with(DRAFT_HEADER), "{envelope}");

    // Restored draft text and re-captured envelope must be byte-identical.
    let (restored_session, restored_doc) = restore_draft(&envelope, &dir).unwrap();
    assert_eq!(restored_doc.write().unwrap(), canonical_draft);
    assert_eq!(restored_session.to_text(), envelope);

    // Must be accepted identically by `StudioSessionData::from_text_in` and `App::load_session_from_path`.
    let parsed_via_session = StudioSessionData::from_text_in(&envelope, &dir).unwrap();
    assert_eq!(parsed_via_session.to_text(), envelope);

    let file = dir.join("unassigned.bssession");
    fs::write(&file, &envelope).unwrap();
    let mut reopened = App::new_cpu_preview();
    reopened.load_session_from_path(&file).unwrap();
    let live_draft = reopened
        .run_script_text("query graph")
        .unwrap()
        .queries
        .remove(0)
        .1;
    assert_eq!(live_draft, canonical_draft);

    // Loading another project while the restored live draft is open must stay refused.
    let other_file = dir.join("other.bssession");
    fs::write(&other_file, base.to_text()).unwrap();
    assert!(
        reopened.load_session_from_path(&other_file).is_err(),
        "loading a project while a live draft is open must stay refused"
    );
}

#[test]
fn draft_round_trip_supports_linked_groups_and_studio_docs_envelope() {
    let dir = scratch_dir("iw4h-draft-linked-v6");
    let mut author = App::new_cpu_preview();
    author.set_material_library_dir(&dir);
    author
        .run_script_text(
            "graph_new
             graph_add image.solid 0 0 0.3
             graph_add image.invert 200 0
             graph_connect 0 1 a",
        )
        .unwrap();
    author.save_material_group("chip", &[NodeId(0), NodeId(1)]).unwrap();

    // Build an unassigned draft referencing `asset/chip.bsg`.
    let mut host = App::new_cpu_preview();
    host.set_material_library_dir(&dir);
    host.run_script_text("graph_new\ngraph_add image.blend 400 0 0.5")
        .unwrap();
    host.insert_linked_material_group("chip", None).unwrap();
    let draft_text = host
        .run_script_text("query graph")
        .unwrap()
        .queries
        .remove(0)
        .1;
    assert!(draft_text.contains("asset/chip.bsg"), "{draft_text}");

    let mut base = host.capture_session();
    base.set_studio_doc("notes", "hello studio\n".to_string())
        .unwrap();

    let envelope = capture_with_draft_text(&base, &draft_text, &dir).unwrap();
    assert!(envelope.starts_with("BSSESSION 6\n"), "{envelope}");
    assert!(envelope.contains(DRAFT_HEADER), "{envelope}");

    let (restored, doc) = restore_draft(&envelope, &dir).unwrap();
    assert_eq!(restored.studio_doc("notes"), Some("hello studio\n"));
    assert_eq!(doc.write().unwrap(), draft_text);
    assert_eq!(restored.to_text(), envelope);
}

#[test]
fn corrupt_or_malformed_draft_payloads_fail_closed() {
    let dir = scratch_dir("iw4h-draft-corrupt");
    let app = App::new_cpu_preview();
    let base = app.capture_session();
    let draft_text = "schema=1\nkind=graph\nnodes\n0,image.solid,0,0,width=64;height=64;value=0.5\nedges\n";
    let draft_doc = ProceduralTextureGraph::open_graph_in_dir(draft_text, &dir).unwrap();
    let valid = capture_with_draft(&base, &draft_doc, &dir).unwrap();

    // 1. Draft-less session fails `restore_draft` but succeeds `restore_optional_draft`.
    let plain = base.to_text();
    assert!(restore_draft(&plain, &dir).is_err());
    let (_, opt) = restore_optional_draft(&plain, &dir).unwrap();
    assert!(opt.is_none());

    // 2. Single-byte corruption inside draft body fails checksum.
    let flipped = valid.replace("value=0.5", "value=0.6");
    assert_ne!(flipped, valid);
    assert!(restore_draft(&flipped, &dir).is_err());

    // 3. Truncated draft fails.
    let truncated = &valid[..valid.len() / 2];
    assert!(restore_draft(truncated, &dir).is_err());

    // 4. Trailing junk after checksum fails.
    let trailing = format!("{valid}extra\n");
    assert!(restore_draft(&trailing, &dir).is_err());

    // 5. Wrong draft lengths (0, oversized, non-numeric, mismatched) fail.
    let bad_len_zero = format!("BSSESSION 5\ndraft=0\n{plain}session_sha256={}\n", sha256_hex(format!("BSSESSION 5\ndraft=0\n{plain}").as_bytes()));
    assert!(restore_draft(&bad_len_zero, &dir).is_err());

    let bad_len_big = format!(
        "BSSESSION 5\ndraft={}\n{draft_text}{plain}",
        MAX_DRAFT_BYTES + 1
    );
    let bad_len_big = format!("{bad_len_big}session_sha256={}\n", sha256_hex(bad_len_big.as_bytes()));
    assert!(restore_draft(&bad_len_big, &dir).is_err());

    let bad_len_alpha = format!("BSSESSION 5\ndraft=abc\n{draft_text}{plain}");
    let bad_len_alpha = format!(
        "{bad_len_alpha}session_sha256={}\n",
        sha256_hex(bad_len_alpha.as_bytes())
    );
    assert!(restore_draft(&bad_len_alpha, &dir).is_err());

    // 6. Malformed graph body (with valid outer SHA-256!) still fails closed.
    let malformed_graph = "schema=1\nkind=graph\nnodes\n0,image.nope,0,0,\nedges\n";
    let malformed_body = format!("BSSESSION 5\ndraft={}\n{malformed_graph}{plain}", malformed_graph.len());
    let malformed_env = format!(
        "{malformed_body}session_sha256={}\n",
        sha256_hex(malformed_body.as_bytes())
    );
    assert!(restore_draft(&malformed_env, &dir).is_err());

    // 7. Missing linked asset referenced by draft fails closed.
    let missing_ref = "schema=1\nkind=graph\nnodes\n0,asset/missing.bsg,0,0,instance=0\nedges\n";
    let missing_body = format!("BSSESSION 5\ndraft={}\n{missing_ref}{plain}", missing_ref.len());
    let missing_env = format!(
        "{missing_body}session_sha256={}\n",
        sha256_hex(missing_body.as_bytes())
    );
    assert!(restore_draft(&missing_env, &dir).is_err());

    // 8. Missing checksum fails closed.
    let no_checksum = valid.rsplit_once("session_sha256=").unwrap().0;
    assert!(restore_draft(no_checksum, &dir).is_err());

    // 9. Oversized / CRLF / non-graph draft text fails `validate_draft_text`.
    assert!(validate_draft_text("", &dir).is_err());
    assert!(validate_draft_text(&"x".repeat(MAX_DRAFT_BYTES + 1), &dir).is_err());
    assert!(validate_draft_text(&draft_text.replace('\n', "\r\n"), &dir).is_err());
    assert!(validate_draft_text("schema=1\nkind=subgraph\nnodes\nedges\n", &dir).is_err());

    // 10. Double-wrapping a session that already carries a draft is refused.
    let already_draft = StudioSessionData::from_text_in(&valid, &dir).unwrap();
    assert!(capture_with_draft(&already_draft, &draft_doc, &dir).is_err());

    // 11. Corrupt BSSESSION 6 outer wrapper around a valid BSSESSION 5 draft fails closed.
    let mut base_v6 = base.clone();
    base_v6.set_studio_doc("notes", "abc\n".to_string()).unwrap();
    let valid_v6 = capture_with_draft(&base_v6, &draft_doc, &dir).unwrap();
    let corrupt_v6 = valid_v6.replace("abc\n", "xyz\n");
    assert!(restore_draft(&corrupt_v6, &dir).is_err());
}
