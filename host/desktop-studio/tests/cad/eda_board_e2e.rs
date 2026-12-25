use crate::scratch;

use desktop_studio::{
    DesktopStudioApp,
    capability_pipeline::{execute_real_eda_drc, execute_real_eda_gerber},
    eda_board_doc::{
        EdaBoardDocument, FAB_BUNDLE_BOARD_FILE, FAB_BUNDLE_BOM_CSV, FAB_BUNDLE_CENTROID_CSV,
        FAB_BUNDLE_GBL, FAB_BUNDLE_GBO, FAB_BUNDLE_GBP, FAB_BUNDLE_GBS, FAB_BUNDLE_GKO,
        FAB_BUNDLE_GTL, FAB_BUNDLE_GTO, FAB_BUNDLE_GTP, FAB_BUNDLE_GTS, FAB_BUNDLE_MANIFEST_FILE,
        FAB_BUNDLE_NPTH_DRL, FAB_BUNDLE_PTH_DRL, verify_fab_bundle,
    },
    studio_shell::StudioId,
};
use eda_pcb::{
    DrcViolationKind, GerberPrimitive, Layer, PadLayers, PadShape, TraceSegment, parse_excellon,
    parse_gerber_rs274x,
};
use std::fs;
use std::path::PathBuf;

fn scratch_dir(label: &str) -> PathBuf {
    scratch::create_dir(
        foundation::native::resolve_scratch_dir(None),
        &format!("eda-board-e2e-{label}"),
    )
}

fn assert_mask_matches_expanded_pads(
    pads: &[eda_pcb::ResolvedPad],
    layer: Layer,
    expansion_mm: f64,
    gerber_text: &str,
) {
    let parsed = parse_gerber_rs274x(gerber_text).expect("parse mask Gerber X2");
    let flashes: Vec<([f64; 2], PadShape)> = parsed
        .primitives
        .iter()
        .filter_map(|p| match p {
            GerberPrimitive::Flash { center, shape } => Some((*center, *shape)),
            GerberPrimitive::Draw { .. } => None,
        })
        .collect();

    let expected_pads: Vec<&eda_pcb::ResolvedPad> =
        pads.iter().filter(|p| p.layers.includes(layer)).collect();
    assert!(
        flashes.len() >= expected_pads.len(),
        "expected at least {} mask openings on {:?}, got {}",
        expected_pads.len(),
        layer,
        flashes.len()
    );

    let tol = 1e-4;
    for pad in expected_pads {
        let matched = flashes.iter().any(|(center, shape)| {
            let pos_ok = (center[0] - pad.x_mm).abs() <= tol && (center[1] - pad.y_mm).abs() <= tol;
            if !pos_ok {
                return false;
            }
            match (pad.shape, *shape) {
                (PadShape::Circle { diameter_mm: d }, PadShape::Circle { diameter_mm: md }) => {
                    (md - (d + 2.0 * expansion_mm)).abs() <= tol
                }
                (
                    PadShape::Rect {
                        width_mm: w,
                        height_mm: h,
                    },
                    PadShape::Rect {
                        width_mm: mw,
                        height_mm: mh,
                    },
                ) => {
                    (mw - (w + 2.0 * expansion_mm)).abs() <= tol
                        && (mh - (h + 2.0 * expansion_mm)).abs() <= tol
                }
                (
                    PadShape::Oblong {
                        width_mm: w,
                        height_mm: h,
                    },
                    PadShape::Oblong {
                        width_mm: mw,
                        height_mm: mh,
                    },
                ) => {
                    (mw - (w + 2.0 * expansion_mm)).abs() <= tol
                        && (mh - (h + 2.0 * expansion_mm)).abs() <= tol
                }
                _ => false,
            }
        });
        assert!(
            matched,
            "pad {}.{} on {:?} missing expanded mask opening (exp={expansion_mm} mm)",
            pad.pin_ref.refdes, pad.pin_ref.pin, layer
        );
    }
}

#[test]
fn e2e_six_component_board_erc_route_drc_save_reopen_and_fab_bundle() {
    let root = scratch_dir("full-flow");

    let mut doc = EdaBoardDocument::reference_regulator_sensor_board()
        .expect("construct 6-component / 7-net reference board");
    assert_eq!(doc.schematic.components.len(), 6);
    assert_eq!(doc.schematic.nets.len(), 7);
    assert_eq!(doc.board.placements.len(), 6);
    assert_eq!(doc.board.mounting_holes.len(), 4);

    // 1. ERC = 0 errors
    doc.run_erc().expect("reference board must pass ERC");
    assert_eq!(doc.last_erc_passed, Some(true));

    // 2. Route all 7 nets
    let route_summary = doc.route().expect("route_board must route all 7 nets");
    assert_eq!(route_summary.routed_nets, 7);
    assert_eq!(route_summary.total_nets, 7);
    assert!(route_summary.trace_segment_count > 0);
    assert!(route_summary.total_wirelength_mm > 0.0);

    // 3. DRC = 0 violations (with orphan-trace checking enabled)
    assert!(doc.rules.check_orphan_traces);
    let drc_report = doc.run_drc().expect("run_drc");
    assert!(
        drc_report.passed && drc_report.violations.is_empty(),
        "expected 0 DRC violations, got: {:?}",
        drc_report.violations
    );
    assert_eq!(drc_report.routed_nets, 7);
    assert_eq!(drc_report.total_nets, 7);

    // 4. Deterministic .bspcb2 save & reopen round-trip
    let board_path = root.join("sensor_ldo_rev1.bspcb2");
    doc.save_new(&board_path).expect("save .bspcb2");
    let mut reopened = EdaBoardDocument::open(&board_path).expect("reopen .bspcb2");

    assert_eq!(reopened.name, doc.name);
    assert_eq!(reopened.width_mm, doc.width_mm);
    assert_eq!(reopened.height_mm, doc.height_mm);
    assert_eq!(reopened.schematic, doc.schematic);
    assert_eq!(reopened.board, doc.board);
    assert_eq!(reopened.rules, doc.rules);
    assert_eq!(reopened.router_options, doc.router_options);
    assert_eq!(reopened.fab_options, doc.fab_options);
    assert_eq!(
        reopened.revision_sha256().unwrap(),
        doc.revision_sha256().unwrap()
    );

    reopened.run_erc().expect("reopened board ERC");
    let reopened_drc = reopened.run_drc().expect("reopened board DRC");
    assert!(reopened_drc.passed && reopened_drc.violations.is_empty());

    // 5. Export verified fab bundle with SHA-256 manifest
    let bundle_dir = root.join("fab_bundle");
    let export_res = reopened
        .export_fab_bundle(&bundle_dir)
        .expect("export verified fab bundle");
    assert_eq!(export_res.bundle_files.len(), 15);
    assert_eq!(export_res.verification.silk_over_pad_violations, 0);
    assert_eq!(export_res.verification.mask_bridge_violations, 0);

    for fname in [
        FAB_BUNDLE_BOARD_FILE,
        FAB_BUNDLE_GTL,
        FAB_BUNDLE_GBL,
        FAB_BUNDLE_GTS,
        FAB_BUNDLE_GBS,
        FAB_BUNDLE_GTO,
        FAB_BUNDLE_GBO,
        FAB_BUNDLE_GTP,
        FAB_BUNDLE_GBP,
        FAB_BUNDLE_GKO,
        FAB_BUNDLE_PTH_DRL,
        FAB_BUNDLE_NPTH_DRL,
        FAB_BUNDLE_BOM_CSV,
        FAB_BUNDLE_CENTROID_CSV,
        FAB_BUNDLE_MANIFEST_FILE,
    ] {
        assert!(
            bundle_dir.join(fname).is_file(),
            "missing exported bundle file `{fname}`"
        );
    }

    // 6. Full bundle verification from disk
    let verify_res = verify_fab_bundle(&bundle_dir).expect("verify exported fab bundle");
    assert_eq!(verify_res.board_name, "sensor_ldo_rev1");
    assert_eq!(verify_res.verified_files, 14);
    assert_eq!(verify_res.drc_violations, 0);
    assert_eq!(verify_res.fab_report.silk_over_pad_violations, 0);
    assert_eq!(verify_res.fab_report.mask_bridge_violations, 0);
    assert!(verify_res.fab_report.top_silk_primitives > 0);
    assert!(verify_res.fab_report.bottom_silk_primitives > 0);
    assert!(verify_res.fab_report.top_paste_flashes > 0);
    assert!(verify_res.fab_report.bottom_paste_flashes > 0);
    assert!(verify_res.fab_report.pth_drill_hits >= 4);
    assert_eq!(verify_res.fab_report.npth_drill_hits, 4);
    assert_eq!(verify_res.fab_report.bom_rows, 6);
    assert_eq!(verify_res.fab_report.centroid_rows, 6);

    // 7. Independent Gerber X2 header & mask expansion round-trip check
    let pads = reopened.board.resolved_pads().expect("resolved pads");
    let exp = reopened.fab_options.solder_mask_expansion_mm;
    let gts = fs::read_to_string(bundle_dir.join(FAB_BUNDLE_GTS)).unwrap();
    let gbs = fs::read_to_string(bundle_dir.join(FAB_BUNDLE_GBS)).unwrap();
    assert_mask_matches_expanded_pads(&pads, Layer::TopCopper, exp, &gts);
    assert_mask_matches_expanded_pads(&pads, Layer::BottomCopper, exp, &gbs);

    for (fname, expected_fn) in [
        (FAB_BUNDLE_GTL, "Copper,L1,Top"),
        (FAB_BUNDLE_GBL, "Copper,L2,Bot"),
        (FAB_BUNDLE_GTS, "Soldermask,Top"),
        (FAB_BUNDLE_GBS, "Soldermask,Bot"),
        (FAB_BUNDLE_GTO, "Legend,Top"),
        (FAB_BUNDLE_GBO, "Legend,Bot"),
        (FAB_BUNDLE_GTP, "Paste,Top"),
        (FAB_BUNDLE_GBP, "Paste,Bot"),
        (FAB_BUNDLE_GKO, "Profile,NP"),
    ] {
        let content = fs::read_to_string(bundle_dir.join(fname)).unwrap();
        let parsed = parse_gerber_rs274x(&content).unwrap();
        assert_eq!(
            parsed.file_function(),
            Some(expected_fn),
            "FileFunction mismatch in `{fname}`"
        );
    }

    // 8. Independent PTH vs NPTH Excellon separation check
    let pth = parse_excellon(&fs::read_to_string(bundle_dir.join(FAB_BUNDLE_PTH_DRL)).unwrap())
        .expect("parse PTH drill");
    let npth = parse_excellon(&fs::read_to_string(bundle_dir.join(FAB_BUNDLE_NPTH_DRL)).unwrap())
        .expect("parse NPTH drill");
    assert_eq!(npth.hits.len(), 4);
    assert!(
        npth.hits.iter().all(|h| (h.diameter_mm - 3.2).abs() < 1e-3),
        "NPTH hits should all be 3.2 mm M3 holes"
    );
    let expected_th_pads = pads
        .iter()
        .filter(|p| p.layers == PadLayers::ThroughHole)
        .count();
    assert_eq!(pth.hits.len(), expected_th_pads + reopened.board.vias.len());
    assert!(
        pth.hits.iter().all(|h| (h.diameter_mm - 3.2).abs() > 0.1),
        "PTH drill file must not contain NPTH mounting holes"
    );

    // 9. BOM & Centroid content check
    let bom = fs::read_to_string(bundle_dir.join(FAB_BUNDLE_BOM_CSV)).unwrap();
    for needle in [
        "AMS1117-3.3",
        "TMP102-CTRL",
        "10uF",
        "330R",
        "LED_GREEN",
        "CONN_4P",
    ] {
        assert!(bom.contains(needle), "BOM missing `{needle}`:\n{bom}");
    }
    let centroid = fs::read_to_string(bundle_dir.join(FAB_BUNDLE_CENTROID_CSV)).unwrap();
    for refdes in ["J1", "U1", "C1", "U2", "R1", "D1"] {
        assert!(
            centroid.contains(refdes),
            "Centroid CSV missing `{refdes}`:\n{centroid}"
        );
    }
}

#[test]
fn negative_orphan_trace_stub_caught_by_drc_and_blocks_fab_export() {
    let root = scratch_dir("orphan-stub");
    let mut doc = EdaBoardDocument::reference_regulator_sensor_board().unwrap();
    doc.run_erc().unwrap();
    doc.route().unwrap();
    let clean = doc.run_drc().unwrap();
    assert!(clean.passed, "clean routed board must pass DRC");

    // Inject a floating disconnected orphan trace stub in open board space
    let net_id = doc.board.netlist.nets[0].id;
    doc.board.traces.push(TraceSegment {
        net_id,
        layer: Layer::BottomCopper,
        start: [14.0, 5.0],
        end: [19.0, 5.0],
        width_mm: 0.25,
    });

    let dirty = doc.run_drc().unwrap();
    assert!(!dirty.passed, "orphan trace stub must fail DRC");
    assert!(
        dirty
            .violations
            .iter()
            .any(|v| v.kind == DrcViolationKind::OrphanTrace),
        "expected DrcViolationKind::OrphanTrace, got: {:?}",
        dirty.violations
    );

    let blocked_dir = root.join("blocked_bundle");
    let err = doc
        .export_fab_bundle(&blocked_dir)
        .expect_err("orphan trace stub must block fab bundle export");
    assert!(
        err.contains("OrphanTrace") || err.contains("DRC"),
        "unexpected error message: {err}"
    );
    assert!(
        !blocked_dir.exists(),
        "blocked export must not create bundle directory"
    );

    // Removing the orphan trace restores clean DRC and unblocks export
    doc.board.traces.pop();
    let restored = doc.run_drc().unwrap();
    assert!(restored.passed && restored.violations.is_empty());
}

#[test]
fn negative_tampered_bspcb2_and_tampered_or_stray_fab_bundle_fail_verification() {
    let root = scratch_dir("tamper");
    let mut doc = EdaBoardDocument::reference_regulator_sensor_board().unwrap();
    doc.run_erc().unwrap();
    doc.route().unwrap();
    assert!(doc.run_drc().unwrap().passed);

    // Tampered .bspcb2 body fails checksum
    let bspcb2_path = root.join("board.bspcb2");
    doc.save_new(&bspcb2_path).unwrap();
    let raw = fs::read_to_string(&bspcb2_path).unwrap();
    let bad_body_path = root.join("tampered_body.bspcb2");
    fs::write(
        &bad_body_path,
        raw.replacen("sensor_ldo_rev1", "sensor_ldo_rev9", 1),
    )
    .unwrap();
    let err = EdaBoardDocument::open(&bad_body_path).expect_err("tampered .bspcb2 must fail");
    assert!(err.contains("checksum"), "unexpected error: {err}");

    // Tampered .bspcb2 SHA256 digest fails
    let bad_hash_path = root.join("tampered_hash.bspcb2");
    let mut bad_hash = raw.clone();
    let last_ch = bad_hash.pop().unwrap();
    let flip = bad_hash.pop().unwrap();
    bad_hash.push(if flip == '0' { '1' } else { '0' });
    bad_hash.push(last_ch);
    fs::write(&bad_hash_path, bad_hash).unwrap();
    assert!(EdaBoardDocument::open(&bad_hash_path).is_err());

    // Export valid bundle, then verify tamper detection on files, missing file, and stray file
    let bundle_dir = root.join("bundle");
    doc.export_fab_bundle(&bundle_dir).unwrap();
    verify_fab_bundle(&bundle_dir).unwrap();

    for (fname, needle, replacement) in [
        (FAB_BUNDLE_GTL, "%MOMM*%", "%MOIN*%"),
        (FAB_BUNDLE_NPTH_DRL, "C3.200", "C3.500"),
        (FAB_BUNDLE_BOM_CSV, "AMS1117-3.3", "AMS1117-5.0"),
    ] {
        let p = bundle_dir.join(fname);
        let orig = fs::read_to_string(&p).unwrap();
        assert!(orig.contains(needle), "{fname} missing `{needle}`");
        fs::write(&p, orig.replacen(needle, replacement, 1)).unwrap();
        let e = verify_fab_bundle(&bundle_dir)
            .expect_err("tampered fab bundle file must fail verification");
        assert!(e.contains(fname), "error should name `{fname}`: {e}");
        fs::write(&p, orig).unwrap();
    }

    // Stray file rejected
    let stray = bundle_dir.join("stray.gbr");
    fs::write(&stray, "unexpected").unwrap();
    let e = verify_fab_bundle(&bundle_dir).expect_err("stray file must fail verification");
    assert!(e.contains("stray.gbr"), "unexpected error: {e}");
    fs::remove_file(&stray).unwrap();

    // Missing file rejected
    let gto_path = bundle_dir.join(FAB_BUNDLE_GTO);
    let gto_backup = fs::read_to_string(&gto_path).unwrap();
    fs::remove_file(&gto_path).unwrap();
    let e = verify_fab_bundle(&bundle_dir).expect_err("missing file must fail verification");
    assert!(e.contains(FAB_BUNDLE_GTO), "unexpected error: {e}");
    fs::write(&gto_path, gto_backup).unwrap();

    // Restored bundle passes again
    verify_fab_bundle(&bundle_dir).unwrap();
}

#[test]
fn studio_script_workflow_and_legacy_coupon_coexistence() {
    let root = scratch_dir("studio-workflow");
    let bspcb2_path = root.join("studio_board.bspcb2");
    let bundle_dir = root.join("studio_bundle");

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Eda);

    let script = format!(
        "eda_doc_new_reference\n\
         eda_doc_erc\n\
         eda_doc_route\n\
         eda_doc_drc\n\
         query eda_doc\n\
         eda_doc_save {}\n\
         eda_doc_clear\n\
         eda_doc_open {}\n\
         eda_doc_drc\n\
         eda_doc_export {}\n\
         eda_doc_verify {}\n",
        bspcb2_path.display(),
        bspcb2_path.display(),
        bundle_dir.display(),
        bundle_dir.display(),
    );
    let out = app
        .run_script_text(&script)
        .expect("run EDA doc Studio script");
    assert_eq!(out.executed_commands, 11);
    assert_eq!(out.queries.len(), 1);
    assert_eq!(out.queries[0].0, "eda_doc");
    assert!(
        out.queries[0].1.contains("comps=6 nets=7")
            && out.queries[0].1.contains("erc=ok")
            && out.queries[0].1.contains("drc=0"),
        "unexpected eda_doc summary: {}",
        out.queries[0].1
    );

    // AssetDb received all 13 published fab artifacts matching disk bytes
    for fname in [
        FAB_BUNDLE_GTL,
        FAB_BUNDLE_GBL,
        FAB_BUNDLE_GTS,
        FAB_BUNDLE_GBS,
        FAB_BUNDLE_GTO,
        FAB_BUNDLE_GBO,
        FAB_BUNDLE_GTP,
        FAB_BUNDLE_GBP,
        FAB_BUNDLE_GKO,
        FAB_BUNDLE_PTH_DRL,
        FAB_BUNDLE_NPTH_DRL,
        FAB_BUNDLE_BOM_CSV,
        FAB_BUNDLE_CENTROID_CSV,
    ] {
        let uri = format!("eda://boards/sensor_ldo_rev1/{fname}");
        let rec = app
            .workspace
            .context
            .doc
            .db
            .get_by_uri(&uri)
            .unwrap_or_else(|| panic!("missing published asset `{uri}`"));
        assert_eq!(
            rec.payload.as_slice(),
            fs::read(bundle_dir.join(fname)).unwrap().as_slice(),
            "published asset `{uri}` diverges from bundle file on disk"
        );
    }

    // Legacy 16x10 coupon path still works untouched in the same Studio session
    let coupon_out = app
        .run_script_text("eda_clear\neda_route vcc top\neda_route gnd bottom\nquery eda")
        .expect("legacy 16x10 coupon script must still work");
    assert!(
        coupon_out.queries[0].1.contains("drc=0"),
        "unexpected legacy coupon query: {}",
        coupon_out.queries[0].1
    );
    assert_eq!(
        execute_real_eda_drc(&mut app.workspace.interactive.eda).unwrap(),
        0
    );
    let (uri, gbr, drl) = execute_real_eda_gerber(
        &mut app.workspace.interactive.eda,
        &mut app.workspace.context.doc,
    )
    .unwrap();
    assert!(uri.starts_with("eda://boards/main_"));
    assert!(!gbr.is_empty() && !drl.is_empty());

    // Switching away from EDA studio still guards eda_doc_* commands
    app.select_studio(StudioId::Cad);
    assert!(app.run_script_text("eda_doc_route").is_err());
}
